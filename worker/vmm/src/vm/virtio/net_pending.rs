//! A net's frames kept in memory, in the order its machine sent them, until
//! the machine that sent them is known to be sound: then they are sent on,
//! or, when the machine is set back, forgotten.
//!
//! vhost-net moves a machine's frames from its transmit queue to the tap in
//! the host's kernel, where nothing can keep them. While a net's frames are
//! kept, vhost-net has only its receive queue: a thread of this process
//! ([`Serving`]) takes each frame from the transmit queue, copies it here and
//! answers the machine at once.
//!
//! What is kept is cut into steps. Every frame has the next number, and
//! cutting step `k` says that the frames up to now are of `k` or of the steps
//! before it. [`Pending::send`] gives the frames up to a cut to the tap,
//! lowest number first, and [`Pending::abandon`] forgets the frames after one.
//!
//! The frames are in this process's memory. When it ends they are gone, as
//! frames lost on their way.

use std::collections::VecDeque;
use std::fs::File;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, TryLockError};
use std::thread::JoinHandle;

use virtio_queue::desc::split::Descriptor;
use virtio_queue::{Queue, QueueT};
use vm_memory::{Bytes, GuestMemoryMmap};
use vmm_sys_util::eventfd::{EFD_NONBLOCK, EventFd};

use super::net::{Commands, carry_out};
use super::net_again::Again;
use super::ring::{self, Stop};
use super::{Active, Ending, Interrupt, Position};

#[cfg(test)]
#[path = "net_pending_tests.rs"]
mod tests;

/// The most a net keeps before its transmit queue is left alone. Its last
/// frame may go over the bytes.
const MOST: Most = Most {
    frames: 4096,
    bytes: 64 << 20,
};

/// The longest frame taken, its header included: longer than any the tap
/// takes, and a bound on what a machine has this process allocate at once.
const LONGEST: usize = 1 << 20;

/// What a net keeps since its last cut once the step is better ended soon than
/// left to last: a connection carries one window a step, so that one which
/// sends this much waits for its step and for little else.
const CROWDED: usize = 256 << 10;

/// Tells who takes the steps that a net has something to send, or much.
#[derive(Debug)]
pub struct Crowd {
    some: AtomicBool,
    much: AtomicBool,
    event: EventFd,
}

impl Crowd {
    pub fn new() -> std::io::Result<Self> {
        Ok(Self {
            some: AtomicBool::new(false),
            much: AtomicBool::new(false),
            event: EventFd::new(EFD_NONBLOCK)?,
        })
    }

    fn tell(&self, much: bool) {
        let first = !self.some.swap(true, Ordering::AcqRel);
        if (much && !self.much.swap(true, Ordering::AcqRel)) || first {
            let _ = self.event.write(1);
        }
    }

    pub fn has_some(&self) -> bool {
        self.some.load(Ordering::Acquire)
    }

    pub fn has_much(&self) -> bool {
        self.much.load(Ordering::Acquire)
    }

    /// Takes the event back, and not what it told.
    pub fn heard(&self) {
        let _ = self.event.read();
    }

    /// A step is taken: what is kept from its cut on counts anew.
    pub fn served(&self) {
        self.heard();
        self.some.store(false, Ordering::Release);
        self.much.store(false, Ordering::Release);
    }

    pub fn fd(&self) -> i32 {
        self.event.as_raw_fd()
    }
}

#[derive(Debug, Clone, Copy)]
struct Most {
    frames: usize,
    bytes: usize,
}

/// Why an order about a net's pending frames is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error("step {step} is not one cut and not sent; the last cut is {cut}")]
    NotCut { step: u64, cut: u64 },
    #[error("step {step} cannot be cut after step {cut}")]
    CutBefore { step: u64, cut: u64 },
    #[error("step {begun} is sent, or part of it: the frames since step {after} are not forgotten")]
    Sent { after: u64, begun: u64 },
    #[error("{frames} frames are pending")]
    StillPending { frames: usize },
    #[error("the net's transmit queue is being taken from")]
    Taken,
    #[error("another order about the net's pending frames is under way")]
    UnderWay,
}

/// What is pending, where the steps stand, and what did not go as sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stands {
    /// The last step sent.
    pub sent: u64,
    /// The last step cut.
    pub cut: u64,
    pub frames: usize,
    pub bytes: usize,
    /// How many times the transmit queue was left alone for want of room.
    pub waits: u64,
    /// The frames not sent because their sum was wrong.
    pub damaged: u64,
    /// The frames the tap did not take.
    pub refused: u64,
    /// What the machine asked to have sent that could not be read as a frame:
    /// it was answered, and nothing of it kept.
    pub unread: u64,
}

struct Frame {
    number: u64,
    /// The virtio-net header the machine wrote, then the frame.
    bytes: Box<[u8]>,
    /// Of the bytes, taken as they came from the machine.
    sum: u32,
}

struct Cut {
    step: u64,
    /// The number of the last frame of the step, and of the steps before it.
    last: u64,
}

#[derive(Default)]
struct Frames {
    /// The number of the last frame kept: they are counted from one.
    last: u64,
    kept: VecDeque<Frame>,
    bytes: usize,
    /// The bytes kept since the last cut.
    since_cut: usize,
    /// The steps cut and not sent, the earliest first.
    cuts: VecDeque<Cut>,
    cut: u64,
    sent: u64,
    /// The last step of which anything may be sent: past `sent` while its
    /// frames are on their way.
    begun: u64,
    /// Whether a thread may be taking frames from the transmit queue.
    taken: bool,
    /// What wakes the thread that found no room, until there is some.
    waiting: Option<Arc<EventFd>>,
    waits: u64,
    damaged: u64,
    refused: u64,
    unread: u64,
}

impl Frames {
    fn last_of(&self, step: u64) -> Result<u64, Refused> {
        self.cuts
            .iter()
            .find(|cut| cut.step == step)
            .map(|cut| cut.last)
            .ok_or(Refused::NotCut {
                step,
                cut: self.cut,
            })
    }

    /// Takes the first frame out, if its number is `last` or before.
    fn first(&mut self, last: u64) -> Option<Frame> {
        let frame = self.kept.pop_front_if(|frame| frame.number <= last)?;
        self.bytes -= frame.bytes.len();
        Some(frame)
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The frames of one net, kept from the step it was made at. They outlive the
/// thread that takes them, which ends each time the net is quieted.
pub struct Pending {
    tap: File,
    most: Most,
    frames: Mutex<Frames>,
    /// Held by a send for as long as it sends, and by an abandon: only ever
    /// tried, so that none waits behind another. Taken before `frames`.
    sending: Mutex<()>,
    crowd: OnceLock<Arc<Crowd>>,
    /// What the machine was sent, where it can be kept.
    again: Option<Again>,
}

impl Pending {
    /// Keeps the frames that are to go to `tap`, those before being of step
    /// `step` and sent.
    pub fn new(tap: File, step: u64) -> Self {
        let again = Again::new(&tap)
            .inspect_err(|error| {
                tracing::warn!(%error, "what the machine is sent in a step it goes back on is not sent again");
            })
            .ok();
        Self {
            again,
            ..Self::bounded(tap, step, MOST)
        }
    }

    fn bounded(tap: File, step: u64, most: Most) -> Self {
        Self {
            tap,
            most,
            frames: Mutex::new(Frames {
                cut: step,
                sent: step,
                begun: step,
                ..Frames::default()
            }),
            sending: Mutex::new(()),
            crowd: OnceLock::new(),
            again: None,
        }
    }

    /// Step `step` is about to be cut, and `safe` is the last that is.
    pub fn came(&self, step: u64, safe: u64) {
        if let Some(again) = &self.again {
            again.cut(step, safe);
        }
    }

    /// Sends the machine, which runs on from step `safe`, all again that it was
    /// sent since.
    pub fn again(&self, safe: u64) {
        if let Some(again) = &self.again {
            let frames = again.give(safe);
            tracing::debug!(safe, frames, "the machine is sent again what it was sent");
        }
    }

    /// Has `crowd` told from here on of what is kept since a cut.
    pub fn tells(&self, crowd: Arc<Crowd>) {
        let _ = self.crowd.set(crowd);
    }

    pub fn stands(&self) -> Stands {
        let frames = locked(&self.frames);
        Stands {
            sent: frames.sent,
            cut: frames.cut,
            frames: frames.kept.len(),
            bytes: frames.bytes,
            waits: frames.waits,
            damaged: frames.damaged,
            refused: frames.refused,
            unread: frames.unread,
        }
    }

    fn only(&self) -> Result<MutexGuard<'_, ()>, Refused> {
        match self.sending.try_lock() {
            Ok(held) => Ok(held),
            Err(TryLockError::Poisoned(held)) => Ok(held.into_inner()),
            Err(TryLockError::WouldBlock) => Err(Refused::UnderWay),
        }
    }

    /// Refuses unless nothing is pending: no frame is left behind by a net
    /// whose frames are kept no more.
    pub(super) fn empty(&self) -> Result<(), Refused> {
        let frames = locked(&self.frames).kept.len();
        match frames {
            0 => Ok(()),
            frames => Err(Refused::StillPending { frames }),
        }
    }

    /// Ends step `step`: what is pending and of no step yet is of this one.
    /// Only while nothing takes frames, so that none is taken as it is cut.
    /// Asked again before another frame is taken, it does nothing more.
    pub(super) fn cut(&self, step: u64) -> Result<(), Refused> {
        let mut frames = locked(&self.frames);
        if frames.taken {
            return Err(Refused::Taken);
        }
        let last = frames.last;
        if frames
            .cuts
            .back()
            .is_some_and(|cut| cut.step == step && cut.last == last)
        {
            return Ok(());
        }
        if step <= frames.cut {
            return Err(Refused::CutBefore {
                step,
                cut: frames.cut,
            });
        }
        frames.cuts.push_back(Cut { step, last });
        frames.cut = step;
        frames.since_cut = 0;
        tracing::debug!(step, last, "the frames of a step are cut");
        Ok(())
    }

    /// Gives the frames of every step up to `step` to the tap, in the order
    /// the machine sent them. The machine may run on, and its frames come in,
    /// meanwhile. A step already sent is answered as done.
    ///
    /// A frame whose sum is wrong is not sent, and neither is one the tap does
    /// not take: each is counted, and to the machine it is one lost on its way.
    pub fn send(&self, step: u64) -> Result<(), Refused> {
        let _sending = self.only()?;
        let last = {
            let mut frames = locked(&self.frames);
            if step <= frames.sent {
                return Ok(());
            }
            let last = frames.last_of(step)?;
            frames.begun = step;
            last
        };
        // `frames` is let go as each frame is sent, so that those the machine
        // sends meanwhile are kept without a wait.
        let (mut damaged, mut refused) = (0, 0);
        loop {
            let next = locked(&self.frames).first(last);
            let Some(frame) = next else {
                break;
            };
            if crc32c::crc32c(&frame.bytes) != frame.sum {
                tracing::error!(
                    step,
                    frame = frame.number,
                    len = frame.bytes.len(),
                    "a pending frame is not what the machine sent: it is not sent on"
                );
                damaged += 1;
            } else if let Err(error) = self.write(&frame.bytes) {
                tracing::debug!(%error, step, frame = frame.number, "the tap does not take a frame");
                refused += 1;
            }
        }
        let mut frames = locked(&self.frames);
        frames.damaged += damaged;
        frames.refused += refused;
        frames.sent = step;
        frames.cuts.retain(|cut| cut.step > step);
        self.wake(&mut frames);
        tracing::debug!(
            step,
            last,
            damaged,
            refused,
            kept = frames.kept.len(),
            "the frames of a step are sent"
        );
        Ok(())
    }

    /// Writes one frame to the tap, which takes it whole or not at all: its
    /// header as the machine wrote it, so that a checksum or a segmentation
    /// left to the device is left to the tap, as vhost-net leaves it.
    fn write(&self, frame: &[u8]) -> std::io::Result<()> {
        loop {
            match (&self.tap).write(frame) {
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                written => return written.map(|_| ()),
            }
        }
    }

    /// Forgets every frame since the cut of step `after`, or since the last
    /// step sent if that is `after`. Only while nothing takes frames: one
    /// taken after this, from the machine as it is about to be set back, would
    /// be of no step that ever was.
    pub fn abandon(&self, after: u64) -> Result<(), Refused> {
        let _sending = self.only()?;
        let mut frames = locked(&self.frames);
        if frames.taken {
            return Err(Refused::Taken);
        }
        if after < frames.begun {
            return Err(Refused::Sent {
                after,
                begun: frames.begun,
            });
        }
        let last = match after == frames.sent {
            true => 0,
            false => frames.last_of(after)?,
        };
        let stay = frames.kept.partition_point(|frame| frame.number <= last);
        let gone = frames.kept.split_off(stay);
        frames.bytes -= gone.iter().map(|frame| frame.bytes.len()).sum::<usize>();
        frames.cuts.retain(|cut| cut.step <= after);
        frames.cut = after;
        frames.since_cut = 0;
        self.wake(&mut frames);
        tracing::info!(
            after,
            frames = gone.len(),
            kept = frames.kept.len(),
            last = frames.last,
            "pending frames are forgotten"
        );
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn keeps(&self, frame: &[u8]) {
        self.lay(frame.into());
    }

    fn lay(&self, bytes: Box<[u8]>) {
        let sum = crc32c::crc32c(&bytes);
        let mut frames = locked(&self.frames);
        frames.last += 1;
        frames.bytes += bytes.len();
        frames.since_cut += bytes.len();
        let crowded = frames.since_cut >= CROWDED;
        let number = frames.last;
        frames.kept.push_back(Frame { number, bytes, sum });
        drop(frames);
        if let Some(crowd) = self.crowd.get() {
            crowd.tell(crowded);
        }
    }

    fn full(&self, frames: &Frames) -> bool {
        frames.kept.len() >= self.most.frames || frames.bytes >= self.most.bytes
    }

    /// Whether one more frame may be kept. If not, `wake` is written once it
    /// may.
    fn room(&self, wake: &Arc<EventFd>) -> bool {
        let mut frames = locked(&self.frames);
        let full = self.full(&frames);
        let waits = frames
            .waiting
            .as_ref()
            .is_some_and(|waiting| Arc::ptr_eq(waiting, wake));
        if full && !waits {
            frames.waits += 1;
            frames.waiting = Some(Arc::clone(wake));
        }
        !full
    }

    fn wake(&self, frames: &mut Frames) {
        if !self.full(frames)
            && let Some(wake) = frames.waiting.take()
        {
            let _ = wake.write(1);
        }
    }

    fn taken(&self, taken: bool) {
        locked(&self.frames).taken = taken;
    }
}

/// Why what a machine asked to have sent is not a frame.
#[derive(Debug, thiserror::Error)]
enum Unread {
    #[error("a part of it is for the device to write")]
    Writable,
    #[error("it goes on past its last part that can be followed")]
    Unended,
    #[error("it is {0} bytes long")]
    Length(u64),
    #[error("it lies outside the machine's memory: {0}")]
    Memory(#[from] vm_memory::GuestMemoryError),
}

/// Copies the frame in `parts`, its header first, out of the machine's memory.
///
/// Every byte of a frame is read from that memory here and nowhere else. A
/// read that fails, for whatever reason one comes to fail, leaves through the
/// `?` below: nothing of the frame is kept, and the machine is answered as for
/// a frame lost on its way.
fn copied(memory: &GuestMemoryMmap, parts: &[Descriptor]) -> Result<Box<[u8]>, Unread> {
    if parts.iter().any(Descriptor::is_write_only) {
        return Err(Unread::Writable);
    }
    // A chain that goes round, or on to where nothing can be read, is given
    // here as far as it was followed: that is not the frame the machine sent.
    if parts.last().is_some_and(Descriptor::has_next) {
        return Err(Unread::Unended);
    }
    let length: u64 = parts.iter().map(|part| u64::from(part.len())).sum();
    let whole = usize::try_from(length)
        .ok()
        .filter(|length| (1..=LONGEST).contains(length))
        .ok_or(Unread::Length(length))?;
    let mut bytes = vec![0; whole].into_boxed_slice();
    let mut rest = &mut bytes[..];
    for part in parts {
        // No longer than the whole, which is a usize.
        let (into, after) = rest.split_at_mut(part.len() as usize);
        memory.read_slice(into, part.addr())?;
        rest = after;
    }
    Ok(bytes)
}

/// One of the machine's rings, as this thread serves it.
struct Ring {
    queue: Queue,
    interrupt: Interrupt,
}

/// The rings, looked at by the thread only while it holds them.
struct Rings {
    /// Of each pair of the net's queues, in their order.
    transmits: Vec<Ring>,
    control: Option<(Ring, Commands)>,
}

struct Shared {
    memory: GuestMemoryMmap,
    pending: Arc<Pending>,
    /// Held by the thread from its first look at a ring to its last, the
    /// interrupt included. Taken before the locks of `pending`.
    rings: Mutex<Rings>,
    /// Set before `rings` is taken from the thread: it lets them go after the
    /// frame it is at, and takes nothing until this is cleared.
    still: AtomicBool,
    end: Stop,
    wake: Arc<EventFd>,
}

/// Where the rings a [`Serving`] has stand, the transmit queues in the order
/// it was given them.
pub(super) struct Stood {
    pub(super) transmits: Vec<Position>,
    pub(super) control: Option<Position>,
}

/// The thread that serves, in this process, the queues a net's vhost-net does
/// not have while its frames are kept: the transmit queues, and the control
/// queue with them, so that one lock stops all of a net that writes to its
/// machine's memory from here.
pub(super) struct Serving {
    shared: Arc<Shared>,
    thread: JoinHandle<()>,
}

impl Serving {
    pub(super) fn start(
        memory: GuestMemoryMmap,
        pending: &Arc<Pending>,
        transmits: impl IntoIterator<Item = Active>,
        control: Option<(Active, Commands)>,
    ) -> std::io::Result<Self> {
        let ring = |active: Active| {
            let Active {
                queue,
                kick,
                interrupt,
            } = active;
            (Ring { queue, interrupt }, kick)
        };
        let (transmits, mut kicks): (Vec<_>, Vec<_>) = transmits.into_iter().map(ring).unzip();
        let (control, control_kick) = control
            .map(|(active, commands)| {
                let (ring, kick) = ring(active);
                ((ring, commands), kick)
            })
            .unzip();
        let shared = Arc::new(Shared {
            memory,
            pending: Arc::clone(pending),
            rings: Mutex::new(Rings { transmits, control }),
            still: AtomicBool::new(false),
            end: Stop::new()?,
            wake: Arc::new(EventFd::new(EFD_NONBLOCK)?),
        });
        kicks.extend(control_kick);
        let serving = Arc::clone(&shared);
        pending.taken(true);
        let thread = std::thread::Builder::new()
            .name("virtax-heal-tx".into())
            .spawn(move || serving.run(&kicks))
            .inspect_err(|_| pending.taken(false))?;
        Ok(Self { shared, thread })
    }

    /// Has the thread stop between two frames and take nothing more until
    /// [`Self::go`]: once this returns it reads and writes nothing of the
    /// machine's memory, and every frame it took is answered. Answers where
    /// the transmit queues and the control queue stand.
    pub(super) fn stand(&self) -> Stood {
        self.shared.still.store(true, Ordering::Release);
        let rings = locked(&self.shared.rings);
        self.shared.pending.taken(false);
        rings.stand()
    }

    pub(super) fn go(&self) {
        self.shared.pending.taken(true);
        self.shared.still.store(false, Ordering::Release);
        let _ = self.shared.wake.write(1);
    }

    /// Stands still for good; the thread ends as `ending` does.
    pub(super) fn end(self, ending: &mut Ending) -> Stood {
        let stood = self.stand();
        self.shared.end.set();
        ending.join(self.thread);
        stood
    }
}

impl Rings {
    fn stand(&self) -> Stood {
        let position = |ring: &Ring| Position::of(&ring.queue);
        Stood {
            transmits: self.transmits.iter().map(position).collect(),
            control: self.control.as_ref().map(|(ring, _)| position(ring)),
        }
    }
}

impl Shared {
    fn run(&self, kicks: &[EventFd]) {
        let waited: Vec<&EventFd> = kicks.iter().chain([&*self.wake]).collect();
        let polled = |fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let mut polled: Vec<libc::pollfd> = waited
            .iter()
            .map(|event| event.as_raw_fd())
            .chain([self.end.fd()])
            .map(polled)
            .collect();
        loop {
            while self.pass() {}
            if self.end.is_set() {
                return;
            }
            // SAFETY: polled is a valid array of as many pollfd as it is long,
            // and outlives the call.
            if unsafe { libc::poll(polled.as_mut_ptr(), polled.len() as libc::nfds_t, -1) } < 0 {
                continue;
            }
            for (event, polled) in waited.iter().zip(&polled) {
                if polled.revents != 0 {
                    let _ = event.read();
                }
            }
        }
    }

    /// Looks at each ring once. Whether there may be more to take without
    /// waiting for a kick.
    fn pass(&self) -> bool {
        let mut rings = locked(&self.rings);
        if self.still.load(Ordering::Acquire) {
            return false;
        }
        let Rings { transmits, control } = &mut *rings;
        if let Some((ring, commands)) = control
            && !carry_out(
                &self.memory,
                &mut ring.queue,
                &ring.interrupt,
                &self.end,
                commands,
            )
        {
            ring.queue.set_ready(false);
        }
        // Each in turn, whatever the one before it had.
        let mut more = false;
        for ring in transmits {
            more |= self.take(ring).unwrap_or_else(|error| {
                tracing::warn!(%error, "a net's transmit queue failed");
                ring.queue.set_ready(false);
                false
            });
        }
        more
    }

    /// Takes the frames in the transmit queue, at most as many as it has
    /// places, so that the control queue never waits behind one kept full;
    /// whether it ended there, with more to take.
    fn take(&self, ring: &mut Ring) -> Result<bool, virtio_queue::Error> {
        let memory = &self.memory;
        let queue = &mut ring.queue;
        let mut left = queue.size();
        let mut answered = false;
        queue.disable_notification(memory)?;
        if !ring::reachable(queue, memory) {
            return Ok(false);
        }
        let more = loop {
            if self.still.load(Ordering::Acquire) || !self.pending.room(&self.wake) {
                break false;
            }
            if left == 0 {
                break true;
            }
            let Some(chain) = queue.pop_descriptor_chain(memory) else {
                // Asked for a kick only once the ring is empty, and the ring
                // looked at again for a frame laid before it was asked.
                if !queue.enable_notification(memory)? {
                    break false;
                }
                queue.disable_notification(memory)?;
                if !ring::reachable(queue, memory) {
                    break false;
                }
                continue;
            };
            let head = chain.head_index();
            let Some(parts) = ring::parts(chain, queue.size()) else {
                ring::wrong(
                    queue,
                    "a request links more parts than the queue has places",
                );
                break false;
            };
            match copied(memory, &parts) {
                Ok(frame) => self.pending.lay(frame),
                Err(why) => {
                    tracing::debug!(%why, "what the machine asks to have sent is no frame");
                    locked(&self.pending.frames).unread += 1;
                }
            }
            queue.add_used(memory, head, 0)?;
            answered = true;
            left -= 1;
        };
        // Before the rings are let go: what is answered at a cut is told too.
        if answered && queue.needs_notification(memory)? {
            ring.interrupt.trigger();
        }
        Ok(more)
    }
}
