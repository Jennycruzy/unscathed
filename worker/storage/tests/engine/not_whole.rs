//! A live layer whose log does not read back whole is not opened: what the
//! pool or this worker's push marker holds goes on past where its log reads
//! back to. Every normal state near it opens as before.

use super::*;
use std::collections::BTreeMap;

const SIZE: u64 = 32 * MIB;
const SEGMENT: u64 = 4 * MIB;

fn v() -> VolumeName {
    VolumeName::from("v")
}

/// v-0 written on `node` across several segments, its checkpoints held so
/// that a replay reads its log from the start, pushed and stopped: the model
/// of it, and its log's places by ordinal.
fn written_on(place: &Place, node: &str, rounds: u64) -> (Model, BTreeMap<u32, u64>) {
    place.record.put("v", SIZE, &[], Some("v-0"), Some(node));
    let engine = place.worker(node);
    engine.hold_checkpoints(true);
    let disk = engine.warm(&v()).expect("warm");
    let mut model = Model::new(SIZE);
    for round in 0..rounds {
        model.write(&disk, (round % 8) * MIB, &pattern(round + 1, MIB as usize));
        disk.flush().expect("a flush");
    }
    settle(&engine);
    let places: BTreeMap<u32, u64> = engine
        .log_places(&LayerName::from("v-0"))
        .into_iter()
        .map(|(ordinal, _, at)| (ordinal, at))
        .collect();
    drop(disk);
    let _ = engine.stop();
    (model, places)
}

/// The first batch of the segment at `at` in the pool, as a pool that lost
/// it would read it: zeros where its descriptor was.
fn first_batch_lost(place: &Place, at: u64) {
    let pool = place.base();
    pool.write(at + 4096, &vec![0; 4096]).expect("zeroed");
    pool.flush().expect("flushed");
}

fn read_pool(place: &Place, at: u64, len: usize) -> Vec<u8> {
    let mut read = vec![0; len];
    place.base().read(at, &mut read).expect("read");
    read
}

fn told_behind_why(place: &Place) -> Option<String> {
    place.record.told().into_iter().find_map(|told| match told {
        Told::Behind { volume, why, .. } if volume == v() => why,
        _ => None,
    })
}

/// A batch of the log lost in the pool before batches after it: the layer
/// opened live on another worker from the pool is refused, told Behind
/// with why, and nothing of it is written over.
#[test]
fn a_live_layer_whose_log_has_a_hole_in_the_pool_is_refused_and_told() {
    let place = Place::small();
    let (_, places) = written_on(&place, "worker-0", 14);
    assert!(places.len() >= 3, "three segments at least: {places:?}");
    first_batch_lost(&place, places[&1]);
    let after = read_pool(&place, places[&2], SEGMENT as usize);
    place
        .record
        .put("v", SIZE, &[], Some("v-0"), Some("worker-1"));
    let other = place.worker("worker-1");
    other.asking_again_at_most(Duration::from_secs(1));
    let refused = other.warm(&v()).err().expect("not opened");
    assert!(
        refused.to_string().contains("does not read back whole"),
        "{refused}"
    );
    let why = told_behind_why(&place).expect("told Behind, with why");
    assert!(why.contains("segment 2"), "{why}");
    assert!(
        read_pool(&place, places[&2], SEGMENT as usize) == after,
        "nothing of the log after the hole is written over"
    );
    let _ = other.stop();
}

/// The last batches lost in the pool, and this worker's push marker past
/// what the pool still holds: refused, though no later segment says so.
#[test]
fn a_live_layer_pushed_past_what_the_pool_holds_is_refused() {
    let place = Place::small();
    let (_, places) = written_on(&place, "worker-0", 14);
    let last = *places.keys().next_back().expect("a last segment");
    first_batch_lost(&place, places[&last]);
    // This worker's copy cannot be opened as it is (its record gone), so
    // the layer is read from the pool, its push marker kept aside with it.
    let dir = place.dir.path().join("worker-0/layers/v-0");
    assert!(dir.join("pushed").exists(), "a push marker");
    std::fs::remove_file(dir.join("layer")).expect("the record gone");
    let again = place.worker("worker-0");
    again.asking_again_at_most(Duration::from_secs(1));
    let refused = again.warm(&v()).err().expect("not opened");
    assert!(
        refused.to_string().contains("pushed it through"),
        "{refused}"
    );
    let _ = again.stop();
}

/// A place the log took for its next segment, its header in the pool and
/// nothing after it (its first batch never landed): the layer opens as
/// before, on another worker.
#[test]
fn a_place_taken_ahead_with_its_header_alone_opens() {
    let place = Place::small();
    place
        .record
        .put("v", SIZE, &[], Some("v-0"), Some("worker-0"));
    let gated = Arc::new(WritesHeld::new(place.base()));
    gated.let_go();
    let engine = place.worker_on("worker-0", Arc::clone(&gated) as Arc<dyn PoolIo>);
    engine.hold_checkpoints(true);
    let disk = engine.warm(&v()).expect("warm");
    for round in 0..3 {
        disk.write(round * MIB, &pattern(round + 1, MIB as usize))
            .expect("a write");
    }
    disk.flush().expect("a flush");
    settle(&engine);
    let before = engine.log_places(&LayerName::from("v-0")).len();
    // Its headers pass, its batches are held: the next segment's place is
    // taken and its header written, and nothing more lands.
    gated.passes_headers_of.store(SEGMENT, Ordering::SeqCst);
    gated.hold();
    for round in 3..6 {
        disk.write(round * MIB, &pattern(round + 1, MIB as usize))
            .expect("a write");
    }
    disk.flush().expect("a flush");
    let until = Instant::now() + Duration::from_secs(20);
    while engine.log_places(&LayerName::from("v-0")).len() <= before {
        assert!(Instant::now() < until, "a place taken ahead");
        thread::sleep(Duration::from_millis(20));
    }
    gated.fail();
    drop(disk);
    let _ = engine.stop();
    place
        .record
        .put("v", SIZE, &[], Some("v-0"), Some("worker-1"));
    let other = place.worker("worker-1");
    other
        .warm(&v())
        .expect("a place with its header alone is no lost log");
    assert_eq!(told_behind_why(&place), None);
    let _ = other.stop();
}

/// A layer moved to another worker, written there, and moved back: this
/// worker's older copy and push marker are of a life the pool has gone past,
/// and the layer opens from the pool with every write.
#[test]
fn a_layer_moved_away_and_back_opens_with_every_write() {
    let place = Place::small();
    let (mut model, _) = written_on(&place, "worker-0", 6);
    place
        .record
        .put("v", SIZE, &[], Some("v-0"), Some("worker-1"));
    let other = place.worker("worker-1");
    let disk = other.warm(&v()).expect("warm on worker-1");
    for round in 0..6 {
        model.write(&disk, round * MIB, &pattern(round + 50, MIB as usize));
        disk.flush().expect("a flush");
    }
    settle(&other);
    drop(disk);
    let _ = other.stop();
    place
        .record
        .put("v", SIZE, &[], Some("v-0"), Some("worker-0"));
    let back = place.worker("worker-0");
    let disk = back.warm(&v()).expect("opened again where it was");
    model.check(&disk);
    assert_eq!(told_behind_why(&place), None);
    drop(disk);
    let _ = back.stop();
}

/// A layer whose log the pool holds whole, opened on another worker: as
/// before.
#[test]
fn a_whole_log_opens_on_another_worker() {
    let place = Place::small();
    let (model, _) = written_on(&place, "worker-0", 14);
    place
        .record
        .put("v", SIZE, &[], Some("v-0"), Some("worker-1"));
    let other = place.worker("worker-1");
    let disk = other.warm(&v()).expect("opened");
    model.check(&disk);
    assert_eq!(told_behind_why(&place), None);
    drop(disk);
    let _ = other.stop();
}

/// A copy on this worker torn at its end (a power loss took the last part's
/// batches) while the pool lost them too, and the push marker past both:
/// refused, and the copy's parts are as they were. Nothing past where it
/// reads back is set aside or cut before the refusal.
#[test]
fn a_local_copy_refused_keeps_its_parts_as_they_were() {
    let place = Place::small();
    let (_, places) = written_on(&place, "worker-0", 14);
    let last = *places.keys().next_back().expect("a last segment");
    first_batch_lost(&place, places[&last]);
    let dir = place.dir.path().join("worker-0/layers/v-0");
    let part = dir.join(last.to_string());
    // The part's batches lost to a power loss: its header block alone.
    std::fs::OpenOptions::new()
        .write(true)
        .open(&part)
        .expect("the last part")
        .set_len(4096)
        .expect("cut to its header");
    let before = std::fs::read(&part).expect("the part");
    let again = place.worker("worker-0");
    again.asking_again_at_most(Duration::from_secs(1));
    let refused = again.warm(&v()).err().expect("not opened");
    assert!(
        refused.to_string().contains("pushed it through"),
        "{refused}"
    );
    assert!(
        std::fs::read(&part).ok() == Some(before),
        "the last part is as it was: not set aside, not cut"
    );
    assert!(told_behind_why(&place).is_some(), "told Behind, with why");
    let _ = again.stop();
}

/// A pool that answers the reads of one range as zeros, the first time it
/// is read, as a bucket answering an object absent once does.
struct AbsentOnce {
    pool: Arc<dyn PoolIo>,
    at: u64,
    len: u64,
    answered: AtomicBool,
}

impl AbsentOnce {
    fn zeroed(&self, at: u64, len: usize) -> bool {
        at < self.at + self.len
            && self.at < at + len as u64
            && !self.answered.swap(true, Ordering::SeqCst)
    }
}

impl Through for AbsentOnce {
    fn inner(&self) -> &dyn PoolIo {
        &*self.pool
    }
    fn read(&self, at: u64, into: &mut [u8]) -> Result<(), PoolFailure> {
        if self.zeroed(at, into.len()) {
            into.fill(0);
            return Ok(());
        }
        self.pool.read(at, into)
    }
    fn read_then(&self, at: u64, len: usize, done: ReadDone) {
        if self.zeroed(at, len) {
            done(Ok(vec![0; len]));
            return;
        }
        self.pool.read_then(at, len, done);
    }
}

through!(AbsentOnce);

/// A batch the pool answers as zeros once (a bucket's object read absent
/// once), whole the next time: the open reads the log again before it
/// refuses, and the layer opens with every write.
#[test]
fn a_batch_read_absent_once_is_read_again_and_the_layer_opens() {
    let place = Place::small();
    let (model, places) = written_on(&place, "worker-0", 14);
    place
        .record
        .put("v", SIZE, &[], Some("v-0"), Some("worker-1"));
    let absent = Arc::new(AbsentOnce {
        pool: place.base(),
        at: places[&1] + 4096,
        len: 4096,
        answered: AtomicBool::new(false),
    });
    let other = place.worker_on("worker-1", Arc::clone(&absent) as Arc<dyn PoolIo>);
    other.asking_again_at_most(Duration::from_secs(5));
    let disk = other.warm(&v()).expect("opened, read again");
    assert!(
        absent.answered.load(Ordering::SeqCst),
        "the batch was read absent once"
    );
    model.check(&disk);
    assert_eq!(told_behind_why(&place), None, "nothing is told");
    drop(disk);
    let _ = other.stop();
}
