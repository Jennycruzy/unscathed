//! A machine whose memory is healed, step after step, under work that knows its
//! own results (try/unbroken.c), its disks served by a storage server in a
//! process of its own and its net on a tap: what it does is let out only once
//! its step is safe, a page of a safe step that is lost comes back without its
//! noticing, and an order that cannot be carried out meanwhile says so.
//!
//! Each needs a kernel that can mark a lost page, the host module built with
//! its test hooks, and root: `try/heal` boots one and runs them there.
#![cfg(target_arch = "x86_64")]

#[path = "heal/common.rs"]
mod common;

use std::time::{Duration, Instant};

use common::{Numbered, Shape, Try, Waiting, hook, wanted};
use tonic::{Code, Status};
use virtax_vmm::healing_answer::State;
use virtax_vmm::*;

/// A step so long that few end while a test looks at one.
const LONG: u32 = 2_000;

fn number(name: &str, otherwise: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(otherwise)
}

/// That `answered` is a refusal of an order the machine is not fit for, which
/// says `why`.
#[track_caller]
fn refused<T: std::fmt::Debug>(answered: Result<T, Status>, why: &str) {
    let status = answered.expect_err("the order is refused");
    assert_eq!(status.code(), Code::FailedPrecondition, "{status}");
    assert!(status.message().contains(why), "{:?}", status.message());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn a_machine_stepped_a_thousand_times_under_load_runs_on() {
    let rounds = number("VIRTAX_TRY_STEPS", 1000);
    let mut tried = Try::boot().await;
    let numbered = Numbered::new();
    let mut asking = tried.works(Some(&numbered)).await;
    let first = asking.sound(None, &tried.vmm.console);
    let off = tried.vmm.healing().await;
    assert_eq!(off.state(), State::Off);

    tried.vmm.heal(100).await.expect("healing is turned on");
    let on = tried.vmm.healing().await;
    assert_eq!(on.state(), State::On);
    assert!(
        on.safe_step >= 1,
        "on before its first step is safe: {on:?}"
    );
    assert!(on.parity_pages > 0 && on.interval_ms == 100, "{on:?}");
    let started = Instant::now();
    let mut told = first;
    let (mut frames, mut bytes) = (0, 0);
    let last = loop {
        let healing = tried.vmm.healing().await;
        assert_eq!(healing.state(), State::On, "{healing:?}");
        frames = frames.max(healing.pending_frames);
        bytes = bytes.max(healing.pending_write_bytes);
        if healing.steps_safe >= rounds {
            break healing;
        }
        assert!(
            started.elapsed() < Duration::from_secs(600),
            "the steps stand still: {healing:?}"
        );
        told = asking.sound(Some(told), &tried.vmm.console);
    };
    println!(
        "\nvirtax-try: {} steps safe in {:.1} s, the longest pause {} us; {last:?}",
        last.steps_safe,
        started.elapsed().as_secs_f64(),
        last.pause_us_max
    );
    assert!(last.steps_made >= last.steps_safe && last.step > last.safe_step);
    assert!(last.pause_us_last > 0 && last.pause_us_max >= last.pause_us_last);
    assert!(last.safe_us_last > 0 && last.patrolled > 0);
    assert!(frames > 0, "no frame was ever seen pending");
    assert!(bytes > 0, "no write was ever seen pending");
    assert_eq!((last.frames_not_sent, last.silent), (0, 0), "{last:?}");

    tried
        .vmm
        .heal_no_more()
        .await
        .expect("healing is turned off");
    let off = tried.vmm.healing().await;
    assert_eq!((off.state(), off.pending_frames), (State::Off, 0));
    // Its frames and its writes go straight out again.
    let heard = numbered.number();
    numbered.beyond(heard + 100).await;
    asking.sound(Some(told), &tried.vmm.console);
    // And on once more: nothing of the first time is in the way.
    tried
        .vmm
        .heal(100)
        .await
        .expect("healing is turned on again");
    tried
        .vmm
        .healing_until("steps are taken again", |healing| healing.safe_step >= 10)
        .await;
    asking.sound(Some(told), &tried.vmm.console);
    numbered.number();
    tried.end().await;
}

/// The steps are long, and most pages are made again before the one under way
/// ends: the module's own signal has them found, and no step.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn a_hit_on_a_safe_page_is_not_noticed_by_the_guest() {
    let hits = number("VIRTAX_TRY_HITS", 50);
    let mut tried = Try::boot().await;
    let numbered = Numbered::new();
    let mut asking = tried.works(Some(&numbered)).await;
    tried.vmm.heal(LONG).await.expect("healing is turned on");
    let mut told = asking.sound(None, &tried.vmm.console);
    let mut page = 0;
    let (mut slowest, mut between) = (Duration::ZERO, 0);
    for hit in 1..=hits {
        let steps = tried.vmm.healing().await.steps_made;
        // From all over the memory, the kernel's pages and the program's.
        page = tried.hit("safe", (page + 1021) % 60_000);
        let lost = Instant::now();
        let healing = tried
            .vmm
            .healing_until("the page is made again", |healing| healing.rebuilt >= hit)
            .await;
        slowest = slowest.max(lost.elapsed());
        between += u64::from(healing.steps_made == steps);
        if hit % 10 == 0 {
            told = asking.sound(Some(told), &tried.vmm.console);
        }
    }
    let healing = tried.vmm.healing().await;
    println!(
        "\nvirtax-try: {hits} safe pages lost, each made again within {slowest:?}, {between} between two steps: {healing:?}"
    );
    assert!(
        between * 2 > hits,
        "the steps found them, and not the signal"
    );
    assert_eq!(healing.state(), State::On);
    assert!(
        healing.hits_found >= hits && healing.last_bad_frame > 0,
        "{healing:?}"
    );
    assert!(healing.retired_frames >= hits, "{healing:?}");
    asking.sound(Some(told), &tried.vmm.console);
    // What its steps let out is whole as well.
    tried
        .vmm
        .heal_no_more()
        .await
        .expect("healing is turned off");
    let heard = numbered.number();
    numbered.beyond(heard).await;
    tried.end().await;
}

/// The parity of a group is made again too, and the machine is none the wiser.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn a_hit_on_the_parity_is_made_again_while_the_machine_runs() {
    let mut tried = Try::boot().await;
    let mut asking = tried.works(None).await;
    tried.vmm.heal(LONG).await.expect("healing is turned on");
    let before = tried.vmm.healing().await.parity_made;
    tried.hit("parity", 3);
    tried
        .vmm
        .healing_until("the parity is made again", |healing| {
            healing.parity_made > before
        })
        .await;
    let told = asking.sound(None, &tried.vmm.console);
    asking.sound(Some(told), &tried.vmm.console);
    tried.end().await;
}

/// While a step is being made safe nothing it did is outside, nor what the
/// machine does meanwhile: no frame at the host's end of the tap, no write in
/// what the storage server wrote, though the machine was told the write is on
/// its disk. All of it is there once its step is safe.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn what_a_step_did_is_seen_outside_only_once_the_step_is_safe() {
    let mut tried = Try::boot().await;
    let numbered = Numbered::new();
    let _asking = tried.works(Some(&numbered)).await;
    // The steps held below last longer than the machine waits for a neighbour
    // to answer, and it would drop what it has for the host.
    let tap = format!("/sys/class/net/{}/address", wanted("VIRTAX_TRY_TAP"));
    let host = std::fs::read_to_string(tap).expect("the tap's address");
    let knows = format!(
        "arp -s {} {} && echo kn-$((4+5))",
        common::HOST,
        host.trim()
    );
    let said = tried.vmm.console.runs(&knows).await;
    assert!(said.contains("kn-9"), "{said}");
    tried.vmm.heal(LONG).await.expect("healing is turned on");
    let word = |round: u32, when: &str| format!("{when}-{round}-{}", std::process::id());
    let writes =
        |word: &str| format!("yes {word} | head -c 65536 >/{word}; sync; cat /{word} | wc -c");
    for round in 0..3 {
        // A step has just begun, and is long enough for the write.
        let before = tried.vmm.healing().await.steps_safe;
        tried
            .vmm
            .healing_until("a step is let out", |healing| healing.steps_safe > before)
            .await;
        let of_the_step = word(round, "in-the-step");
        let said = tried.vmm.console.runs(&writes(&of_the_step)).await;
        assert!(said.contains("65536"), "{said}");
        let waiting = Waiting::at("hold_heal_safe_read");
        waiting.reached().await;
        // The step before was let out before this one was cut.
        let settled = settled(&numbered).await;

        let since = word(round, "meanwhile");
        let said = tried.vmm.console.runs(&writes(&since)).await;
        assert!(said.contains("65536"), "{said}");
        tokio::time::sleep(Duration::from_millis(200)).await;
        let healing = tried.vmm.healing().await;
        assert_eq!(healing.steps_safe + 1, healing.steps_made, "{healing:?}");
        assert!(
            healing.pending_frames > 0 && healing.pending_write_bytes > 0,
            "{healing:?}"
        );
        assert_eq!(
            numbered.number(),
            settled,
            "a frame of a step not safe is out"
        );
        for word in [&of_the_step, &since] {
            assert!(
                !tried.stored.has(word.as_bytes()),
                "{word}, written in a step not safe, is on the disk"
            );
        }
        drop(waiting);
        numbered.beyond(settled + 100).await;
        for word in [&of_the_step, &since] {
            let started = Instant::now();
            while !tried.stored.has(word.as_bytes()) {
                assert!(started.elapsed() < common::PATIENCE, "{word} never lands");
            }
        }
    }
    tried.end().await;
}

/// The last number heard, once what was let out has all come.
async fn settled(numbered: &Numbered) -> u64 {
    let mut last = numbered.number();
    loop {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let now = numbered.number();
        if now == last {
            return now;
        }
        last = now;
    }
}

/// A page written since the safe step is lost: the machine must not go on from
/// it, and does not. What it did since is not let out.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn a_hit_above_the_safe_step_stops_the_machine_and_lets_nothing_out() {
    let mut tried = Try::boot().await;
    let numbered = Numbered::new();
    let _asking = tried.works(Some(&numbered)).await;
    tried.vmm.heal(LONG).await.expect("healing is turned on");
    let safe = tried.vmm.healing().await.safe_step;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let heard = numbered.number();
    tried.hit("own", 0);
    let why = tried.vmm.ended().await;
    println!("\nvirtax-try: {why}");
    assert!(
        why.contains("a page the machine wrote since its last safe step was lost")
            && why.contains(&format!("go back to step {safe}")),
        "{why:?}"
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(numbered.number(), heard, "what it did since got out");
    // The vmm may run a machine over the same disks again.
    let from = tried.vmm.console.seen().len();
    tried
        .vmm
        .client
        .start(StartRequest::default())
        .await
        .expect("the machine starts again");
    tried.vmm.console.wait_since("virtax-guest: up", from).await;
    tried.end().await;
}

/// More was lost than its parity can make again: the machine stops, and says
/// what was lost.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn a_page_and_its_parity_lost_at_once_stop_the_machine_with_the_reason() {
    let mut tried = Try::boot().await;
    let _asking = tried.works(None).await;
    tried.vmm.heal(LONG).await.expect("healing is turned on");
    // The parity's loss is told to no one, so that nothing makes it again
    // before the page needs it. Page i of a region of n is in group i modulo
    // n / 8 (heal/docs/healing.md).
    let page = 4096;
    let group = page % (common::MEMORY / 4096 / 8);
    tried.destroys("heal_change", "parity", group);
    tried.destroys("heal_hit", "safe", page);
    let why = tried.vmm.ended().await;
    println!("\nvirtax-try: {why}");
    assert!(why.contains("were lost at once"), "{why:?}");
    tried.end().await;
}

/// More than may be pending, a ring waits; and a frame its tap takes no more is
/// dropped as on a wire, and counted. The machine works on through both.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn a_ring_that_waits_and_a_frame_that_is_not_sent_are_counted() {
    let mut tried = Try::boot().await;
    let numbered = Numbered::new();
    let mut asking = tried.works(Some(&numbered)).await;
    tried.vmm.heal(LONG).await.expect("healing is turned on");
    tried
        .vmm
        .healing_until("a ring waits", |healing| healing.ring_waits > 0)
        .await;
    tried
        .vmm
        .heal_no_more()
        .await
        .expect("healing is turned off");
    let told = asking.sound(None, &tried.vmm.console);

    tried.vmm.heal(100).await.expect("healing is turned on");
    let tap = |state: &str| {
        let set = std::process::Command::new("ip")
            .args(["link", "set", &wanted("VIRTAX_TRY_TAP"), state])
            .status();
        assert!(
            set.is_ok_and(|status| status.success()),
            "the tap is {state}"
        );
    };
    tap("down");
    tried
        .vmm
        .healing_until("a frame is not sent", |healing| healing.frames_not_sent > 0)
        .await;
    tap("up");
    asking.sound(Some(told), &tried.vmm.console);
    assert_eq!(tried.vmm.healing().await.state(), State::On);
    tried.end().await;
}

/// Stopped or restarted, a healed machine has on its disk what it was told is
/// there, though its step is far from its end.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn what_a_machine_wrote_last_is_on_its_disk_when_it_restarts_or_is_stopped() {
    let mut tried = Try::boot().await;
    tried.vmm.heal(LONG).await.expect("healing is turned on");
    tried
        .vmm
        .console
        .runs("echo of-the-restart >/last; sync")
        .await;
    let from = tried.vmm.console.seen().len();
    tried.vmm.console.type_line("reboot -f").await;
    tried.vmm.console.wait_since("virtax-guest: up", from).await;
    let said = tried.vmm.console.runs("cat /last").await;
    assert!(said.contains("of-the-restart"), "{said}");
    assert_eq!(
        tried.vmm.healing().await.state(),
        State::Off,
        "a machine that restarts is healed when it is told to be again"
    );

    tried
        .vmm
        .heal(LONG)
        .await
        .expect("healing is turned on again");
    tried
        .vmm
        .console
        .runs("echo of-the-stop >/last; sync")
        .await;
    let client = &mut tried.vmm.client;
    client.stop(StopRequest::default()).await.expect("it stops");
    let from = tried.vmm.console.seen().len();
    let client = &mut tried.vmm.client;
    client
        .start(StartRequest::default())
        .await
        .expect("it starts");
    tried.vmm.console.wait_since("virtax-guest: up", from).await;
    let said = tried.vmm.console.runs("cat /last").await;
    assert!(said.contains("of-the-stop"), "{said}");
    tried.end().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn save_resize_plug_and_unplug_are_refused_while_healing() {
    const WHY: &str = "the machine's memory is being healed: turn healing off first";
    let mut tried = Try::boot().await;
    tried.vmm.heal(100).await.expect("healing is turned on");
    let client = &mut tried.vmm.client;
    let resize = ResizeRequest {
        cpus: Some(1),
        memory: None,
    };
    let plug = || PlugRequest {
        plug: Some(plug_request::Plug::Block(PlugBlock {
            block: Some(virtax_machine::proto::Block {
                name: "more".into(),
                volume: "volume-more".into(),
            }),
            file: None,
        })),
    };
    let unplug = UnplugRequest {
        unplug: Some(unplug_request::Unplug::Block("second".into())),
    };
    refused(client.resize(resize).await, WHY);
    refused(client.plug(plug()).await, WHY);
    refused(client.unplug(unplug.clone()).await, WHY);
    client.pause(PauseRequest {}).await.expect("it pauses");
    refused(client.save(SaveRequest {}).await, WHY);
    client.resume(ResumeRequest {}).await.expect("it goes on");
    client
        .throttle(ThrottleRequest { share: 0.5 })
        .await
        .expect("a healed machine is throttled as any");
    let steps = tried.vmm.healing().await.safe_step;
    tried
        .vmm
        .healing_until("a throttled machine's steps go on", |healing| {
            healing.safe_step > steps + 3
        })
        .await;
    let client = &mut tried.vmm.client;
    let free = ThrottleRequest { share: 1.0 };
    client.throttle(free).await.expect("it runs freely");

    tried
        .vmm
        .heal_no_more()
        .await
        .expect("healing is turned off");
    let client = &mut tried.vmm.client;
    client.resize(resize).await.expect("it is resized");
    client.plug(plug()).await.expect("a block is plugged in");
    client.unplug(unplug).await.expect("a block is taken away");
    client.pause(PauseRequest {}).await.expect("it pauses");
    client
        .save(SaveRequest {})
        .await
        .expect("its state is taken");
    client.resume(ResumeRequest {}).await.expect("it goes on");
    tried.vmm.console.runs("ls /").await;
    tried.end().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn healing_is_refused_for_a_machine_with_a_disk_the_storage_server_does_not_serve() {
    let mut tried = Try::shaped(Shape {
        host_disks: true,
        ..Shape::default()
    })
    .await;
    refused(tried.vmm.heal(100).await, "is a file of this host's");
    assert_eq!(tried.vmm.healing().await.state(), State::Off);
    tried.vmm.console.runs("ls /").await;
    tried.end().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn healing_is_refused_for_a_machine_of_two_processors() {
    let mut tried = Try::shaped(Shape {
        cpus: 2,
        ..Shape::default()
    })
    .await;
    refused(
        tried.vmm.heal(100).await,
        "only a machine of one processor is healed: this one has 2",
    );
    tried.end().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn healing_is_refused_for_memory_that_is_not_the_host_modules() {
    let mut tried = Try::shaped(Shape {
        plain_memory: true,
        ..Shape::default()
    })
    .await;
    refused(tried.vmm.heal(100).await, "is not the host module's");
    tried.end().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn an_order_to_heal_that_makes_no_sense_as_the_machine_stands_is_refused() {
    let mut tried = Try::boot().await;
    for interval in [0, 9, 2_001] {
        let status = tried.vmm.heal(interval).await.expect_err("no such step");
        assert_eq!(status.code(), Code::InvalidArgument, "{status}");
    }
    refused(tried.vmm.heal_no_more().await, "is not being healed");
    let client = &mut tried.vmm.client;
    client.pause(PauseRequest {}).await.expect("it pauses");
    let status = tried.vmm.heal(100).await.expect_err("it does not run");
    assert_eq!(status.code(), Code::FailedPrecondition, "{status}");
    let client = &mut tried.vmm.client;
    client.resume(ResumeRequest {}).await.expect("it goes on");

    // What the module refuses is said in its words, and the machine runs on.
    std::fs::write(hook("heal_no_erms"), "1").expect("the hook");
    let answered = tried.vmm.heal(100).await;
    std::fs::write(hook("heal_no_erms"), "0").expect("the hook");
    refused(answered, "this host cannot heal memory");
    // The parity finds no room: healing is not on, and can be asked for again.
    std::fs::write(hook("fail_heal_alloc"), "40").expect("the hook");
    let answered = tried.vmm.heal(100).await;
    std::fs::write(hook("fail_heal_alloc"), "0").expect("the hook");
    refused(answered, "");
    assert_eq!(tried.vmm.healing().await.state(), State::Off);
    tried.vmm.console.runs("ls /").await;

    tried.vmm.heal(100).await.expect("healing is turned on");
    refused(tried.vmm.heal(100).await, "is being healed already");
    tried.end().await;
}

/// Paused by an order, the machine takes no step and runs nothing, for longer
/// than many steps are; the order finds the step under way let out, and the
/// steps go on once it is resumed.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn a_pause_order_stops_stepping_and_quiet_resume_never_runs_a_paused_machine() {
    let mut tried = Try::boot().await;
    let numbered = Numbered::new();
    let mut asking = tried.works(Some(&numbered)).await;
    tried.vmm.heal(100).await.expect("healing is turned on");
    let mut told = asking.sound(None, &tried.vmm.console);
    for round in 0..20 {
        let client = &mut tried.vmm.client;
        client.pause(PauseRequest {}).await.expect("it pauses");
        let paused = tried.vmm.healing().await;
        assert_eq!(
            paused.steps_made, paused.steps_safe,
            "a step is left halfway: {paused:?}"
        );
        // The next step is long due by now, and is not taken.
        tokio::time::sleep(Duration::from_millis(250)).await;
        // A page lost meanwhile is healed, and wakes the steps' thread.
        if round % 10 == 0 {
            tried.hit("safe", 5000 + round);
            tried
                .vmm
                .healing_until("healed while paused", |healing| {
                    healing.rebuilt > paused.rebuilt
                })
                .await;
        }
        assert!(!asking.answers(), "a paused machine answers");
        let still = tried.vmm.healing().await;
        assert_eq!(still.steps_made, paused.steps_made, "{still:?}");
        let client = &mut tried.vmm.client;
        client.resume(ResumeRequest {}).await.expect("it goes on");
        tried
            .vmm
            .healing_until("the steps go on", |healing| {
                healing.steps_safe > paused.steps_safe
            })
            .await;
        told = asking.sound(Some(told), &tried.vmm.console);
    }
    numbered.number();
    tried.end().await;
}

/// Memory the machine says is free stays where it is while the memory is
/// healed: the module gives none of it back, and the machine works on.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn a_healed_machine_that_reports_free_memory_gives_none_back() {
    let mut tried = Try::boot().await;
    let console = &tried.vmm.console;
    console
        .runs("mkdir -p /dev/shm; mount -t tmpfs shm /dev/shm")
        .await;
    let fill = "dd if=/dev/zero of=/dev/shm/fill bs=1M count=80 2>/dev/null";
    let empty = tried.held();
    console.runs(fill).await;
    let full = tried.held();
    println!("\nvirtax-try: {empty} bytes held, then {full}");
    console.runs("rm /dev/shm/fill").await;
    tried.held_below(full - (32 << 20)).await;

    console.runs(fill).await;
    tried.vmm.heal(100).await.expect("healing is turned on");
    let full = tried.held();
    let console = &tried.vmm.console;
    console.runs("rm /dev/shm/fill; sleep 6").await;
    let held = tried.held();
    assert!(held >= full, "of {full} bytes {held} are left");
    let mut asking = tried.works(None).await;
    let told = asking.sound(None, &tried.vmm.console);
    asking.sound(Some(told), &tried.vmm.console);
    tried.end().await;
}

/// The median, the 99th of 100 and the largest of `all`.
fn spread(all: &mut [u64]) -> String {
    all.sort_unstable();
    let at = |share: usize| all.get((all.len() * share / 100).min(all.len().saturating_sub(1)));
    format!(
        "{:?}/{:?}/{:?} of {}",
        at(50).copied().unwrap_or(0),
        at(99).copied().unwrap_or(0),
        all.last().copied().unwrap_or(0),
        all.len()
    )
}

impl Try {
    /// The pause and the making safe of each step taken in `within`, as the vmm
    /// counts them.
    async fn steps(&mut self, within: Duration) -> (Vec<u64>, Vec<u64>) {
        let (mut pauses, mut safe, mut last) = (Vec::new(), Vec::new(), 0);
        let started = Instant::now();
        while started.elapsed() < within {
            let healing = self.vmm.healing().await;
            if healing.steps_safe > last && healing.steps_safe == healing.steps_made {
                last = healing.steps_safe;
                pauses.push(healing.pause_us_last);
                safe.push(healing.safe_us_last);
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        (pauses, safe)
    }

    /// Megabytes a second the machine sends over TCP and writes to its disk,
    /// and how many of 4 KiB it writes one by one a second, each for some
    /// seconds.
    async fn carries(&self) -> (f64, f64, f64) {
        let listener = std::net::TcpListener::bind((common::HOST, 0)).expect("the host's address");
        let port = listener.local_addr().expect("its address").port();
        let taking = tokio::task::spawn_blocking(move || {
            use std::io::Read;
            let mut from = listener.accept().expect("the machine connects").0;
            from.set_read_timeout(Some(Duration::from_secs(20)))
                .expect("a time to wait");
            let (started, mut piece, mut taken) = (Instant::now(), vec![0; 1 << 20], 0);
            while let Ok(read @ 1..) = from.read(&mut piece) {
                taken += read;
            }
            taken as f64 / 1e6 / started.elapsed().as_secs_f64()
        });
        let console = &self.vmm.console;
        console
            .runs(&format!("timeout 5 nc {} {port} </dev/zero", common::HOST))
            .await;
        let sent = taking.await.expect("it is heard");
        let written = self.writes("bs=64k count=1536 oflag=direct").await;
        let small = self.writes("bs=4k count=8192 oflag=direct").await;
        (sent, written, small * 1e6 / 4096.0)
    }

    /// Megabytes a second the machine writes to a file `as_` says.
    async fn writes(&self, as_: &str) -> f64 {
        let started = Instant::now();
        let said = self
            .vmm
            .console
            .runs(&format!(
                "rm -f /written; timeout 5 dd if=/dev/zero of=/written {as_} 2>/dev/null; echo =$(wc -c </written)="
            ))
            .await;
        let took = started.elapsed().as_secs_f64();
        let bytes = said
            .rsplit('=')
            .nth(1)
            .and_then(|bytes| bytes.parse::<u64>().ok());
        bytes.unwrap_or_else(|| panic!("{said}")) as f64 / 1e6 / took
    }
}

/// The faults KVM has mapped a page for, of every machine this kernel runs.
fn page_faults() -> u64 {
    std::fs::read_to_string("/sys/kernel/debug/kvm/pf_fixed")
        .ok()
        .and_then(|count| count.trim().parse().ok())
        .expect("KVM's counts, in debugfs")
}

/// What the steps cost the machine: how long each holds it, idle and at work.
/// It holds nothing to a bound: the host it runs on is shared.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn what_the_steps_cost_is_told() {
    let within = Duration::from_secs(number("VIRTAX_TRY_SECONDS", 10));
    let mut tried = Try::boot().await;
    for works in [false, true] {
        let numbered = Numbered::new();
        let mut asking = None;
        if works {
            asking = Some(tried.works(Some(&numbered)).await);
        }
        // At work, steps of 20 ms leave a machine two hypervisors deep no time
        // for more than its page faults.
        let shortest = if works { None } else { Some(Some(20)) };
        let intervals = [None, Some(1000), Some(300), Some(100)];
        for interval in intervals.into_iter().chain(shortest) {
            if let Some(interval) = interval {
                tried.vmm.heal(interval).await.expect("healing is on");
            }
            let before = asking
                .as_mut()
                .map(|asking| asking.sound(None, &tried.vmm.console));
            let (started, faults) = (Instant::now(), page_faults());
            let (mut pauses, mut safe) = tried.steps(within).await;
            let faults = (page_faults() - faults) as f64 / started.elapsed().as_secs_f64();
            let healing = tried.vmm.healing().await;
            println!(
                "virtax-try: {}, a step every {interval:?} ms: median/p99/largest us: pause {} safe {}; {faults:.0} page faults of its a second; {healing:?}",
                if works { "at work" } else { "idle" },
                spread(&mut pauses),
                spread(&mut safe),
            );
            if let (Some(asking), Some(before)) = (&mut asking, before) {
                let after = asking.sound(None, &tried.vmm.console);
                let seconds = (after.now - before.now) as f64 / 1e9;
                let each = |now: u64, then: u64| (now - then) as f64 / seconds;
                println!(
                    "virtax-try:   its work a second, for {seconds:.1} s: {:.0} sums, {:.0} sleeps of 1 ms, {:.1} pieces to the disk; its longest sleep {} us, its clock once not read for {} us",
                    each(after.sums, before.sums),
                    each(after.sleeps, before.sleeps),
                    each(after.disk, before.disk),
                    after.late / 1000,
                    after.gap / 1000
                );
            }
            if interval.is_some() {
                tried.vmm.heal_no_more().await.expect("healing is off");
            }
        }
        numbered.number();
    }
    tried.end().await;
}

/// What the machine carries over its net and to its disk, healed and not.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn what_a_healed_machine_carries_is_told() {
    let mut tried = Try::boot().await;
    for turn in 0..3 {
        for interval in [None, Some(1000), Some(300), Some(100)] {
            if let Some(interval) = interval {
                tried.vmm.heal(interval).await.expect("healing is on");
            }
            let (sent, written, small) = tried.carries().await;
            println!(
                "virtax-try: carried, turn {turn}, a step every {interval:?} ms: {sent:.1} MB/s over TCP, {written:.1} MB/s to the disk, {small:.0} writes of 4 KiB one by one a second"
            );
            if interval.is_some() {
                tried.vmm.heal_no_more().await.expect("healing is off");
            }
        }
    }
    tried.end().await;
}
