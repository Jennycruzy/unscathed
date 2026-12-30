//! The rings of a disk whose writes are kept pending: when they are taken
//! from, and when they are not.

use std::time::Instant;

use super::super::pending::{Pending, Refused};
use super::super::taking::OVERHEAD;
use super::*;

const PATIENT: Duration = Duration::from_secs(5);

fn over<B: Block>(block: &Arc<B>, most: u64) -> Arc<Pending<B>> {
    Arc::new(Pending::new(block.clone(), Arc::default(), most))
}

/// Long enough for a ring that would be taken from to have been.
fn a_while() {
    std::thread::sleep(Duration::from_millis(200));
}

#[test]
fn a_cut_answers_where_each_ring_stands_and_nothing_is_taken_until_the_go() {
    let block = Arc::new(Recorded::default());
    let pending = over(&block, super::super::MOST);
    pending.keep(0).unwrap();
    let ring = ring(pending.clone(), watcher());
    ring.change(0, OUT, 8);
    ring.change(1, FLUSH, 0);
    ring.submit(2);
    a_while();
    assert_eq!(ring.answered(), 0, "nothing is taken before the first go");
    pending.go().unwrap();
    ring.until_answered(2, PATIENT);
    let stood = pending.cut(1).unwrap();
    assert_eq!(stood, [super::super::Stood { ring: 0, next: 2 }]);
    ring.change(2, OUT, 16);
    ring.submit(3);
    a_while();
    assert_eq!(ring.answered(), 2, "nothing is taken after the cut");
    assert_eq!(pending.cut(1).unwrap(), stood, "asked again");
    pending.commit(1).unwrap();
    assert_eq!(block.done(), ["write 4096", "flush"]);
    pending.go().unwrap();
    ring.until_answered(3, PATIENT);
    assert_eq!(ring.status(2), 0);
    assert_eq!(pending.stands().entries, 1);
    drop(ring.frontend);
    ring.serving.join().unwrap().unwrap();
}

/// At the most that is kept, the ring is left alone and no write waits on
/// one of the server's threads: a cut and a commit go through, and the
/// commit's room has the ring taken from again.
#[test]
fn at_the_most_a_disk_keeps_its_ring_is_left_alone_until_a_commit_and_no_write_waits() {
    let block = Arc::new(Recorded::default());
    let each = 4096 + OVERHEAD;
    let pending = over(&block, 2 * each);
    pending.keep(0).unwrap();
    pending.go().unwrap();
    let ring = ring(pending.clone(), watcher());
    for request in 0..5 {
        ring.change(request, OUT, u64::from(request) * 8);
    }
    ring.submit(5);
    ring.until_answered(2, PATIENT);
    a_while();
    let stands = pending.stands();
    assert_eq!(ring.answered(), 2, "the ring is left alone");
    assert_eq!((stands.entries, stands.bytes), (2, 2 * each));
    assert_eq!(stands.waits, 1, "and the wait is counted once");
    let began = Instant::now();
    assert_eq!(pending.cut(1).unwrap()[0].next, 2);
    pending.go().unwrap();
    assert!(
        began.elapsed() < Duration::from_secs(1),
        "a cut waits for no room"
    );
    a_while();
    assert_eq!(ring.answered(), 2, "still no room");
    pending.commit(1).unwrap();
    ring.until_answered(4, PATIENT);
    a_while();
    assert_eq!(ring.answered(), 4);
    pending.cut(2).unwrap();
    pending.go().unwrap();
    pending.commit(2).unwrap();
    ring.until_answered(5, PATIENT);
    // Those of a step were taken together, and several threads carry them out.
    let mut done = block.done();
    done[..2].sort();
    done[3..5].sort();
    assert_eq!(
        done,
        [
            "write 0",
            "write 4096",
            "flush",
            "write 12288",
            "write 8192",
            "flush"
        ]
    );
    drop(ring.frontend);
    ring.serving.join().unwrap().unwrap();
}

#[test]
fn a_ring_left_alone_for_want_of_room_stops_when_its_vmm_asks() {
    let pending = over(&Arc::new(Recorded::default()), 1);
    pending.keep(0).unwrap();
    pending.go().unwrap();
    let ring = ring(pending.clone(), watcher());
    ring.change(0, OUT, 0);
    ring.change(1, OUT, 8);
    ring.submit(2);
    ring.until_answered(1, PATIENT);
    a_while();
    let Ring {
        frontend, serving, ..
    } = ring;
    let (based, base) = channel();
    let stopping = std::thread::spawn(move || {
        let _ = based.send(frontend.get_vring_base(0));
        frontend
    });
    assert_eq!(base.recv_timeout(PATIENT).unwrap().unwrap(), 1);
    assert_eq!(
        pending.cut(1).unwrap(),
        [],
        "a stopped ring is none to wait for"
    );
    drop(stopping.join().unwrap());
    serving.join().unwrap().unwrap();
}

/// A request in flight as a step is given up is answered first, and is no
/// entry after: its write would be one the machine set back never made.
#[test]
fn what_was_taken_since_the_cut_is_answered_and_forgotten_as_the_step_is_given_up() {
    let block = Arc::new(Gated::default());
    let pending = over(&block, super::super::MOST);
    pending.keep(0).unwrap();
    pending.go().unwrap();
    let ring = ring(pending.clone(), watcher());
    ring.change(0, OUT, 0);
    ring.submit(1);
    ring.until_answered(1, PATIENT);
    pending.cut(1).unwrap();
    pending.go().unwrap();
    ring.change(1, OUT, 8);
    read_request(&ring.memory, 2, 800);
    ring.submit(3);
    ring.until_answered(2, PATIENT);
    let giving_up = std::thread::spawn({
        let pending = pending.clone();
        move || pending.abandon(1)
    });
    a_while();
    assert!(
        !giving_up.is_finished(),
        "it waits for the read the disk has not given back"
    );
    assert_eq!(pending.cut(2).map(drop), Err(Refused::UnderWay));
    block.open();
    giving_up.join().unwrap().unwrap();
    assert_eq!(ring.answered(), 3, "everything taken is answered");
    assert_eq!(pending.stands().entries, 1, "step 1's write alone is left");
    drop(ring.frontend);
    ring.serving.join().unwrap().unwrap();
}

/// Turned on under a machine that runs, what was taken before goes to the
/// disk and what is taken after is kept.
#[test]
fn writes_come_to_be_kept_only_once_those_taken_before_are_on_the_disk() {
    let block = Arc::new(Gated::default());
    let pending = over(&block, super::super::MOST);
    let ring = ring(pending.clone(), watcher());
    ring.change(0, OUT, 0);
    ring.submit(1);
    while block.started.load(Ordering::SeqCst) == 0 {
        std::thread::sleep(Duration::from_millis(1));
    }
    let keeping = std::thread::spawn({
        let pending = pending.clone();
        move || pending.keep(0)
    });
    a_while();
    assert!(!keeping.is_finished(), "a write is on its way to the disk");
    ring.change(1, OUT, 8);
    ring.submit(2);
    block.open();
    keeping.join().unwrap().unwrap();
    assert_eq!((ring.answered(), pending.stands().entries), (1, 0));
    pending.go().unwrap();
    ring.until_answered(2, PATIENT);
    assert_eq!(pending.stands().entries, 1);
    assert_eq!(block.started.load(Ordering::SeqCst), 1);
    drop(ring.frontend);
    ring.serving.join().unwrap().unwrap();
}

/// What is pending outlives the session it came in: the link goes, and a new
/// session of the volume reads it. Rings started before the go wait for it.
#[test]
fn what_is_pending_is_there_for_the_next_session_of_the_volume() {
    let block = Arc::new(Recorded::default());
    let pending = over(&block, super::super::MOST);
    pending.keep(0).unwrap();
    pending.go().unwrap();
    let first = ring(pending.clone(), watcher());
    first
        .memory
        .write_obj(0x1234_5678u32, GuestAddress(first.header(0) + 0x1000))
        .unwrap();
    first.change(0, OUT, 8);
    first.submit(1);
    first.until_answered(1, PATIENT);
    drop(first.frontend);
    first.serving.join().unwrap().unwrap();
    assert_eq!(pending.stands().entries, 1);
    let second = ring(pending.clone(), watcher());
    read_request(&second.memory, 0, 8);
    second.submit(1);
    second.until_answered(1, PATIENT);
    assert_eq!(
        second
            .memory
            .read_obj::<u32>(GuestAddress(second.header(0) + 0x1000))
            .unwrap(),
        0x1234_5678
    );
    assert!(block.done().is_empty(), "nothing went to the disk");
    drop(second.frontend);
    second.serving.join().unwrap().unwrap();
}

/// A disk in memory, for what everything around it costs.
struct Bytes4k(Vec<Mutex<[u8; 4096]>>);

impl Block for Bytes4k {
    type Error = std::io::Error;

    fn size(&self) -> u64 {
        self.0.len() as u64 * 4096
    }

    fn read(&self, at: u64, into: &mut [u8]) -> std::io::Result<()> {
        into.copy_from_slice(&self.0[usize::try_from(at / 4096).unwrap()].lock().unwrap()[..]);
        Ok(())
    }

    fn write(&self, at: u64, data: &[u8]) -> std::io::Result<()> {
        self.0[usize::try_from(at / 4096).unwrap()]
            .lock()
            .unwrap()
            .copy_from_slice(data);
        Ok(())
    }

    fn write_zeroes(&self, _: u64, _: u64) -> std::io::Result<()> {
        Ok(())
    }

    fn discard(&self, _: u64, _: u64) -> std::io::Result<()> {
        Ok(())
    }

    fn flush(&self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Requests a second through a ring kept `DEPTH` deep, half of them writes.
fn a_second<B: Block>(block: Arc<B>, requests: u32) -> f64 {
    const DEPTH: u16 = 4;
    let ring = ring(block, watcher());
    let offer = |at: u16| {
        let request = at % DEPTH;
        match request % 2 {
            0 => ring.change(request, OUT, u64::from(request) * 8),
            _ => read_request(&ring.memory, request, u64::from(request) * 8),
        }
        ring.memory
            .write_obj(
                request * 3,
                GuestAddress(AVAILABLE + 4 + u64::from(at % SIZE) * 2),
            )
            .unwrap();
        ring.memory
            .write_obj(at.wrapping_add(1), GuestAddress(AVAILABLE + 2))
            .unwrap();
    };
    let began = Instant::now();
    let (mut offered, mut answered) = (0u32, 0u32);
    while answered < requests {
        // The whole depth at once, then all of its answers: a request's
        // place is used again only once it is answered.
        for _ in 0..DEPTH {
            offer(u16::try_from(offered & 0xffff).unwrap());
            offered += 1;
        }
        ring.kick.write(1).unwrap();
        while ring.answered() != u16::try_from(offered & 0xffff).unwrap() {
            std::hint::spin_loop();
        }
        answered = offered;
    }
    let took = began.elapsed().as_secs_f64();
    drop(ring.frontend);
    ring.serving.join().unwrap().unwrap();
    f64::from(answered) / took
}

#[test]
#[ignore = "measures for about a minute: run alone, in a release build"]
fn what_a_disk_that_could_keep_its_writes_costs_while_it_does_not() {
    const REQUESTS: u32 = 200_000;
    const ROUNDS: usize = 15;
    let store = || {
        Arc::new(Bytes4k(
            (0..64).map(|_| Mutex::new([0; 4096])).collect::<Vec<_>>(),
        ))
    };
    let (mut alone, mut wrapped, mut keeping) = (Vec::new(), Vec::new(), Vec::new());
    for _ in 0..ROUNDS {
        alone.push(a_second(store(), REQUESTS));
        wrapped.push(a_second(over(&store(), super::super::MOST), REQUESTS));
        // Of some 120 MiB of writes, under the most that is kept.
        let kept = over(&store(), super::super::MOST);
        kept.keep(0).unwrap();
        kept.go().unwrap();
        keeping.push(a_second(kept, 60_000));
    }
    for (what, rates) in [
        ("the disk alone", &mut alone),
        ("through Pending, not keeping", &mut wrapped),
        ("through Pending, keeping", &mut keeping),
    ] {
        rates.sort_by(f64::total_cmp);
        println!(
            "virtax-try: {what}: requests a second, least {:.0}, median {:.0}, most {:.0}",
            rates[0],
            rates[ROUNDS / 2],
            rates[ROUNDS - 1]
        );
    }
}
