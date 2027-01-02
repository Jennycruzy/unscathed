//! A machine whose memory is healed: it runs in short steps, each made safe
//! before anything it did is let out (`heal/docs/steps.md`).
//!
//! A step ends with a cut. The disks and the devices are had to stand still
//! while the machine runs on, then its processors are parked, its state is
//! read, and the host module freezes its memory. The machine runs again at
//! once, into the next step, while the frozen one is made safe; only then are
//! its disk writes committed, and only then are its frames sent.
//!
//! The state read at the last safe step is kept: it is what the machine goes
//! back to when a page written since is lost ([`Steps::go_back`]).

use std::collections::{BTreeMap, VecDeque};
use std::os::fd::{AsRawFd, BorrowedFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use virtax_host_module::{HealAnswer, HealCounts, HealFailure, HealStop, Healed, Memory};
use virtax_machine::{BlockName, Machine, VolumeName};
use vmm_sys_util::eventfd::{EFD_NONBLOCK, EventFd};

use super::bus::lock;
use super::virtio::net_pending::{Crowd, Pending};
use super::{Ending, Vm, lost, memory, saved, vcpu};
use crate::storage::{Storage, Undone};

/// How long a step is unless the order says otherwise.
pub const INTERVAL: Duration = Duration::from_millis(100);
/// How long a step is at least that ends early: only where the order left the
/// length of a step to us, and for a net that has much to send, or anything and
/// the machine has little else to do, which a cut then takes little from.
pub const SOON: Duration = Duration::from_millis(5);
/// What a step may be asked to be. Shorter, the machine would do little but be
/// cut. Longer, its ARP requests would wait past the three seconds in which it
/// gives up on a neighbour that does not answer, and drops what it had for it.
pub const SHORTEST: Duration = Duration::from_millis(10);
pub const LONGEST: Duration = Duration::from_secs(2);
/// How many safe pages are read after each step, to find one changed that no
/// one touched.
const PATROLLED: u64 = 256;
/// The first wait before the storage server is asked again what it did not
/// answer, doubled up to [`ASK_MOST`].
const ASK_FIRST: Duration = Duration::from_millis(5);
const ASK_MOST: Duration = Duration::from_secs(1);
/// How long the storage server is asked again once the machine is ending.
const ASK_AT_END: Duration = Duration::from_secs(5);
/// How long the module is asked again to take the memory back while the host
/// has no memory for it.
const ROOM_WITHIN: Duration = Duration::from_secs(5);
/// How long an order that pauses the machine waits for the step under way.
const PAUSE_WITHIN: Duration = Duration::from_secs(10);

/// Why the steps do not go on.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Halt {
    /// Healing is not turned on: nothing of the machine changed, and it runs
    /// on as it did.
    Refused(String),
    /// What is not safe was lost: the machine is to go back to its safe step.
    Back(String),
    /// The machine cannot go on at all.
    Stop(String),
}

/// What the steps are made of: the machine, its memory's healing, its disks
/// and its nets. The order they are called in is [`Steps`]'s alone.
trait Parts {
    type State;

    /// Turns the module's healing on, no device writing the machine's memory
    /// meanwhile.
    fn turn_on(&self) -> Result<(), Halt>;
    /// Builds the parity of the machine's memory, while it runs.
    fn build(&self) -> Result<(), Halt>;
    /// Has the disks' writes and the nets' frames kept pending from here on.
    fn keep_output(&self) -> Result<(), Halt>;
    /// Has the lost pages found so far healed.
    fn look(&self) -> Result<(), Halt>;
    /// Has every disk and device stand still for the cut of `step`, the
    /// machine running on.
    fn stand(&self, step: u64) -> Result<(), Halt>;
    /// Parks the processors. Done again it changes nothing.
    fn park(&self) -> vcpu::Paused;
    /// Ends `step` of the nets' frames, sees that every device stands, and
    /// reads the machine's state, none of one whose processors ended.
    fn read(&self, step: u64, parked: vcpu::Paused) -> Result<Option<Self::State>, Halt>;
    /// Freezes what the machine wrote since the step before; says its number.
    fn freeze(&self) -> Result<u64, Halt>;
    /// Lets the processors run.
    fn run(&self);
    /// Lets the disks and the devices go on.
    fn go(&self) -> Result<(), Halt>;
    fn make_safe(&self, step: u64) -> Result<(), Halt>;
    fn commit(&self, step: u64) -> Result<(), Halt>;
    fn send(&self, step: u64) -> Result<(), Halt>;
    fn patrol(&self) -> Result<(), Halt>;
    /// Quiets every device of the parked machine: none touches its memory from
    /// here on, nor has a frame of it in its hands.
    fn quiet(&self) -> Result<(), Halt>;
    /// Forgets all output since `safe`, which the machine goes back to.
    fn forget(&self, safe: u64) -> Result<(), Halt>;
    /// Takes the machine's memory back to what it was at `safe`.
    fn back(&self, safe: u64) -> Result<(), Halt>;
    /// Sets the machine but its memory back to `state`.
    fn set_back(&self, state: &Self::State) -> Result<(), Halt>;
    /// Starts the devices of a machine set back, each disk joined to its
    /// storage server.
    fn start(&self) -> Result<(), Halt>;
    /// Lets the processors of a machine set back run, one that ended since too.
    fn run_from_before(&self);
    /// Has the machine, which runs on from `safe`, sent again what it was sent
    /// since.
    fn send_again(&self, safe: u64);
    /// Turns the module's healing off, and lets the output straight out again:
    /// only once nothing is pending.
    fn turn_off(&self) -> Result<(), Halt>;
    /// Forgets all output since `safe`, and keeps none any more. The machine
    /// is over: what cannot be done is logged.
    fn abandon(&self, safe: u64);
    /// Ends the machine, saying why.
    fn stop(&self, reason: String);
}

/// The steps of one machine, in their order.
struct Steps<P: Parts> {
    parts: P,
    counted: Arc<Counted>,
    /// The states of the safe step and of the one being made safe.
    kept: VecDeque<(u64, P::State)>,
    /// The last safe step.
    safe: u64,
    /// How often the machine went back.
    backs: u64,
}

/// Whether the machine runs on once its step is frozen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Then {
    Runs,
    /// Its last step: it stays parked, and its devices still.
    Stays,
}

impl<P: Parts> Steps<P> {
    fn new(parts: P, counted: Arc<Counted>) -> Self {
        Self {
            parts,
            counted,
            kept: VecDeque::new(),
            safe: 0,
            backs: 0,
        }
    }

    /// Turns healing on, up to a first step that is safe.
    fn begin(&mut self) -> Result<vcpu::Paused, Halt> {
        self.parts.turn_on()?;
        self.parts.build()?;
        self.parts.keep_output()?;
        self.take(Then::Runs)
    }

    /// Ends the step under way, makes it safe, and lets out what it did.
    /// Nothing of it goes out before [`Parts::make_safe`] answered that it is
    /// safe, and no frame before every disk has the writes the machine made
    /// before it.
    fn take(&mut self, then: Then) -> Result<vcpu::Paused, Halt> {
        let step = self.safe + 1;
        self.parts.look()?;
        self.parts.stand(step)?;
        let parking = Instant::now();
        let parked = self.parts.park();
        let state = self.parts.read(step, parked)?;
        let frozen = self.parts.freeze()?;
        if frozen != step {
            return Err(Halt::Stop(format!(
                "the host module froze step {frozen} of the machine's memory where its disks and nets were cut at step {step}"
            )));
        }
        if let Some(state) = state {
            self.kept.push_back((step, state));
        }
        if then == Then::Runs {
            self.parts.run();
            self.counted.paused(parking.elapsed());
            self.parts.go()?;
        }
        let making = Instant::now();
        self.parts.make_safe(step)?;
        self.safe = step;
        self.counted.safe(making.elapsed());
        self.parts.commit(step)?;
        self.parts.send(step)?;
        self.kept.retain(|(kept, _)| *kept >= step);
        self.parts.patrol()?;
        tracing::debug!(
            step,
            pause_us = self.counted.pause_us_last.load(Ordering::Relaxed),
            safe_us = self.counted.safe_us_last.load(Ordering::Relaxed),
            "a step is safe"
        );
        Ok(parked)
    }

    /// Makes one last step safe and turns healing off. The machine is left
    /// parked, or its processors have ended.
    fn end(&mut self) -> Result<(), Halt> {
        let _parked = self.take(Then::Stays)?;
        self.parts.turn_off()
    }

    /// Ends the steps as `over` says; false if the machine that said it ended
    /// said so before it went back, and runs on.
    fn over(&mut self, over: Over) -> Result<bool, Halt> {
        let whole = match over {
            Over::Off | Over::Machine { whole: true } => true,
            Over::Machine { whole: false } => false,
            Over::Itself { backs, .. } if backs != self.backs => return Ok(false),
            Over::Itself { whole, .. } => {
                // It may have crashed for what was lost under it.
                self.parts.look()?;
                whole
            }
        };
        if !whole {
            let _parked = self.parts.park();
            self.parts.abandon(self.safe);
            return Ok(true);
        }
        self.end()?;
        if over == Over::Off {
            self.parts.run();
            self.parts.go()?;
        }
        Ok(true)
    }

    /// The steps cannot go on: the machine is held where it is, so that
    /// nothing runs on from what was lost, and stops.
    fn halted(&mut self, halt: Halt) -> String {
        let _parked = self.parts.park();
        let reason = match halt {
            Halt::Refused(reason) | Halt::Stop(reason) => reason,
            Halt::Back(why) => format!(
                "{why}, and the machine is not taken back to {}",
                match self.safe {
                    0 => String::from("a safe step: it has none yet"),
                    safe => format!("step {safe}, its last safe one: what it did since is lost"),
                }
            ),
        };
        self.parts.abandon(self.safe);
        self.parts.stop(reason.clone());
        reason
    }

    /// Goes on from `halt`: a machine that is to go back does, again and again
    /// if what it goes back on is lost meanwhile, and any other stops, as one
    /// does that is ending or whose safe state there is none of. Why it
    /// stopped, if it did.
    fn recover(&mut self, mut halt: Halt, shared: &Shared) -> Result<(), String> {
        let mut wait = ASK_FIRST.min(shared.interval);
        loop {
            tracing::debug!(
                ?halt,
                safe = self.safe,
                "the steps do not go on as they were"
            );
            let Halt::Back(why) = &halt else {
                return Err(self.halted(halt));
            };
            if self.safe == 0 || shared.is_ending() {
                return Err(self.halted(halt));
            }
            let why = why.clone();
            match self.go_back(&why) {
                Ok(()) => return Ok(()),
                Err(again @ Halt::Back(_)) => {
                    shared.ask_again_after(wait);
                    wait = (wait * 2).min(ASK_MOST);
                    halt = again;
                }
                Err(other) => halt = other,
            }
        }
    }

    /// Takes the machine back to its last safe step, from wherever in a step it
    /// is, and lets it run on from there.
    ///
    /// What that step did is let out first, if it was not all: it is what the
    /// machine did. All output since is forgotten before the memory goes back:
    /// the storage server answers what it took into the memory as it is before
    /// it forgets it, and an answer that came later would be of a request the
    /// machine never made. The state goes on top of the memory it was read
    /// with. Only then does anything of the machine run.
    ///
    /// Done again, it is as done once: the state of the safe step is kept until
    /// the next one is safe.
    fn go_back(&mut self, why: &str) -> Result<(), Halt> {
        let (began, safe) = (Instant::now(), self.safe);
        let _parked = self.parts.park();
        self.parts.quiet()?;
        self.parts.commit(safe)?;
        self.parts.send(safe)?;
        self.parts.forget(safe)?;
        self.parts.back(safe)?;
        // That of the step that was being made safe is of a time that never was.
        self.kept.retain(|(step, _)| *step == safe);
        let Some((_, state)) = self.kept.front() else {
            return Err(Halt::Stop(format!(
                "{why}, and the state the machine had at step {safe} is not kept"
            )));
        };
        self.parts.set_back(state)?;
        self.parts.start()?;
        self.parts.run_from_before();
        self.backs += 1;
        self.counted.back(began.elapsed());
        tracing::warn!(
            %why,
            safe,
            back_us = self.counted.back_us_last.load(Ordering::Relaxed),
            "the machine went back to its last safe step"
        );
        self.parts.go()?;
        self.parts.send_again(safe);
        Ok(())
    }
}

/// What the vmm counts of a machine's healing, beside what the module does.
#[derive(Debug, Default)]
struct Counted {
    pause_us_last: AtomicU64,
    pause_us_max: AtomicU64,
    safe_us_last: AtomicU64,
    back_us_last: AtomicU64,
    back_us_max: AtomicU64,
    /// What was pending of each disk at its last cut, in bytes, and how often
    /// its rings were left alone for want of room.
    disks: Mutex<BTreeMap<VolumeName, (u64, u64)>>,
}

fn micros(took: Duration) -> u64 {
    u64::try_from(took.as_micros()).unwrap_or(u64::MAX)
}

impl Counted {
    fn paused(&self, took: Duration) {
        self.pause_us_last.store(micros(took), Ordering::Relaxed);
        self.pause_us_max.fetch_max(micros(took), Ordering::Relaxed);
    }

    fn safe(&self, took: Duration) {
        self.safe_us_last.store(micros(took), Ordering::Relaxed);
    }

    fn back(&self, took: Duration) {
        self.back_us_last.store(micros(took), Ordering::Relaxed);
        self.back_us_max.fetch_max(micros(took), Ordering::Relaxed);
    }
}

/// How the machine's healing stands, as those outside its thread see it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Stage {
    Starting,
    On,
    /// Turned off, or never on: why, if it was refused.
    Off(Option<String>),
    /// The machine was stopped for it.
    Stopped(String),
}

/// Who ends the steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Over {
    /// Healing is turned off; the machine runs on.
    Off,
    /// The machine is ended by who has it. `whole` says that what it did last
    /// still counts.
    Machine { whole: bool },
    /// The machine says that it ended, having gone back `backs` times by then:
    /// `whole` if as it meant to, and not by a fault. If that was since a step
    /// that is lost, it goes back instead, and runs on.
    Itself { whole: bool, backs: u64 },
}

#[derive(Debug)]
struct Turn {
    /// An order has the machine paused: no step is taken, and nothing here
    /// lets its processors run.
    paused: bool,
    /// A step is being taken, or the machine goes back: no order pauses the machine meanwhile.
    under_way: bool,
    over: Option<Over>,
    stage: Stage,
}

/// What the thread of the steps does next.
/// Whether a machine that used `used` of the `whole` time of its processors is
/// idle, as it `was` before: below half it becomes so, and it stays so below
/// three quarters. Steps that end early take processor time of their own, and
/// would else end themselves.
fn is_idle(was: bool, used: Duration, whole: Duration) -> bool {
    if was {
        used * 4 < whole * 3
    } else {
        used * 2 < whole
    }
}

/// The processor time of this process, its machine's processors with it.
fn processor_time() -> Duration {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: time is a valid timespec that outlives the call.
    let _ = unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &raw mut time) };
    Duration::new(
        u64::try_from(time.tv_sec).unwrap_or(0),
        u32::try_from(time.tv_nsec).unwrap_or(0),
    )
}

#[derive(Debug, PartialEq, Eq)]
enum Next {
    /// The module found something, or an order changed what is wanted. The
    /// machine may go back for it.
    Look,
    /// As [`Next::Look`], of a machine that an order has paused.
    Glance,
    Step,
    Over(Over),
}

/// What the thread of the steps shares with the orders.
struct Shared {
    turn: Mutex<Turn>,
    changed: Condvar,
    /// Written by the module when it finds a lost page, and here when an order
    /// changes the turn.
    wake: EventFd,
    interval: Duration,
    /// What a net with much to send tells, where a step may end early for it.
    crowd: Option<Arc<Crowd>>,
    /// When it was last seen how much the machine uses, and the processor time
    /// this process, the machine's processors with it, had then.
    used: Mutex<(Instant, Duration)>,
    /// Whether the machine had left half of its processors' time unused then.
    idle: AtomicBool,
    processors: u32,
    counted: Arc<Counted>,
    nets: Mutex<Vec<Arc<Pending>>>,
}

impl Shared {
    fn new(interval: Duration, counted: Arc<Counted>) -> std::io::Result<Self> {
        Ok(Self {
            turn: Mutex::new(Turn {
                paused: false,
                under_way: true,
                over: None,
                stage: Stage::Starting,
            }),
            changed: Condvar::new(),
            wake: EventFd::new(EFD_NONBLOCK)?,
            interval,
            crowd: None,
            used: Mutex::new((Instant::now(), processor_time())),
            idle: AtomicBool::new(false),
            processors: 1,
            counted,
            nets: Mutex::default(),
        })
    }

    /// Steps of `interval`, or sooner when a net has much to send.
    fn sooner(interval: Duration, processors: u32, counted: Arc<Counted>) -> std::io::Result<Self> {
        Ok(Self {
            processors,
            crowd: Some(Arc::new(Crowd::new()?)),
            ..Self::new(interval, counted)?
        })
    }

    /// A step is taken: what the nets have to send counts anew, and so does what
    /// the machine uses.
    fn stepped(&self) {
        let Some(crowd) = &self.crowd else {
            return;
        };
        crowd.served();
        // Over as long as a step left to last: in the few milliseconds of one
        // that ended early an answer being made looks like work.
        let now = (Instant::now(), processor_time());
        let mut before = lock(&self.used);
        let passed = now.0 - before.0;
        if passed < self.interval {
            return;
        }
        let used = now.1.saturating_sub(before.1);
        *before = now;
        let idle = self.idle.load(Ordering::Relaxed);
        self.idle.store(
            is_idle(idle, used, passed * self.processors),
            Ordering::Relaxed,
        );
    }

    /// When the step that is due at `due` is, as the nets stand now.
    fn hurried(&self, due: Instant) -> Instant {
        match &self.crowd {
            Some(crowd)
                if crowd.has_much() || (crowd.has_some() && self.idle.load(Ordering::Relaxed)) =>
            {
                due - self.interval.saturating_sub(SOON)
            }
            _ => due,
        }
    }

    /// Has no step taken until [`Self::resume`], once the one under way is
    /// done: false if it is not within `within`, and the steps go on.
    fn pause(&self, within: Duration) -> bool {
        self.change(|turn| turn.paused = true);
        let done = self.wait_while(Some(within), |turn| turn.under_way);
        if !done {
            self.resume();
        }
        done
    }

    fn resume(&self) {
        self.change(|turn| turn.paused = false);
    }

    fn change<T>(&self, change: impl FnOnce(&mut Turn) -> T) -> T {
        let changed = change(&mut lock(&self.turn));
        self.changed.notify_all();
        self.look();
        changed
    }

    /// Waits while `wait` says so of the turn, at most `within`: whether it
    /// came to say otherwise.
    fn wait_while(&self, within: Option<Duration>, wait: impl Fn(&Turn) -> bool) -> bool {
        let turn = lock(&self.turn);
        match within {
            None => {
                drop(
                    self.changed
                        .wait_while(turn, |turn| wait(turn))
                        .unwrap_or_else(PoisonError::into_inner),
                );
                true
            }
            Some(within) => !self
                .changed
                .wait_timeout_while(turn, within, |turn| wait(turn))
                .unwrap_or_else(PoisonError::into_inner)
                .1
                .timed_out(),
        }
    }

    /// What is to be done next, waiting for it: a step once `latest` has come,
    /// or sooner for a net with much to send, and never with `latest` none. All but a glance is under way from here until
    /// [`Self::done`].
    fn next(&self, latest: Option<Instant>) -> Next {
        loop {
            let due = latest.map(|due| self.hurried(due));
            {
                let mut turn = lock(&self.turn);
                match turn.over {
                    Some(over @ (Over::Machine { .. } | Over::Itself { .. })) => {
                        turn.under_way = true;
                        return Next::Over(over);
                    }
                    Some(over) if !turn.paused => {
                        turn.under_way = true;
                        return Next::Over(over);
                    }
                    None if !turn.paused && due.is_some_and(|due| due <= Instant::now()) => {
                        turn.under_way = true;
                        return Next::Step;
                    }
                    _ => {}
                }
                // A turn changed from here on writes the event first waited on
                // below.
                drop(turn);
            }
            let paused = lock(&self.turn).paused;
            let within = match due {
                Some(due) if !paused => {
                    let left = due.saturating_duration_since(Instant::now());
                    // Rounded up, so that the wait does not end just before.
                    i32::try_from(left.as_millis() + 1).unwrap_or(i32::MAX)
                }
                _ => -1,
            };
            if self.woken(within) {
                let mut turn = lock(&self.turn);
                if turn.paused {
                    return Next::Glance;
                }
                turn.under_way = true;
                return Next::Look;
            }
        }
    }

    /// Waits for the event at most `within` milliseconds, for ever if that is
    /// negative.
    fn woken(&self, within: i32) -> bool {
        let polled = |fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // One that is negative is passed over.
        let crowd = self.crowd.as_ref().map_or(-1, |crowd| crowd.fd());
        let mut both = [polled(self.wake.as_raw_fd()), polled(crowd)];
        // SAFETY: both are valid pollfds that outlive the call.
        let ready = unsafe { libc::poll(both.as_mut_ptr(), 2, within) };
        if ready > 0
            && both[1].revents != 0
            && let Some(crowd) = &self.crowd
        {
            crowd.heard();
        }
        ready > 0 && self.wake.read().is_ok()
    }

    fn wake_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: the event owns the descriptor, and is borrowed as long as
        // what this answers.
        unsafe { BorrowedFd::borrow_raw(self.wake.as_raw_fd()) }
    }

    /// Has the thread of the steps look for what is lost.
    fn look(&self) {
        if let Err(error) = self.wake.write(1) {
            tracing::error!(%error, "cannot wake the thread of the machine's steps");
        }
    }

    fn done(&self) {
        lock(&self.turn).under_way = false;
        self.changed.notify_all();
    }

    /// The machine went back: if it had ended, it has not.
    fn went_back(&self) {
        let mut turn = lock(&self.turn);
        if matches!(turn.over, Some(Over::Itself { .. })) {
            turn.over = None;
        }
    }

    /// The machine that said it ended runs on.
    fn runs_on(&self) {
        self.went_back();
        self.done();
    }

    /// Whether the machine is ending and does not go back any more: who has it
    /// ends it, or it ended itself and an order had it paused, which going back
    /// would let run.
    fn is_ending(&self) -> bool {
        let turn = lock(&self.turn);
        match turn.over {
            Some(Over::Machine { .. }) => true,
            Some(Over::Itself { .. }) => turn.paused,
            Some(Over::Off) | None => false,
        }
    }

    fn stage(&self) -> Stage {
        lock(&self.turn).stage.clone()
    }

    fn set_stage(&self, stage: Stage) {
        let mut turn = lock(&self.turn);
        turn.stage = stage;
        turn.under_way = false;
        drop(turn);
        self.changed.notify_all();
    }

    /// Waits up to `within` before something is asked for again: false once
    /// the machine is ending, which nothing holds up for long.
    fn ask_again_after(&self, within: Duration) -> bool {
        let ending =
            |turn: &Turn| matches!(turn.over, Some(Over::Machine { .. } | Over::Itself { .. }));
        if ending(&lock(&self.turn)) {
            std::thread::sleep(within);
            return false;
        }
        !self.wait_while(Some(within), |turn| !ending(turn))
    }
}

/// Takes the machine through its steps until it is told to end or cannot go
/// on.
fn serve<P: Parts>(steps: &mut Steps<P>, shared: &Shared) {
    // A turn of its own, as each step: no order pauses the machine while its
    // healing is turned on, but while its parity is built.
    let mut parked = match steps.begin() {
        Ok(parked) => parked,
        Err(Halt::Refused(reason)) => {
            shared.set_stage(Stage::Off(Some(reason)));
            return;
        }
        Err(halt) => match steps.recover(halt, shared) {
            Ok(()) => vcpu::Paused::Whole,
            Err(reason) => {
                shared.set_stage(Stage::Stopped(reason));
                return;
            }
        },
    };
    tracing::info!(
        interval_ms = shared.interval.as_millis(),
        "the machine's memory is healed from here on"
    );
    shared.set_stage(Stage::On);
    let mut due = Instant::now() + shared.interval;
    loop {
        // A machine whose processors ended is waited for: its end comes as an
        // order, and with it its last step.
        let wanted = (parked == vcpu::Paused::Whole).then_some(due);
        let done = match shared.next(wanted) {
            Next::Glance => match steps.parts.look() {
                // The machine stands still for an order. It goes back once that
                // lets it run: the resume has the thread look again.
                Err(Halt::Back(_)) | Ok(()) => continue,
                Err(halt) => Err(halt),
            },
            Next::Look => steps.parts.look(),
            Next::Step => {
                shared.stepped();
                due = Instant::now() + shared.interval;
                steps.take(Then::Runs).map(|how| parked = how)
            }
            Next::Over(over) => match steps.over(over) {
                Ok(true) => {
                    tracing::info!(steps = steps.safe, "the machine's memory is healed no more");
                    shared.set_stage(Stage::Off(None));
                    return;
                }
                Ok(false) => {
                    shared.runs_on();
                    continue;
                }
                Err(halt) => Err(halt),
            },
        };
        if let Err(halt) = done {
            if let Err(reason) = steps.recover(halt, shared) {
                shared.set_stage(Stage::Stopped(reason));
                return;
            }
            // As it was at the safe step, it had not ended.
            parked = vcpu::Paused::Whole;
            due = Instant::now() + shared.interval;
            shared.went_back();
            // Going back came before what else was lost is made again.
            shared.look();
        }
        shared.done();
    }
}

/// The words of a stop the module answered.
fn stopped(counts: std::io::Result<HealCounts>) -> Halt {
    Halt::Stop(match counts {
        Ok(counts) => match counts.stopped_for {
            Some(HealStop::TwoOfAGroup) => format!(
                "two pages of one group were lost at once, one of them page {}",
                counts.last_bad_index
            ),
            Some(HealStop::PageAndParity) => format!(
                "the parity of a group and one of its pages were lost at once: page {}",
                counts.last_bad_index
            ),
            Some(HealStop::ZeroPage) => {
                String::from("the page of zeros that every machine of this host shares was lost")
            }
            Some(HealStop::BeforeOn) => String::from("a page was lost before healing was on"),
            None => String::from("the host module says a page is lost for good, and not why"),
        },
        Err(error) => {
            format!("a page is lost for good, and the host module does not say why: {error}")
        }
    })
}

/// What is asked again about a disk when the storage server did not answer,
/// and what its other answers mean for the machine.
fn asked_until_answered<T>(
    shared: &Shared,
    order: impl Fn() -> Result<T, Undone>,
) -> Result<T, Halt> {
    let (began, mut wait) = (Instant::now(), ASK_FIRST);
    loop {
        let undone = match order() {
            Ok(done) => return Ok(done),
            Err(undone) => undone,
        };
        return Err(match undone {
            Undone::Unanswered { .. } => {
                tracing::debug!(%undone, "the storage server is asked again");
                let ending = !shared.ask_again_after(wait);
                wait = (wait * 2).min(ASK_MOST);
                if !ending || began.elapsed() < ASK_AT_END {
                    continue;
                }
                Halt::Stop(format!("the machine ends without its last step: {undone}"))
            }
            Undone::Gone { .. } => Halt::Back(undone.to_string()),
            Undone::Lost { .. } => Halt::Stop(format!(
                "the storage server was lost in the middle of a commit: {undone}"
            )),
            Undone::Damaged { .. } | Undone::Refused { .. } | Undone::NotKept(_) => {
                Halt::Stop(undone.to_string())
            }
        });
    }
}

/// The machine itself, as its steps go through it.
struct Whole {
    vm: Arc<Vm>,
    shared: Arc<Shared>,
    memory: Arc<Memory>,
    storage: Storage,
    blocks: Vec<(BlockName, VolumeName)>,
    nets: Vec<virtax_machine::NetName>,
    patrolled: AtomicU64,
    /// There from before healing is on until it is off again, or the machine is
    /// no more.
    watch: Arc<Mutex<Option<lost::Watch>>>,
}

impl Whole {
    fn module(
        &self,
        what: &str,
        answered: std::io::Result<Result<Healed, HealFailure>>,
    ) -> Result<Healed, Halt> {
        match answered {
            Ok(Ok(healed)) => match healed.answer {
                HealAnswer::Done => Ok(healed),
                HealAnswer::Back => Err(Halt::Back(String::from(
                    "a page the machine wrote since its last safe step was lost",
                ))),
                HealAnswer::Stopped => Err(stopped(self.memory.heal_counts())),
                HealAnswer::CalledOff => Err(Halt::Stop(format!("{what} was called off"))),
            },
            Ok(Err(refused)) => Err(Halt::Stop(format!("{what} is refused: {refused}"))),
            Err(error) => Err(Halt::Stop(format!("{what} failed: {error}"))),
        }
    }

    /// Healing is off, and nothing was lost: a processor that ends, and a bus
    /// error, are what they are of any machine.
    fn unwatched(&self) {
        self.vm.processors.may_go_back(false);
        *lock(&self.watch) = None;
        self.vm.processors.look_again();
    }

    /// Where the rings of `block` stand for the cut of `step`, told to the
    /// device; nothing for one its driver has not started. Whether the device
    /// stands now.
    fn stand_block(&self, block: &BlockName, volume: &VolumeName, step: u64) -> Result<bool, Halt> {
        // The storage server answers of the rings it serves as it is asked. A
        // driver may reset the device and start it meanwhile, and its rings
        // stand elsewhere then: the answer is only taken for the start it was
        // asked after.
        let started = lock(&self.vm.root)
            .block(block.as_str())
            .map(|block| block.started());
        let cut = asked_until_answered(&self.shared, || self.storage.cut(volume, step))?;
        lock(&self.shared.counted.disks).insert(volume.clone(), (cut.bytes, cut.waits));
        let mut root = lock(&self.vm.root);
        let Some(device) = root.block(block.as_str()) else {
            return Err(Halt::Stop(format!("the machine has no block {block}")));
        };
        if Some(device.started()) == started {
            device.stands_at(&cut.rings);
        }
        Ok(device.stands())
    }
}

impl Parts for Whole {
    type State = saved::State;

    fn turn_on(&self) -> Result<(), Halt> {
        // Every device is quieted as before a state is taken, and not only cut:
        // the disks' writes are not kept pending yet, so the storage server
        // knows of no step to stand still for.
        let parked = self.vm.park();
        let watched =
            self.shared.wake.try_clone().and_then(|wake| {
                lost::Watch::over(self.memory.clone(), &self.vm.maker.guest, wake)
            });
        let on = if parked == vcpu::Paused::Ended {
            Err(Halt::Refused(String::from("the machine is ending")))
        } else if let Err(error) = &watched {
            Err(Halt::Refused(format!(
                "the vmm cannot be kept from ending by a lost page: {error}"
            )))
        } else {
            let quiet = lock(&self.vm.root).quiesce();
            match quiet {
                Err(error) => Err(Halt::Refused(format!(
                    "a device of the machine cannot be quieted: {error:#}"
                ))),
                Ok(()) => match self.memory.heal_on(Some(self.shared.wake_fd())) {
                    Ok(Ok(_)) => Ok(()),
                    Ok(Err(refused)) => Err(Halt::Refused(refused.to_string())),
                    Err(error) => Err(Halt::Refused(format!(
                        "the host module cannot heal the machine's memory: {error}"
                    ))),
                },
            }
        };
        if on.is_ok() {
            *lock(&self.watch) = watched.ok();
            self.vm.processors.may_go_back(true);
        }
        lock(&self.vm.root).thaw();
        self.vm.unpark();
        on
    }

    fn build(&self) -> Result<(), Halt> {
        // The machine runs on for as long as this takes, and an order may
        // pause it: nothing here touches its processors.
        self.shared.done();
        let built = self.memory.heal_build();
        self.shared.begin_again();
        let why = match built {
            Ok(Ok(_)) => return self.module("building the parity", built).map(drop),
            Ok(Err(refused)) => refused.to_string(),
            Err(error) => error.to_string(),
        };
        // Nothing is promised yet, and nothing kept back: the machine runs on
        // as one that is not healed.
        if let Err(error) = self.memory.heal_off() {
            tracing::error!(%error, "healing that could not begin is not turned off");
        }
        self.unwatched();
        Err(Halt::Refused(format!(
            "the parity of the machine's memory cannot be built: {why}"
        )))
    }

    fn keep_output(&self) -> Result<(), Halt> {
        for (_, volume) in &self.blocks {
            asked_until_answered(&self.shared, || self.storage.pend(volume, 0))?;
            asked_until_answered(&self.shared, || self.storage.go(volume))?;
        }
        let mut pending = Vec::with_capacity(self.nets.len());
        for net in &self.nets {
            pending.push(self.vm.pend_net(net, 0).map_err(|error| {
                Halt::Stop(format!(
                    "the frames of the net {net} cannot be kept: {error:#}"
                ))
            })?);
        }
        if let Some(crowd) = &self.shared.crowd {
            for net in &pending {
                net.tells(Arc::clone(crowd));
            }
        }
        *lock(&self.shared.nets) = pending;
        Ok(())
    }

    fn look(&self) -> Result<(), Halt> {
        // Before the module is asked: what is found lost from here on holds the
        // processors again.
        lost::clear();
        let healed = self.module("healing the lost pages", self.memory.heal_now())?;
        if healed.found > 0 {
            tracing::warn!(
                found = healed.found,
                rebuilt = healed.rebuilt,
                parity_made = healed.parity_made,
                not_ours = healed.not_ours,
                "pages of the host's memory were lost; those of this machine's are healed"
            );
        }
        self.vm.processors.look_again();
        Ok(())
    }

    fn stand(&self, step: u64) -> Result<(), Halt> {
        // While the nets still give the machine what comes: one that came before
        // this and was not given to it by the cut would be missed.
        for pending in &*lock(&self.shared.nets) {
            pending.came(step, step - 1);
        }
        // The disks first: they may have requests in flight, or a storage
        // server out of reach, and the machine's own devices serve it
        // meanwhile.
        for (block, volume) in &self.blocks {
            self.stand_block(block, volume, step)?;
        }
        lock(&self.vm.root).stand().map_err(cannot_stand)
    }

    fn park(&self) -> vcpu::Paused {
        self.vm.park()
    }

    fn read(&self, step: u64, parked: vcpu::Paused) -> Result<Option<saved::State>, Halt> {
        // A device its driver reset and started since `stand` stands no more.
        lock(&self.vm.root).stand().map_err(cannot_stand)?;
        for net in &self.nets {
            self.vm
                .cut_net(net, step)
                .map_err(|error| Halt::Stop(format!("the net {net} cannot be cut: {error:#}")))?;
        }
        for (block, volume) in &self.blocks {
            let stands = lock(&self.vm.root)
                .block(block.as_str())
                .is_some_and(|device| device.stands());
            if !stands && !self.stand_block(block, volume, step)? {
                return Err(Halt::Back(format!(
                    "the link of the block {block} to the storage server broke"
                )));
            }
        }
        if parked == vcpu::Paused::Ended {
            return Ok(None);
        }
        self.vm
            .standing_state()
            .map(Some)
            .map_err(|error| Halt::Stop(format!("the machine's state cannot be read: {error:#}")))
    }

    fn freeze(&self) -> Result<u64, Halt> {
        self.module("freezing a step", self.memory.heal_step())
            .map(|healed| healed.step)
    }

    fn run(&self) {
        self.vm.unpark();
    }

    fn go(&self) -> Result<(), Halt> {
        lock(&self.vm.root)
            .go_on()
            .map_err(|error| Halt::Stop(format!("a device cannot go on: {error:#}")))?;
        for (_, volume) in &self.blocks {
            if self.storage.pends(volume) {
                asked_until_answered(&self.shared, || self.storage.go(volume))?;
            }
        }
        Ok(())
    }

    fn make_safe(&self, step: u64) -> Result<(), Halt> {
        self.module("making a step safe", self.memory.heal_safe(step))
            .map(drop)
    }

    fn commit(&self, step: u64) -> Result<(), Halt> {
        self.blocks.iter().try_for_each(|(_, volume)| {
            asked_until_answered(&self.shared, || self.storage.commit(volume, step))
        })
    }

    fn send(&self, step: u64) -> Result<(), Halt> {
        lock(&self.shared.nets).iter().try_for_each(|pending| {
            pending.send(step).map_err(|refused| {
                Halt::Stop(format!("the frames of a net are not sent: {refused}"))
            })
        })
    }

    fn patrol(&self) -> Result<(), Halt> {
        let from = self.patrolled.load(Ordering::Relaxed);
        let read = self.module(
            "reading the safe pages",
            self.memory.heal_patrol(from, PATROLLED),
        )?;
        self.patrolled.store(read.next, Ordering::Relaxed);
        Ok(())
    }

    fn quiet(&self) -> Result<(), Halt> {
        lock(&self.vm.root).quiesce().map_err(|error| {
            Halt::Stop(format!(
                "a device of the machine cannot be quieted for it to go back: {error:#}"
            ))
        })
    }

    fn forget(&self, safe: u64) -> Result<(), Halt> {
        for (_, volume) in &self.blocks {
            asked_until_answered(&self.shared, || self.storage.abandon(volume, safe))?;
        }
        lock(&self.shared.nets).iter().try_for_each(|pending| {
            pending.abandon(safe).map_err(|refused| {
                Halt::Stop(format!("the frames of a net are not forgotten: {refused}"))
            })
        })
    }

    fn back(&self, safe: u64) -> Result<(), Halt> {
        let began = Instant::now();
        let went = loop {
            // Refused for want of memory, it changed nothing.
            match self.memory.heal_back(safe) {
                Err(error)
                    if error.raw_os_error() == Some(libc::ENOMEM)
                        && began.elapsed() < ROOM_WITHIN =>
                {
                    std::thread::sleep(ASK_FIRST);
                }
                went => break went,
            }
        };
        self.module("taking the memory back to its safe step", went)
            .map(drop)
    }

    fn set_back(&self, state: &saved::State) -> Result<(), Halt> {
        let steps = self
            .vm
            .set_in_place(state)
            .map_err(|error| Halt::Stop(error.to_string()))?;
        tracing::debug!(?steps, "the machine is set back");
        Ok(())
    }

    fn start(&self) -> Result<(), Halt> {
        let (began, mut wait) = (Instant::now(), ASK_FIRST);
        loop {
            self.vm.maker.joins.let_go();
            let lost = {
                let mut root = lock(&self.vm.root);
                root.thaw();
                root.repair_lost();
                root.lost()
            };
            if lost.is_empty() {
                return Ok(());
            }
            self.vm.maker.joins.hold();
            let ending = !self.shared.ask_again_after(wait);
            wait = (wait * 2).min(ASK_MOST);
            if ending && began.elapsed() >= ASK_AT_END {
                return Err(Halt::Stop(format!(
                    "the machine ends as it goes back, out of reach of its disks: {}",
                    lost.join(", ")
                )));
            }
        }
    }

    fn send_again(&self, safe: u64) {
        for pending in &*lock(&self.shared.nets) {
            pending.again(safe);
        }
    }

    fn run_from_before(&self) {
        // What was found lost was of what the machine left. In the order of the
        // channel, all it said until here is of that too.
        lost::clear();
        let _gone = self.vm.endings.send(Ending::WentBack);
        self.vm.processors.run_from_before();
        if let Some(refill) = &self.vm.refill {
            refill.run();
        }
    }

    fn turn_off(&self) -> Result<(), Halt> {
        self.module("turning healing off", self.memory.heal_off())?;
        self.unwatched();
        for (_, volume) in &self.blocks {
            asked_until_answered(&self.shared, || self.storage.pend_no_more(volume))?;
        }
        for net in &self.nets {
            self.vm.pend_net_no_more(net).map_err(|error| {
                Halt::Stop(format!(
                    "the frames of the net {net} cannot go straight out: {error:#}"
                ))
            })?;
        }
        lock(&self.shared.nets).clear();
        Ok(())
    }

    fn abandon(&self, safe: u64) {
        // The watch stays for as long as the machine is there: a thread of its
        // devices may yet come upon what was lost.
        lost::stopped();
        self.vm.processors.may_go_back(false);
        for (_, volume) in &self.blocks {
            // The safe step is committed first: it is what the machine did, and
            // a stop may have come between its being safe and its commit.
            if let Err(undone) = self.storage.settle(volume, safe) {
                tracing::error!(%volume, safe, %undone, "the writes a machine left pending are not dealt with");
            }
        }
        for pending in lock(&self.shared.nets).drain(..) {
            let stands = pending.stands();
            tracing::info!(
                frames = stands.frames,
                safe,
                "a machine that ends leaves frames unsent"
            );
        }
        if let Err(error) = self.memory.heal_off() {
            tracing::error!(%error, "the healing of a machine that ends is not turned off");
        }
    }

    fn stop(&self, reason: String) {
        let _gone = self.vm.endings.send(Ending::Crash(reason));
    }
}

fn cannot_stand(error: anyhow::Error) -> Halt {
    Halt::Stop(format!("a device cannot stand still for a cut: {error:#}"))
}

impl Shared {
    /// Another turn of the thread's own, once no order has the machine paused.
    fn begin_again(&self) {
        let mut turn = self
            .changed
            .wait_while(lock(&self.turn), |turn| turn.paused && turn.over.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        turn.under_way = true;
    }
}

/// Why the machine's memory cannot be healed as it is now, or an order cannot
/// be carried out while it is.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unhealed {
    #[error("{0}")]
    Refused(String),
    #[error("the machine's step under way does not end: {0}")]
    NotYet(String),
}

fn refused(why: impl Into<String>) -> Unhealed {
    Unhealed::Refused(why.into())
}

/// Told once healing stands on, or not.
pub struct Begun(Arc<Shared>);

impl Begun {
    pub fn wait(&self) -> Result<(), Unhealed> {
        self.0
            .wait_while(None, |turn| turn.stage == Stage::Starting);
        match self.0.stage() {
            Stage::Starting | Stage::On => Ok(()),
            Stage::Off(why) => {
                Err(refused(why.unwrap_or_else(|| {
                    String::from("healing was turned off as it was turned on")
                })))
            }
            Stage::Stopped(why) => Err(refused(why)),
        }
    }
}

/// How far the healing of a machine's memory is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    Off,
    /// Nothing is promised yet.
    TurningOn,
    On,
    /// The machine was stopped for it.
    Stopped,
}

/// How the healing of a machine's memory stands, and what it counted.
#[derive(Debug, Clone)]
pub struct Stands {
    pub standing: Standing,
    /// Why the machine was stopped for it, or healing was not turned on.
    pub why: Option<String>,
    pub interval: Duration,
    pub module: Option<HealCounts>,
    pub pause_us_last: u64,
    pub pause_us_max: u64,
    pub safe_us_last: u64,
    pub back_us_last: u64,
    pub back_us_max: u64,
    pub pending_write_bytes: u64,
    pub pending_frames: u64,
    pub frames_not_sent: u64,
    pub ring_waits: u64,
}

struct Healing {
    shared: Arc<Shared>,
    memory: Arc<Memory>,
    thread: Option<JoinHandle<()>>,
}

impl Healing {
    /// Ends the steps as `over` says, and waits for it.
    fn end(&mut self, over: Over) -> Stage {
        self.shared.change(|turn| {
            turn.over.get_or_insert(over);
        });
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::error!("the thread of the machine's steps panicked");
        }
        self.shared.stage()
    }

    fn goes_on(&self) -> bool {
        matches!(self.shared.stage(), Stage::Starting | Stage::On)
    }
}

/// A machine whose memory may be healed. While it is not, each order goes to
/// the machine as it is.
pub struct Healable {
    vm: Arc<Vm>,
    healing: Mutex<Option<Healing>>,
    /// Let go after the machine, whose memory it watches over.
    watch: Arc<Mutex<Option<lost::Watch>>>,
}

/// What became of a machine that said it ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    /// It is over; why it did not end as it meant to, if it did not.
    Over(Option<String>),
    /// What it did last was lost: it went back to before it ended, and runs on.
    RunsOn,
}

impl std::ops::Deref for Healable {
    type Target = Vm;

    fn deref(&self) -> &Vm {
        &self.vm
    }
}

impl From<Vm> for Healable {
    fn from(vm: Vm) -> Self {
        Self {
            vm: Arc::new(vm),
            healing: Mutex::new(None),
            watch: Arc::default(),
        }
    }
}

impl Drop for Healable {
    /// The steps end before anything of the machine does: they hold it, and
    /// alone let what it did last go out.
    fn drop(&mut self) {
        let _why = self.over(true);
    }
}

impl Healable {
    /// Begins to heal the memory of this machine, which is `machine` and runs,
    /// its disks served by `storage` but those in `files`, in steps of
    /// `interval`; with none told, of [`INTERVAL`] at most and sooner when a net
    /// has much to send. Refused, in words, where it cannot be.
    pub fn heal(
        &self,
        machine: &Machine,
        served_here: impl IntoIterator<Item = BlockName>,
        storage: &Storage,
        interval: Option<Duration>,
    ) -> Result<Begun, Unhealed> {
        let mut healing = lock(&self.healing);
        if healing.as_ref().is_some_and(Healing::goes_on) {
            return Err(refused("the machine's memory is being healed already"));
        }
        if let Some(block) = served_here.into_iter().next() {
            return Err(refused(format!(
                "the block {block} is a file of this host's, whose writes cannot be kept back: only a machine whose disks the storage server serves is healed"
            )));
        }
        let memory = self.vm.healable(machine)?;
        let counted = Arc::new(Counted::default());
        let shared = match interval {
            Some(interval) => Shared::new(interval, counted.clone()),
            None => Shared::sooner(INTERVAL, machine.cpus, counted.clone()),
        }
        .map_err(|error| refused(format!("cannot make an event: {error}")))?;
        let shared = Arc::new(shared);
        let whole = Whole {
            vm: self.vm.clone(),
            shared: shared.clone(),
            memory: memory.clone(),
            storage: storage.clone(),
            blocks: machine
                .blocks
                .iter()
                .map(|block| (block.name.clone(), block.volume.clone()))
                .collect(),
            nets: machine.nets.iter().map(|net| net.name.clone()).collect(),
            patrolled: AtomicU64::new(0),
            watch: self.watch.clone(),
        };
        // That of a machine that stopped and is there still.
        *lock(&self.watch) = None;
        let its = shared.clone();
        let thread = std::thread::Builder::new()
            .name("virtax-heal".into())
            .spawn(move || {
                let ended = Panicked(&its, whole.vm.endings.clone());
                serve(&mut Steps::new(whole, counted), &its);
                std::mem::forget(ended);
            })
            .map_err(|error| refused(format!("cannot start a thread: {error}")))?;
        *healing = Some(Healing {
            shared: shared.clone(),
            memory,
            thread: Some(thread),
        });
        Ok(Begun(shared))
    }

    /// Turns healing off once the machine's last step is safe and what it did
    /// is let out; the machine runs on.
    pub fn heal_no_more(&self) -> Result<(), Unhealed> {
        let mut healing = lock(&self.healing);
        let Some(on) = healing.as_mut().filter(|healing| healing.goes_on()) else {
            return Err(refused("the machine's memory is not being healed"));
        };
        match on.end(Over::Off) {
            Stage::Stopped(why) => Err(refused(why)),
            _ => Ok(()),
        }
    }

    /// Whether the machine's memory is being healed, or is about to be.
    pub fn healed(&self) -> bool {
        lock(&self.healing).as_ref().is_some_and(Healing::goes_on)
    }

    pub fn stands(&self) -> Option<Stands> {
        let healing = lock(&self.healing);
        let Healing { shared, memory, .. } = healing.as_ref()?;
        let (standing, why) = match shared.stage() {
            Stage::Starting => (Standing::TurningOn, None),
            Stage::On => (Standing::On, None),
            Stage::Off(why) => (Standing::Off, why),
            Stage::Stopped(why) => (Standing::Stopped, Some(why)),
        };
        let nets: Vec<_> = lock(&shared.nets)
            .iter()
            .map(|pending| pending.stands())
            .collect();
        let counted = &shared.counted;
        let disks: Vec<_> = lock(&counted.disks).values().copied().collect();
        Some(Stands {
            standing,
            why,
            interval: shared.interval,
            module: memory
                .heal_counts()
                .inspect_err(
                    |error| tracing::warn!(%error, "the host module does not say what it counted"),
                )
                .ok(),
            pause_us_last: counted.pause_us_last.load(Ordering::Relaxed),
            pause_us_max: counted.pause_us_max.load(Ordering::Relaxed),
            safe_us_last: counted.safe_us_last.load(Ordering::Relaxed),
            back_us_last: counted.back_us_last.load(Ordering::Relaxed),
            back_us_max: counted.back_us_max.load(Ordering::Relaxed),
            pending_write_bytes: disks.iter().map(|(bytes, _)| bytes).sum(),
            pending_frames: nets.iter().map(|net| net.frames as u64).sum(),
            frames_not_sent: nets.iter().map(|net| net.damaged + net.refused).sum(),
            ring_waits: disks.iter().map(|(_, waits)| waits).sum::<u64>()
                + nets.iter().map(|net| net.waits).sum::<u64>(),
        })
    }

    /// Pauses the machine as [`Vm::pause`] does, once the step under way is
    /// safe and what it did is let out. No step is taken until
    /// [`Self::resume`].
    pub fn pause(&self) -> Result<vcpu::Paused, Unhealed> {
        let shared = lock(&self.healing)
            .as_ref()
            .map(|healing| healing.shared.clone());
        if let Some(shared) = shared
            && !shared.pause(PAUSE_WITHIN)
        {
            return Err(Unhealed::NotYet(format!(
                "it is not safe, or its writes are not on the disks, after {} s",
                PAUSE_WITHIN.as_secs()
            )));
        }
        Ok(self.vm.pause())
    }

    /// Resumes the machine as [`Vm::resume`] does; its steps go on.
    pub fn resume(&self) -> Result<(), Vec<String>> {
        self.vm.resume()?;
        if let Some(healing) = lock(&self.healing).as_ref() {
            healing.shared.resume();
        }
        Ok(())
    }

    /// The machine says it ended, having told of `backs` times that it went
    /// back: `whole` if as it meant to. What it did last is let out once it is
    /// safe. If that is lost the machine goes back, and has not ended.
    pub fn ends(&self, whole: bool, backs: u64) -> End {
        let Some(shared) = lock(&self.healing)
            .as_ref()
            .map(|healing| healing.shared.clone())
        else {
            return End::Over(None);
        };
        shared.change(|turn| {
            turn.over.get_or_insert(Over::Itself { whole, backs });
        });
        let goes_on = |turn: &Turn| matches!(turn.stage, Stage::Starting | Stage::On);
        shared.wait_while(None, |turn| turn.over.is_some() && goes_on(turn));
        if goes_on(&lock(&shared.turn)) {
            return End::RunsOn;
        }
        End::Over(self.over(whole))
    }

    /// The machine is over: `whole` if it ended as it meant to, and what it
    /// did last is let out once it is safe. Why it is not, if it is not.
    pub fn over(&self, whole: bool) -> Option<String> {
        let mut healing = lock(&self.healing).take()?;
        match healing.end(Over::Machine { whole }) {
            Stage::Stopped(why) => Some(why),
            _ => None,
        }
    }
}

/// Dropped only as the thread of the steps panics: the machine ends then, and
/// nothing waits for its next step.
struct Panicked<'a>(&'a Shared, tokio::sync::mpsc::UnboundedSender<Ending>);

impl Drop for Panicked<'_> {
    fn drop(&mut self) {
        let why = String::from("the thread that takes the machine through its steps failed");
        let _gone = self.1.send(Ending::Crash(why.clone()));
        self.0.set_stage(Stage::Stopped(why));
    }
}

impl Vm {
    /// Why the memory of this machine cannot be healed, or that memory.
    fn healable(&self, machine: &Machine) -> Result<Arc<Memory>, Unhealed> {
        let present = self.processors.present();
        if let missing @ 1.. = present.iter().filter(|here| !**here).count() {
            return Err(refused(format!(
                "only a machine with every processor it may have is healed: {missing} of {} are not there",
                present.len()
            )));
        }
        let memory::Giver::Release(memory) = &*self.giver else {
            return Err(refused("the machine's memory is not the host module's"));
        };
        if self.replugs.iter().any(|replug| !replug.is_finished()) {
            return Err(refused("a net of the machine is being plugged in again"));
        }
        if self
            .memory
            .as_ref()
            .is_some_and(|plugged| plugged.save().requested != plugged.plugged())
        {
            return Err(refused("the size of the machine's memory is being changed"));
        }
        let lost = self.lost();
        if !lost.is_empty() {
            return Err(refused(format!(
                "the storage server is out of reach of the machine's disks: {}",
                lost.join(", ")
            )));
        }
        let left: Vec<_> = lock(&self.root)
            .queues_of(saved::Kind::Block)
            .into_iter()
            .map(|(name, _)| name)
            .filter(|name| {
                !machine
                    .blocks
                    .iter()
                    .any(|block| block.name.as_str() == name)
            })
            .collect();
        if !left.is_empty() {
            return Err(refused(format!(
                "the machine still has disks it is to let go of: {}",
                left.join(", ")
            )));
        }
        Ok(memory.clone())
    }

    /// Parks the machine's processors for the cut of a step. The machine is
    /// not said paused, and is not told: to it this is a moment in which it did
    /// not run.
    fn park(&self) -> vcpu::Paused {
        if let Some(refill) = &self.refill {
            refill.hold();
        }
        self.maker.joins.hold();
        self.processors.pause()
    }

    /// Lets the processors run after [`Self::park`].
    fn unpark(&self) {
        self.maker.joins.let_go();
        self.processors.resume();
        if let Some(refill) = &self.refill {
            refill.run();
        }
    }
}

#[cfg(feature = "testing")]
impl Vm {
    /// The machine held and its state read as the cut of `step` does it, for
    /// tests that keep its memory by hand: `blocks` are those whose storage
    /// server stopped them, and where; any other is quieted. It stays held
    /// until [`Self::go_on_from_a_cut`].
    pub fn cut_as_a_step(
        &self,
        step: u64,
        blocks: &[(BlockName, Vec<virtax_storage::RingStands>)],
        nets: &[virtax_machine::NetName],
    ) -> anyhow::Result<saved::State> {
        {
            let mut root = lock(&self.root);
            for (name, _) in root.queues_of(saved::Kind::Block) {
                let stands = blocks.iter().find(|(block, _)| block.as_str() == name);
                if let Some(device) = root.block(&name) {
                    match stands {
                        Some((_, rings)) => device.stands_at(rings),
                        None => device.quiesce()?,
                    }
                }
            }
            root.stand()?;
        }
        let _parked = self.park();
        lock(&self.root).stand()?;
        for net in nets {
            self.cut_net(net, step)?;
        }
        self.standing_state()
    }

    pub fn go_on_from_a_cut(&self) -> anyhow::Result<()> {
        self.unpark();
        lock(&self.root).go_on()
    }
}

#[cfg(test)]
#[path = "heal_orders_tests.rs"]
mod orders_tests;
#[cfg(test)]
#[path = "heal_tests.rs"]
mod tests;
