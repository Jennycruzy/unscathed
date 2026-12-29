//! A name `fresh` makes is never made again by this worker: vmms started at
//! the same instant never share a socket, however its clock reads.

use super::*;

/// Names made at once on many threads, all at one instant of the clock (one
/// that does not move, as two reads of a coarse clock in the same
/// nanosecond see it), are all different.
#[test]
fn names_made_at_once_at_one_instant_are_all_different() {
    const THREADS: usize = 8;
    const EACH: usize = 1000;
    let instant = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let start = Arc::new(std::sync::Barrier::new(THREADS));
    let made: Vec<String> = (0..THREADS)
        .map(|_| {
            let start = Arc::clone(&start);
            std::thread::spawn(move || {
                start.wait();
                (0..EACH)
                    .map(|_| fresh_at("vmm", instant))
                    .collect::<Vec<_>>()
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .flat_map(|thread| thread.join().unwrap())
        .collect();
    let different: BTreeSet<&String> = made.iter().collect();
    assert_eq!(
        different.len(),
        THREADS * EACH,
        "no two vmms get the same name"
    );
}

/// A name made after the clock moved past the names made before stamps the
/// clock's own reading: the stamp is the time of its making, as an own
/// layer's name is read back (`own_of`).
#[test]
fn a_name_made_once_the_clock_moved_on_is_stamped_with_the_clock() {
    let later = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        + 3_600_000_000_000;
    assert_eq!(fresh_at("mch", later), format!("mch.{later:x}"));
    let layer = MemoryLayerName::from(fresh_at("mch", later + 1));
    assert_eq!(own_of(&layer), Some(("mch", later + 1)));
}

/// A take the vmm refuses because it holds a machine already, in the vmm's
/// own words and detail, is known as such, so that the start's failure
/// leaves that vmm, and the machine in it, as they are; any other refusal
/// is not.
#[test]
fn a_take_refused_by_a_vmm_that_holds_another_machine_is_known_as_such() {
    let occupied = virtax_program::failure(
        tonic::Code::FailedPrecondition,
        "this vmm already has a machine",
        OCCUPIED,
        &vmm::Occupied {},
    );
    let error = take_refused(occupied);
    assert!(error.is::<HoldsAnother>(), "{error:#}");
    assert_eq!(
        format!("{error:#}"),
        "the vmm refused to take the machine, as it holds another: this vmm already has a machine"
    );
    let other = take_refused(tonic::Status::failed_precondition(
        "this vmm has no machine",
    ));
    assert!(!other.is::<HoldsAnother>(), "{other:#}");
}
