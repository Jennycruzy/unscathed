//! Every order in which things can happen to a machine that is healed: the
//! very [`Steps`] the vmm runs, over a machine in miniature.
//!
//! The machine writes to its disk, waits until the disk has it, and then tells
//! the host so in a frame. Between any two things the steps do, it or a device
//! may do something, or a page be lost; [`Orders`] goes through each choice
//! there is, one run for each. What must hold is asked at every one: nothing is
//! let out that is not of a safe step, no frame before the write it tells of,
//! nothing twice, the machine never runs on a memory and processors of two
//! different times, and it stops only where it has nothing to go back to.
//!
//! `heal/orders` does the same to the steps with a mistake planted in them.

use std::cell::{Cell, RefCell};

use super::*;

/// What the machine did, each by a number that no other has: one it does again
/// after it went back is another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Did {
    Wrote(u32),
    /// Told of that write.
    Told(u32),
    /// Read a page that was lost, and went wrong from there.
    Wrong,
}

/// What the machine's memory holds: all it did, and what it asked of its
/// devices that they have not taken yet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Holds {
    did: Vec<Did>,
    to_disk: VecDeque<u32>,
    to_net: VecDeque<u32>,
    /// The last write the disk answered.
    answered: Option<u32>,
}

/// Output kept back, and the step it was cut in once it was.
type Kept = Vec<(u32, Option<u64>)>;

#[derive(Default)]
struct World {
    memory: Holds,
    /// What its processors know it did: of the same time as the memory.
    knows: Vec<Did>,
    runs: bool,
    devices: bool,
    healing: bool,
    keeps: bool,
    step: u64,
    safe: (u64, Holds),
    frozen: Option<(u64, Holds)>,
    /// A page written since the safe step is lost.
    lost: bool,
    /// Two pages of a group are.
    over: bool,
    stopped: bool,
    writes: Kept,
    frames: Kept,
    disk: Vec<u32>,
    heard: Vec<u32>,
    numbers: u32,
    acts: u32,
    losses: u32,
    /// How often its processors were parked.
    parks: u32,
    told: Vec<String>,
}

impl World {
    fn holds_together(&self) {
        if !self.lost && !self.over {
            assert_eq!(
                self.memory.did, self.knows,
                "its memory and its processors are of two times"
            );
        }
    }

    fn does(&mut self, did: Did) {
        self.memory.did.push(did);
        self.knows.push(did);
    }

    fn is_safe(&self, did: Did) -> bool {
        !self.keeps || self.safe.1.did.contains(&did)
    }

    fn written(&mut self, write: u32) {
        assert!(
            self.is_safe(Did::Wrote(write)),
            "a write of no safe step reached the disk"
        );
        assert!(!self.disk.contains(&write), "a write is done twice");
        self.disk.push(write);
    }

    fn heard(&mut self, frame: u32) {
        assert!(
            self.is_safe(Did::Told(frame)),
            "a frame of no safe step was sent"
        );
        assert!(
            self.disk.contains(&frame),
            "a frame was sent before the write it tells of was done"
        );
        assert!(!self.heard.contains(&frame), "a frame is sent twice");
        self.heard.push(frame);
    }
}

fn let_out(kept: &mut Kept, step: u64) -> Vec<u32> {
    let out = |of: &Option<u64>| of.is_some_and(|of| of <= step);
    let gone = kept
        .iter()
        .filter(|(_, of)| out(of))
        .map(|(number, _)| *number)
        .collect();
    kept.retain(|(_, of)| !out(of));
    gone
}

fn cut(kept: &mut Kept, step: u64) {
    for (_, of) in kept.iter_mut().filter(|(_, of)| of.is_none()) {
        *of = Some(step);
    }
}

/// The choices of one run, and after it those of the next.
#[derive(Default)]
struct Orders {
    /// Each choice: which was taken, of how many.
    taken: RefCell<Vec<(usize, usize)>>,
    at: Cell<usize>,
}

impl Orders {
    fn one_of(&self, many: usize) -> usize {
        let mut taken = self.taken.borrow_mut();
        let at = self.at.replace(self.at.get() + 1);
        match taken.get(at) {
            Some((which, of)) => {
                assert_eq!(*of, many, "the same choices lead to the same place");
                *which
            }
            None => {
                taken.push((0, many));
                0
            }
        }
    }

    /// False once there is no order left.
    fn next(&self, from: usize) -> bool {
        self.at.set(0);
        let mut taken = self.taken.borrow_mut();
        while taken.len() > from {
            let last = taken.last_mut().expect("there is one");
            if last.0 + 1 < last.1 {
                last.0 += 1;
                return true;
            }
            taken.pop();
        }
        false
    }
}

#[derive(Debug, Clone, Copy)]
enum Event {
    Write,
    Tell,
    DiskTakes,
    NetTakes,
    Loses,
    LosesTwo,
}

#[derive(Clone, Copy)]
struct Most {
    steps: u32,
    acts: u32,
    losses: u32,
}

/// The machine in miniature, as the steps see it.
struct Small<'a> {
    orders: &'a Orders,
    world: &'a RefCell<World>,
    most: Most,
}

impl Small<'_> {
    /// What may happen where the steps are at `place`: nothing, or one thing
    /// after another.
    fn meanwhile(&self, place: &str) {
        loop {
            let mut world = self.world.borrow_mut();
            let mut may = Vec::with_capacity(6);
            if world.runs && world.acts < self.most.acts {
                may.push(Event::Write);
                let told = world.memory.did.iter().rev().find_map(|did| match did {
                    Did::Told(write) => Some(*write),
                    _ => None,
                });
                if world.memory.answered.is_some() && world.memory.answered != told {
                    may.push(Event::Tell);
                }
            }
            // A device takes all there is, so that it does so once at most
            // after each thing the machine did.
            if world.devices && !world.memory.to_disk.is_empty() {
                may.push(Event::DiskTakes);
            }
            if world.devices && !world.memory.to_net.is_empty() {
                may.push(Event::NetTakes);
            }
            if world.losses < self.most.losses && world.healing && !world.stopped {
                may.push(Event::Loses);
                may.push(Event::LosesTwo);
            }
            if may.is_empty() {
                return;
            }
            let which = self.orders.one_of(may.len() + 1);
            if which == 0 {
                return;
            }
            let event = may[which - 1];
            world.told.push(format!("{place}: {event:?}"));
            self.happens(&mut world, event);
        }
    }

    fn happens(&self, world: &mut World, event: Event) {
        match event {
            Event::Write => {
                world.acts += 1;
                world.numbers += 1;
                let number = world.numbers;
                world.does(Did::Wrote(number));
                world.memory.to_disk.push_back(number);
            }
            Event::Tell => {
                world.acts += 1;
                let number = world.memory.answered.expect("it was answered");
                world.does(Did::Told(number));
                world.memory.to_net.push_back(number);
            }
            Event::DiskTakes => {
                while let Some(number) = world.memory.to_disk.pop_front() {
                    world.memory.answered = Some(number);
                    match world.keeps {
                        true => world.writes.push((number, None)),
                        false => world.written(number),
                    }
                }
            }
            Event::NetTakes => {
                while let Some(number) = world.memory.to_net.pop_front() {
                    match world.keeps {
                        true => world.frames.push((number, None)),
                        false => world.heard(number),
                    }
                }
            }
            Event::Loses => {
                world.losses += 1;
                world.lost = true;
                // The machine sees what the safe step had there, if anything.
                world.memory.did.push(Did::Wrong);
            }
            Event::LosesTwo => {
                world.losses += 1;
                world.over = true;
                world.memory.did.push(Did::Wrong);
            }
        }
    }

    /// What the host's module answers any call once a page is lost.
    fn module(&self, world: &World) -> Result<(), Halt> {
        match (world.over, world.lost) {
            (true, _) => Err(Halt::Stop(String::from("two pages of a group are lost"))),
            (_, true) => Err(Halt::Back(String::from("a page is lost"))),
            _ => Ok(()),
        }
    }

    fn still(world: &World) {
        assert!(!world.runs, "the machine runs");
        assert!(!world.devices, "a device is at work");
    }
}

impl Parts for Small<'_> {
    type State = Vec<Did>;

    fn turn_on(&self) -> Result<(), Halt> {
        let mut world = self.world.borrow_mut();
        world.healing = true;
        world.safe = (0, world.memory.clone());
        Ok(())
    }

    fn build(&self) -> Result<(), Halt> {
        self.meanwhile("build");
        self.module(&self.world.borrow())
    }

    fn keep_output(&self) -> Result<(), Halt> {
        let mut world = self.world.borrow_mut();
        world.keeps = true;
        Ok(())
    }

    fn look(&self) -> Result<(), Halt> {
        self.meanwhile("look");
        self.module(&self.world.borrow())
    }

    fn stand(&self, step: u64) -> Result<(), Halt> {
        self.meanwhile("stand");
        let mut world = self.world.borrow_mut();
        world.devices = false;
        cut(&mut world.writes, step);
        Ok(())
    }

    fn park(&self) -> vcpu::Paused {
        self.meanwhile("park");
        let mut world = self.world.borrow_mut();
        world.runs = false;
        // Each loss takes it back once, and once more when it comes as it goes.
        world.parks += 1;
        assert!(world.parks < 100, "it goes back again and again");
        vcpu::Paused::Whole
    }

    fn read(&self, step: u64, _parked: vcpu::Paused) -> Result<Option<Self::State>, Halt> {
        self.meanwhile("read");
        let mut world = self.world.borrow_mut();
        Self::still(&world);
        cut(&mut world.frames, step);
        Ok(Some(world.knows.clone()))
    }

    fn freeze(&self) -> Result<u64, Halt> {
        self.meanwhile("freeze");
        let mut world = self.world.borrow_mut();
        Self::still(&world);
        self.module(&world)?;
        assert!(world.frozen.is_none(), "two steps are frozen at once");
        world.holds_together();
        world.step += 1;
        world.frozen = Some((world.step, world.memory.clone()));
        Ok(world.step)
    }

    fn run(&self) {
        self.meanwhile("run");
        let mut world = self.world.borrow_mut();
        assert!(!world.stopped, "a machine that stopped runs");
        world.holds_together();
        world.runs = true;
    }

    fn go(&self) -> Result<(), Halt> {
        self.meanwhile("go");
        self.world.borrow_mut().devices = true;
        Ok(())
    }

    fn make_safe(&self, step: u64) -> Result<(), Halt> {
        self.meanwhile("make_safe");
        let mut world = self.world.borrow_mut();
        self.module(&world)?;
        let frozen = world.frozen.take().expect("a step is frozen");
        assert_eq!(frozen.0, step);
        world.safe = frozen;
        Ok(())
    }

    fn commit(&self, step: u64) -> Result<(), Halt> {
        self.meanwhile("commit");
        let mut world = self.world.borrow_mut();
        for write in let_out(&mut world.writes, step) {
            world.written(write);
        }
        Ok(())
    }

    fn send(&self, step: u64) -> Result<(), Halt> {
        self.meanwhile("send");
        let mut world = self.world.borrow_mut();
        for frame in let_out(&mut world.frames, step) {
            world.heard(frame);
        }
        Ok(())
    }

    fn patrol(&self) -> Result<(), Halt> {
        self.meanwhile("patrol");
        self.module(&self.world.borrow())
    }

    fn quiet(&self) -> Result<(), Halt> {
        self.meanwhile("quiet");
        let mut world = self.world.borrow_mut();
        assert!(!world.runs, "the machine runs");
        world.devices = false;
        Ok(())
    }

    fn forget(&self, safe: u64) -> Result<(), Halt> {
        self.meanwhile("forget");
        let mut world = self.world.borrow_mut();
        Self::still(&world);
        // The storage server answers into the memory what it forgets.
        if let Some((last, _)) = world.writes.last().copied() {
            world.memory.answered = Some(last);
        }
        let older = |of: &Option<u64>| of.is_some_and(|of| of <= safe);
        world.writes.retain(|(_, of)| older(of));
        world.frames.retain(|(_, of)| older(of));
        Ok(())
    }

    fn back(&self, safe: u64) -> Result<(), Halt> {
        self.meanwhile("back");
        let mut world = self.world.borrow_mut();
        Self::still(&world);
        if world.over {
            return self.module(&world);
        }
        assert_eq!(world.safe.0, safe, "the memory has another safe step");
        world.memory = world.safe.1.clone();
        world.frozen = None;
        world.step = safe;
        world.lost = false;
        Ok(())
    }

    fn set_back(&self, state: &Self::State) -> Result<(), Halt> {
        let mut world = self.world.borrow_mut();
        Self::still(&world);
        world.knows.clone_from(state);
        Ok(())
    }

    fn start(&self) -> Result<(), Halt> {
        self.meanwhile("start");
        Self::still(&self.world.borrow());
        Ok(())
    }

    fn run_from_before(&self) {
        self.run();
    }

    fn send_again(&self, _safe: u64) {}

    fn turn_off(&self) -> Result<(), Halt> {
        let mut world = self.world.borrow_mut();
        Self::still(&world);
        assert!(
            world.writes.is_empty() && world.frames.is_empty(),
            "output is left behind"
        );
        // What is lost from here on is the host's to answer for.
        self.module(&world)?;
        world.healing = false;
        world.keeps = false;
        Ok(())
    }

    fn abandon(&self, _safe: u64) {
        let mut world = self.world.borrow_mut();
        world.writes.clear();
        world.frames.clear();
    }

    fn stop(&self, _reason: String) {
        let mut world = self.world.borrow_mut();
        assert!(!world.runs, "a machine that stops runs");
        world.stopped = true;
    }
}

/// How a run ended.
#[derive(Debug, Default, Clone, Copy)]
struct Counts {
    orders: u64,
    went_back: u64,
    stopped: u64,
}

fn run(orders: &Orders, world: &RefCell<World>, most: Most, shared: &Shared) -> Counts {
    let small = Small {
        orders,
        world,
        most,
    };
    let mut steps = Steps::new(small, Arc::default());
    let goes_on = |steps: &mut Steps<Small<'_>>, done: Result<(), Halt>| match done {
        Ok(()) => true,
        Err(halt) => steps.recover(halt, shared).is_ok(),
    };
    let begun = steps.begin().map(drop);
    let mut on = goes_on(&mut steps, begun);
    for _ in 0..most.steps {
        if on {
            let taken = steps.take(Then::Runs).map(drop);
            on = goes_on(&mut steps, taken);
        }
    }
    // Turned off, as often as it takes: a loss has it go back first.
    while on {
        match steps.over(Over::Off) {
            Ok(_) => break,
            Err(halt) => on = goes_on(&mut steps, Err(halt)),
        }
    }
    let mut world = world.borrow_mut();
    if on {
        assert!(world.runs && world.devices && !world.healing);
        world.holds_together();
        // With no healing, all it did goes straight out.
        steps.parts.happens(&mut world, Event::DiskTakes);
        steps.parts.happens(&mut world, Event::NetTakes);
        let (mut wrote, mut told) = (Vec::new(), Vec::new());
        for did in &world.memory.did {
            match did {
                Did::Wrote(number) => wrote.push(*number),
                Did::Told(number) => told.push(*number),
                Did::Wrong => panic!("it runs on from a page that was lost"),
            }
        }
        assert_eq!(world.disk, wrote, "the disk has not what the machine wrote");
        assert_eq!(world.heard, told, "the host heard not what it was told");
    } else {
        assert!(world.stopped && !world.runs);
        assert!(
            world.over || world.safe.0 == 0,
            "it stopped where it could have gone back"
        );
    }
    Counts {
        orders: 1,
        went_back: u64::from(steps.backs > 0),
        stopped: u64::from(!on),
    }
}

/// Every order that begins with the choices `first`.
fn walk(first: Vec<(usize, usize)>, most: Most) -> Counts {
    let from = first.len();
    let orders = Orders {
        taken: RefCell::new(first),
        at: Cell::new(0),
    };
    // No wait between two tries to go back.
    let shared = Shared::new(Duration::ZERO, Arc::default()).expect("an event");
    let mut counts = Counts::default();
    loop {
        let world = RefCell::new(World {
            runs: true,
            devices: true,
            ..World::default()
        });
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run(&orders, &world, most, &shared)
        }));
        let one = ran.unwrap_or_else(|_| {
            let told = match world.try_borrow() {
                Ok(world) => world.told.join("\n  "),
                Err(_) => String::from("the machine is at work"),
            };
            panic!("it does not hold in this order of events:\n  {told}");
        });
        counts.orders += one.orders;
        counts.went_back += one.went_back;
        counts.stopped += one.stopped;
        if !orders.next(from) {
            return counts;
        }
    }
}

#[test]
fn in_every_order_of_events_nothing_of_a_step_that_was_lost_is_seen_outside() {
    let most = |name: &str, usual| {
        std::env::var(name)
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(usual)
    };
    let told = Most {
        steps: most("VIRTAX_ORDERS_STEPS", 1),
        acts: most("VIRTAX_ORDERS_ACTS", 2),
        losses: most("VIRTAX_ORDERS_LOSSES", 1),
    };
    // Lost again after it went back, as well: what the first left behind.
    let twice = Most {
        steps: 2,
        acts: 1,
        losses: 2,
    };
    for most in [told, twice] {
        let counts = walk_all(most);
        println!(
            "orders: {} of at most {} steps after the first, {} acts of the machine and {} losses: {} went back, {} stopped, and it held in every one",
            counts.orders, most.steps, most.acts, most.losses, counts.went_back, counts.stopped
        );
        assert!(counts.went_back > 0 && counts.stopped > 0);
    }
}

/// Each order once, shared out among the processors by how it begins.
fn walk_all(most: Most) -> Counts {
    let begins = Mutex::new(beginnings(most, 4));
    let processors = std::thread::available_parallelism().map_or(1, usize::from);
    std::thread::scope(|scope| {
        let walkers: Vec<_> = (0..processors)
            .map(|_| {
                scope.spawn(|| {
                    let mut counts = Counts::default();
                    loop {
                        let Some(first) = lock(&begins).pop() else {
                            return counts;
                        };
                        let some = walk(first, most);
                        counts.orders += some.orders;
                        counts.went_back += some.went_back;
                        counts.stopped += some.stopped;
                    }
                })
            })
            .collect();
        let mut all = Counts::default();
        for walker in walkers {
            let some = walker.join().expect("it holds");
            all.orders += some.orders;
            all.went_back += some.went_back;
            all.stopped += some.stopped;
        }
        all
    })
}

/// The first `deep` choices of every order.
fn beginnings(most: Most, deep: usize) -> Vec<Vec<(usize, usize)>> {
    let mut all: Vec<Vec<(usize, usize)>> = vec![Vec::new()];
    let shared = Shared::new(Duration::ZERO, Arc::default()).expect("an event");
    for _ in 0..deep {
        let mut longer = Vec::new();
        for first in all {
            let at = first.len();
            let orders = Orders {
                taken: RefCell::new(first.clone()),
                at: Cell::new(0),
            };
            let world = RefCell::new(World {
                runs: true,
                devices: true,
                ..World::default()
            });
            run(&orders, &world, most, &shared);
            match orders.taken.borrow().get(at) {
                None => longer.push(first),
                Some((_, many)) => longer.extend((0..*many).map(|which| {
                    let mut next = first.clone();
                    next.push((which, *many));
                    next
                })),
            }
        }
        all = longer;
    }
    all
}
