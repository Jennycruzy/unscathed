//! Freezing the step a machine writes in and making it safe while it writes
//! on: what a step wrote is taken into the parity of its groups, and what was
//! safe before stays so until all of it is.

use super::*;

/// Freezes the open step and makes it safe: its number.
pub(super) fn step(memory: &Memory) -> u64 {
    let frozen = healed(memory.heal_step()).step;
    assert_eq!(healed(memory.heal_safe(frozen)).step, frozen);
    frozen
}

/// A healing call that is not refused, but says that the memory must go back.
pub(super) fn goes_back(answer: std::io::Result<Result<Healed, HealFailure>>) -> Healed {
    let healed = answer
        .expect("the test machine can do this")
        .expect("the call is not refused");
    assert_eq!(healed.answer, HealAnswer::Back);
    healed
}

/// A healing call that is not refused, but says that healing has stopped, and
/// the memory that it is for that.
pub(super) fn stops(
    memory: &Memory,
    answer: std::io::Result<Result<Healed, HealFailure>>,
    why: HealStop,
) {
    let healed = answer
        .expect("the test machine can do this")
        .expect("the call is not refused");
    assert_eq!(healed.answer, HealAnswer::Stopped);
    let counts = memory.heal_counts().expect("the test machine can do this");
    assert_eq!(
        (counts.state, counts.stopped, counts.stopped_for),
        (HealState::Stopped, 1, Some(why))
    );
}

/// A region whose every page is written, healing, its first step safe.
pub(super) fn on(control: &Opened, size: u64, name: &str) -> (Region, Mapping) {
    let (region, mapping) = mapped(control, size, &[], name);
    for index in 0..size {
        // The last of each group apart from the others, so that no group is
        // all zeros together.
        let last = u8::from(index + size.div_ceil(8) >= size) << 7;
        mapping.write(index, (index as u8 | 1) ^ last);
    }
    built(&mapping.memory);
    assert_eq!(step(&mapping.memory), 1);
    assert_eq!(
        mapping
            .memory
            .heal_counts()
            .expect("the test machine can do this")
            .state,
        HealState::On
    );
    (region, mapping)
}

/// Three steps, the last with pages no layer had before and none in some
/// groups: each made safe goes through as many pages as it wrote, every group
/// is right after it, and only the groups it wrote for the first time have a
/// parity page more. Healing is on once the first is safe. Turned off, the
/// region has every byte, in the layers it had before.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_step_made_safe_changes_parity_only_for_the_pages_it_wrote() {
    test_hooks();
    // 26 groups; the pages of the first 64 are of the base.
    const REGION: u64 = 203;
    let control = crate::common::open().unwrap();
    let base = Base::imported(&control, "heal-step", 64);
    let name = format!("heal-step-{}", std::process::id());
    let over = std::slice::from_ref(&base.layer);
    let (region, mapping) = mapped(&control, REGION, over, &name);
    let (before, many) = (told(&control, &region), layers(&control));
    built(&mapping.memory);
    let mut expected = bytes_of(&control, &region, REGION);
    for (at, wrote) in [vec![1, 2, 27, 202], vec![], vec![1, 99, 100, 125]]
        .iter()
        .enumerate()
    {
        let number = at as u64 + 1;
        for &index in wrote {
            mapping.write(index, 0x10 + number as u8);
            expected[(index * PAGE) as usize + 100] = 0x10 + number as u8;
        }
        assert_eq!(healed(mapping.memory.heal_step()).step, number);
        let counts = mapping.memory.heal_counts().unwrap();
        assert_eq!((counts.step, counts.safe_step), (number + 1, number - 1));
        assert_eq!((counts.steps_made, counts.steps_safe), (number, number - 1));
        // Written since the freeze: of the step after, and in no parity yet.
        mapping.write(60, 0x20 + number as u8);
        expected[60 * PAGE as usize + 100] = 0x20 + number as u8;
        let pages = wrote.len() as u64 + u64::from(number > 1);
        let safe = healed(mapping.memory.heal_safe(number));
        assert_eq!((safe.step, safe.pages), (number, pages), "step {number}");
        let counts = mapping.memory.heal_counts().unwrap();
        assert_eq!(counts.state, HealState::On);
        assert_eq!((counts.steps_safe, counts.safe_step), (number, number));
        assert_eq!(counts.heal_layers, 1 + number);
        assert_eq!(counts.parity_pages, 26, "each group has bytes of the base");
        assert_eq!(wrong_group(&name), None, "step {number}");
        sees(&control, &region, &mapping, &expected, "a step made safe");
    }
    // Of the three steps and the open one 4, 1, 5 and 1.
    assert_eq!(healed(mapping.memory.heal_off()).pages, 11);
    assert_eq!(layers(&control), many);
    assert_eq!(told(&control, &region).own, before.own);
    sees(&control, &region, &mapping, &expected, "healing off");
    removed(&control, vec![(region, mapping)]);
    base.forgotten(&control);
}

/// One step writes a page twice, two pages of one group, a page that was all
/// zeros, and pages that leave their group all zeros together: its parity page
/// comes and goes with that.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_page_written_twice_in_one_group_in_one_step_leaves_parity_right() {
    test_hooks();
    // Eight groups.
    const REGION: u64 = 64;
    let control = crate::common::open().unwrap();
    let name = format!("heal-twice-{}", std::process::id());
    let (region, mapping) = mapped(&control, REGION, &[], &name);
    built(&mapping.memory);
    let parity_pages = || mapping.memory.heal_counts().unwrap().parity_pages;
    assert_eq!(parity_pages(), 0);
    // 3 and 11 are of one group, 4 of another.
    for (index, byte) in [(3, 0x31), (11, 0x32), (3, 0x33), (4, 0x34)] {
        mapping.write(index, byte);
    }
    step(&mapping.memory);
    assert_eq!((parity_pages(), wrong_group(&name)), (2, None));
    // The two of one group now have the same bytes.
    for (index, byte) in [(3, 0x35), (11, 0x31), (11, 0x35)] {
        mapping.write(index, byte);
    }
    step(&mapping.memory);
    assert_eq!((parity_pages(), wrong_group(&name)), (1, None));
    for (index, byte) in [(3, 0x35), (11, 0x35), (4, 0x34)] {
        assert_eq!(mapping.page(index)[100], byte, "page {index}");
    }
    removed(&control, vec![(region, mapping)]);
}

/// While a step is frozen and not yet safe there is no other to freeze, nor is
/// healing turned off; only that step is made safe, by one call at a time; and
/// made safe again it is said to be, with nothing gone through.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_step_is_frozen_only_once_the_one_before_it_is_safe() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-one-{}", std::process::id());
    let (region, mapping) = on(&control, 64, &name);
    let healing = &mapping.memory;
    let not_safe = Err(HealFailure::StepNotSafe);
    mapping.write(1, 0x41);
    let frozen = healed(healing.heal_step()).step;
    mapping.write(1, 0x42);
    assert_eq!(healing.heal_step().unwrap(), not_safe);
    assert_eq!(healing.heal_off().unwrap(), not_safe);
    for other in [frozen + 1, frozen + 2] {
        assert_eq!(
            healing.heal_safe(other).unwrap(),
            Err(HealFailure::NotHealing),
            "step {other}"
        );
    }
    let held = Hold::next("hold_heal_switch");
    std::thread::scope(|scope| {
        let making = scope.spawn(|| healing.heal_safe(frozen));
        held.reached();
        let answers = [healing.heal_safe(frozen), healing.heal_step()];
        drop(held);
        assert_eq!(healed(making.join().expect("the call ends")).pages, 1);
        for answer in answers {
            assert_eq!(answer.unwrap(), not_safe, "while it is made safe");
        }
    });
    let again = healed(healing.heal_safe(frozen));
    assert_eq!((again.step, again.pages), (frozen, 0));
    assert_eq!(healing.heal_counts().unwrap().steps_safe, 2);
    assert_eq!(wrong_group(&name), None);
    assert_eq!(mapping.page(1)[100], 0x42);
    healed(healing.heal_off());
    removed(&control, vec![(region, mapping)]);
}

/// The one call of healing this module has not: said by the kernel's word for
/// it, and nothing is changed.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_step_back_is_answered_as_a_call_the_module_does_not_have() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-no-back-{}", std::process::id());
    let (region, mapping) = on(&control, 64, &name);
    let error = mapping.memory.heal_back(1).unwrap_err();
    assert_eq!(error.raw_os_error(), Some(libc::EOPNOTSUPP));
    assert_eq!(mapping.memory.heal_counts().unwrap().state, HealState::On);
    assert_eq!(wrong_group(&name), None);
    removed(&control, vec![(region, mapping)]);
}

/// A page of the frozen step is lost once the group before its own has been
/// gone through: its bytes are not used, the step does not become safe, and
/// the parity stays that of the step before. The machine sees that step's page
/// there, a read call of the region fails, and every call for a step says that
/// the memory must go back.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_page_lost_while_its_step_is_made_safe_never_reaches_parity() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-late-{}", std::process::id());
    let (region, mapping) = on(&control, 64, &name);
    let healing = &mapping.memory;
    for index in [1, 2] {
        mapping.write(index, 0x50);
    }
    let frozen = healed(healing.heal_step()).step;
    let held = Hold::next("hold_heal_safe_read");
    std::thread::scope(|scope| {
        let making = scope.spawn(|| healing.heal_safe(frozen));
        held.reached();
        hit(&name, "frozen", 2);
        drop(held);
        let back = goes_back(making.join().expect("the call ends"));
        assert_eq!(back.step, frozen - 1, "the safe step is the one before");
    });
    assert_eq!(wrong_group(&name), None);
    let counts = healing.heal_counts().unwrap();
    assert_eq!((counts.safe_step, counts.steps_safe), (1, 1));
    assert_eq!((counts.hits_found, counts.rebuilt), (1, 0));
    assert_eq!(
        (counts.last_bad_frame, counts.last_bad_index),
        (frame_hit(), 2)
    );
    assert_eq!(touch(&mapping, 2, None), Ok(3), "the safe step's page");
    assert_eq!(
        read_out_of(&control, &region, 40),
        Err(EHWPOISON),
        "what the region has is of two steps"
    );
    goes_back(healing.heal_step());
    goes_back(healing.heal_safe(frozen));
    goes_back(healing.heal_now());
    goes_back(healing.heal_off());
    assert_eq!(healing.heal_counts().unwrap().state, HealState::On);
    removed(&control, vec![(region, mapping)]);
}

/// Every page of the step has been read, and one is lost, and found by a touch
/// of it, before the step is switched in: the step does not become safe.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_hit_taken_between_the_last_read_and_the_switch_keeps_the_step_from_being_safe() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-switch-{}", std::process::id());
    let (region, mapping) = on(&control, 64, &name);
    let healing = &mapping.memory;
    mapping.write(9, 0x51);
    let frozen = healed(healing.heal_step()).step;
    let held = Hold::next("hold_heal_switch");
    std::thread::scope(|scope| {
        let making = scope.spawn(|| healing.heal_safe(frozen));
        held.reached();
        hit(&name, "frozen", 9);
        assert_eq!(touch(&mapping, 9, None), Ok(9), "the safe step's page");
        drop(held);
        goes_back(making.join().expect("the call ends"));
    });
    assert_eq!(wrong_group(&name), None);
    assert_eq!(healing.heal_counts().unwrap().safe_step, 1);
    removed(&control, vec![(region, mapping)]);
}

/// A page of the frozen step that the machine has written over since is lost:
/// the machine does not see it any more, but the step cannot be made safe
/// without it.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_page_lost_from_the_frozen_step_under_a_newer_one_keeps_the_step_from_being_safe() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-under-newer-{}", std::process::id());
    let (region, mapping) = on(&control, 64, &name);
    mapping.write(9, 0x52);
    let frozen = healed(mapping.memory.heal_step()).step;
    mapping.write(9, 0x53);
    hit(&name, "frozen", 9);
    assert_eq!(touch(&mapping, 9, None), Ok(0x53), "the open step's page");
    goes_back(mapping.memory.heal_safe(frozen));
    assert_eq!(wrong_group(&name), None);
    removed(&control, vec![(region, mapping)]);
}

/// The first step is not safe yet when a page of it is lost: there is no safe
/// step to go back to, and healing stops.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_page_lost_from_the_first_step_while_it_is_made_safe_stops_the_memory() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-first-{}", std::process::id());
    let (region, mapping) = mapped(&control, 64, &[], &name);
    built(&mapping.memory);
    mapping.write(9, 0x54);
    healed(mapping.memory.heal_step());
    hit(&name, "frozen", 9);
    stops(
        &mapping.memory,
        mapping.memory.heal_safe(1),
        HealStop::BeforeOn,
    );
    assert_eq!(mapping.memory.heal_counts().unwrap().before_on, 1);
    assert_eq!(touch(&mapping, 9, None), LOST);
    stops(
        &mapping.memory,
        mapping.memory.heal_step(),
        HealStop::BeforeOn,
    );
    healed(mapping.memory.heal_off());
    removed(&control, vec![(region, mapping)]);
}

/// A page that is safe, and that the step wrote anew, changed with nothing to
/// tell of it; and so did a parity page. Taking such bytes into the parity
/// would hide the change for ever: each is found by its sum, and made again
/// first.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_safe_page_or_parity_that_changed_unseen_is_made_again_before_a_step_is_taken_into_parity() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-unseen-{}", std::process::id());
    let (region, mapping) = on(&control, 64, &name);
    for index in [5, 6, 14] {
        mapping.write(index, 0x55);
    }
    change(&name, "safe", 5);
    change(&name, "parity", 6);
    step(&mapping.memory);
    let counts = mapping.memory.heal_counts().unwrap();
    assert_eq!((counts.rebuilt, counts.parity_made), (1, 1));
    assert_eq!((counts.silent, counts.hits_found), (2, 2));
    assert_eq!(wrong_group(&name), None);
    for index in [5, 6, 14] {
        assert_eq!(mapping.page(index)[100], 0x55);
    }
    removed(&control, vec![(region, mapping)]);
}

/// A memory of two regions, each with pages of its own.
pub(super) fn two(control: &Opened, size: u64, name: &str) -> (Vec<Region>, Mapping) {
    let regions: Vec<Region> = (0..2)
        .map(|at| {
            let region = control
                .create(Bytes(size * PAGE), &[], &own())
                .expect("the test machine can do this")
                .expect("the module takes it");
            control
                .map(&region.name, &memory(name), Bytes(at * size * PAGE))
                .expect("the test machine can do this")
                .expect("the module takes it");
            region
        })
        .collect();
    let mapping = Mapping::of(
        Memory::take(&memory(name))
            .expect("the test machine can do this")
            .expect("the memory is there"),
    );
    for index in 0..2 * size {
        mapping.write(index, index as u8 | 1);
    }
    (regions, mapping)
}

/// Two regions are one machine's memory. A step is made safe in both; and when
/// a page of it is lost from the one, once all of the other's are gone through,
/// it becomes safe in neither.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_step_of_two_regions_is_safe_in_both_or_in_neither() {
    test_hooks();
    const REGION: u64 = 40;
    let control = crate::common::open().unwrap();
    // Which region is gone through first is the module's to say.
    for lost_of in 0..2 {
        let name = format!("heal-both-{lost_of}-{}", std::process::id());
        let (regions, mapping) = two(&control, REGION, &name);
        let healing = &mapping.memory;
        built(healing);
        for index in [1, REGION + 1] {
            mapping.write(index, 0x56);
        }
        let first = healed(healing.heal_step()).step;
        assert_eq!(healed(healing.heal_safe(first)).pages, 2);
        let counts = healing.heal_counts().unwrap();
        assert_eq!((counts.state, counts.safe_step), (HealState::On, 1));
        assert_eq!((counts.steps_safe, counts.heal_layers), (1, 4));
        assert_eq!(wrong_group(&name), None);
        for index in [1, REGION + 1] {
            mapping.write(index, 0x57);
        }
        let second = healed(healing.heal_step()).step;
        let held = Hold::next("hold_heal_switch");
        let lost = lost_of * REGION + 1;
        std::thread::scope(|scope| {
            let making = scope.spawn(|| healing.heal_safe(second));
            held.reached();
            destroyed("heal_hit", &name, 1 - lost_of as u32, "frozen", 1);
            // The region mapped last is 0.
            assert_eq!(touch(&mapping, lost, None), Ok(0x56));
            drop(held);
            goes_back(making.join().expect("the call ends"));
        });
        assert_eq!(healing.heal_counts().unwrap().safe_step, 1);
        assert_eq!(wrong_group(&name), None, "each has the first step's parity");
        // Its frozen page is found as such only while it lies above the safe layers.
        destroyed("heal_hit", &name, lost_of as u32, "frozen", 1);
        drop(mapping);
        for region in &regions {
            control.remove(&region.name).unwrap().unwrap();
        }
    }
}

/// Each allocation in freezing a step of two regions, and in making it safe,
/// fails in its turn. The freeze then freezes neither region, and a step that
/// could not be made safe is frozen still, its parity that of the step before;
/// the same call succeeds once there is memory.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_step_that_runs_out_of_memory_at_any_point_changes_nothing() {
    test_hooks();
    const REGION: u64 = 24;
    let control = crate::common::open().unwrap();
    let name = format!("heal-step-short-{}", std::process::id());
    let (regions, mapping) = two(&control, REGION, &name);
    let healing = &mapping.memory;
    built(healing);
    step(healing);
    for index in [1, 2, 5, REGION + 1] {
        mapping.write(index, 0x58);
    }
    let expected: Vec<Vec<u8>> = regions
        .iter()
        .map(|region| bytes_of(&control, region, REGION))
        .collect();
    let many = layers(&control);
    let fail = |nth: u32| {
        std::fs::write(hook("fail_heal_alloc"), format!("{nth}\n")).expect("the module takes it");
    };
    let unchanged = |nth: u32, safe_step: u64| {
        assert_eq!(healing.heal_counts().unwrap().safe_step, safe_step);
        assert_eq!(wrong_group(&name), None, "allocation {nth}");
        for (region, expected) in regions.iter().zip(&expected) {
            assert!(
                &bytes_of(&control, region, REGION) == expected,
                "allocation {nth}"
            );
        }
    };
    let short = |answer: std::io::Result<Result<Healed, HealFailure>>| match answer {
        Err(error) => {
            assert_eq!(error.raw_os_error(), Some(libc::ENOMEM));
            None
        }
        Ok(done) => Some(done.expect("the call is not refused")),
    };
    let (mut in_step, mut in_safe) = (0, 0);
    let frozen = loop {
        fail(in_step + 1);
        if let Some(done) = short(healing.heal_step()) {
            break done.step;
        }
        in_step += 1;
        assert_eq!(layers(&control), many, "allocation {in_step}");
        assert_eq!(healing.heal_counts().unwrap().step, 2);
        unchanged(in_step, 1);
        assert!(in_step < 100, "a freeze makes that many at most");
    };
    unchanged(0, 1);
    loop {
        fail(in_safe + 1);
        if short(healing.heal_safe(frozen)).is_some() {
            break;
        }
        in_safe += 1;
        unchanged(in_safe, 1);
        assert!(in_safe < 100, "making it safe makes that many at most");
    }
    fail(0);
    unchanged(0, 2);
    // Of each region the chain, layer, marks and store of its freeze; and a
    // record and a parity page of each group written.
    assert_eq!((in_step, in_safe), (2 * 4, 3 * 2));
    drop(mapping);
    for region in &regions {
        control.remove(&region.name).unwrap().unwrap();
    }
}

/// The file whose call turned healing on goes while a step is frozen and not
/// yet safe: with nothing lost, all of it is kept, in the layers the worker
/// knew.
#[test]
#[ignore = "needs root and the host module loaded"]
fn closing_the_memory_with_a_step_frozen_keeps_what_both_steps_wrote() {
    test_hooks();
    let control = crate::common::open().unwrap();
    let name = format!("heal-close-step-{}", std::process::id());
    let (region, mapping) = mapped(&control, 64, &[], &name);
    let (before, many) = (told(&control, &region), layers(&control));
    let staying = Mapping::of(Memory::take(&memory(&name)).unwrap().unwrap());
    built(&mapping.memory);
    mapping.write(1, 0x59);
    mapping.write(2, 0x59);
    healed(mapping.memory.heal_step());
    mapping.write(2, 0x5a);
    let expected = bytes_of(&control, &region, 64);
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
    removed(&control, vec![(region, staying)]);
}

/// Threads write on, each its own pages, while step after step is frozen and
/// made safe: every group is right after each, and no write is lost.
#[test]
#[ignore = "needs root and the host module loaded"]
fn a_machine_that_writes_on_while_its_steps_are_made_safe_loses_no_write() {
    test_hooks();
    const REGION: u64 = 512;
    const WRITERS: u64 = 3;
    const ROUNDS: u32 = 40;
    let control = crate::common::open().unwrap();
    let name = format!("heal-steps-on-{}", std::process::id());
    let (region, mapping) = mapped(&control, REGION, &[], &name);
    built(&mapping.memory);
    let address = mapping.address();
    let ended = AtomicBool::new(false);
    let written: Vec<Vec<u8>> = std::thread::scope(|scope| {
        let (address, ended) = (&address, &ended);
        let writers: Vec<_> = (0..WRITERS)
            .map(|writer| {
                scope.spawn(move || {
                    let mut last = vec![0_u8; REGION.div_ceil(WRITERS) as usize];
                    let mut lost = Vec::new();
                    while !ended.load(Ordering::Relaxed) {
                        for (at, last) in last.iter_mut().enumerate() {
                            let index = writer + at as u64 * WRITERS;
                            if index >= REGION {
                                break;
                            }
                            // SAFETY: a byte of the live, writable mapping, which only this thread touches.
                            let byte = unsafe { address.0.add((index * PAGE) as usize + 100) };
                            // SAFETY: as above.
                            let found = unsafe { byte.read_volatile() };
                            if found != *last {
                                lost.push((index, *last, found));
                            }
                            *last = last.wrapping_add(1);
                            address.write(index, *last);
                        }
                    }
                    assert_eq!(lost, vec![], "page, byte written, byte found");
                    last
                })
            })
            .collect();
        let ending = Ending(ended);
        for _ in 0..ROUNDS {
            step(&mapping.memory);
            assert_eq!(wrong_group(&name), None);
        }
        drop(ending);
        writers
            .into_iter()
            .map(|writer| writer.join().expect("no write is lost"))
            .collect()
    });
    healed(mapping.memory.heal_off());
    for index in 0..REGION {
        let expected = written[(index % WRITERS) as usize][(index / WRITERS) as usize];
        assert_eq!(mapping.page(index)[100], expected, "page {index}");
    }
    removed(&control, vec![(region, mapping)]);
}
