use std::sync::Barrier;
use std::sync::atomic::AtomicUsize;

use super::*;

const SIZE: usize = 1 << 20;
const SECTOR: u64 = 512;

/// A disk in memory that says what was asked of it, and fails the writes it
/// is told to.
struct Store {
    bytes: Mutex<Vec<u8>>,
    done: Mutex<Vec<String>>,
    /// How many more changes it takes before it refuses one.
    takes: AtomicUsize,
}

impl Store {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            bytes: Mutex::new(vec![0; SIZE]),
            done: Mutex::default(),
            takes: AtomicUsize::new(usize::MAX),
        })
    }

    fn bytes(&self) -> Vec<u8> {
        locked(&self.bytes).clone()
    }

    fn done(&self) -> Vec<String> {
        std::mem::take(&mut locked(&self.done))
    }

    fn change(&self, what: &str, at: u64, len: u64, of: impl Fn(&mut [u8])) -> std::io::Result<()> {
        if self.takes.load(Ordering::SeqCst) == 0 {
            return Err(std::io::Error::other("the disk takes no more"));
        }
        self.takes.fetch_sub(1, Ordering::SeqCst);
        locked(&self.done).push(format!("{what} {at}+{len}"));
        let at = usize::try_from(at).unwrap();
        of(&mut locked(&self.bytes)[at..at + usize::try_from(len).unwrap()]);
        Ok(())
    }
}

impl Block for Store {
    type Error = std::io::Error;

    fn size(&self) -> u64 {
        SIZE as u64
    }

    fn read(&self, at: u64, into: &mut [u8]) -> std::io::Result<()> {
        locked(&self.done).push(format!("read {at}+{}", into.len()));
        let at = usize::try_from(at).unwrap();
        into.copy_from_slice(&locked(&self.bytes)[at..at + into.len()]);
        Ok(())
    }

    fn write(&self, at: u64, data: &[u8]) -> std::io::Result<()> {
        self.change("write", at, data.len() as u64, |bytes| {
            bytes.copy_from_slice(data)
        })
    }

    fn write_zeroes(&self, at: u64, len: u64) -> std::io::Result<()> {
        self.change("zeroes", at, len, |bytes| bytes.fill(0))
    }

    fn discard(&self, at: u64, len: u64) -> std::io::Result<()> {
        self.change("discard", at, len, |bytes| bytes.fill(0))
    }

    fn flush(&self) -> std::io::Result<()> {
        if self.takes.load(Ordering::SeqCst) == 0 {
            return Err(std::io::Error::other("the disk takes no more"));
        }
        locked(&self.done).push("flush".into());
        Ok(())
    }
}

fn over(store: &Arc<Store>) -> Pending<Store> {
    Pending::new(store.clone(), Arc::default(), u64::MAX)
}

/// One whose writes are kept, from step 0 on.
fn kept(store: &Arc<Store>) -> Pending<Store> {
    let pending = over(store);
    pending.keep(0).unwrap();
    pending.go().unwrap();
    pending
}

fn read(pending: &Pending<Store>, at: u64, len: usize) -> Vec<u8> {
    let mut bytes = vec![0xee; len];
    pending.read(at, &mut bytes).unwrap();
    bytes
}

/// Cuts `step` and lets the machine go on.
fn cut(pending: &Pending<Store>, step: u64) {
    pending.cut(step).unwrap();
    pending.go().unwrap();
}

/// The same numbers every run, none of them random.
struct Numbers(u64);

impl Numbers {
    fn next(&mut self, below: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % below
    }
}

#[test]
fn a_disk_whose_writes_are_not_kept_has_every_request_passed_through() {
    let store = Store::new();
    let pending = over(&store);
    pending.write(0, &[1; 512]).unwrap();
    pending.write_zeroes(512, 512).unwrap();
    pending.discard(1024, 512).unwrap();
    pending.flush().unwrap();
    assert_eq!(read(&pending, 0, 512), [1; 512]);
    assert_eq!(
        store.done(),
        [
            "write 0+512",
            "zeroes 512+512",
            "discard 1024+512",
            "flush",
            "read 0+512"
        ]
    );
    for refused in [
        pending.cut(1).map(drop),
        pending.commit(1),
        pending.abandon(0),
    ] {
        assert_eq!(refused, Err(Refused::NotKept));
    }
}

#[test]
fn a_kept_write_is_read_back_and_is_not_on_the_disk() {
    let store = Store::new();
    store.write(0, &[9; 2048]).unwrap();
    let pending = kept(&store);
    store.done();
    pending.write(512, &[1; 512]).unwrap();
    pending.flush().unwrap();
    assert!(store.done().is_empty(), "nothing is asked of the disk");
    assert_eq!(read(&pending, 512, 512), [1; 512]);
    assert!(
        store.done().is_empty(),
        "nor for a read of what is pending alone"
    );
    let whole = read(&pending, 0, 2048);
    assert_eq!(whole[..512], [9; 512], "the disk's before it");
    assert_eq!(whole[512..1024], [1; 512]);
    assert_eq!(whole[1024..], [9; 1024], "and after it");
    assert_eq!(store.bytes()[..2048], [9; 2048]);
    let stands = pending.stands();
    assert_eq!((stands.entries, stands.bytes), (1, 512 + OVERHEAD));
}

#[test]
fn writes_that_overlap_are_read_as_the_last_of_each_byte() {
    let store = Store::new();
    let pending = kept(&store);
    pending.write(0, &[1; 4096]).unwrap();
    pending.write(1024, &[2; 1024]).unwrap();
    pending.write(1536, &[3; 1024]).unwrap();
    let mut wanted = vec![1; 4096];
    wanted[1024..2048].fill(2);
    wanted[1536..2560].fill(3);
    assert_eq!(read(&pending, 0, 4096), wanted);
    assert_eq!(read(&pending, 1500, 100), wanted[1500..1600]);
    pending.write(0, &[4; 4096]).unwrap();
    assert_eq!(read(&pending, 0, 4096), [4; 4096], "one over all of them");
}

#[test]
fn zeroes_and_a_discard_are_kept_as_a_write_is() {
    let store = Store::new();
    store.write(0, &[9; 4096]).unwrap();
    let pending = kept(&store);
    store.done();
    pending.write(0, &[1; 1024]).unwrap();
    pending.write_zeroes(512, 1024).unwrap();
    pending.discard(2048, 512).unwrap();
    pending.write(2048, &[2; 256]).unwrap();
    let mut wanted = vec![9; 4096];
    wanted[..512].fill(1);
    wanted[512..1536].fill(0);
    wanted[2048..2560].fill(0);
    wanted[2048..2304].fill(2);
    assert_eq!(read(&pending, 0, 4096), wanted);
    assert_eq!(store.done(), ["read 0+4096"], "the disk changed not at all");
    cut(&pending, 1);
    pending.commit(1).unwrap();
    assert_eq!(store.bytes()[..4096], wanted);
    assert_eq!(
        store.done(),
        [
            "write 0+1024",
            "zeroes 512+1024",
            "zeroes 2048+512",
            "write 2048+256",
            "flush"
        ],
        "in the order they came, then a flush"
    );
}

#[test]
fn a_change_outside_the_disk_is_refused_as_it_is_made() {
    let pending = kept(&Store::new());
    let end = SIZE as u64;
    for refused in [
        pending.write(end - 512, &[1; 1024]),
        pending.write_zeroes(end, 512),
        pending.discard(u64::MAX, 512),
        pending.read(end - 256, &mut [0; 512]),
    ] {
        assert!(matches!(refused, Err(Unserved::Outside { .. })));
    }
    pending.write(end, &[]).unwrap();
    assert_eq!(pending.stands().entries, 0);
}

#[test]
fn a_commit_writes_its_step_and_leaves_what_came_after_the_cut() {
    let store = Store::new();
    let pending = kept(&store);
    pending.write(0, &[1; 512]).unwrap();
    cut(&pending, 1);
    pending.write(0, &[2; 256]).unwrap();
    pending.write(512, &[2; 512]).unwrap();
    cut(&pending, 2);
    pending.write(1024, &[3; 512]).unwrap();
    pending.commit(1).unwrap();
    assert_eq!(store.done(), ["write 0+512", "flush"]);
    let stands = pending.stands();
    assert_eq!((stands.committed, stands.cut, stands.entries), (1, 2, 3));
    let mut wanted = vec![2; 1536];
    wanted[256..512].fill(1);
    wanted[1024..].fill(3);
    assert_eq!(read(&pending, 0, 1536), wanted);
    assert_eq!(
        pending.commit(3),
        Err(Refused::NotCut { step: 3, cut: 2 }),
        "a step not cut is not whole"
    );
    pending.commit(2).unwrap();
    assert_eq!(store.bytes()[..1024], wanted[..1024]);
    assert_eq!(store.bytes()[1024..1536], [0; 512], "of no step yet");
}

#[test]
fn a_commit_asked_for_again_is_done_and_writes_nothing() {
    let store = Store::new();
    let pending = kept(&store);
    pending.write(0, &[1; 512]).unwrap();
    cut(&pending, 1);
    pending.write(0, &[2; 512]).unwrap();
    pending.commit(1).unwrap();
    store.done();
    pending.commit(1).unwrap();
    assert!(store.done().is_empty());
    assert_eq!(read(&pending, 0, 512), [2; 512]);
}

/// What a commit's failure leaves is a disk that has the first of the step's
/// writes, in order, and none of the rest; asked again it writes the rest.
#[test]
fn a_commit_the_disk_fails_goes_on_where_it_stood_and_cannot_be_abandoned() {
    let store = Store::new();
    let pending = kept(&store);
    for sector in 0..4 {
        pending.write(sector * SECTOR, &[1; 512]).unwrap();
    }
    cut(&pending, 1);
    store.takes.store(2, Ordering::SeqCst);
    let failed = pending.commit(1).unwrap_err();
    assert_eq!(
        failed.to_string(),
        "step 1 is not wholly written: the disk takes no more"
    );
    assert_eq!(store.done(), ["write 0+512", "write 512+512"]);
    assert_eq!(read(&pending, 0, 2048), [1; 2048]);
    assert_eq!(
        pending.abandon(0),
        Err(Refused::Written { after: 0, begun: 1 }),
        "part of the step is on the disk"
    );
    pending.abandon(1).unwrap();
    pending.go().unwrap();
    store.takes.store(usize::MAX, Ordering::SeqCst);
    store.done();
    pending.commit(1).unwrap();
    assert_eq!(store.done(), ["write 1024+512", "write 1536+512", "flush"]);
}

#[test]
fn an_abandoned_step_is_as_if_it_never_was() {
    let store = Store::new();
    let pending = kept(&store);
    pending.write(0, &[1; 1024]).unwrap();
    cut(&pending, 1);
    pending.write(512, &[2; 1024]).unwrap();
    cut(&pending, 2);
    pending.write_zeroes(0, 4096).unwrap();
    pending.abandon(1).unwrap();
    pending.go().unwrap();
    let mut wanted = vec![0; 2048];
    wanted[..1024].fill(1);
    assert_eq!(read(&pending, 0, 2048), wanted, "what lay under it is back");
    let stands = pending.stands();
    assert_eq!(
        (stands.cut, stands.entries, stands.bytes),
        (1, 1, 1024 + OVERHEAD)
    );
    // The machine goes through step 2 again, otherwise.
    pending.write(1024, &[4; 512]).unwrap();
    cut(&pending, 2);
    pending.commit(2).unwrap();
    wanted[1024..1536].fill(4);
    assert_eq!(store.bytes()[..2048], wanted);
    pending.write(0, &[5; 512]).unwrap();
    assert_eq!(
        pending.abandon(1),
        Err(Refused::Written { after: 1, begun: 2 })
    );
    pending.abandon(2).unwrap();
    pending.go().unwrap();
    assert_eq!(read(&pending, 0, 2048), wanted, "the disk's own again");
    assert_eq!(pending.stands().bytes, 0);
}

#[test]
fn a_step_is_cut_once_and_only_after_the_one_before() {
    let pending = kept(&Store::new());
    pending.write(0, &[1; 512]).unwrap();
    pending.cut(1).unwrap();
    pending.cut(1).unwrap();
    pending.go().unwrap();
    assert_eq!(
        pending.cut(1),
        Err(Refused::CutBefore { step: 1, cut: 1 }),
        "the machine ran on since"
    );
    assert_eq!(
        pending.stop_keeping(),
        Err(Refused::StillPending { entries: 1 })
    );
    pending.commit(1).unwrap();
    pending.stop_keeping().unwrap();
    pending.go().unwrap();
    assert_eq!(pending.commit(1), Err(Refused::NotKept));
}

/// The machine was answered its flush while the writes were kept: whether they
/// were made before that, or by a commit whose own flush failed, the disk is
/// flushed before a flush goes to it again.
#[test]
fn a_disk_is_flushed_before_its_writes_are_kept_no_longer() {
    let store = Store::new();
    let pending = over(&store);
    pending.write(0, &[1; 512]).unwrap();
    pending.keep(0).unwrap();
    pending.go().unwrap();
    pending.flush().unwrap();
    pending.stop_keeping().unwrap();
    assert_eq!(store.done(), ["write 0+512", "flush"]);

    pending.keep(4).unwrap();
    pending.go().unwrap();
    pending.write(0, &[2; 512]).unwrap();
    pending.flush().unwrap();
    cut(&pending, 5);
    store.takes.store(1, Ordering::SeqCst);
    for refused in [pending.commit(5), pending.stop_keeping()] {
        assert!(
            matches!(refused, Err(Refused::NotWritten { step: 5, .. })),
            "{refused:?}"
        );
    }
    assert_eq!(pending.stands().committed, 4);
    assert_eq!(pending.cut(6), Ok(Vec::new()), "the writes are still kept");
    store.takes.store(usize::MAX, Ordering::SeqCst);
    pending.stop_keeping().unwrap();
    assert_eq!(store.done(), ["write 0+512", "flush"]);
    assert_eq!(pending.stands().committed, 6);
}

/// An entry whose bytes changed in this process's memory is found by its sum
/// as it is committed: not even the good entries before it are written.
#[test]
fn a_pending_write_whose_sum_is_wrong_is_never_written_nor_any_of_its_step() {
    for bit in [Some(100), None] {
        let store = Store::new();
        let pending = kept(&store);
        for sector in 0..3 {
            pending.write(sector * SECTOR, &[1; 512]).unwrap();
        }
        {
            let mut entries = locked(&pending.entries);
            let entry = &entries.by_number[&2];
            let (mut at, mut bytes) = (entry.at, entry.bytes.clone().unwrap());
            match bit {
                Some(bit) => bytes[bit / 8] ^= 1 << (bit % 8),
                None => at += SECTOR,
            }
            let changed = Entry {
                at,
                len: entry.len,
                bytes: Some(bytes),
                sum: entry.sum,
            };
            entries.by_number.insert(2, Arc::new(changed));
        }
        cut(&pending, 1);
        cut(&pending, 2);
        for step in [1, 1, 2] {
            assert_eq!(
                pending.commit(step),
                Err(Refused::Damaged { step: 1, entry: 2 })
            );
        }
        assert!(store.done().is_empty(), "nothing reached the disk");
        pending.abandon(0).unwrap();
        pending.go().unwrap();
        pending.write(0, &[3; 512]).unwrap();
        cut(&pending, 1);
        pending.commit(1).unwrap();
        assert_eq!(store.done(), ["write 0+512", "flush"]);
    }
}

/// Eight threads write, zero and read one small disk as the machine's
/// requests do, while each step is committed as they work on the next: after
/// each commit the disk is, byte for byte, what the machine read as the step
/// was cut.
#[test]
fn a_disk_is_after_each_commit_what_was_read_at_its_cut_whatever_is_written_meanwhile() {
    const THREADS: u64 = 8;
    const STEPS: u64 = 40;
    const WRITES: u64 = 200;
    let store = Store::new();
    let pending = kept(&store);
    // All stand still twice a step: for the cut, and once it is made.
    let barrier = Barrier::new(usize::try_from(THREADS).unwrap() + 1);
    let mut otherwise = Vec::new();
    std::thread::scope(|scope| {
        for thread in 0..THREADS {
            let (pending, barrier) = (&pending, &barrier);
            scope.spawn(move || {
                let mut numbers = Numbers(thread);
                for step in 0..STEPS {
                    for write in 0..WRITES {
                        let at = numbers.next(120) * SECTOR;
                        let len = (1 + numbers.next(8)) * SECTOR;
                        let of = u8::try_from((thread * 31 + step * 7 + write) % 251).unwrap();
                        let bytes = vec![of; usize::try_from(len).unwrap()];
                        match numbers.next(8) {
                            0 => pending.write_zeroes(at, len).unwrap(),
                            1 => pending.discard(at, len).unwrap(),
                            2 => drop(read(pending, at, bytes.len())),
                            _ => pending.write(at, &bytes).unwrap(),
                        }
                    }
                    barrier.wait();
                    barrier.wait();
                }
            });
        }
        for step in 1..=STEPS {
            barrier.wait();
            pending.cut(step).unwrap();
            let wanted = read(&pending, 0, SIZE);
            pending.go().unwrap();
            barrier.wait();
            if pending.commit(step).is_err() || store.bytes() != wanted {
                otherwise.push(step);
            }
        }
    });
    assert!(
        otherwise.is_empty(),
        "steps after which the disk was otherwise: {otherwise:?}"
    );
    assert_eq!(pending.stands().committed, STEPS);
    assert_eq!(
        read(&pending, 0, SIZE),
        store.bytes(),
        "nothing is left to read over the disk"
    );
    assert_eq!(pending.stands().bytes, 0);
}

/// A read that began before a commit wrote and let go of an entry has that
/// entry's bytes, not the disk's of before it.
#[test]
fn a_read_never_finds_a_write_gone_as_its_step_is_committed() {
    let store = Store::new();
    let pending = kept(&store);
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let reading = scope.spawn(|| {
            let mut last = 0u64;
            while !done.load(Ordering::SeqCst) {
                let bytes = read(&pending, 0, 4096);
                let now = u64::from_le_bytes(bytes[..8].try_into().unwrap());
                assert!(now >= last, "{now} read after {last}");
                last = now;
            }
            last
        });
        for step in 1..=3000u64 {
            pending.write(0, &step.to_le_bytes()).unwrap();
            cut(&pending, step);
            pending.commit(step).unwrap();
        }
        done.store(true, Ordering::SeqCst);
        assert!(reading.join().unwrap() > 0);
    });
}
