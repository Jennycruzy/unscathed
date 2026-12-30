//! Going back to the safe step: what the frozen step and the open one wrote is
//! dropped in every region of the memory, and each byte is again what it was
//! when the safe step was frozen.

use std::collections::BTreeSet;
use std::sync::{Mutex, RwLock};

use super::steps::{goes_back, on, step, stops, two};
use super::*;

/// Takes the memory back to step `to`: how many pages it dropped.
fn back(memory: &Memory, to: u64) -> u64 {
    let before = memory.heal_counts().expect("the test machine can do this");
    let went = healed(memory.heal_back(to));
    assert_eq!(went.step, to);
    let counts = memory.heal_counts().expect("the test machine can do this");
    assert_eq!(counts.stepped_back, before.stepped_back + 1);
    assert_eq!((counts.step, counts.safe_step), (to + 1, to));
    assert_eq!(counts.state, HealState::On);
    went.pages
}

/// The pages of the region written since this was last asked.
fn written(control: &Opened, region: &Region) -> BTreeSet<u64> {
    let runs = control
        .written(&region.name, region.size)
        .expect("the test machine can do this")
        .expect("the region is there");
    runs.iter()
        .flat_map(|run| run.from.0 / PAGE..(run.from.0 + run.size.0) / PAGE)
        .collect()
}

/// The machine goes on after a step back: it writes, its next step is made
/// safe, and healing is turned off, each byte being the one expected.
fn goes_on(
    control: &Opened,
    region: &Region,
    mapping: &Mapping,
    name: &str,
    mut expected: Vec<u8>,
) {
    for index in [1, 9] {
        mapping.write(index, 0xee);
        expected[(index * PAGE) as usize + 100] = 0xee;
    }
    step(&mapping.memory);
    assert_eq!(wrong_group(name), None, "the step after");
    sees(control, region, mapping, &expected, "the step after");
    healed(mapping.memory.heal_off());
    sees(control, region, mapping, &expected, "healing off");
}

/// A page of the open step is lost. Whether a touch has found that or nobody
/// has yet, the step back drops what the step wrote, keeps the frame out of
/// use and counts it, and the machine goes on.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_page_lost_from_the_open_step_steps_back_to_the_safe_one() {
    test_hooks();
    let control = crate::common::open().unwrap();
    for found in [true, false] {
        let name = format!("heal-back-open-{found}-{}", std::process::id());
        let (region, mapping) = on(&control, 64, &name);
        let healing = &mapping.memory;
        let expected = bytes_of(&control, &region, 64);
        let many = layers(&control);
        let retired = healing.heal_counts().unwrap().retired_frames;
        for index in [7, 8, 40] {
            mapping.write(index, 0x81);
        }
        hit(&name, "own", 7);
        let lost = frame_hit();
        if found {
            assert_eq!(touch(&mapping, 7, None), Ok(7), "the safe step's page");
            goes_back(healing.heal_step());
        }
        // The lost page is no longer among those the step has, once it was found.
        assert_eq!(back(healing, 1), 2);
        let counts = healing.heal_counts().unwrap();
        assert_eq!((counts.hits_found, counts.rebuilt), (1, 0));
        assert_eq!((counts.last_bad_frame, counts.last_bad_index), (lost, 7));
        assert_eq!(counts.retired_frames, retired + 1);
        assert_eq!(layers(&control), many);
        assert_eq!(wrong_group(&name), None);
        sees(&control, &region, &mapping, &expected, "gone back");
        // Known already, though the kernel's word of it is only read now.
        let now = healed(healing.heal_now());
        assert_eq!((now.found, now.not_ours), (0, 0));
        goes_on(&control, &region, &mapping, &name, expected);
        removed(&control, vec![(region, mapping)]);
    }
}

/// A page of the frozen step is lost, before anything has read it or as it is
/// made safe: the step back drops that step and the open one.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_page_lost_from_the_frozen_step_steps_back_to_the_safe_one() {
    test_hooks();
    let control = crate::common::open().unwrap();
    for found in [true, false] {
        let name = format!("heal-back-frozen-{found}-{}", std::process::id());
        let (region, mapping) = on(&control, 64, &name);
        let healing = &mapping.memory;
        let expected = bytes_of(&control, &region, 64);
        let many = layers(&control);
        for index in [9, 10] {
            mapping.write(index, 0x82);
        }
        let frozen = healed(healing.heal_step()).step;
        for index in [10, 11] {
            mapping.write(index, 0x83);
        }
        hit(&name, "frozen", 9);
        if found {
            goes_back(healing.heal_safe(frozen));
        }
        assert_eq!(
            back(healing, 1),
            3,
            "one of the frozen step, two of the open"
        );
        let counts = healing.heal_counts().unwrap();
        assert_eq!((counts.hits_found, counts.steps_safe), (1, 1));
        assert_eq!((counts.steps_made, counts.heal_layers), (2, 2));
        assert_eq!(layers(&control), many);
        assert_eq!(wrong_group(&name), None);
        sees(&control, &region, &mapping, &expected, "gone back");
        // The abandoned step is no more, and the next has its number.
        assert_eq!(
            healing.heal_safe(frozen).unwrap(),
            Err(HealFailure::NotHealing)
        );
        goes_on(&control, &region, &mapping, &name, expected);
        removed(&control, vec![(region, mapping)]);
    }
}

/// With nothing lost: pages of every layer a region can have, and of none, are
/// written in the frozen step, in the open one and in both, in runs across what
/// one lock guards, and mapped twice. After the step back both mappings and the
/// read call have every byte of the safe step; so it is again and again.
#[test]
#[ignore = "needs root and the host module loaded"]
fn after_a_step_back_every_byte_is_the_safe_steps() {
    test_hooks();
    const REGION: u64 = 400;
    let control = crate::common::open().unwrap();
    let base = Base::imported(&control, "heal-back", 128);
    let name = format!("heal-back-{}", std::process::id());
    let (region, mapping) = layered(&control, &base, REGION, &name);
    let (before, many) = (told(&control, &region), layers(&control));
    built(&mapping.memory);
    mapping.write(2, 0x84);
    step(&mapping.memory);
    let mut expected = bytes_of(&control, &region, REGION);
    let again = mapped_again(&mapping);
    for round in 0..12_u64 {
        let safe = round + 1;
        // Both mappings have pages of the safe step, some of them written next.
        for index in 0..REGION {
            assert_eq!(
                again.read(index),
                expected[(index * PAGE) as usize],
                "page {index}"
            );
        }
        for index in (50..80).chain([2, 3, 7, 200 + round, 399]) {
            mapping.write(index, 0x85);
        }
        if round % 3 != 0 {
            healed(mapping.memory.heal_step());
        }
        for index in (60..140).chain([3, 300 + round]) {
            again.write(index, 0x86);
        }
        let pages = back(&mapping.memory, safe);
        // Written once in each step, or once in the one there was.
        let both = 30 + 5 + 80 + 2;
        let twice = 20 + 1;
        assert_eq!(pages, if round % 3 != 0 { both } else { both - twice });
        assert_eq!(wrong_group(&name), None, "round {round}");
        sees(&control, &region, &mapping, &expected, "gone back");
        for (index, page) in expected.chunks(PAGE as usize).enumerate() {
            // SAFETY: the page lies inside the live mapping, which nothing writes now.
            let seen = unsafe {
                std::slice::from_raw_parts(again.0.add(index * PAGE as usize), PAGE as usize)
            };
            assert!(seen == page, "the other mapping sees page {index}");
        }
        mapping.write(390 + round % 8, round as u8);
        expected[((390 + round % 8) * PAGE) as usize + 100] = round as u8;
        assert_eq!(step(&mapping.memory), safe + 1);
    }
    unmap(again, &mapping);
    assert_eq!(wrong_group(&name), None);
    healed(mapping.memory.heal_off());
    sees(&control, &region, &mapping, &expected, "healing off");
    assert_eq!(layers(&control), many);
    assert_eq!(told(&control, &region).own, before.own);
    let under = region.chain.under.clone();
    removed(&control, vec![(region, mapping)]);
    let Some(Under::Shared(frozen)) = under.last() else {
        panic!("a frozen layer is shared")
    };
    forgotten(&control, [frozen]);
    base.forgotten(&control);
}

/// Whoever reads a region in rounds had read pages of the steps given up: they
/// are told as written again, the page that was lost and taken out among them,
/// and no other is.
#[test]
#[ignore = "needs root and the host module loaded"]
fn the_pages_a_step_back_changes_are_told_as_written() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-back-told-{}", std::process::id());
    let (region, mapping) = on(&control, 200, &name);
    let healing = &mapping.memory;
    for index in [3, 4, 70, 71] {
        mapping.write(index, 0x87);
    }
    healed(healing.heal_step());
    for index in [71, 72, 130] {
        mapping.write(index, 0x88);
    }
    written(&control, &region);
    assert_eq!(written(&control, &region), BTreeSet::new());
    for (place, index) in [("frozen", 4), ("own", 130)] {
        hit(&name, place, index);
        assert_eq!(touch(&mapping, index, None), Ok(index as u8 | 1));
    }
    back(healing, 1);
    assert_eq!(
        written(&control, &region),
        BTreeSet::from([3, 4, 70, 71, 72, 130])
    );
    assert_eq!(written(&control, &region), BTreeSet::new());
    // A write after that is told as any is.
    mapping.write(70, 0x89);
    assert_eq!(written(&control, &region), BTreeSet::from([70]));
    removed(&control, vec![(region, mapping)]);
}

/// Two regions are one machine's memory: a page of either is lost, and both go
/// back, to the bytes both had when the safe step was frozen.
#[test]
#[ignore = "needs root and the host module loaded"]
fn two_regions_of_one_memory_step_and_step_back_together() {
    test_hooks();
    const REGION: u64 = 40;
    let control = crate::common::open().unwrap();
    for lost_of in 0..2_u64 {
        let name = format!("heal-back-both-{lost_of}-{}", std::process::id());
        let (regions, mapping) = two(&control, REGION, &name);
        let healing = &mapping.memory;
        built(healing);
        step(healing);
        let expected: Vec<Vec<u8>> = regions
            .iter()
            .map(|region| bytes_of(&control, region, REGION))
            .collect();
        for index in [1, 2, REGION + 1, REGION + 3] {
            mapping.write(index, 0x8a);
        }
        let frozen = healed(healing.heal_step()).step;
        for index in [2, REGION + 4] {
            mapping.write(index, 0x8b);
        }
        // The region mapped last is 0.
        destroyed("heal_hit", &name, 1 - lost_of as u32, "frozen", 1);
        goes_back(healing.heal_safe(frozen));
        assert_eq!(back(healing, 1), 5);
        assert_eq!(healing.heal_counts().unwrap().heal_layers, 4);
        assert_eq!(wrong_group(&name), None);
        for (at, (region, expected)) in regions.iter().zip(&expected).enumerate() {
            assert!(
                &bytes_of(&control, region, REGION) == expected,
                "region {at}"
            );
            for (index, page) in expected.chunks(PAGE as usize).enumerate() {
                let index = at as u64 * REGION + index as u64;
                assert!(mapping.page(index) == page, "the machine sees page {index}");
            }
        }
        for index in [1, REGION + 1] {
            mapping.write(index, 0x8c);
        }
        assert_eq!(step(healing), 2);
        assert_eq!(wrong_group(&name), None);
        healed(healing.heal_off());
        drop(mapping);
        for region in &regions {
            control.remove(&region.name).unwrap().unwrap();
        }
    }
}

/// The memory goes back while a step is being made safe: once a group is gone
/// through, or all of them. That call ends, says that it was called off, and
/// makes nothing safe, not even the next step, which has the same number; until
/// it has ended no other makes a step safe.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_step_back_while_a_step_is_made_safe_calls_that_off() {
    test_hooks();
    let control = crate::common::open().unwrap();
    for at in ["hold_heal_safe_read", "hold_heal_switch"] {
        let name = format!("{at}-{}", std::process::id());
        let (region, mapping) = on(&control, 64, &name);
        let healing = &mapping.memory;
        for index in [1, 2, 10] {
            mapping.write(index, 0x8d);
        }
        let frozen = healed(healing.heal_step()).step;
        let held = Hold::next(at);
        std::thread::scope(|scope| {
            let making = scope.spawn(|| healing.heal_safe(frozen));
            held.reached();
            let went = healing.heal_back(frozen - 1);
            mapping.write(2, 0x8e);
            let next = healing.heal_step();
            let meanwhile = healing.heal_safe(frozen);
            drop(held);
            let made = making.join().expect("the call ends");
            assert_eq!(healed(went).step, frozen - 1);
            assert_eq!(healed(next).step, frozen, "at {at}");
            assert_eq!(meanwhile.unwrap(), Err(HealFailure::StepNotSafe));
            let made = made.unwrap().unwrap();
            assert_eq!(
                (made.answer, made.step),
                (HealAnswer::CalledOff, frozen - 1),
                "at {at}"
            );
        });
        let counts = healing.heal_counts().unwrap();
        assert_eq!((counts.steps_safe, counts.safe_step), (1, frozen - 1));
        assert_eq!(wrong_group(&name), None, "at {at}");
        // Of the next step one page.
        assert_eq!(healed(healing.heal_safe(frozen)).pages, 1);
        assert_eq!(wrong_group(&name), None, "at {at}");
        for (index, byte) in [(1, 1), (2, 0x8e), (10, 11)] {
            assert_eq!(mapping.page(index)[100], byte, "page {index}");
        }
        removed(&control, vec![(region, mapping)]);
    }
}

/// Each allocation of a step back of two regions fails in its turn: nothing is
/// dropped in either, but for a step then being made safe, which is called off
/// all the same, so that the safe step is still the one the call names when it
/// is made again.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_step_back_that_runs_out_of_memory_drops_nothing_and_can_be_made_again() {
    test_hooks();
    const REGION: u64 = 24;
    let control = crate::common::open().unwrap();
    let name = format!("heal-back-short-{}", std::process::id());
    let (regions, mapping) = two(&control, REGION, &name);
    let healing = &mapping.memory;
    built(healing);
    step(healing);
    let bytes = || -> Vec<Vec<u8>> {
        regions
            .iter()
            .map(|region| bytes_of(&control, region, REGION))
            .collect()
    };
    let expected = bytes();
    for index in [1, 2, REGION + 1] {
        mapping.write(index, 0x8f);
    }
    let frozen = healed(healing.heal_step()).step;
    mapping.write(5, 0x90);
    let (dropped, many) = (bytes(), layers(&control));
    let short = |nth: u32| {
        std::fs::write(hook("fail_heal_alloc"), format!("{nth}\n")).expect("the module takes it");
        match healing.heal_back(1) {
            Err(error) => {
                assert_eq!(error.raw_os_error(), Some(libc::ENOMEM));
                true
            }
            Ok(went) => {
                assert_eq!(went.unwrap().answer, HealAnswer::Done);
                false
            }
        }
    };
    let held = Hold::next("hold_heal_switch");
    std::thread::scope(|scope| {
        let making = scope.spawn(|| healing.heal_safe(frozen));
        held.reached();
        let failed = short(1);
        drop(held);
        let made = making.join().expect("the call ends").unwrap().unwrap();
        assert!(failed);
        assert_eq!((made.answer, made.step), (HealAnswer::CalledOff, 1));
    });
    let mut failed = 0;
    while short(failed + 1) {
        failed += 1;
        let counts = healing.heal_counts().unwrap();
        assert_eq!((counts.step, counts.safe_step), (3, 1));
        assert_eq!((counts.stepped_back, counts.heal_layers), (0, 6));
        assert_eq!(layers(&control), many, "allocation {failed}");
        assert_eq!(wrong_group(&name), None, "allocation {failed}");
        assert!(bytes() == dropped, "allocation {failed}");
        assert!(failed < 100, "a step back makes that many at most");
    }
    std::fs::write(hook("fail_heal_alloc"), "0\n").unwrap();
    // Of each region the chain, and the layer, its marks and its store.
    assert_eq!(failed, 2 * 4);
    assert!(bytes() == expected, "gone back");
    assert_eq!(wrong_group(&name), None);
    drop(mapping);
    for region in &regions {
        control.remove(&region.name).unwrap().unwrap();
    }
}

/// A step back names the safe step, and is refused for any other; before the
/// first step is safe there is none; and a memory that has stopped does not go
/// back. Refused, it changes nothing.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_step_back_is_refused_but_to_the_safe_step() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-back-refused-{}", std::process::id());
    let (region, mapping) = mapped(&control, 64, &[], &name);
    let healing = &mapping.memory;
    let refused = |step: u64| {
        healing
            .heal_back(step)
            .unwrap()
            .expect_err("the call is refused")
    };
    mapping.write(1, 0x91);
    assert_eq!(refused(0), HealFailure::NotHealing, "healing is off");
    healed(healing.heal_on(None));
    assert_eq!(refused(0), HealFailure::NotHealing, "parity is not built");
    healed(healing.heal_build());
    assert_eq!(refused(0), HealFailure::NotHealing, "no step is safe");
    let first = healed(healing.heal_step()).step;
    assert_eq!(refused(0), HealFailure::NotHealing, "the first is frozen");
    healed(healing.heal_safe(first));
    mapping.write(1, 0x92);
    let second = healed(healing.heal_step()).step;
    mapping.write(1, 0x93);
    for step in [0, second, second + 1] {
        assert_eq!(refused(step), HealFailure::StepNotSafe, "step {step}");
    }
    assert_eq!(healing.heal_counts().unwrap().stepped_back, 0);
    assert_eq!(mapping.page(1)[100], 0x93);
    // Two of one group are lost at once, once their step is safe.
    for index in [2, 10, 18] {
        mapping.write(index, 0x95);
    }
    healed(healing.heal_safe(second));
    let third = step(healing);
    for index in [2, 10] {
        hit(&name, "safe", index);
    }
    stops(healing, healing.heal_now(), HealStop::TwoOfAGroup);
    mapping.write(1, 0x96);
    let answered = healing.heal_back(third).unwrap().unwrap();
    assert_eq!(
        (answered.answer, answered.step),
        (HealAnswer::Stopped, third)
    );
    assert_eq!(mapping.page(1)[100], 0x96, "nothing is dropped");
    assert_eq!(healing.heal_counts().unwrap().stepped_back, 0);
    healed(healing.heal_off());
    removed(&control, vec![(region, mapping)]);
}

/// Writes byte `at` of page `index`.
fn put(address: &Address, index: u64, at: usize, byte: u8) {
    // SAFETY: a byte of the live, writable mapping the test made.
    unsafe {
        address
            .0
            .add((index * PAGE) as usize + at)
            .write_volatile(byte)
    };
}

/// A fault that loaded the chain before the step back has copied a page of the
/// frozen step up, and has not mapped it yet: the step back waits for it. And
/// once the regions have the safe layers, a fault that comes before the pages
/// dropped are unmapped maps the safe page. When the call returns nothing of
/// either page dropped is seen.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_fault_that_loaded_the_chain_before_a_step_back_maps_no_dropped_page() {
    test_hooks();
    const COPIED: u64 = 9;
    const READ: u64 = 100;
    let control = crate::common::open().unwrap();
    let name = format!("heal-back-fault-{}", std::process::id());
    let (region, mapping) = on(&control, 128, &name);
    let healing = &mapping.memory;
    let expected = bytes_of(&control, &region, 128);
    let address = mapping.address();
    for index in [COPIED, READ] {
        put(&address, index, 200, 0x97);
    }
    healed(healing.heal_step());
    // Not mapped in it until it is touched.
    let fresh = mapped_again(&mapping);
    let copied = Hold::next("hold_copied");
    let swapped = Hold::next("hold_heal_back");
    std::thread::scope(|scope| {
        let writing = scope.spawn(|| put(&address, COPIED, 100, 0x98));
        copied.reached();
        let going = scope.spawn(|| healing.heal_back(1));
        std::thread::sleep(Duration::from_millis(200));
        let waited = std::fs::read_to_string(hook("hold_heal_back")).unwrap();
        drop(copied);
        writing.join().expect("the write ends");
        swapped.reached();
        let seen = fresh.read(READ);
        // SAFETY: a byte of the live mapping, made by the read above.
        let dropped = unsafe { fresh.0.add((READ * PAGE) as usize + 200).read_volatile() };
        drop(swapped);
        healed(going.join().expect("the call ends"));
        assert_eq!(waited.trim(), "1", "it waits for the fault under way");
        assert_eq!((seen, dropped), (0, 0), "the safe step's page");
    });
    for index in [COPIED, READ] {
        let safe = &expected[(index * PAGE) as usize..][..PAGE as usize];
        for address in [&address, &fresh] {
            // SAFETY: the page lies inside a live mapping, which nothing writes now.
            let page = unsafe {
                std::slice::from_raw_parts(address.0.add((index * PAGE) as usize), PAGE as usize)
            };
            // The byte written meanwhile is there or not: nothing may write then.
            for (at, (byte, safe)) in page.iter().zip(safe).enumerate() {
                assert!(
                    byte == safe || (index, at) == (COPIED, 100),
                    "byte {at} of page {index}"
                );
            }
        }
    }
    assert_eq!(wrong_group(&name), None);
    unmap(fresh, &mapping);
    removed(&control, vec![(region, mapping)]);
}

/// Between its two halves a step back holds no lock. Every other call then says
/// that the memory must go back, and changes nothing; a second step back is
/// refused; and a frame the kernel has told of, which may be of the layers
/// dropped, is not taken for another's.
#[test]
#[ignore = "needs root and the host module loaded"]
fn no_call_takes_a_memory_that_is_going_back_for_one_that_is_back() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-back-meanwhile-{}", std::process::id());
    let (region, mapping) = on(&control, 64, &name);
    let healing = &mapping.memory;
    let expected = bytes_of(&control, &region, 64);
    for index in [1, 2] {
        mapping.write(index, 0x99);
    }
    let frozen = healed(healing.heal_step()).step;
    hit(&name, "frozen", 2);
    let held = Hold::next("hold_heal_back");
    std::thread::scope(|scope| {
        let going = scope.spawn(|| healing.heal_back(1));
        held.reached();
        let answers = [
            healing.heal_step(),
            healing.heal_safe(frozen),
            healing.heal_now(),
            healing.heal_off(),
            healing.heal_patrol(0, 64),
        ];
        let second = healing.heal_back(1);
        let read = read_out_of(&control, &region, 1);
        drop(held);
        assert_eq!(healed(going.join().expect("the call ends")).pages, 1);
        for answer in answers {
            assert_eq!(goes_back(answer).not_ours, 0);
        }
        assert_eq!(second.unwrap(), Err(HealFailure::StepNotSafe));
        assert_eq!(read.unwrap()[100], 1, "a read call has the safe step's");
    });
    let now = healed(healing.heal_now());
    assert_eq!((now.found, now.not_ours), (0, 0));
    let counts = healing.heal_counts().unwrap();
    assert_eq!((counts.hits_found, counts.not_ours), (1, 0));
    assert_eq!((counts.stepped_back, counts.steps_made), (1, 2));
    assert_eq!(wrong_group(&name), None);
    sees(&control, &region, &mapping, &expected, "gone back");
    removed(&control, vec![(region, mapping)]);
}

/// A merge of safe layers is gathering when the memory goes back: it is given
/// up, the step it came after is safe, and the next one's goes through.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_step_back_while_safe_steps_are_folded_has_that_given_up() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-back-fold-{}", std::process::id());
    let (region, mapping) = on(&control, 64, &name);
    let healing = &mapping.memory;
    for number in 2..=7 {
        mapping.write(number, 0x9a);
        step(healing);
    }
    mapping.write(8, 0x9b);
    let frozen = healed(healing.heal_step()).step;
    let held = Hold::next("hold_heal_fold");
    std::thread::scope(|scope| {
        let making = scope.spawn(|| healing.heal_safe(frozen));
        held.reached();
        mapping.write(3, 0x9c);
        let went = healing.heal_back(frozen);
        drop(held);
        let made = healed(making.join().expect("the call ends"));
        assert_eq!(made.step, frozen, "it was safe before the merge");
        assert_eq!(healed(went).pages, 1);
    });
    let counts = healing.heal_counts().unwrap();
    assert_eq!((counts.folds_given_up, counts.heal_layers), (1, 9));
    assert_eq!(wrong_group(&name), None);
    assert_eq!(mapping.page(3)[100], 0x9a);
    step(healing);
    let counts = healing.heal_counts().unwrap();
    assert_eq!((counts.folds_given_up, counts.heal_layers), (1, 3));
    assert_eq!(wrong_group(&name), None);
    assert_eq!(mapping.page(8)[100], 0x9b);
    removed(&control, vec![(region, mapping)]);
}

/// A region with as many layers as it can have goes back all the same: it needs
/// no room for one more.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_region_of_sixty_four_layers_goes_back() {
    test_hooks();
    const MOST: usize = 61;
    let control = crate::common::open().unwrap();
    let name = format!("heal-back-full-{}", std::process::id());
    let (mut region, mapping) = mapped(&control, 64, &[], &name);
    mapping.write(1, 0x9d);
    let mut frozen = Vec::new();
    while region.chain.under.len() + 1 < MOST {
        region = freeze(&control, &region);
        frozen.push(frozen_layer(&region));
    }
    let healing = &mapping.memory;
    built(healing);
    mapping.write(2, 0x9e);
    step(healing);
    let expected = bytes_of(&control, &region, 64);
    mapping.write(1, 0x9f);
    healed(healing.heal_step());
    mapping.write(2, 0x9f);
    assert_eq!(healing.heal_counts().unwrap().heal_layers, 3, "64 in all");
    assert_eq!(back(healing, 1), 2);
    assert_eq!(healing.heal_counts().unwrap().heal_layers, 2);
    assert_eq!(wrong_group(&name), None);
    sees(&control, &region, &mapping, &expected, "gone back");
    healed(healing.heal_off());
    removed(&control, vec![(region, mapping)]);
    forgotten(&control, &frozen);
}

/// A safe page is made again from its group when the memory goes back before it
/// has taken the lost one's place: the layer it is for is a safe one still, and
/// it takes that place. Another of its group, lost only then, is made again
/// after it.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_page_made_again_while_the_memory_goes_back_takes_its_place() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-back-rebuilt-{}", std::process::id());
    let (region, mapping) = on(&control, 64, &name);
    let healing = &mapping.memory;
    let expected = bytes_of(&control, &region, 64);
    for index in [4, 12] {
        mapping.write(index, 0xa0);
    }
    healed(healing.heal_step());
    hit(&name, "safe", 3);
    let held = Hold::next("hold_heal_rebuilt");
    std::thread::scope(|scope| {
        let address = mapping.address();
        let first = scope.spawn(move || address.read(3));
        held.reached();
        let went = healing.heal_back(1);
        hit(&name, "safe", 11);
        drop(held);
        first.join().expect("the read ends");
        assert_eq!(healed(went).pages, 2);
    });
    assert_eq!(touch(&mapping, 11, None), Ok(11));
    let counts = healing.heal_counts().unwrap();
    assert_eq!((counts.rebuilt, counts.stopped), (2, 0));
    assert_eq!(wrong_group(&name), None);
    sees(&control, &region, &mapping, &expected, "gone back");
    removed(&control, vec![(region, mapping)]);
}

/// The file whose call turned healing on goes, its process killed say, with a
/// step frozen and pages of the next written, one of them lost: the memory is
/// left at the safe step, all that anyone was told of, in the layers the worker
/// knew. The other file that has it mapped sees that too.
#[test]
#[ignore = "needs root and the host module loaded"]
fn closing_the_memory_while_healing_leaves_the_safe_step() {
    test_hooks();
    let control = crate::common::open().unwrap();
    for lost in [None, Some("frozen"), Some("own")] {
        let name = format!("heal-close-back-{lost:?}-{}", std::process::id());
        let (region, mapping) = mapped(&control, 200, &[], &name);
        for index in 0..200 {
            mapping.write(index, index as u8 | 1);
        }
        let (before, many) = (told(&control, &region), layers(&control));
        let staying = Mapping::of(Memory::take(&memory(&name)).unwrap().unwrap());
        built(&mapping.memory);
        mapping.write(1, 0xa1);
        step(&mapping.memory);
        let expected = bytes_of(&control, &region, 200);
        for index in [1, 2, 63, 64] {
            staying.write(index, 0xa2);
        }
        healed(mapping.memory.heal_step());
        for index in [2, 3, 199] {
            staying.write(index, 0xa3);
        }
        written(&control, &region);
        if let Some(place) = lost {
            hit(&name, place, 2);
        }
        drop(mapping);
        assert_eq!(staying.memory.heal_counts().unwrap().state, HealState::Off);
        assert_eq!(layers(&control), many);
        assert_eq!(told(&control, &region).own, before.own);
        sees(
            &control,
            &region,
            &staying,
            &expected,
            "the healing file gone",
        );
        assert_eq!(
            written(&control, &region),
            BTreeSet::from([1, 2, 3, 63, 64, 199])
        );
        staying.write(2, 0xa4);
        let region = freeze(&control, &region);
        assert_eq!(staying.page(2)[100], 0xa4);
        let frozen = frozen_layer(&region);
        removed(&control, vec![(region, staying)]);
        forgotten(&control, [&frozen]);
    }
}

/// The file whose call turned healing on goes while another's step back is
/// between its two halves: healing is turned off once that has ended.
#[test]
#[ignore = "needs root and the host module loaded"]
fn healing_is_turned_off_only_once_a_step_back_has_ended() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-close-going-{}", std::process::id());
    let (region, staying) = mapped(&control, 64, &[], &name);
    let many = layers(&control);
    staying.write(5, 0xa4);
    let healing = Memory::take(&memory(&name)).unwrap().unwrap();
    built(&healing);
    step(&healing);
    let expected = bytes_of(&control, &region, 64);
    staying.write(5, 0xa5);
    let held = Hold::next("hold_heal_back");
    std::thread::scope(|scope| {
        let going = scope.spawn(|| staying.memory.heal_back(1));
        held.reached();
        let closing = scope.spawn(|| drop(healing));
        std::thread::sleep(Duration::from_millis(200));
        let waited = !closing.is_finished();
        drop(held);
        closing.join().expect("the file is closed");
        assert_eq!(healed(going.join().expect("the call ends")).pages, 1);
        assert!(waited, "it waits for the step back");
    });
    assert_eq!(staying.memory.heal_counts().unwrap().state, HealState::Off);
    assert_eq!(layers(&control), many);
    sees(&control, &region, &staying, &expected, "both gone");
    removed(&control, vec![(region, staying)]);
}

/// How many threads the machine of the test below writes with.
const WRITERS: u64 = 8;

/// A machine whose threads write their own pages on and on, and what each page
/// was last written.
struct Machine<'a> {
    address: Address,
    /// Held to write a page, and by whoever has the machine stand still.
    runs: RwLock<()>,
    /// Of each page the byte its thread wrote last.
    last: Vec<Mutex<u8>>,
    /// The pages found with another byte than that one since the last step back.
    differ: Mutex<Vec<(u64, u8, u8)>>,
    ended: &'a AtomicBool,
}

impl Machine<'_> {
    fn write_on(&self, writer: u64) {
        while !self.ended.load(Ordering::Relaxed) {
            for index in (writer..self.last.len() as u64).step_by(WRITERS as usize) {
                let _running = self.runs.read().expect("no thread panicked");
                let mut last = self.last[index as usize]
                    .lock()
                    .expect("no thread panicked");
                // SAFETY: a byte of the live mapping, which only this thread writes.
                let found = unsafe {
                    self.address
                        .0
                        .add((index * PAGE) as usize + 100)
                        .read_volatile()
                };
                if found != *last {
                    self.differ
                        .lock()
                        .expect("no thread panicked")
                        .push((index, *last, found));
                }
                *last = last.wrapping_add(1);
                self.address.write(index, *last);
            }
        }
    }

    /// Asserts that each page, all zeros but for the byte its thread writes, has
    /// the one of `bytes` there, while the machine stands still.
    fn has(&self, bytes: &[u8], when: &str) {
        for (index, byte) in bytes.iter().enumerate() {
            // SAFETY: the page lies inside the live mapping, which nothing writes now.
            let page = unsafe {
                std::slice::from_raw_parts(self.address.0.add(index * PAGE as usize), PAGE as usize)
            };
            assert_eq!(page[100], *byte, "page {index}, {when}");
            assert!(
                page[..100]
                    .iter()
                    .chain(&page[101..])
                    .all(|&byte| byte == 0),
                "page {index}, {when}"
            );
        }
    }

    fn bytes(&self) -> Vec<u8> {
        self.last
            .iter()
            .map(|last| *last.lock().expect("no thread panicked"))
            .collect()
    }
}

/// Eight threads write on while a step is frozen every ten milliseconds and
/// made safe, and a page is destroyed every fifty: a safe one, one of the frozen
/// step or the open one, a parity page or one being made, one after another. For
/// a page of the two steps the memory goes back, and so do the threads. Every
/// byte is compared after each step back, and at the end. For a minute.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_machine_hit_wherever_it_writes_goes_back_and_loses_nothing_that_was_safe() {
    test_hooks();
    const REGION: u64 = 1024;
    const LASTS: Duration = Duration::from_secs(60);
    let control = crate::common::open().unwrap();
    let name = format!("heal-hit-anywhere-{}", std::process::id());
    let (region, mapping) = on(&control, REGION, &name);
    let healing = &mapping.memory;
    let ended = AtomicBool::new(false);
    let machine = Machine {
        address: mapping.address(),
        runs: RwLock::new(()),
        last: (0..REGION)
            .map(|index| Mutex::new(mapping.page(index)[100]))
            .collect(),
        differ: Mutex::new(Vec::new()),
        ended: &ended,
    };
    // What the pages had when the safe step was frozen.
    let safe = Mutex::new(machine.bytes());
    let went_back = |to: u64| {
        let _still = machine.runs.write().expect("no thread panicked");
        back(healing, to);
        let safe = safe.lock().expect("no thread panicked");
        machine.has(&safe, "gone back");
        for (last, safe) in machine.last.iter().zip(&*safe) {
            *last.lock().expect("no thread panicked") = *safe;
        }
        machine.differ.lock().expect("no thread panicked").clear();
    };
    let mut hits = 0;
    std::thread::scope(|scope| {
        let ending = Ending(&ended);
        for writer in 0..WRITERS {
            let machine = &machine;
            scope.spawn(move || machine.write_on(writer));
        }
        let stepping = scope.spawn(|| {
            let mut to = 1;
            while !ended.load(Ordering::Relaxed) {
                let frozen = {
                    let _still = machine.runs.write().expect("no thread panicked");
                    let frozen = healing.heal_step().unwrap().unwrap();
                    (frozen.answer == HealAnswer::Done).then(|| (frozen.step, machine.bytes()))
                };
                let made = frozen.map(|(step, bytes)| {
                    (
                        healing.heal_safe(step).unwrap().unwrap().answer,
                        step,
                        bytes,
                    )
                });
                match made {
                    Some((HealAnswer::Done, step, bytes)) => {
                        to = step;
                        *safe.lock().expect("no thread panicked") = bytes;
                    }
                    Some((HealAnswer::Back, ..)) | None => went_back(to),
                    Some(other) => panic!("the step is neither safe nor given up: {other:?}"),
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let until = Instant::now() + LASTS;
        // The same places in the same order each time.
        let mut drawn = 0x9e37_79b9_7f4a_7c15_u64;
        while Instant::now() < until && !stepping.is_finished() {
            std::thread::sleep(Duration::from_millis(50));
            drawn = drawn
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            let (by, place, of) = [
                ("heal_hit", "safe", REGION),
                ("heal_hit", "safe", REGION),
                ("heal_hit", "frozen", REGION),
                ("heal_hit", "own", REGION),
                ("heal_hit", "parity", REGION / 8),
                ("heal_change", "parity", REGION / 8),
                ("heal_hit", "next_parity", REGION / 8),
            ][(drawn >> 60) as usize % 7];
            let index = (drawn >> 32) % of;
            let said = std::fs::write(hook(by), format!("{name} 0 {place} {index}\n"));
            match said {
                Ok(()) => hits += 1,
                // No step is frozen just now, or it has no such page.
                Err(error) => assert_eq!(error.raw_os_error(), Some(libc::ENOENT), "{place}"),
            }
            let now = healing.heal_now().unwrap().unwrap();
            assert_ne!(now.answer, HealAnswer::Stopped, "after a hit of {place}");
            // What nothing told of.
            if by == "heal_change" {
                healing.heal_patrol(0, REGION / 8).unwrap().unwrap();
            }
        }
        drop(ending);
        stepping
            .join()
            .expect("every step is made safe or given up");
    });
    // A hit after the last step is still to be gone back from.
    let counts = healing.heal_counts().unwrap();
    if healing.heal_now().unwrap().unwrap().answer == HealAnswer::Back {
        went_back(counts.safe_step);
    }
    assert_eq!(
        *machine.differ.lock().unwrap(),
        vec![],
        "page, byte written, byte found, with nothing gone back from"
    );
    machine.has(&machine.bytes(), "at the end");
    let counts = healing.heal_counts().unwrap();
    println!(
        "virtax-try: {hits} pages hit in {} steps: {} made again, {} parity pages, {} steps back, {} folds given up",
        counts.steps_made,
        counts.rebuilt,
        counts.parity_made,
        counts.stepped_back,
        counts.folds_given_up
    );
    assert!(counts.rebuilt > 0 && counts.parity_made > 0 && counts.stepped_back > 0);
    assert_eq!((counts.stopped, counts.not_ours), (0, 0));
    assert_eq!(wrong_group(&name), None);
    healed(healing.heal_off());
    machine.has(&machine.bytes(), "healing off");
    removed(&control, vec![(region, mapping)]);
}
