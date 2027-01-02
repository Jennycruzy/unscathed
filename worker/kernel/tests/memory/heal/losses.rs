//! What healing does about a page that is lost: a safe one is made again from
//! its group, wherever it lies and whoever comes upon it, and one above the
//! safe step is taken out.

use super::steps::{goes_back, has_what_was_written, on, step, stops, two, while_written};
use super::*;

/// A page of each layer [`over_layers`] makes, from the base up.
const FROM_BASE: u64 = 10;
const FROZEN_BEFORE: u64 = 21;
const KNOWN_OWN: u64 = 35;
const FROM_STEP: u64 = 44;

/// A region over a layer of a file and one frozen before healing, healing, with
/// a step safe on top of what was its own.
fn over_layers(control: &Opened, base: &Base, size: u64, name: &str) -> (Region, Mapping) {
    let (region, mapping) = mapped(control, size, std::slice::from_ref(&base.layer), name);
    mapping.write(FROZEN_BEFORE, 0x21);
    let region = freeze(control, &region);
    mapping.write(KNOWN_OWN, 0x22);
    built(&mapping.memory);
    mapping.write(FROM_STEP, 0x23);
    step(&mapping.memory);
    (region, mapping)
}

/// A safe page is lost from each layer it can lie in: a layer of a file, one
/// frozen before healing, the region's own from then, and a step of healing's.
/// Whoever comes upon it first, a read, a write, or the module's read call,
/// finds the very bytes it had; the frame is out of use, and the parity right.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_lost_safe_page_is_rebuilt_with_its_very_bytes_before_it_is_read_again() {
    test_hooks();
    const REGION: u64 = 64;
    let control = crate::common::open().unwrap();
    let base = Base::imported(&control, "heal-rebuilt", REGION);
    let name = format!("heal-rebuilt-{}", std::process::id());
    let (region, mapping) = over_layers(&control, &base, REGION, &name);
    let expected = bytes_of(&control, &region, REGION);
    for index in 0..REGION {
        let _ = mapping.frame(index);
    }
    let retired = mapping.memory.heal_counts().unwrap().retired_frames;
    let mut lost = 0;
    for index in [FROM_BASE, FROZEN_BEFORE, KNOWN_OWN, FROM_STEP] {
        let page = &expected[(index * PAGE) as usize..][..PAGE as usize];
        hit(&name, "safe", index);
        assert_eq!(touch(&mapping, index, None), Ok(page[100]), "a read");
        assert_ne!(mapping.frame(index), frame_hit(), "another frame");
        assert!(mapping.page(index) == page, "page {index}, read");
        hit(&name, "safe", index);
        assert!(
            read_out_of(&control, &region, index).as_deref() == Ok(page),
            "page {index}, by the read call"
        );
        lost += 2;
        let counts = mapping.memory.heal_counts().unwrap();
        assert_eq!((counts.hits_found, counts.rebuilt), (lost, lost));
        assert_eq!(counts.retired_frames, retired + lost);
        assert_eq!(
            (counts.last_bad_frame, counts.last_bad_index),
            (frame_hit(), index)
        );
        assert_eq!((counts.silent, counts.stopped), (0, 0));
        assert_eq!(wrong_group(&name), None);
    }
    sees(&control, &region, &mapping, &expected, "all rebuilt");
    healed(mapping.memory.heal_off());
    sees(&control, &region, &mapping, &expected, "healing off");
    let frozen = frozen_layer(&region);
    removed(&control, vec![(region, mapping)]);
    forgotten(&control, [&frozen]);
    base.forgotten(&control);
}

/// A write to a page whose copy below is lost: the page is made again, and
/// then copied, so that the write is on the bytes that were there.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_copy_up_from_a_lost_page_heals_it_and_then_copies() {
    test_hooks();
    const REGION: u64 = 64;
    let control = crate::common::open().unwrap();
    let base = Base::imported(&control, "heal-copied", REGION);
    let name = format!("heal-copied-{}", std::process::id());
    let (region, mapping) = over_layers(&control, &base, REGION, &name);
    for index in [FROM_BASE, FROZEN_BEFORE, KNOWN_OWN, FROM_STEP] {
        let _ = mapping.frame(index);
        hit(&name, "safe", index);
        assert_eq!(touch(&mapping, index, Some(0x60)), Ok(0x60));
        assert_eq!(mapping.page(index), stamped(index, 0x60), "page {index}");
    }
    assert_eq!(mapping.memory.heal_counts().unwrap().rebuilt, 4);
    assert_eq!(wrong_group(&name), None, "of the safe step");
    step(&mapping.memory);
    assert_eq!(wrong_group(&name), None, "of the writes after it");
    let frozen = frozen_layer(&region);
    removed(&control, vec![(region, mapping)]);
    forgotten(&control, [&frozen]);
    base.forgotten(&control);
}

/// Two machines lie over one layer, and one of them heals. A page of that
/// layer is lost, and one changes unseen, while both have it mapped: once the
/// one that heals has made it again, both read the bytes it had, and neither
/// has the lost frame mapped any more.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_lost_safe_page_under_a_shared_layer_is_rebuilt_for_every_region_over_it() {
    test_hooks();
    const REGION: u64 = 64;
    let run = std::process::id();
    let control = crate::common::open().unwrap();
    let base = Base::imported(&control, "heal-shared", REGION);
    let over = std::slice::from_ref(&base.layer);
    let name = format!("heal-shared-{run}");
    let (region, mapping) = mapped(&control, REGION, over, &name);
    let (other, other_mapping) = mapped(&control, REGION, over, &format!("heal-sharing-{run}"));
    built(&mapping.memory);
    step(&mapping.memory);
    for index in [FROM_BASE, FROZEN_BEFORE] {
        assert_eq!(mapping.frame(index), other_mapping.frame(index));
    }
    hit(&name, "safe", FROM_BASE);
    assert_eq!(
        touch(&mapping, FROM_BASE, None),
        Ok(base_page(FROM_BASE)[100])
    );
    assert_eq!(other_mapping.page(FROM_BASE), base_page(FROM_BASE));
    change(&name, "safe", FROZEN_BEFORE);
    let changed = frame_hit();
    assert_eq!(other_mapping.frame(FROZEN_BEFORE), changed, "mapped still");
    // The step that writes it anew has it read, and found to be changed.
    mapping.write(FROZEN_BEFORE, 0x61);
    step(&mapping.memory);
    assert_eq!(mapping.memory.heal_counts().unwrap().silent, 1);
    assert_ne!(other_mapping.frame(FROZEN_BEFORE), changed);
    assert_eq!(other_mapping.page(FROZEN_BEFORE), base_page(FROZEN_BEFORE));
    assert_eq!(wrong_group(&name), None);
    removed(&control, vec![(region, mapping), (other, other_mapping)]);
    base.forgotten(&control);
}

/// A page of the open step is lost: nothing has its bytes. Every call for a
/// step says that the memory must go back, the read call fails, and the
/// machine sees the page of the safe step.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_page_lost_from_the_open_step_is_taken_out_and_the_memory_must_go_back() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-open-{}", std::process::id());
    let (region, mapping) = on(&control, 64, &name);
    let healing = &mapping.memory;
    let retired = healing.heal_counts().unwrap().retired_frames;
    mapping.write(7, 0x62);
    hit(&name, "own", 7);
    assert_eq!(read_out_of(&control, &region, 7), Err(EHWPOISON));
    assert_eq!(read_out_of(&control, &region, 8), Err(EHWPOISON));
    assert_eq!(touch(&mapping, 7, None), Ok(7), "the safe step's page");
    let counts = healing.heal_counts().unwrap();
    assert_eq!((counts.hits_found, counts.rebuilt), (1, 0));
    assert_eq!(counts.retired_frames, retired + 1);
    assert_eq!(counts.state, HealState::On);
    goes_back(healing.heal_step());
    goes_back(healing.heal_off());
    // A safe page is made again all the same.
    hit(&name, "safe", 8);
    assert_eq!(touch(&mapping, 8, None), Ok(9));
    assert_eq!(healing.heal_counts().unwrap().rebuilt, 1);
    assert_eq!(wrong_group(&name), None);
    removed(&control, vec![(region, mapping)]);
}

/// Two pages of one group are lost at once: neither can be made from the
/// other. The touch is answered with a bus error, every call says that healing
/// has stopped, and the counts say for what; a page of another group reads as
/// it was, and healing can be turned off.
#[test]
#[ignore = "needs root and the host module loaded"]
fn two_pages_of_one_group_lost_at_once_stop_the_machine_and_say_which() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-two-lost-{}", std::process::id());
    let (region, mapping) = on(&control, 64, &name);
    let healing = &mapping.memory;
    hit(&name, "safe", 3);
    hit(&name, "safe", 11);
    assert_eq!(touch(&mapping, 11, None), LOST);
    stops(healing, healing.heal_step(), HealStop::TwoOfAGroup);
    stops(healing, healing.heal_safe(1), HealStop::TwoOfAGroup);
    stops(healing, healing.heal_now(), HealStop::TwoOfAGroup);
    let counts = healing.heal_counts().unwrap();
    assert_eq!((counts.hits_found, counts.rebuilt), (2, 0));
    assert_eq!(counts.last_bad_index, 11, "the page asked for");
    assert_eq!(counts.before_on, 0);
    assert_eq!(touch(&mapping, 3, None), LOST);
    assert_eq!(touch(&mapping, 4, None), Ok(5), "of another group");
    assert_eq!(healing.heal_counts().unwrap().hits_found, 2);
    healed(healing.heal_off());
    assert_eq!(touch(&mapping, 3, None), LOST);
    removed(&control, vec![(region, mapping)]);
}

/// A page and the parity of its group are lost at once, and healing stops for
/// that.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_page_and_its_groups_parity_lost_at_once_stop_the_machine() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-with-parity-{}", std::process::id());
    let (region, mapping) = on(&control, 64, &name);
    let healing = &mapping.memory;
    hit(&name, "parity", 3);
    hit(&name, "safe", 11);
    assert_eq!(touch(&mapping, 11, None), LOST);
    stops(healing, healing.heal_step(), HealStop::PageAndParity);
    assert_eq!(healing.heal_counts().unwrap().hits_found, 2);
    removed(&control, vec![(region, mapping)]);
}

/// The page of zeros is every machine's, and there is no other to put in its
/// place.
#[test]
#[ignore = "needs root and the host module loaded"]
fn the_page_of_zeros_lost_stops_the_machine() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-zero-{}", std::process::id());
    let (region, mapping) = mapped(&control, 64, &[], &name);
    built(&mapping.memory);
    step(&mapping.memory);
    let lost = Set::on("heal_zero_lost");
    let touched = touch(&mapping, 5, None);
    drop(lost);
    assert_eq!(touched, LOST);
    stops(
        &mapping.memory,
        mapping.memory.heal_step(),
        HealStop::ZeroPage,
    );
    removed(&control, vec![(region, mapping)]);
}

/// While a page is made again from its group, another of the group is lost.
/// The first is made already, of bytes that were right; and the other is made
/// from it.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_page_lost_once_another_of_its_group_is_made_again_is_made_again_after_it() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-next-lost-{}", std::process::id());
    let (region, mapping) = on(&control, 64, &name);
    hit(&name, "safe", 3);
    let held = Hold::next("hold_heal_rebuilt");
    std::thread::scope(|scope| {
        let address = mapping.address();
        let first = scope.spawn(move || address.read(3));
        held.reached();
        hit(&name, "safe", 11);
        drop(held);
        assert_eq!(first.join().expect("the read ends"), 0);
    });
    assert_eq!(mapping.page(3)[100], 3);
    assert_eq!(touch(&mapping, 11, None), Ok(11));
    let counts = mapping.memory.heal_counts().unwrap();
    assert_eq!((counts.rebuilt, counts.stopped), (2, 0));
    assert_eq!(wrong_group(&name), None);
    removed(&control, vec![(region, mapping)]);
}

/// Two come upon one lost page: both make it again, one of the two is put in
/// its place, and the other is given up.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_lost_page_that_two_come_upon_is_replaced_once() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-both-came-{}", std::process::id());
    let (region, mapping) = on(&control, 64, &name);
    let retired = mapping.memory.heal_counts().unwrap().retired_frames;
    hit(&name, "safe", 3);
    let held = Hold::next("hold_heal_rebuilt");
    std::thread::scope(|scope| {
        let address = mapping.address();
        let first = scope.spawn(move || address.read(3));
        held.reached();
        assert_eq!(read_out_of(&control, &region, 3).unwrap()[100], 3);
        let counts = mapping.memory.heal_counts().unwrap();
        assert_eq!(counts.rebuilt, 1, "by the one that was not held");
        drop(held);
        first.join().expect("the read ends");
    });
    assert_eq!(mapping.page(3)[100], 3);
    let counts = mapping.memory.heal_counts().unwrap();
    assert_eq!((counts.rebuilt, counts.hits_found), (1, 1));
    assert_eq!(counts.retired_frames, retired + 1);
    assert_eq!(wrong_group(&name), None);
    removed(&control, vec![(region, mapping)]);
}

/// Which of `frames` the pages of a new region are of: the kernel gives the
/// module frames that were the module's before it gives it any other.
fn given_out(control: &Opened, frames: &[u64]) -> Vec<bool> {
    const REGION: u64 = 32 * MIB / PAGE;
    let name = format!("heal-after-{}", std::process::id());
    let (region, mapping) = mapped(control, REGION, &[], &name);
    let new: std::collections::HashSet<u64> = (0..REGION)
        .map(|index| {
            mapping.write(index, 1);
            mapping.frame(index)
        })
        .collect();
    removed(control, vec![(region, mapping)]);
    frames.iter().map(|frame| new.contains(frame)).collect()
}

/// The frame of a lost page stays out of use once the region is gone, whether
/// the kernel has marked it or its bytes were only found to be wrong; so does
/// that of a parity page, and of one of the open step.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_bad_frame_is_never_given_out_again() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-out-of-use-{}", std::process::id());
    let (region, mapping) = on(&control, 64, &name);
    let mut frames = Vec::new();
    for index in [5, 6, 7] {
        mapping.write(index, 0x63);
    }
    change(&name, "safe", 5);
    frames.push(frame_hit());
    change(&name, "parity", 6);
    frames.push(frame_hit());
    step(&mapping.memory);
    mapping.write(7, 0x64);
    hit(&name, "safe", 20);
    frames.push(frame_hit());
    assert_eq!(touch(&mapping, 20, None), Ok(21));
    hit(&name, "own", 7);
    frames.push(frame_hit());
    assert_eq!(touch(&mapping, 7, None), Ok(0x63), "the safe step's page");
    let whole: Vec<u64> = (30..40).map(|index| mapping.frame(index)).collect();
    removed(&control, vec![(region, mapping)]);
    assert_eq!(
        given_out(&control, &frames),
        [false; 4],
        "changed, its parity, marked, of the open step"
    );
    assert!(
        given_out(&control, &whole).contains(&true),
        "one that was not lost is given out again"
    );
}

/// A layer that a region heals over is written out, and read from the storage
/// device, with a page of it lost: the page is made again first. One that the
/// region does not see, for a page over it, it cannot make again.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_lost_page_of_a_layer_a_region_heals_over_is_rebuilt_before_the_layer_is_given_out() {
    test_hooks();
    const REGION: u64 = 64;
    let run = std::process::id();
    let control = crate::common::open().unwrap();
    let storage = Storage::open().unwrap();
    let name = format!("heal-given-out-{run}");
    let (region, mapping) = mapped(&control, REGION, &[], &name);
    for index in 0..REGION {
        mapping.write(index, index as u8 | 1);
    }
    let region = freeze(&control, &region);
    let frozen = frozen_layer(&region);
    mapping.write(9, 0x65);
    let path = crate::common::try_directory().join(format!("virtax-heal-given-out-{run}"));
    let to = HostFile::from(path.clone());
    control.export(&frozen, &to).unwrap().unwrap();
    let whole = std::fs::read(&path).unwrap();
    built(&mapping.memory);
    step(&mapping.memory);
    for index in [0, 17, 63] {
        hit(&name, "safe", index);
    }
    control.export(&frozen, &to).unwrap().unwrap();
    assert!(std::fs::read(&path).unwrap() == whole, "the very same file");
    assert_eq!(mapping.memory.heal_counts().unwrap().rebuilt, 3);
    let outgoing = storage.outgoing(&frozen).unwrap().unwrap();
    hit(&name, "safe", 40);
    let mut page = vec![0; PAGE as usize];
    outgoing.read(40 * PAGE, &mut page).unwrap();
    assert_eq!(page[100], 41);
    assert_eq!(mapping.memory.heal_counts().unwrap().rebuilt, 4);
    healed(mapping.memory.heal_off());
    hit(&name, "below", 9);
    built(&mapping.memory);
    step(&mapping.memory);
    match control.export(&frozen, &to) {
        Err(virtax_host_module::Error::Host(error)) => {
            assert_eq!(error.raw_os_error(), Some(EHWPOISON));
        }
        other => panic!("the export of a layer with a lost page answered {other:?}"),
    }
    let read = outgoing.read(9 * PAGE, &mut page);
    assert_eq!(read.unwrap_err().raw_os_error(), Some(libc::ENODATA));
    assert_eq!(touch(&mapping, 9, None), Ok(0x65), "what the machine sees");
    assert_eq!(wrong_group(&name), None);
    std::fs::remove_file(&path).unwrap();
    drop(outgoing);
    removed(&control, vec![(region, mapping)]);
    forgotten(&control, [&frozen]);
}

/// One read call of the whole region comes upon lost pages between runs of
/// zeros: it gives every byte, and names every run once.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_read_that_heals_on_its_way_gives_every_byte_and_every_run_of_zeros_once() {
    test_hooks();
    const REGION: u64 = 256;
    let control = crate::common::open().unwrap();
    let name = format!("heal-read-on-{}", std::process::id());
    let (region, mapping) = mapped(&control, REGION, &[], &name);
    let written: Vec<u64> = (0..REGION).filter(|index| index % 8 > 2).collect();
    for &index in &written {
        mapping.write(index, index as u8 | 1);
    }
    built(&mapping.memory);
    step(&mapping.memory);
    let asked = Pages {
        from: Bytes(0),
        size: Bytes(REGION * PAGE),
    };
    let read = || {
        let mut all = vec![0; (REGION * PAGE) as usize];
        let zeros = control.read(&region.name, asked, &mut all).unwrap();
        (pages(&zeros.unwrap()), all)
    };
    let before = read();
    assert_eq!(before.0.len(), 32);
    // Each of another group of 32, one the first page of a run, one the last.
    let lost = [3, 46, 47, 109, 255];
    for index in lost {
        hit(&name, "safe", index);
    }
    let after = read();
    assert_eq!(after.0, before.0, "the runs of zeros");
    assert!(after.1 == before.1, "the bytes");
    assert_eq!(
        mapping.memory.heal_counts().unwrap().rebuilt,
        lost.len() as u64
    );
    removed(&control, vec![(region, mapping)]);
}

/// An eventfd that a read of it empties, and a read of an empty one ends at once.
fn eventfd() -> std::fs::File {
    // SAFETY: the call takes no pointer.
    let made = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
    assert!(made >= 0, "{}", std::io::Error::last_os_error());
    // SAFETY: the descriptor was just made, and nothing else owns it.
    std::fs::File::from(unsafe { OwnedFd::from_raw_fd(made) })
}

/// Whether the eventfd was signalled since last asked.
fn signalled(wake: &mut std::fs::File) -> bool {
    match wake.read(&mut [0; 8]) {
        Ok(read) => {
            assert_eq!(read, 8);
            true
        }
        Err(error) => {
            assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
            false
        }
    }
}

/// What a call of `heal_now` that found something says it did: how many lost
/// frames it found, pages it rebuilt, parity pages it made, and frames that
/// are not the memory's.
fn now(memory: &Memory) -> (u32, u32, u32, u32) {
    let done = healed(memory.heal_now());
    (done.found, done.rebuilt, done.parity_made, done.not_ours)
}

/// Pages of every layer are lost, that nothing touches: the caller is told by
/// its eventfd, and one call makes them all again. Another finds nothing more.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_call_to_heal_rebuilds_every_page_the_kernel_said_is_lost() {
    test_hooks();
    const REGION: u64 = 64;
    let control = crate::common::open().unwrap();
    let base = Base::imported(&control, "heal-told", REGION);
    let name = format!("heal-told-{}", std::process::id());
    let over = std::slice::from_ref(&base.layer);
    let (region, mapping) = mapped(&control, REGION, over, &name);
    mapping.write(KNOWN_OWN, 0x71);
    let mut wake = eventfd();
    healed(mapping.memory.heal_on(Some(wake.as_fd())));
    healed(mapping.memory.heal_build());
    mapping.write(FROM_STEP, 0x72);
    step(&mapping.memory);
    let expected = bytes_of(&control, &region, REGION);
    let _ = mapping.frame(FROM_BASE);
    assert!(!signalled(&mut wake), "nothing is lost yet");
    for index in [FROM_BASE, KNOWN_OWN, FROM_STEP] {
        hit(&name, "safe", index);
        assert!(signalled(&mut wake), "page {index}");
    }
    assert_eq!(now(&mapping.memory), (3, 3, 0, 0));
    let counts = mapping.memory.heal_counts().unwrap();
    assert_eq!((counts.hits_found, counts.rebuilt), (3, 3));
    assert_eq!(now(&mapping.memory), (0, 0, 0, 0));
    assert_eq!(wrong_group(&name), None);
    sees(&control, &region, &mapping, &expected, "all rebuilt");
    removed(&control, vec![(region, mapping)]);
    base.forgotten(&control);
}

/// A parity page is lost, and is made again with the bytes it had; the group's
/// pages can be made from it again.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_lost_parity_page_is_made_again_from_its_group() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-parity-{}", std::process::id());
    let (region, mapping) = on(&control, 64, &name);
    hit(&name, "parity", 3);
    assert_eq!(wrong_group(&name), Some(3));
    assert_eq!(now(&mapping.memory), (1, 0, 1, 0));
    assert_eq!(wrong_group(&name), None);
    let counts = mapping.memory.heal_counts().unwrap();
    assert_eq!((counts.parity_made, counts.parity_pages), (1, 8));
    assert_eq!(
        (counts.last_bad_frame, counts.last_bad_index),
        (frame_hit(), 3)
    );
    hit(&name, "safe", 11);
    assert_eq!(touch(&mapping, 11, None), Ok(11));
    removed(&control, vec![(region, mapping)]);
}

/// A page of the parity being made for the frozen step is lost: once while
/// other groups are still to come, and once when all are done. Its group is
/// gone through again before the step becomes safe.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_new_parity_page_lost_before_the_switch_is_built_again() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-new-parity-{}", std::process::id());
    let (region, mapping) = on(&control, 64, &name);
    let healing = &mapping.memory;
    for (round, at) in [(1, "hold_heal_safe_read"), (2, "hold_heal_switch")] {
        for index in [1, 2, 10] {
            mapping.write(index, 0x72 + round);
        }
        let frozen = healed(healing.heal_step()).step;
        let held = Hold::next(at);
        std::thread::scope(|scope| {
            let making = scope.spawn(|| healing.heal_safe(frozen));
            held.reached();
            hit(&name, "next_parity", 1);
            let answer = healing.heal_now();
            drop(held);
            let done = healed(answer);
            assert_eq!((done.found, done.parity_made), (1, 1), "at {at}");
            let safe = healed(making.join().expect("the call ends"));
            assert_eq!((safe.step, safe.pages), (frozen, 4), "page 1 twice");
        });
        assert_eq!(wrong_group(&name), None, "at {at}");
        let counts = healing.heal_counts().unwrap();
        assert_eq!(counts.parity_made, u64::from(round), "at {at}");
    }
    removed(&control, vec![(region, mapping)]);
}

/// A call that finds a page above the safe step lost says at once that the
/// memory must go back, as the next does, and leaves what else is lost until it
/// has: a page of the open step, gone with that, and a safe one, made again.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_call_to_heal_takes_out_what_is_lost_above_the_safe_step() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-now-back-{}", std::process::id());
    let (region, mapping) = on(&control, 64, &name);
    mapping.write(7, 0x75);
    mapping.write(8, 0x75);
    healed(mapping.memory.heal_step());
    mapping.write(8, 0x76);
    hit(&name, "frozen", 7);
    hit(&name, "own", 8);
    hit(&name, "safe", 20);
    let healing = &mapping.memory;
    assert_eq!(goes_back(healing.heal_now()).found, 1);
    assert_eq!(goes_back(healing.heal_now()).found, 0);
    assert_eq!(healing.heal_counts().unwrap().rebuilt, 0, "not before");
    let safe = healing.heal_counts().unwrap().safe_step;
    healed(healing.heal_back(safe));
    assert_eq!(healed(healing.heal_now()).rebuilt, 1);
    for index in [7, 8, 20] {
        assert_eq!(mapping.page(index)[100], index as u8 | 1, "the safe step's");
    }
    let counts = healing.heal_counts().unwrap();
    assert_eq!((counts.hits_found, counts.rebuilt), (3, 1));
    assert_eq!(wrong_group(&name), None);
    removed(&control, vec![(region, mapping)]);
}

/// Two pages of one group, and the page of zeros: the call that finds them
/// lost says that healing has stopped.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_call_to_heal_what_cannot_be_healed_says_that_healing_has_stopped() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-now-stops-{}", std::process::id());
    let (region, mapping) = on(&control, 64, &name);
    let healing = &mapping.memory;
    hit(&name, "safe", 7);
    hit(&name, "safe", 15);
    stops(healing, healing.heal_now(), HealStop::TwoOfAGroup);
    assert_eq!(healing.heal_now().unwrap().unwrap().found, 2);
    healed(healing.heal_off());
    removed(&control, vec![(region, mapping)]);
    let (region, mapping) = on(&control, 64, &name);
    let healing = &mapping.memory;
    let lost = Set::on("heal_zero_lost");
    let answer = healing.heal_now();
    drop(lost);
    stops(healing, answer, HealStop::ZeroPage);
    removed(&control, vec![(region, mapping)]);
}

/// More frames are said to be lost than are kept: every page is looked at
/// instead, and all are found, those of parity among them.
#[test]
#[ignore = "needs root and the host module loaded"]
fn more_lost_frames_than_are_kept_are_found_by_a_look_at_every_page() {
    test_hooks();
    // 2048 groups, more than are looked at at once in pages.
    const REGION: u64 = 16384;
    let control = crate::common::open().unwrap();
    let name = format!("heal-many-{}", std::process::id());
    let (region, mapping) = on(&control, REGION, &name);
    let expected = bytes_of(&control, &region, REGION);
    // Each of another group, and of all parts of the region.
    let lost: Vec<u64> = (0..100).map(|at| at * 163 + 1).collect();
    for &index in &lost {
        hit(&name, "safe", index);
    }
    for group in [0, 2047] {
        hit(&name, "parity", group);
    }
    assert_eq!(now(&mapping.memory), (102, 100, 2, 0));
    let counts = mapping.memory.heal_counts().unwrap();
    assert!(counts.walk_us_last > 0, "the look took some time");
    assert_eq!(wrong_group(&name), None);
    sees(&control, &region, &mapping, &expected, "all rebuilt");
    removed(&control, vec![(region, mapping)]);
}

/// A page lost under a newer one is seen by nobody: that of a step of
/// healing's is taken out, and that of a layer other regions may lie on is left
/// for them, and counted once. The second was lost before healing was turned
/// on, so that no frame was said to be: a look at every page finds it.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_page_lost_under_a_newer_one_is_out_of_use_and_stops_nothing() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-hidden-{}", std::process::id());
    let (region, mapping) = mapped(&control, 64, &[], &name);
    for index in 0..64 {
        mapping.write(index, index as u8 | 1);
    }
    let region = freeze(&control, &region);
    let frozen = frozen_layer(&region);
    mapping.write(9, 0x77);
    hit(&name, "below", 9);
    built(&mapping.memory);
    step(&mapping.memory);
    let healing = &mapping.memory;
    assert_eq!(now(healing), (1, 0, 0, 0));
    assert_eq!(now(healing), (0, 0, 0, 0), "counted once");
    assert_eq!(healing.heal_counts().unwrap().state, HealState::On);
    let retired = healing.heal_counts().unwrap().retired_frames;
    // The safe page is lost as a newer one becomes the safe one.
    mapping.write(20, 0x78);
    step(healing);
    mapping.write(20, 0x79);
    let second = healed(healing.heal_step()).step;
    let held = Hold::next("hold_heal_switch");
    std::thread::scope(|scope| {
        let making = scope.spawn(|| healing.heal_safe(second));
        held.reached();
        hit(&name, "safe", 20);
        drop(held);
        healed(making.join().expect("the call ends"));
    });
    assert_eq!(now(healing), (1, 0, 0, 0));
    assert_eq!(healing.heal_counts().unwrap().retired_frames, retired + 1);
    assert_eq!(wrong_group(&name), None);
    assert_eq!(mapping.page(9)[100], 0x77);
    assert_eq!(mapping.page(20)[100], 0x79);
    healed(healing.heal_off());
    assert_eq!(mapping.page(20)[100], 0x79);
    removed(&control, vec![(region, mapping)]);
    forgotten(&control, [&frozen]);
}

/// A page of a region that does not heal is lost: a memory that heals is told
/// of the frame, finds it is not its own, says so and touches nothing.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_marked_frame_that_is_not_ours_is_left_alone() {
    test_hooks();
    let run = std::process::id();
    let control = crate::common::open().unwrap();
    let name = format!("heal-ours-{run}");
    let (region, mapping) = on(&control, 64, &name);
    let beside = format!("heal-not-ours-{run}");
    let (other, other_mapping) = mapped(&control, 64, &[], &beside);
    other_mapping.write(5, 0x7a);
    hit(&beside, "own", 5);
    assert_eq!(now(&mapping.memory), (0, 0, 0, 1));
    let counts = mapping.memory.heal_counts().unwrap();
    assert_eq!((counts.not_ours, counts.hits_found), (1, 0));
    assert_eq!(touch(&other_mapping, 5, None), LOST, "as ever");
    assert_eq!(wrong_group(&name), None);
    removed(&control, vec![(region, mapping), (other, other_mapping)]);
}

/// Two memories heal, and the page one of them has at an index is lost: its
/// frame carries the number of that index, which the other has a page at too,
/// and that page is left as it is. So is it with the parity of a group.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_frame_whose_tag_points_at_another_page_is_not_taken_for_ours() {
    test_hooks();
    let run = std::process::id();
    let control = crate::common::open().unwrap();
    let names = [format!("heal-one-{run}"), format!("heal-other-{run}")];
    let (region, mapping) = on(&control, 64, &names[0]);
    let (other, other_mapping) = on(&control, 64, &names[1]);
    let frame = mapping.frame(5);
    hit(&names[1], "safe", 5);
    hit(&names[1], "parity", 3);
    assert_eq!(now(&mapping.memory), (0, 0, 0, 2));
    assert_eq!(mapping.frame(5), frame, "the page it has there is left");
    assert_eq!(now(&other_mapping.memory), (2, 1, 1, 0));
    for name in &names {
        assert_eq!(wrong_group(name), None);
    }
    assert_eq!(other_mapping.page(5)[100], 5);
    removed(&control, vec![(region, mapping), (other, other_mapping)]);
}

/// The processor reports memory errors: one it corrected and one that does not
/// say where are passed over; an uncorrected one has the caller told, and the
/// page made again, though no frame was marked for it.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_memory_error_the_processor_reports_is_told_to_the_memory_that_heals() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-report-{}", std::process::id());
    let (region, mapping) = mapped(&control, 64, &[], &name);
    for index in 0..64 {
        mapping.write(index, index as u8 | 1);
    }
    let mut wake = eventfd();
    healed(mapping.memory.heal_on(Some(wake.as_fd())));
    healed(mapping.memory.heal_build());
    step(&mapping.memory);
    change(&name, "safe", 20);
    let report = |uncorrected: u32, address: u32| {
        let said = format!("{} {uncorrected} {address}\n", frame_hit());
        std::fs::write(hook("heal_report"), said).expect("the kernel takes it for a memory error");
    };
    report(0, 1);
    report(1, 0);
    assert!(
        !signalled(&mut wake),
        "nothing was lost, or nobody knows what"
    );
    assert_eq!(now(&mapping.memory), (0, 0, 0, 0));
    report(1, 1);
    assert!(signalled(&mut wake));
    assert_eq!(now(&mapping.memory), (1, 1, 0, 0));
    assert_eq!(mapping.memory.heal_counts().unwrap().silent, 1);
    assert_eq!(mapping.page(20)[100], 21);
    assert_eq!(wrong_group(&name), None);
    removed(&control, vec![(region, mapping)]);
}

/// Pages of every kind of layer, and a parity page, change with nothing to tell
/// of it. The patrol, going on from where it was a few pages at a time, reads
/// each safe page and parity page once a round, and has them made again; the
/// next round finds none.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_safe_page_changed_without_a_mark_is_found_by_the_patrol_and_rebuilt() {
    test_hooks();
    const REGION: u64 = 64;
    let control = crate::common::open().unwrap();
    let base = Base::imported(&control, "heal-patrol", REGION);
    let name = format!("heal-patrol-{}", std::process::id());
    let (region, mapping) = over_layers(&control, &base, REGION, &name);
    let healing = &mapping.memory;
    // A group of the base's pages alone is all zeros together.
    mapping.write(7, 0x24);
    step(healing);
    let _ = mapping.frame(FROM_BASE);
    let in_memory = control.held().unwrap().in_memory;
    let round = || {
        let (mut next, mut found) = (0, (0, 0, 0));
        for (asked, gone_through, then) in [(30, 30, 30), (30, 30, 60), (4, 4, 0)] {
            let done = healed(healing.heal_patrol(next, asked));
            assert_eq!((done.pages, done.next), (gone_through, then));
            next = done.next;
            found.0 += done.found;
            found.1 += done.rebuilt;
            found.2 += done.parity_made;
        }
        found
    };
    assert_eq!(round(), (0, 0, 0));
    assert_eq!(healing.heal_counts().unwrap().patrolled, REGION);
    assert_eq!(
        control.held().unwrap().in_memory,
        in_memory,
        "no page of the file is read for it"
    );
    let lost = [FROM_BASE, FROZEN_BEFORE, KNOWN_OWN, FROM_STEP];
    for index in lost {
        change(&name, "safe", index);
    }
    change(&name, "parity", 7);
    assert_eq!(round(), (5, 4, 1));
    let counts = healing.heal_counts().unwrap();
    assert_eq!((counts.silent, counts.hits_found), (5, 5));
    assert_eq!((counts.rebuilt, counts.parity_made), (4, 1));
    assert_eq!(counts.patrolled, 2 * REGION);
    assert_eq!(wrong_group(&name), None);
    for (index, byte) in [(FROZEN_BEFORE, 0x21), (KNOWN_OWN, 0x22), (FROM_STEP, 0x23)] {
        assert_eq!(mapping.page(index), stamped(index, byte), "page {index}");
    }
    assert_eq!(mapping.page(FROM_BASE), base_page(FROM_BASE));
    assert_eq!(round(), (0, 0, 0));
    let frozen = frozen_layer(&region);
    removed(&control, vec![(region, mapping)]);
    forgotten(&control, [&frozen]);
    base.forgotten(&control);
}

/// The patrol goes through the regions of a memory one after another, and on
/// from the first after the last; asked for more pages than there are it goes
/// round again, and from past the end it starts at the beginning. It reads
/// nothing before healing is on, and says what every call says when the memory
/// must go back or has stopped.
#[test]
#[ignore = "needs root and the host module loaded"]
fn the_patrol_goes_round_every_region_of_the_memory() {
    test_hooks();
    const REGION: u64 = 40;
    let control = crate::common::open().unwrap();
    let name = format!("heal-round-{}", std::process::id());
    let (regions, mapping) = two(&control, REGION, &name);
    let healing = &mapping.memory;
    built(healing);
    assert_eq!(
        healing.heal_patrol(0, 1).unwrap(),
        Err(HealFailure::NotHealing),
        "its first step is not safe yet"
    );
    step(healing);
    for region in 0..2 {
        destroyed("heal_change", &name, region, "safe", 9);
        destroyed("heal_change", &name, region, "parity", 2);
    }
    // To the end of the one, over it, and to the end of the other.
    for (next, pages, found, then) in [
        (0, REGION, 2, REGION),
        (REGION, REGION, 2, 0),
        (70, 25, 0, 15),
        (2 * REGION, 3, 0, 3),
        (1 << 40, 3, 0, 3),
        (5, 0, 0, 5),
    ] {
        let done = healed(healing.heal_patrol(next, pages));
        assert_eq!(
            (done.pages, done.found, done.next),
            (pages, found, then),
            "{pages} pages from {next}"
        );
    }
    assert_eq!(wrong_group(&name), None);
    // Two of a group, neither marked.
    destroyed("heal_change", &name, 0, "safe", 3);
    destroyed("heal_change", &name, 0, "safe", 8);
    stops(
        healing,
        healing.heal_patrol(0, 2 * REGION),
        HealStop::TwoOfAGroup,
    );
    drop(mapping);
    for region in &regions {
        control.remove(&region.name).unwrap().unwrap();
    }
}

/// Threads write on, one makes step after step safe, and pages of the safe step
/// and of the parity are lost one after another, each healed before the next:
/// every byte the threads read is the one they wrote last, and the parity is
/// right at the end.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_machine_whose_safe_pages_are_lost_one_after_another_loses_no_write() {
    test_hooks();
    const REGION: u64 = 512;
    const GROUPS: u64 = REGION / 8;
    const HITS: u64 = 600;
    let control = crate::common::open().unwrap();
    let name = format!("heal-under-fire-{}", std::process::id());
    let (region, mapping) = on(&control, REGION, &name);
    let healing = &mapping.memory;
    let written = while_written(&mapping, REGION, || {
        let ended = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let stepping = scope.spawn(|| {
                while !ended.load(Ordering::Relaxed) {
                    step(healing);
                }
            });
            let ending = Ending(&ended);
            for at in 0..HITS {
                let (by, place, index) = match at % 4 {
                    0 => ("heal_hit", "parity", at * 7 % GROUPS),
                    1 => ("heal_change", "parity", at * 7 % GROUPS),
                    _ => ("heal_hit", "safe", at * 37 % REGION),
                };
                // Where the group's pages are all zeros together just now it
                // has no parity page.
                let said = std::fs::write(
                    hook(by),
                    format!(
                        "{name} 0 {place} {index}
"
                    ),
                );
                if let Err(error) = said {
                    assert_eq!(
                        (error.raw_os_error(), place),
                        (Some(libc::ENOENT), "parity")
                    );
                    continue;
                }
                healed(healing.heal_now());
                // What nothing told of.
                if at % 4 == 1 {
                    healed(healing.heal_patrol(0, GROUPS));
                }
            }
            drop(ending);
            stepping.join().expect("every step is made safe");
        });
    });
    let counts = healing.heal_counts().unwrap();
    println!(
        "virtax-try: {} pages and {} parity pages made again in {} steps, {} folds given up",
        counts.rebuilt, counts.parity_made, counts.steps_safe, counts.folds_given_up
    );
    assert!(counts.rebuilt > 0 && counts.parity_made > 0);
    assert_eq!(counts.stopped, 0);
    assert_eq!(wrong_group(&name), None);
    healed(healing.heal_off());
    has_what_was_written(&mapping, REGION, &written);
    removed(&control, vec![(region, mapping)]);
}

/// The sum kept of a page changes, and with it nothing can say which bytes are
/// the page's: what is made from its group is not taken for them, and healing
/// stops.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_page_made_again_that_is_not_what_its_sum_is_of_is_never_put_in_place() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-wrong-sum-{}", std::process::id());
    let (region, mapping) = on(&control, 64, &name);
    let frame = mapping.frame(20);
    change(&name, "sum", 20);
    stops(
        &mapping.memory,
        mapping.memory.heal_patrol(0, 64),
        HealStop::PageAndParity,
    );
    let counts = mapping.memory.heal_counts().unwrap();
    assert_eq!((counts.rebuilt, counts.last_bad_index), (0, 20));
    assert_eq!(mapping.frame(20), frame, "the page there is left");
    removed(&control, vec![(region, mapping)]);
}

/// A thousand pages lost one after another, each kind in its turn: a safe page;
/// a group's parity page; and a safe page with, while it is made again and before
/// it takes the lost one's place, another of its group, or the group's parity,
/// lost too. Each comes back with its very bytes, which are other for every byte
/// of the region, and the machine reads nothing else on the way.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_thousand_lost_pages_are_each_made_again_with_their_very_bytes() {
    test_hooks();
    const REGION: u64 = 512;
    const GROUPS: u64 = REGION / 8;
    const LOST: u64 = 1000;
    let control = crate::common::open().unwrap();
    let name = format!("heal-thousand-{}", std::process::id());
    let (region, mapping) = mapped(&control, REGION, &[], &name);
    let address = mapping.address();
    let mut drawn = 0x2545_f491_4f6c_dd1d_u64;
    for at in 0..(REGION * PAGE) as usize / 8 {
        drawn ^= drawn << 13;
        drawn ^= drawn >> 7;
        drawn ^= drawn << 17;
        // SAFETY: eight bytes of the live, writable mapping, aligned as it is.
        unsafe { address.0.cast::<u64>().add(at).write_volatile(drawn) };
    }
    let healing = &mapping.memory;
    built(healing);
    step(healing);
    let expected = bytes_of(&control, &region, REGION);
    let is_right = |index: u64, when: &str| {
        let safe = &expected[(index * PAGE) as usize..][..PAGE as usize];
        assert!(mapping.page(index) == safe, "page {index}, {when}");
    };
    let (mut right, mut safe, mut parity) = (0, 0, 0);
    let (mut with_page, mut with_parity) = (0, 0);
    let mut lost = 0;
    for round in 0.. {
        let index = round * 37 % REGION;
        match round % 5 {
            _ if lost == LOST => break,
            kind if kind < 2 || lost + 1 == LOST => {
                hit(&name, "safe", index);
                is_right(index, "lost and read");
                (safe, lost) = (safe + 1, lost + 1);
            }
            2 => {
                hit(&name, "parity", index % GROUPS);
                assert_eq!(healed(healing.heal_now()).parity_made, 1);
                // Right only if it is the parity of the page then lost.
                assert_eq!(wrong_group(&name), None, "parity of page {index}");
                (parity, lost) = (parity + 1, lost + 1);
            }
            kind => {
                hit(&name, "safe", index);
                let held = Hold::next("hold_heal_rebuilt");
                let beside = (index + GROUPS) % REGION;
                std::thread::scope(|scope| {
                    let (address, is_right) = (&address, &is_right);
                    let reading = scope.spawn(move || address.read(index));
                    held.reached();
                    if kind == 3 {
                        hit(&name, "safe", beside);
                    } else {
                        hit(&name, "parity", index % GROUPS);
                    }
                    drop(held);
                    let first = reading.join().expect("the read ends");
                    assert_eq!(first, expected[(index * PAGE) as usize]);
                    is_right(index, "another lost while it was made again");
                });
                if kind == 3 {
                    is_right(beside, "lost while another was made again");
                } else {
                    assert_eq!(healed(healing.heal_now()).parity_made, 1);
                }
                if kind == 3 {
                    with_page += 2;
                } else {
                    with_parity += 2;
                }
                lost += 2;
            }
        }
        let counts = healing.heal_counts().unwrap();
        right = counts.rebuilt + counts.parity_made;
        assert_eq!(right, lost, "each once");
    }
    println!(
        "virtax-try: {right} of {lost} lost pages made again: {safe} safe pages, {parity} parity pages, {with_page} in pairs of a group and {with_parity} in pairs of a page and its parity, the second lost while the first was made again"
    );
    let counts = healing.heal_counts().unwrap();
    assert_eq!((counts.hits_found, counts.stopped), (lost, 0));
    assert_eq!((counts.not_ours, counts.silent), (0, 0));
    assert_eq!(wrong_group(&name), None);
    sees(
        &control,
        &region,
        &mapping,
        &expected,
        "every page made again",
    );
    healed(healing.heal_off());
    sees(&control, &region, &mapping, &expected, "healing off");
    removed(&control, vec![(region, mapping)]);
}
