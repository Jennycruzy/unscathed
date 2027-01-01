//! Frames kept, cut into steps, sent and forgotten, first alone, then as
//! they are taken from a ring a driver lays them in, then with the net and
//! the vhost-net device the ring is changed over with.

use std::os::fd::OwnedFd;
use std::os::unix::net::UnixDatagram;
use std::time::{Duration, Instant};

use vm_memory::{GuestAddress, GuestMemoryBackend};

use super::super::net::{Net, mac, tests::Tap};
use super::super::{Activated, Activation, Backend, VERSION_1};
use super::*;
use crate::vm::interrupts::{Msix, Routes};

/// How long something is waited for, and how long nothing is.
const LONG: Duration = Duration::from_secs(5);
const WHILE: Duration = Duration::from_millis(50);

/// A tap that keeps the bounds of what is written to it, and its other end.
fn tap() -> (File, UnixDatagram) {
    let (tap, host) = UnixDatagram::pair().expect("a pair");
    host.set_nonblocking(true).expect("it does not block");
    (File::from(OwnedFd::from(tap)), host)
}

fn heard(host: &UnixDatagram) -> Vec<Vec<u8>> {
    let mut frame = [0; 4096];
    std::iter::from_fn(|| {
        host.recv(&mut frame)
            .ok()
            .map(|length| frame[..length].to_vec())
    })
    .collect()
}

fn frame(byte: u8) -> Box<[u8]> {
    vec![byte; 60].into_boxed_slice()
}

/// Frames of the bytes `bytes`, laid and cut as step `step`.
fn step(pending: &Pending, step: u64, bytes: &[u8]) {
    for byte in bytes {
        pending.lay(frame(*byte));
    }
    pending.cut(step).expect("the step is cut");
}

fn firsts(frames: &[Vec<u8>]) -> Vec<u8> {
    frames.iter().map(|frame| frame[0]).collect()
}

#[test]
fn frames_go_to_the_tap_as_they_came_up_to_the_step_sent_and_no_further() {
    let (tap, host) = tap();
    let pending = Pending::new(tap, 4);
    step(&pending, 5, &[1, 2]);
    step(&pending, 6, &[3]);
    step(&pending, 9, &[4, 5]);
    pending.lay(frame(6));
    assert!(
        heard(&host).is_empty(),
        "nothing is sent before it is asked"
    );
    assert_eq!(pending.send(4), Ok(()), "what was sent before is sent");
    assert!(heard(&host).is_empty());

    assert_eq!(pending.send(6), Ok(()));
    let first = heard(&host);
    assert_eq!(firsts(&first), [1, 2, 3]);
    assert_eq!(first[0], *frame(1), "whole");
    let stands = pending.stands();
    assert_eq!((stands.sent, stands.cut), (6, 9));
    assert_eq!((stands.frames, stands.bytes), (3, 180));

    assert_eq!(pending.send(6), Ok(()));
    assert!(heard(&host).is_empty(), "a step is sent once");
    assert_eq!(pending.send(9), Ok(()));
    assert_eq!(firsts(&heard(&host)), [4, 5], "the frame of no step stays");
    assert_eq!(pending.stands().frames, 1);
}

#[test]
fn a_step_that_is_not_cut_is_not_sent_and_none_is_cut_twice_or_out_of_order() {
    let (tap, host) = tap();
    let pending = Pending::new(tap, 0);
    pending.lay(frame(1));
    assert_eq!(pending.send(1), Err(Refused::NotCut { step: 1, cut: 0 }));
    assert_eq!(pending.cut(0), Err(Refused::CutBefore { step: 0, cut: 0 }));
    assert_eq!(pending.cut(2), Ok(()));
    assert_eq!(pending.cut(2), Ok(()), "asked again");
    assert_eq!(pending.send(1), Err(Refused::NotCut { step: 1, cut: 2 }));
    assert!(heard(&host).is_empty());
    pending.lay(frame(2));
    assert_eq!(
        pending.cut(2),
        Err(Refused::CutBefore { step: 2, cut: 2 }),
        "a frame came since: it is not of the step cut before it"
    );
    assert_eq!(pending.send(2), Ok(()));
    assert_eq!(firsts(&heard(&host)), [1]);
}

#[test]
fn a_frame_whose_sum_is_wrong_is_not_sent_and_is_counted_and_those_after_it_are_sent() {
    let (tap, host) = tap();
    let pending = Pending::new(tap, 0);
    step(&pending, 1, &[1, 2, 3]);
    locked(&pending.frames).kept[1].bytes[59] ^= 1;
    assert_eq!(pending.send(1), Ok(()));
    assert_eq!(firsts(&heard(&host)), [1, 3]);
    let stands = pending.stands();
    assert_eq!((stands.damaged, stands.refused, stands.frames), (1, 0, 0));
}

#[test]
fn a_frame_the_tap_does_not_take_is_counted_and_lost() {
    let (tap, host) = tap();
    drop(host);
    let pending = Pending::new(tap, 0);
    step(&pending, 1, &[1, 2]);
    assert_eq!(pending.send(1), Ok(()));
    let stands = pending.stands();
    assert_eq!((stands.refused, stands.damaged, stands.frames), (2, 0, 0));
    assert_eq!(stands.sent, 1);
}

#[test]
fn what_is_abandoned_is_never_sent_whether_of_a_later_step_or_of_none() {
    let (tap, host) = tap();
    let pending = Pending::new(tap, 0);
    step(&pending, 1, &[1]);
    step(&pending, 2, &[2, 3]);
    step(&pending, 3, &[4]);
    pending.lay(frame(5));
    assert_eq!(pending.abandon(2), Ok(()));
    let stands = pending.stands();
    assert_eq!((stands.cut, stands.frames, stands.bytes), (2, 3, 180));
    assert_eq!(pending.send(3), Err(Refused::NotCut { step: 3, cut: 2 }));
    assert_eq!(pending.send(2), Ok(()));
    assert_eq!(firsts(&heard(&host)), [1, 2, 3]);

    // Back to the step sent last, and the steps after it made again.
    step(&pending, 3, &[6]);
    assert_eq!(pending.abandon(2), Ok(()));
    assert_eq!(pending.stands().frames, 0);
    step(&pending, 3, &[7]);
    assert_eq!(pending.send(3), Ok(()));
    assert_eq!(firsts(&heard(&host)), [7]);
}

#[test]
fn frames_since_a_step_before_the_last_sent_are_not_forgotten() {
    let (tap, _host) = tap();
    let pending = Pending::new(tap, 0);
    step(&pending, 1, &[1]);
    step(&pending, 2, &[2]);
    assert_eq!(pending.send(2), Ok(()));
    assert_eq!(
        pending.abandon(1),
        Err(Refused::Sent { after: 1, begun: 2 }),
        "the host has a frame of step 2"
    );
    assert_eq!(pending.abandon(4), Err(Refused::NotCut { step: 4, cut: 2 }));
}

#[test]
fn a_step_is_neither_cut_nor_abandoned_while_frames_are_taken() {
    let (tap, _host) = tap();
    let pending = Pending::new(tap, 0);
    pending.taken(true);
    assert_eq!(pending.cut(1), Err(Refused::Taken));
    assert_eq!(pending.abandon(0), Err(Refused::Taken));
    pending.taken(false);
    assert_eq!(pending.cut(1), Ok(()));
    assert_eq!(pending.abandon(0), Ok(()));
}

#[test]
fn a_send_and_an_abandon_wait_for_no_other_and_frames_come_in_meanwhile() {
    let (tap, host) = tap();
    let pending = Pending::new(tap, 0);
    step(&pending, 1, &[1]);
    let sending = pending.sending.lock().expect("nothing sends");
    assert_eq!(pending.send(1), Err(Refused::UnderWay));
    assert_eq!(pending.abandon(0), Err(Refused::UnderWay));
    pending.lay(frame(2));
    drop(sending);
    assert_eq!(pending.stands().frames, 2);
    assert_eq!(pending.send(1), Ok(()));
    assert_eq!(firsts(&heard(&host)), [1]);
}

const PLACES: u16 = 16;
const WRITE: u16 = 2;
const NEXT: u16 = 1;
/// The part is a table of parts.
const TABLE: u16 = 4;
const HEADER: usize = 12;

/// Where a ring's three parts lie, and what its descriptors point to.
#[derive(Clone, Copy)]
struct At(u64);

impl At {
    const RECEIVE: Self = Self(0x10000);
    const TRANSMIT: Self = Self(0x20000);
    const CONTROL: Self = Self(0x30000);

    fn table(self) -> u64 {
        self.0
    }
    fn available(self) -> u64 {
        self.0 + 0x1000
    }
    fn used(self) -> u64 {
        self.0 + 0x2000
    }
    fn buffer(self, place: u16) -> u64 {
        self.0 + 0x4000 + u64::from(place) * 0x800
    }
}

/// A driver of one ring, which answers for each request it lays in turn.
struct Driver {
    at: At,
    memory: GuestMemoryMmap,
    kick: EventFd,
    msix: Arc<Msix>,
    event_idx: bool,
    /// The requests laid, and the next descriptor.
    laid: u16,
    place: u16,
}

fn interrupts() -> Arc<Msix> {
    let vm = crate::vm::arch::machine_for_tests();
    let routes = Arc::new(Routes::new(Arc::new(vm), Default::default()).expect("routes"));
    Arc::new(Msix::new(routes, 4, 0).expect("MSI-X"))
}

fn memory() -> GuestMemoryMmap {
    GuestMemoryMmap::from_ranges(&[(GuestAddress(0), 0x40000)]).expect("memory")
}

impl Driver {
    fn new(at: At, memory: &GuestMemoryMmap, msix: &Arc<Msix>) -> Self {
        Self {
            at,
            memory: memory.clone(),
            kick: EventFd::new(EFD_NONBLOCK).expect("a kick"),
            msix: Arc::clone(msix),
            event_idx: false,
            laid: 0,
            place: 0,
        }
    }

    /// The ring for what serves it, from `position` on.
    fn active(&self, position: Option<Position>) -> Active {
        let mut queue = Queue::new(PLACES).expect("a queue");
        queue.set_desc_table_address(Some(self.at.table() as u32), Some(0));
        queue.set_avail_ring_address(Some(self.at.available() as u32), Some(0));
        queue.set_used_ring_address(Some(self.at.used() as u32), Some(0));
        queue.set_event_idx(self.event_idx);
        if let Some(position) = position {
            queue.set_next_avail(position.next_avail);
            queue.set_next_used(position.next_used);
        }
        queue.set_ready(true);
        Active {
            queue,
            kick: self.kick.try_clone().expect("its kick"),
            interrupt: Interrupt {
                msix: Arc::clone(&self.msix),
                vector: 0,
            },
        }
    }

    /// Lays a request of `parts`, each an address, a length and its flags,
    /// unkicked.
    fn lay(&mut self, parts: &[(u64, u32, u16)]) {
        let head = self.place;
        for (index, (address, length, flags)) in parts.iter().enumerate() {
            let next = (self.place + 1) % PLACES;
            let link = if index + 1 < parts.len() { NEXT } else { 0 };
            let descriptor = Descriptor::new(*address, *length, flags | link, next);
            let at = GuestAddress(self.at.table() + u64::from(self.place) * 16);
            self.memory
                .write_obj(virtio_queue::desc::RawDescriptor::from(descriptor), at)
                .expect("a descriptor");
            self.place = next;
        }
        let slot = GuestAddress(self.at.available() + 4 + u64::from(self.laid % PLACES) * 2);
        self.memory.write_obj(head, slot).expect("its place");
        self.laid = self.laid.wrapping_add(1);
        self.memory
            .store(
                self.laid,
                GuestAddress(self.at.available() + 2),
                Ordering::Release,
            )
            .expect("the index");
    }

    /// Lays `frame` in two parts, its header apart, as Linux does.
    fn lay_frame(&mut self, frame: &[u8]) {
        let at = self.at.buffer(self.place);
        self.memory
            .write_slice(frame, GuestAddress(at))
            .expect("the frame");
        let rest = (frame.len() - HEADER) as u32;
        self.lay(&[(at, HEADER as u32, 0), (at + HEADER as u64, rest, 0)]);
    }

    fn kick(&self) {
        self.kick.write(1).expect("a kick");
    }

    fn used(&self) -> u16 {
        self.memory
            .load(GuestAddress(self.at.used() + 2), Ordering::Acquire)
            .expect("the used index")
    }

    /// Waits until `count` requests are answered.
    fn answered(&self, count: u16) {
        let until = Instant::now() + LONG;
        while self.used() != count {
            assert!(
                Instant::now() < until,
                "{} of {count} requests are answered",
                self.used()
            );
            std::thread::yield_now();
        }
    }

    /// Whether the ring's interrupt was raised, kept by a function whose
    /// interrupts are not enabled.
    fn interrupted(&self) -> bool {
        let mut pending = [0; 8];
        self.msix.read_pending(0, &mut pending);
        pending[0] & 1 != 0
    }
}

/// A frame of an Ethernet type kept for experiments, numbered `number`, with a
/// virtio-net header that asks nothing.
fn numbered(number: u64) -> Vec<u8> {
    let mut frame = vec![0; HEADER];
    frame.extend([0xff; 6]);
    frame.extend([2, 0, 0, 0, 0, 1]);
    frame.extend(EXPERIMENTAL.to_be_bytes());
    frame.extend(number.to_be_bytes());
    frame.resize(HEADER + 60, 0x5a);
    frame
}

const EXPERIMENTAL: u16 = 0x88b5;

fn number_of(ethernet: &[u8]) -> u64 {
    u64::from_be_bytes(ethernet[14..22].try_into().expect("a number"))
}

fn bounded(frames: usize, bytes: usize) -> (Arc<Pending>, UnixDatagram) {
    let (tap, host) = tap();
    let most = Most { frames, bytes };
    (Arc::new(Pending::bounded(tap, 0, most)), host)
}

/// The driver of a transmit queue, and what takes from it for `pending`.
fn serving(pending: &Arc<Pending>) -> (Driver, Serving) {
    let memory = memory();
    let driver = Driver::new(At::TRANSMIT, &memory, &interrupts());
    let transmit = driver.active(None);
    let serving = Serving::start(memory, pending, Some(transmit), None).expect("it is served");
    (driver, serving)
}

/// Cuts `step` between two frames, and answers where the ring stood.
fn cut(pending: &Pending, serving: &Serving, step: u64) -> Position {
    let transmit = serving.stand().transmits.pop();
    pending.cut(step).expect("the step is cut");
    serving.go();
    transmit.expect("a transmit queue")
}

fn end(serving: Serving) -> Stood {
    let mut ending = Ending::default();
    let stood = serving.end(&mut ending);
    ending.end();
    stood
}

#[test]
#[ignore = "needs /dev/kvm"]
fn a_frame_is_copied_whole_and_answered_at_once_and_the_driver_told() {
    let (pending, host) = bounded(100, 1 << 20);
    let (mut driver, serving) = serving(&pending);
    driver.lay_frame(&numbered(1));
    driver.lay_frame(&numbered(2));
    driver.kick();
    driver.answered(2);
    // The frame is the machine's to write over once it is answered.
    let at = GuestAddress(driver.at.buffer(0));
    driver.memory.write_slice(&[0xee; 72], at).expect("written");
    assert_eq!(cut(&pending, &serving, 1), Position::settled(2));
    assert!(driver.interrupted(), "told before the ring stands still");
    assert!(heard(&host).is_empty(), "nothing is sent yet");
    pending.send(1).expect("sent");
    assert_eq!(heard(&host), [numbered(1), numbered(2)]);
    end(serving);
}

/// The queue is left alone at the most kept, with what waits in it unanswered,
/// until a send makes room, and that is counted once however often it is
/// looked at again.
#[test]
#[ignore = "needs /dev/kvm"]
fn a_queue_is_left_alone_at_the_most_frames_and_at_the_most_bytes_until_there_is_room() {
    for (frames, bytes) in [(3, 1 << 20), (100, 72 * 2 + 1)] {
        let (pending, host) = bounded(frames, bytes);
        let (mut driver, serving) = serving(&pending);
        for number in 1..=5 {
            driver.lay_frame(&numbered(number));
        }
        driver.kick();
        driver.answered(3);
        driver.kick();
        assert_eq!(cut(&pending, &serving, 1), Position::settled(3));
        std::thread::sleep(WHILE);
        assert_eq!(driver.used(), 3, "no more is taken");
        assert_eq!(pending.stands().waits, 1);
        pending.send(1).expect("sent");
        driver.answered(5);
        assert_eq!(heard(&host).len(), 3);
        assert_eq!(cut(&pending, &serving, 2), Position::settled(5));
        pending.send(2).expect("sent");
        assert_eq!(heard(&host), [numbered(4), numbered(5)]);
        assert_eq!(pending.stands().waits, 1);

        // An abandon makes room as a send does.
        for number in 6..=9 {
            driver.lay_frame(&numbered(number));
        }
        driver.kick();
        driver.answered(8);
        serving.stand();
        pending.abandon(2).expect("forgotten");
        serving.go();
        driver.answered(9);
        assert_eq!(pending.stands().waits, 2);

        // And the next time there is none is counted as another.
        for number in 10..=12 {
            driver.lay_frame(&numbered(number));
        }
        driver.kick();
        let until = Instant::now() + LONG;
        while pending.stands().waits != 3 {
            assert!(Instant::now() < until, "{:?}", pending.stands());
            std::thread::yield_now();
        }
        assert_eq!(driver.used(), 11);
        end(serving);
    }
}

#[test]
#[ignore = "needs /dev/kvm"]
fn what_is_no_frame_is_answered_and_counted_and_the_next_frame_is_taken() {
    let (pending, host) = bounded(100, 1 << 20);
    let (mut driver, serving) = serving(&pending);
    let buffer = driver.at.buffer(0);
    let outside = driver.memory.last_addr().0 - 10;
    for (unread, parts) in [
        (1, vec![(buffer, 12, 0), (buffer, 60, WRITE)]),
        (2, vec![(buffer, 0, 0)]),
        (3, vec![(buffer, 12, 0), (outside, 60, 0)]),
        (4, vec![(u64::MAX - 5, 60, 0)]),
        (5, vec![(buffer, u32::MAX, 0), (buffer, u32::MAX, 0)]),
        // Every part of it is there, but it is longer than any frame.
        (6, vec![(0, 0x20000, 0); 9]),
    ] {
        driver.lay(&parts);
        driver.kick();
        driver.answered(unread);
        assert_eq!(pending.stands().unread, u64::from(unread), "{parts:?}");
    }
    assert_eq!(pending.stands().frames, 0);
    driver.lay_frame(&numbered(1));
    driver.kick();
    driver.answered(7);
    cut(&pending, &serving, 1);
    pending.send(1).expect("sent");
    assert_eq!(heard(&host), [numbered(1)]);
    end(serving);
}

/// A chain that goes round, and one that goes on outside the machine's memory:
/// what was followed of it is not sent as if it were a frame.
#[test]
#[ignore = "needs /dev/kvm"]
fn a_frame_whose_parts_do_not_end_is_not_kept_in_part() {
    let (pending, _host) = bounded(100, 1 << 20);
    let (mut driver, serving) = serving(&pending);
    let buffer = driver.at.buffer(0);
    // Its one part links the next place, which links itself.
    let round = Descriptor::new(buffer, 1, NEXT, 1);
    driver
        .memory
        .write_obj(
            virtio_queue::desc::RawDescriptor::from(round),
            GuestAddress(driver.at.table() + 16),
        )
        .expect("a descriptor");
    driver.lay(&[(buffer, 60, NEXT)]);
    driver.kick();
    driver.answered(1);
    assert_eq!(pending.stands().unread, 1);
    // Its second part is a table where the machine has no memory.
    driver.lay(&[
        (buffer, 60, 0),
        (driver.memory.last_addr().0 + 1, 32, TABLE),
    ]);
    driver.kick();
    driver.answered(2);
    assert_eq!(pending.stands().unread, 2);
    assert_eq!(pending.stands().frames, 0);
    end(serving);
}

/// A chain of more parts than the queue has places, and a ring that says more
/// waits than it holds: neither is followed, and the queue can still be
/// stopped.
#[test]
#[ignore = "needs /dev/kvm"]
fn a_ring_that_cannot_be_followed_is_taken_from_no_more() {
    for long in [true, false] {
        let (pending, _host) = bounded(100, 1 << 20);
        let (mut driver, serving) = serving(&pending);
        if long {
            let (table, buffer) = (driver.at.buffer(1), driver.at.buffer(0));
            for part in 0..=PLACES {
                let flags = if part < PLACES { NEXT } else { 0 };
                let part_of = Descriptor::new(buffer, 1, flags, part + 1);
                let at = GuestAddress(table + u64::from(part) * 16);
                driver
                    .memory
                    .write_obj(virtio_queue::desc::RawDescriptor::from(part_of), at)
                    .expect("a descriptor");
            }
            driver.lay(&[(table, u32::from(PLACES + 1) * 16, TABLE)]);
        } else {
            let more = PLACES + 1;
            driver
                .memory
                .write_obj(more, GuestAddress(driver.at.available() + 2))
                .expect("the index");
        }
        driver.kick();
        let until = Instant::now() + LONG;
        while locked(&serving.shared.rings)
            .transmit
            .as_ref()
            .is_some_and(|ring| ring.queue.ready())
        {
            assert!(Instant::now() < until, "long: {long}: it is given up");
            std::thread::yield_now();
        }
        driver.lay_frame(&numbered(1));
        driver.kick();
        std::thread::sleep(WHILE);
        assert_eq!((driver.used(), pending.stands().frames), (0, 0));
        end(serving);
    }
}

/// With RING_EVENT_IDX the driver kicks only for the frame it is asked to kick
/// for, and is told only of the one it asks to be told of.
#[test]
#[ignore = "needs /dev/kvm"]
fn a_queue_with_event_idx_asks_for_each_kick_and_tells_the_driver_when_it_asked() {
    let (pending, _host) = bounded(100, 1 << 20);
    let memory = memory();
    let mut driver = Driver::new(At::TRANSMIT, &memory, &interrupts());
    driver.event_idx = true;
    let used_event = GuestAddress(driver.at.available() + 4 + u64::from(PLACES) * 2);
    let avail_event = GuestAddress(driver.at.used() + 4 + u64::from(PLACES) * 8);
    memory.write_obj(3u16, used_event).expect("the event");
    let transmit = driver.active(None);
    let serving =
        Serving::start(memory.clone(), &pending, Some(transmit), None).expect("it is served");
    for count in 0..4u16 {
        driver.lay_frame(&numbered(1));
        std::sync::atomic::fence(Ordering::SeqCst);
        let asked: u16 = memory.load(avail_event, Ordering::Acquire).expect("asked");
        // vring_need_event(event, new, old), of one more laid.
        if asked == count {
            driver.kick();
        }
        driver.answered(count + 1);
        serving.stand();
        assert_eq!(driver.interrupted(), count == 3, "{count}");
        serving.go();
    }
    end(serving);
}

/// A frame laid just as the ring is found empty, before a kick is asked for, is
/// not kicked for: it is found by looking again.
#[test]
#[ignore = "needs /dev/kvm"]
fn no_frame_is_left_lying_though_the_driver_kicks_only_when_it_is_asked_to() {
    const FRAMES: u16 = 20_000;
    let (pending, _host) = bounded(usize::from(FRAMES) + 1, 1 << 30);
    let memory = memory();
    let mut driver = Driver::new(At::TRANSMIT, &memory, &interrupts());
    driver.event_idx = true;
    let avail_event = GuestAddress(driver.at.used() + 4 + u64::from(PLACES) * 8);
    let transmit = driver.active(None);
    let serving =
        Serving::start(memory.clone(), &pending, Some(transmit), None).expect("it is served");
    for count in 0..FRAMES {
        // A little later each time after the one before, so that some are laid
        // just then.
        for _ in 0..count % 512 {
            std::hint::spin_loop();
        }
        let until = Instant::now() + LONG;
        while driver.laid.wrapping_sub(driver.used()) >= PLACES / 2 {
            assert!(Instant::now() < until, "frame {count} finds no place");
            std::thread::yield_now();
        }
        driver.lay_frame(&numbered(1));
        std::sync::atomic::fence(Ordering::SeqCst);
        let asked: u16 = memory.load(avail_event, Ordering::Acquire).expect("asked");
        if asked == count {
            driver.kick();
        }
    }
    driver.answered(FRAMES);
    assert_eq!(pending.stands().frames, usize::from(FRAMES));
    end(serving);
}

/// A machine that sends without a break, cut into steps as it does: each cut
/// falls between two frames, where the ring says it does, every frame gets out
/// with its step, and what serves the ring changes in the middle of it.
#[test]
#[ignore = "needs /dev/kvm"]
fn every_frame_is_sent_once_and_in_order_though_the_ring_is_cut_and_served_anew_as_it_fills() {
    const FRAMES: u64 = 30_000;
    let (pending, host) = bounded(64, 1 << 20);
    host.set_nonblocking(false).expect("it blocks");
    host.set_read_timeout(Some(LONG)).expect("a time to wait");
    let (mut driver, mut serving) = serving(&pending);
    let (msix, memory) = (Arc::clone(&driver.msix), driver.memory.clone());
    let ring = Driver::new(At::TRANSMIT, &memory, &msix);
    let kick = driver.kick.try_clone().expect("its kick");
    let machine = std::thread::spawn(move || {
        for number in 1..=FRAMES {
            let until = Instant::now() + LONG;
            // Two places a frame.
            while driver.laid.wrapping_sub(driver.used()) >= PLACES / 2 {
                assert!(Instant::now() < until, "frame {number} finds no place");
                std::thread::yield_now();
            }
            driver.lay_frame(&numbered(number));
            driver.kick();
        }
    });
    let hearing = std::thread::spawn(move || {
        let mut frame = [0; 4096];
        for number in 1..=FRAMES {
            let length = host.recv(&mut frame).expect("a frame");
            assert!(frame[..length] == numbered(number), "frame {number}");
        }
    });
    let mut step = 0;
    while !hearing.is_finished() {
        step += 1;
        let stood = serving.stand().transmits.pop();
        let stood = stood.expect("a transmit queue");
        assert_eq!(stood.next_avail, stood.next_used, "each taken is answered");
        assert_eq!(
            locked(&pending.frames).last as u16,
            stood.next_avail,
            "a cut falls between two frames"
        );
        pending.cut(step).expect("the step is cut");
        if step % 7 == 0 {
            assert_eq!(end(serving).transmits, [stood]);
            let mut active = ring.active(Some(stood));
            active.kick = kick.try_clone().expect("its kick");
            serving =
                Serving::start(memory.clone(), &pending, Some(active), None).expect("it is served");
        } else {
            serving.go();
        }
        pending.send(step).expect("the step is sent");
        // Every other cut falls as soon as the ring is served again.
        while step % 2 == 0 && pending.stands().frames == 0 && !hearing.is_finished() {
            std::thread::yield_now();
        }
    }
    machine.join().expect("every frame was laid");
    hearing.join().expect("every frame was heard");
    end(serving);
}

/// The host's end of a tap: what the machine sent through it and what it is
/// sent, of the experiments' type alone.
struct Wire(std::os::fd::OwnedFd);

impl Wire {
    fn new(tap: &str) -> Self {
        use std::os::fd::FromRawFd;
        // SAFETY: socket takes no pointer; the descriptor it answers is owned below.
        let socket = unsafe {
            libc::socket(
                libc::AF_PACKET,
                libc::SOCK_RAW | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                0,
            )
        };
        assert!(socket >= 0, "{}", std::io::Error::last_os_error());
        // SAFETY: the descriptor was just opened and is owned by nothing else.
        let socket = unsafe { std::os::fd::OwnedFd::from_raw_fd(socket) };
        let index = std::fs::read_to_string(format!("/sys/class/net/{tap}/ifindex"))
            .expect("the tap's index");
        // SAFETY: sockaddr_ll is plain data for which all zeroes is a valid value.
        let mut address: libc::sockaddr_ll = unsafe { std::mem::zeroed() };
        address.sll_family = libc::AF_PACKET as u16;
        address.sll_protocol = EXPERIMENTAL.to_be();
        address.sll_ifindex = index.trim().parse().expect("a number");
        // SAFETY: bind reads one sockaddr_ll through the pointer, which outlives the call.
        let bound = unsafe {
            libc::bind(
                socket.as_raw_fd(),
                (&raw const address).cast(),
                size_of_val(&address) as libc::socklen_t,
            )
        };
        assert_eq!(bound, 0, "{}", std::io::Error::last_os_error());
        Self(socket)
    }

    /// The numbers of the frames that came from the machine since.
    fn heard(&self) -> Vec<u64> {
        let mut frame = [0u8; 4096];
        std::iter::from_fn(|| {
            // SAFETY: the buffer is valid for its length and outlives the call.
            let length =
                unsafe { libc::recv(self.0.as_raw_fd(), frame.as_mut_ptr().cast(), 4096, 0) };
            (length > 0).then(|| number_of(&frame))
        })
        .collect()
    }

    /// Waits for `count` frames from the machine.
    fn hears(&self, count: usize) -> Vec<u64> {
        let until = Instant::now() + LONG;
        let mut heard = self.heard();
        while heard.len() < count {
            assert!(Instant::now() < until, "{count} frames, not {heard:?}");
            std::thread::yield_now();
            heard.extend(self.heard());
        }
        heard
    }

    fn send(&self, number: u64) {
        let frame = &numbered(number)[HEADER..];
        // SAFETY: the buffer is valid for its length and outlives the call.
        let sent = unsafe { libc::send(self.0.as_raw_fd(), frame.as_ptr().cast(), frame.len(), 0) };
        assert_eq!(sent, frame.len() as isize);
    }
}

/// A net of one queue pair on a tap, and a driver for each of its queues.
struct Netted {
    net: Net,
    wire: Wire,
    drivers: [Driver; 3],
    memory: GuestMemoryMmap,
    _tap: Tap,
}

impl Netted {
    fn new(tag: &str) -> Self {
        let tap = Tap::new(tag);
        // The host has nothing of its own to say on it.
        std::fs::write(
            format!("/proc/sys/net/ipv6/conf/{}/disable_ipv6", tap.0),
            "1",
        )
        .expect("no IPv6");
        let memory = memory();
        let msix = interrupts();
        let drivers =
            [At::RECEIVE, At::TRANSMIT, At::CONTROL].map(|at| Driver::new(at, &memory, &msix));
        let net = Net::new(mac([10, 0, 0, 2].into()), 1500, &tap.0, 1, &memory).expect("the net");
        Self {
            net,
            wire: Wire::new(&tap.0),
            drivers,
            memory,
            _tap: tap,
        }
    }

    fn start(&mut self, positions: &[Option<Position>]) {
        let queues = self
            .drivers
            .iter()
            .enumerate()
            .map(|(index, driver)| Some(driver.active(positions.get(index).copied().flatten())))
            .collect();
        self.net
            .activate(Activation {
                activated: Activated::AfterPause,
                memory: self.memory.clone(),
                features: VERSION_1,
                queues,
            })
            .expect("the net starts");
    }

    /// Lays a place for one frame to the machine.
    fn lay_room(&mut self) {
        let [receive, ..] = &mut self.drivers;
        let at = receive.at.buffer(receive.place);
        receive.lay(&[(at, 0x800, WRITE)]);
        receive.kick();
    }

    /// The number of the `index`th frame the machine was given.
    fn given(&self, index: u16) -> u64 {
        let [receive, ..] = &self.drivers;
        let mut frame = [0; HEADER + 60];
        self.memory
            .read_slice(&mut frame, GuestAddress(receive.at.buffer(index)))
            .expect("the frame");
        number_of(&frame[HEADER..])
    }

    fn all(&self) -> Vec<u8> {
        let mut all = vec![0; 0x40000];
        self.memory
            .read_slice(&mut all, GuestAddress(0))
            .expect("the memory");
        all
    }
}

/// The transmit queue goes from vhost-net to this process and back with frames
/// in it each time, laid as it is quieted among them.
#[test]
#[ignore = "makes a tap, opens vhost-net and KVM: needs root"]
fn frames_go_out_once_and_in_order_as_a_net_comes_to_keep_them_and_to_keep_them_no_more() {
    if !crate::lacking::vhost_net() {
        return;
    }
    let mut netted = Netted::new("k");
    netted.start(&[]);
    let (mut number, mut heard, mut step) = (0, Vec::new(), 0);
    for round in 0..200 {
        let transmit = &mut netted.drivers[1];
        transmit.answered(transmit.laid);
        for _ in 0..5 {
            number += 1;
            transmit.lay_frame(&numbered(number));
            transmit.kick();
        }
        let laid = transmit.laid;
        let positions = netted.net.quiesce().expect("quiet");
        if round % 2 == 0 {
            netted.net.pend(step).expect("kept from here on");
        } else {
            step += 1;
            netted.net.cut(step).expect("cut");
            let pending = netted.net.pend(0).expect("kept already");
            pending.send(step).expect("sent");
            assert_eq!(pending.stands().sent, step, "the same as before");
            netted.net.pend_no_more().expect("nothing is pending");
        }
        let stood = positions[1].expect("the transmit queue").next_avail;
        assert!(laid.wrapping_sub(stood) <= 5);
        netted.start(&positions);
        heard.extend(netted.wire.heard());
        if round % 2 != 0 {
            // Kept no more, a frame needs nobody to send it on.
            number += 1;
            netted.drivers[1].answered(laid);
            netted.drivers[1].lay_frame(&numbered(number));
            netted.drivers[1].kick();
            let left = usize::try_from(number).expect("a count") - heard.len();
            heard.extend(netted.wire.hears(left));
        }
    }
    let transmit = &netted.drivers[1];
    transmit.answered(transmit.laid);
    let left = usize::try_from(number).expect("a count") - heard.len();
    heard.extend(netted.wire.hears(left));
    assert!(heard.iter().copied().eq(1..=number), "{heard:?}");
    netted.net.reset().end();
}

#[test]
#[ignore = "makes a tap, opens vhost-net and KVM: needs root"]
fn a_net_cut_as_it_stands_leaves_the_machines_memory_alone_until_it_goes_on() {
    if !crate::lacking::vhost_net() {
        return;
    }
    let mut netted = Netted::new("c");
    let pending = netted.net.pend(0).expect("kept from here on");
    netted.start(&[]);
    for _ in 0..4 {
        netted.lay_room();
    }
    netted.wire.send(1);
    netted.drivers[0].answered(1);
    netted.drivers[1].lay_frame(&numbered(1));
    netted.drivers[1].kick();
    netted.drivers[1].answered(1);

    let positions = netted.net.cut(1).expect("cut");
    assert_eq!(
        positions,
        [1, 1, 0].map(|next| Some(Position::settled(next)))
    );
    // One frame to the machine, one from it, and a command.
    netted.wire.send(2);
    netted.drivers[1].lay_frame(&numbered(2));
    netted.drivers[1].kick();
    let control = netted.drivers[2].at;
    netted.drivers[2].lay(&[(control.buffer(0), 2, 0), (control.buffer(1), 1, WRITE)]);
    netted.drivers[2].kick();
    let before = netted.all();
    std::thread::sleep(WHILE);
    assert!(netted.all() == before, "nothing is written while it stands");
    assert_eq!(pending.stands().frames, 1);
    assert_eq!(netted.net.cut(1).expect("asked again"), positions);

    netted.net.go().expect("it goes on");
    for driver in &netted.drivers {
        driver.answered(driver.at.expected());
    }
    assert_eq!([netted.given(0), netted.given(1)], [1, 2]);
    pending.send(1).expect("sent");
    assert_eq!(netted.wire.hears(1), [1]);

    // A cut that is refused leaves the net going.
    netted.net.cut(1).expect_err("frame 2 came since");
    netted.wire.send(3);
    netted.drivers[0].answered(3);
    netted.drivers[1].lay_frame(&numbered(3));
    netted.drivers[1].kick();
    netted.drivers[1].answered(3);
    netted.net.cut(2).expect("cut");
    pending.send(2).expect("sent");
    assert_eq!(netted.wire.hears(2), [2, 3]);

    // From standing still it is quieted, and started again, as from running.
    let positions = netted.net.quiesce().expect("quiet");
    assert_eq!(
        positions,
        [3, 3, 1].map(|next| Some(Position::settled(next)))
    );
    netted.start(&positions);
    netted.wire.send(4);
    netted.drivers[0].answered(4);
    assert_eq!(netted.given(3), 4);
    netted.net.reset().end();
}

impl At {
    /// How many requests the test above has answered once its net goes on.
    fn expected(self) -> u16 {
        match self.0 == Self::CONTROL.0 {
            true => 1,
            false => 2,
        }
    }
}

#[test]
#[ignore = "makes taps, opens vhost-net and KVM: needs root"]
fn a_net_comes_to_keep_its_frames_only_while_quiet_and_forgets_none_of_them() {
    if !crate::lacking::vhost_net() {
        return;
    }
    let tap = Tap::new("p");
    let mut two = Net::new(mac([10, 0, 0, 2].into()), 1500, &tap.0, 2, &memory()).expect("the net");
    let refused = two.cut(1).expect_err("nothing is kept");
    assert!(refused.to_string().contains("not kept"), "{refused}");
    two.pend(0).expect("a net of two pairs keeps its frames");
    let stood = two.cut(1).expect("it is cut");
    assert_eq!(stood.len(), 5, "two pairs and the control queue");

    let mut netted = Netted::new("o");
    netted.start(&[]);
    let refused = netted.net.pend(0).err().expect("not while it runs");
    assert!(refused.to_string().contains("quiet"), "{refused}");
    netted.net.quiesce().expect("quiet");
    let pending = netted.net.pend(0).expect("kept");
    netted.start(&[]);
    netted.net.pend_no_more().expect_err("not while it runs");
    netted.drivers[1].lay_frame(&numbered(1));
    netted.drivers[1].kick();
    netted.drivers[1].answered(1);
    netted.net.quiesce().expect("quiet");
    let refused = netted.net.pend_no_more().expect_err("a frame is pending");
    assert_eq!(
        refused.downcast_ref(),
        Some(&Refused::StillPending { frames: 1 })
    );
    pending.abandon(0).expect("forgotten");
    netted.net.pend_no_more().expect("nothing is pending");
    assert!(netted.wire.heard().is_empty());
}
