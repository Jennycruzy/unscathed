//! What healing does about a page that is lost: a safe one is made again from
//! its group, wherever it lies and whoever comes upon it, and one above the
//! safe step is taken out.

use super::steps::{goes_back, on, step, stops};
use super::*;

/// A region over a base and a layer frozen before healing, healing, with one
/// step safe on top: a page of each, and the byte 100 it has.
const FROM_BASE: u64 = 10;
const FROZEN_BEFORE: u64 = 21;
const KNOWN_OWN: u64 = 35;
const FROM_STEP: u64 = 44;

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
        let frame = mapping.memory.heal_counts().unwrap();
        assert_eq!(frame.rebuilt, 1, "by the one that was not held");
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
