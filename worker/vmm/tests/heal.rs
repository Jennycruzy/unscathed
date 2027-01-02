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

use common::{Checks, HOST, Hit, Numbered, Shape, Try, Waiting, Witness, hook, wanted};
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

/// An eighth of a machine's memory is lost at one instant, in one stretch and
/// time after time, while it works. Each group loses one page of each step, so
/// every page is made again, and the machine has what it wrote there.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn an_eighth_of_the_memory_lost_at_once_is_made_again() {
    let rounds = number("VIRTAX_TRY_STRETCHES", 10);
    let shape = Shape::default();
    let mut tried = Try::shaped(shape).await;
    tells_the_address(&tried).await;
    // Much of the memory holds something the machine can tell is right.
    let most = (common::memory_size() >> 20) * 2 / 5;
    let filled = format!(
        "mkdir -p /filled && mount -t tmpfs -o size={most}m none /filled && dd if=/dev/urandom of=/filled/it bs=1M count={most} 2>/dev/null"
    );
    tried.vmm.console.runs(&filled).await;
    let sum = async |tried: &Try| {
        let said = tried.vmm.console.runs("md5sum /filled/it").await;
        // The last of them: one before it may be of the command before.
        said.split_whitespace()
            .rfind(|word| word.len() == 32 && word.chars().all(|each| each.is_ascii_hexdigit()))
            .map(str::to_owned)
            .unwrap_or_else(|| panic!("no sum: {said}"))
    };
    let first = sum(&tried).await;
    let numbered = Numbered::of(shape.cpus);
    let mut asking = tried.works(Some(&numbered)).await;
    tried.vmm.heal(100).await.expect("healing is turned on");
    let mut told = asking.sound(None, &tried.vmm.console);
    let pages = tried.vmm.healing().await.parity_pages;
    let (mut lost, mut took) = (0, Vec::new());
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    for round in 1..=rounds {
        seed = seed.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(round);
        let before = tried.vmm.healing().await;
        let at = (seed >> 20) % (common::memory_size() / 4096 - pages);
        tried.loses_stretch(at, pages);
        let began = Instant::now();
        let safe: u64 = std::fs::read_to_string(hook("heal_hit_stretch"))
            .expect("how many were lost")
            .trim()
            .parse()
            .expect("a number");
        let healing = tried
            .vmm
            .healing_until("each page is made again", |healing| {
                healing.state() == State::Stopped || healing.rebuilt >= before.rebuilt + safe
            })
            .await;
        took.push(u64::try_from(began.elapsed().as_micros()).expect("a short time"));
        assert_eq!(healing.state(), State::On, "round {round}: {healing:?}");
        lost += safe;
        told = asking.sound(Some(told), &tried.vmm.console);
        assert_eq!(
            sum(&tried).await,
            first,
            "round {round}: what the memory holds"
        );
        numbered.number();
    }
    let healing = tried.vmm.healing().await;
    println!(
        "\nvirtax-try: {rounds} times {} MiB of {} MiB lost at once, {lost} pages made again, the machine went back {} times, {} frames heard, its longest sleep of 1 ms {} us: {healing:?}",
        (pages * 4096) >> 20,
        common::memory_size() >> 20,
        healing.stepped_back,
        numbered.number(),
        told.late / 1000,
    );
    println!(
        "virtax-try: all of it made again, median/p99/largest us: {}",
        spread(&mut took)
    );
    assert_eq!((healing.stopped, healing.silent), (0, 0), "{healing:?}");
    never_of_two_steps(&tried);
    tried.end().await;
}

/// No processor of the machine ran on over memory of two steps, with a page it
/// had written as it was before. Going back undoes what came of that in the
/// machine, and not what the machine said of it on its console meanwhile.
fn never_of_two_steps(tried: &Try) {
    let said = tried.vmm.console.seen();
    let wrong: Vec<_> = said
        .lines()
        .filter(|line| {
            ["BROKEN:", "Oops:", "BUG:"]
                .iter()
                .any(|word| line.contains(word))
        })
        .collect();
    assert!(wrong.is_empty(), "before it went back: {wrong:#?}");
}

/// What `command`, run on the host, says; it has to end well.
async fn said(command: &mut tokio::process::Command) -> String {
    let ran = command.output().await.expect("the program is on this host");
    let said = String::from_utf8_lossy(&ran.stdout).into_owned();
    let wrong = String::from_utf8_lossy(&ran.stderr);
    assert!(ran.status.success(), "{}: {said}{wrong}", ran.status);
    said
}

/// A PostgreSQL in the machine is given transfers by pgbench on the host, and an
/// eighth of the machine's memory is lost at once again and again. No connection
/// breaks, every transfer that was answered is there, once, and the books
/// balance.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, pgbench, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn a_database_under_load_loses_an_eighth_of_its_memory_and_no_transfer() {
    let seconds = number("VIRTAX_TRY_SECONDS", 30);
    let clients = number("VIRTAX_TRY_CLIENTS", 16).to_string();
    let shape = Shape {
        database: true,
        ..Shape::default()
    };
    let mut tried = Try::shaped(shape).await;
    tells_the_address(&tried).await;
    let told = tried
        .vmm
        .console
        .runs("mkdir -p /dev/shm && mount -t tmpfs shm /dev/shm; su postgres -c 'PATH=/usr/bin:/bin /usr/libexec/postgresql18/pg_ctl -D /data -w -l /data/log start'")
        .await;
    assert!(told.contains("server started"), "{told}");
    let host = |program: &str| {
        let mut command = tokio::process::Command::new(program);
        command.args(["-h", common::ADDRESS, "-U", "postgres"]);
        command.env("PGDATABASE", "postgres").kill_on_drop(true);
        command
    };
    said(host("pgbench").args(["-i", "-q", "-s", "2"])).await;
    // pgbench's own transfer, its statements sent as one: a client waits for one
    // answer, and holds no row locked meanwhile.
    let transfer = tried.stored.directory.path().join("transfer.sql");
    std::fs::write(
        &transfer,
        "\\set aid random(1, 100000 * :scale)\n\\set bid random(1, :scale)\n\\set tid random(1, 10 * :scale)\n\\set delta random(-5000, 5000)\n\
         BEGIN \\; UPDATE pgbench_accounts SET abalance = abalance + :delta WHERE aid = :aid \\; SELECT abalance FROM pgbench_accounts WHERE aid = :aid \\; UPDATE pgbench_tellers SET tbalance = tbalance + :delta WHERE tid = :tid \\; UPDATE pgbench_branches SET bbalance = bbalance + :delta WHERE bid = :bid \\; INSERT INTO pgbench_history (tid, bid, aid, delta, mtime) VALUES (:tid, :bid, :aid, :delta, CURRENT_TIMESTAMP) \\; END;\n",
    )
    .expect("the transfer is written");
    let bench = |seconds: u64| {
        let mut command = host("pgbench");
        command.args(["-n", "-c", &clients, "-j", "2", "-s", "2"]);
        command.args(["-T", &seconds.to_string(), "-f"]);
        command.arg(&transfer);
        command
    };
    let done = |said: &str| -> (u64, f64) {
        let after = |what: &str| {
            let at = said
                .find(what)
                .unwrap_or_else(|| panic!("no {what}: {said}"));
            said[at + what.len()..]
                .split_whitespace()
                .next()
                .expect("a number")
                .to_owned()
        };
        assert_eq!(after("number of failed transactions:"), "0", "{said}");
        (
            after("number of transactions actually processed:")
                .parse()
                .expect("a number"),
            after("tps =").parse().expect("a number"),
        )
    };
    let (mut answered, plain) = done(&said(&mut bench(seconds / 3)).await);
    tried.vmm.heal(0).await.expect("healing is turned on");
    let (more, healed) = done(&said(&mut bench(seconds / 3)).await);
    answered += more;

    let pages = tried.vmm.healing().await.parity_pages;
    let mut load = bench(seconds);
    let mut load = std::pin::pin!(said(&mut load));
    let (mut rounds, mut seed) = (0_u64, 0x9e37_79b9_7f4a_7c15_u64);
    let (began, mut last) = (Instant::now(), Duration::ZERO);
    let under = loop {
        if began.elapsed() > Duration::from_secs(seconds) {
            // The clients wait for the answers they are still owed.
            break load.await;
        }
        // Not at the very start, before the clients are there.
        let pause = tokio::time::sleep(Duration::from_millis(500));
        tokio::select! {
            said = &mut load => break said,
            () = pause => {}
        }
        seed = seed
            .wrapping_mul(0x5851_f42d_4c95_7f2d)
            .wrapping_add(rounds);
        let before = tried.vmm.healing().await.rebuilt;
        tried.loses_stretch((seed >> 20) % (common::memory_size() / 4096 - pages), pages);
        rounds += 1;
        let safe: u64 = std::fs::read_to_string(hook("heal_hit_stretch"))
            .expect("how many were lost")
            .trim()
            .parse()
            .expect("a number");
        // Not before the last is whole again: two of a group are lost for good.
        let healing = tried
            .vmm
            .healing_until("each page is made again", |healing| {
                healing.state() == State::Stopped || healing.rebuilt >= before + safe
            })
            .await;
        assert_eq!(healing.state(), State::On, "round {rounds}: {healing:?}");
        last = began.elapsed();
    };
    let clients_took = began.elapsed().as_secs_f64();
    let (more, lossy) = done(&under);
    answered += more;

    let healing = tried.vmm.healing().await;
    assert_eq!(healing.state(), State::On, "{healing:?}");
    let asked = "select (select count(*) from pgbench_history), (select sum(abalance) from pgbench_accounts), (select sum(tbalance) from pgbench_tellers), (select sum(bbalance) from pgbench_branches), (select sum(delta) from pgbench_history)";
    let books = said(host("psql").args(["-At", "-F", " ", "-c", asked])).await;
    let books: Vec<i64> = books
        .split_whitespace()
        .map(|sum| sum.parse().expect("a sum"))
        .collect();
    println!(
        "\nvirtax-try: a database lost {} MiB of {} MiB at once {rounds} times in {:.0} s and {clients} connections held for {clients_took:.0} s: {answered} transfers answered, {} in its books, sums {} {} {} {}; transfers a second {plain:.0} unhealed, {healed:.0} healed, {lossy:.0} healed with the losses; {healing:?}",
        (pages * 4096) >> 20,
        common::memory_size() >> 20,
        last.as_secs_f64(),
        books[0],
        books[1],
        books[2],
        books[3],
        books[4],
    );
    assert_eq!(
        u64::try_from(books[0]),
        Ok(answered),
        "transfers in its books"
    );
    assert!(books[1..].iter().all(|sum| *sum == books[1]), "{books:?}");
    assert!(rounds > 0 && healing.stepped_back > 0, "{healing:?}");
    // What its kernel found wrong in a step that was undone is undone too: it is
    // on the console, which is not kept back, and not in the kernel's own log.
    let log = tried
        .vmm
        .console
        .runs(
            "dmesg | grep -c 'BUG\\|WARNING\\|Oops\\|I/O error\\|EXT4-fs error' | sed s/^/found-/",
        )
        .await;
    assert!(
        log.contains("found-0"),
        "the machine's kernel found faults: {log}"
    );
    // What is on its disk is a database still: every page, its indexes too.
    let checked = said(host("psql").args(["-At", "-c", "create extension if not exists amcheck; select count(bt_index_check(oid)) from pg_class where relkind = 'i' and relname like 'pgbench%'"])).await;
    assert!(checked.contains('3'), "{checked}");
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

/// A step of a machine that goes back: short, for it counts the time since the
/// step it goes back to, and says so of a sleep of a second.
const SHORT: u32 = 300;

/// A page written since the safe step is lost: the machine goes back to that
/// step and runs on. What it did since never was, on its disk, on its net and
/// to itself; and what it does then is as of any machine.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn a_hit_on_a_page_being_written_steps_the_machine_back_and_it_runs_on() {
    let mut tried = Try::boot().await;
    let numbered = Numbered::new();
    // The machine goes back over a step that long, and one before it that may
    // not be safe yet, and is held while it does.
    let most = Duration::from_millis(u64::from(3 * LONG) + 1000);
    let mut asking = tried.works_losing(Some(&numbered), most).await;
    // Steps long enough for a write to be made, and lost, within one.
    tried.vmm.heal(LONG).await.expect("healing is turned on");
    let mut told = asking.sound(None, &tried.vmm.console);
    let (mut lost, mut slow) = (0, 0);
    let mut round = 0;
    while lost < 5 {
        round += 1;
        assert!(round < 100, "no write is ever made in time");
        let word = format!("never-was-{round}-{}", std::process::id());
        // One program, whose file is on the disk when it ends: the machine has
        // but one processor, and its other work takes most of it. The name of
        // the file is what is looked for on the disk.
        let write = format!(
            "dd if=/unbroken of=/{word} bs=64k count=1 conv=fsync 2>/dev/null && echo wrote-$((1+1))"
        );
        let before = tried.vmm.healing().await;
        // A step has just been made safe: the one the write is made in has
        // nearly all of its time left.
        tried
            .vmm
            .healing_until("a step ends", |healing| {
                healing.steps_safe > before.steps_safe
            })
            .await;
        let began = Instant::now();
        let said = tried.vmm.console.runs(&write).await;
        assert!(said.contains("wrote-2"), "{said}");
        // The time the machine goes back over is lost to it, and a sleep that
        // ends a second late is one it holds for broken (try/unbroken.c).
        if began.elapsed() > Duration::from_millis(650) {
            slow += 1;
            continue;
        }
        tried.hits_what_is_written(round * 997).await;
        let healing = tried
            .vmm
            .healing_until("it goes back", |healing| {
                healing.stepped_back > before.stepped_back && healing.back_us_last > 0
            })
            .await;
        assert_eq!(healing.state(), State::On, "{healing:?}");
        // It went on to the next step, and that is safe.
        let after = tried
            .vmm
            .healing_until("steps are taken again", |after| {
                after.steps_safe > healing.steps_safe + 1
            })
            .await;
        told = asking.sound(Some(told), &tried.vmm.console);
        // The write was made in a step the machine went back on: it never was.
        // The disk is looked at before the word is typed again, and what is
        // typed then is not all of it: the machine's shell keeps what it is
        // told in a file, which reaches the disk as any other.
        assert!(
            !tried.stored.has(word.as_bytes()),
            "{word}, of a step the machine went back on, is on the disk"
        );
        let said = tried
            .vmm
            .console
            .runs(&format!(
                "test -e /never-was-{round}-* && echo it-$((1+1)) || echo no-$((1+1))"
            ))
            .await;
        assert!(said.contains("no-2"), "{word} is there: {said} {after:?}");
        lost += 1;
        // What it writes now lands as ever.
        let word = format!("lands-{round}-{}", std::process::id());
        tried
            .vmm
            .console
            .runs(&format!("echo {word} >/{word}; sync"))
            .await;
        let started = Instant::now();
        while !tried.stored.has(word.as_bytes()) {
            assert!(started.elapsed() < common::PATIENCE, "{word} never lands");
        }
    }
    let heard = numbered.number();
    numbered.beyond(heard + 100).await;
    tried
        .vmm
        .heal_no_more()
        .await
        .expect("healing is turned off");
    asking.sound(Some(told), &tried.vmm.console);
    numbered.number();
    println!(
        "\nvirtax-try: {lost} writes made in a step the machine went back on never were, in {round} rounds, {slow} of them too slow to try"
    );
    tried.end().await;
}

/// Lost while one step is being made safe and the machine writes the next, of
/// either: both never were.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn a_hit_while_a_step_is_made_safe_takes_the_machine_back_past_both() {
    let mut tried = Try::boot().await;
    let numbered = Numbered::new();
    let mut asking = tried.works(Some(&numbered)).await;
    tried.vmm.heal(SHORT).await.expect("healing is turned on");
    let mut told = asking.sound(None, &tried.vmm.console);
    for place in ["frozen", "own", "frozen", "own"] {
        let waiting = Waiting::at("hold_heal_safe_read");
        waiting.reached().await;
        let before = tried.vmm.healing().await;
        let heard = settled(&numbered).await;
        // The next step has begun, and is at work.
        tokio::time::sleep(Duration::from_millis(20)).await;
        tried.hit_last(place);
        drop(waiting);
        let back = tried
            .vmm
            .healing_until("it goes back", |healing| {
                healing.stepped_back > before.stepped_back
            })
            .await;
        // A page of the open step may be found lost only once the frozen step
        // is safe: that one is not lost then, and the machine goes back to it.
        let most = before.steps_safe + u64::from(place == "own");
        assert!(
            (before.steps_safe..=most).contains(&back.steps_safe),
            "{place}: a step that was lost is safe: {back:?}"
        );
        tried
            .vmm
            .healing_until("steps are taken again", |healing| {
                healing.steps_safe > before.steps_safe + 1
            })
            .await;
        numbered.beyond(heard + 10).await;
        told = asking.sound(Some(told), &tried.vmm.console);
    }
    tried.end().await;
}

/// A machine at work goes back a thousand times, from anywhere in a step, and
/// at times again before another step was safe. It finds nothing broken, no
/// clock it reads ever went back or stood still, each of its frames is heard
/// once and in order, and its disk has what it was told is there.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn guest_time_never_goes_back_across_a_thousand_step_backs() {
    let shape = Shape::default();
    goes_back(
        Try::shaped(shape).await,
        shape.cpus,
        number("VIRTAX_TRY_BACKS", 1000),
    )
    .await;
}

/// The same of a machine of four processors: all of them go back together,
/// with what one had told another and the other had not heard yet.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn a_machine_of_four_processors_goes_back_whole_and_its_time_never_does() {
    let shape = Shape {
        cpus: 4,
        ..Shape::default()
    };
    goes_back(
        Try::shaped(shape).await,
        shape.cpus,
        number("VIRTAX_TRY_BACKS", 1000),
    )
    .await;
}

/// What the test before holds a healed machine to, of one that never heals:
/// how many of its frames one sent later overtakes is its kernel's own doing.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn a_machine_of_four_processors_that_never_heals_is_heard_the_same() {
    let shape = Shape {
        cpus: 4,
        ..Shape::default()
    };
    let tried = Try::shaped(shape).await;
    let numbered = Numbered::of(shape.cpus);
    let mut asking = tried.works(Some(&numbered)).await;
    let mut told = asking.sound(None, &tried.vmm.console);
    let (began, first) = (Instant::now(), numbered.number());
    while began.elapsed() < Duration::from_secs(number("VIRTAX_TRY_SECONDS", 60)) {
        tokio::time::sleep(Duration::from_millis(200)).await;
        told = asking.sound(Some(told), &tried.vmm.console);
        numbered.number();
    }
    println!(
        "\nvirtax-try: not healed, {} frames heard in {:.1} s, {} of them overtaken",
        numbered.number() - first,
        began.elapsed().as_secs_f64(),
        numbered.overtaken(),
    );
    tried.end().await;
}

/// Gives the machine the host's address for good.
///
/// What reaches a machine in a step it goes back on is lost to it, as on a
/// wire. Its kernel asks now and then whether the host still has its address,
/// and gives the address up where three answers in a row are lost, which over
/// as many step backs as these some are: it then drops datagrams itself
/// before any is sent. It is told the address once and for all.
async fn tells_the_address(tried: &Try) {
    let tap = wanted("VIRTAX_TRY_TAP");
    let address = std::fs::read_to_string(format!("/sys/class/net/{tap}/address"))
        .expect("the tap has an address");
    let told = tried
        .vmm
        .console
        .runs(&format!(
            "arp -s {HOST} {} && cat /proc/net/arp",
            address.trim()
        ))
        .await;
    assert!(told.contains("0x6"), "no lasting address: {told}");
}

/// Destroys a page the machine is writing `rounds` times, and holds it to its
/// work, its clocks and its frames.
async fn goes_back(mut tried: Try, cpus: u32, rounds: u64) {
    let numbered = Numbered::of(cpus);
    if let Ok(first) = std::env::var("VIRTAX_TRY_FIRST") {
        println!("virtax-try: {}", tried.vmm.console.runs(&first).await);
    }
    tells_the_address(&tried).await;
    let mut asking = tried.works(Some(&numbered)).await;
    let wrong_before = kernel_wrongs(&tried).await;
    tried.vmm.heal(100).await.expect("healing is turned on");
    let first = asking.sound(None, &tried.vmm.console);
    let (began, first_heard) = (Instant::now(), numbered.number());
    let (mut told, mut took) = (first, Vec::new());
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut again = 0;
    for round in 1..=rounds {
        seed = seed.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(round);
        let safe = tried.vmm.healing().await.steps_safe;
        // Anywhere in the step, and one time in eight at once after the last.
        if (seed >> 40).is_multiple_of(8) {
            again += 1;
        } else {
            tried
                .vmm
                .healing_until("a step is safe", |healing| healing.steps_safe > safe)
                .await;
            tokio::time::sleep(Duration::from_micros((seed >> 20) % 100_000)).await;
        }
        let before = tried.vmm.healing().await.stepped_back;
        tried.hits_what_is_written((seed >> 8) % 65_536).await;
        let healing = tried
            .vmm
            .healing_until("it goes back", |healing| healing.stepped_back > before)
            .await;
        assert_eq!(healing.state(), State::On, "{healing:?}");
        let wrong = numbered.wrong();
        if !wrong.is_empty() {
            // What the machine's own kernel dropped for want of an address.
            let arp = tried.vmm.console.runs("cat /proc/net/stat/arp_cache").await;
            println!("virtax-try: its ARP counts:\n{arp}");
        }
        assert!(wrong.is_empty(), "round {round}: {wrong:?}: {healing:?}");
        if round % 10 == 0 {
            told = asking.sound(Some(told), &tried.vmm.console);
        }
        // Counted once it is back.
        took.push(tried.vmm.healing().await.back_us_last);
    }
    let last = asking.sound(Some(told), &tried.vmm.console);
    let host = began.elapsed().as_secs_f64();
    let guest = (last.now - first.now) as f64 / 1e9;
    let healing = tried.vmm.healing().await;
    println!(
        "\nvirtax-try: went back {} times in {host:.1} s, {again} of them at once after the time before, {} frames heard, its longest sleep of 1 ms {} us, {} of the frames overtaken: {healing:?}",
        healing.stepped_back,
        numbered.number() - first_heard,
        last.late / 1000,
        numbered.overtaken(),
    );
    println!(
        "virtax-try: a go-back, median/p99/largest us: {}",
        spread(&mut took)
    );
    assert!(healing.stepped_back >= rounds, "{healing:?}");
    assert_eq!((healing.stopped, healing.silent), (0, 0), "{healing:?}");
    // The time it went back over has passed to it, all of it and no more.
    assert!(
        (guest - host).abs() < 1.0,
        "{host} s passed, and to the machine {guest} s"
    );
    tried
        .vmm
        .heal_no_more()
        .await
        .expect("healing is turned off");
    asking.sound(Some(last), &tried.vmm.console);
    let heard = numbered.number();
    numbered.beyond(heard + 100).await;
    never_of_two_steps(&tried);
    let wrong = kernel_wrongs(&tried).await;
    assert!(
        wrong <= wrong_before,
        "the machine's kernel tells of {wrong} things gone wrong, {wrong_before} before it was healed:\n{}",
        tried.vmm.console.seen()
    );
    tried.end().await;
}

/// What the kernel of this server wrote of machine checks a program's memory
/// met: the address of each.
fn uncorrected() -> Vec<u64> {
    let said = std::process::Command::new("dmesg")
        .output()
        .expect("dmesg runs");
    String::from_utf8_lossy(&said.stdout)
        .lines()
        .filter_map(|line| {
            let (_, at) =
                line.split_once("Uncorrected hardware memory error in user-access at ")?;
            u64::from_str_radix(at.split_whitespace().next()?, 16).ok()
        })
        .collect()
}

/// What came of the machine checks given to one machine after another.
#[derive(Default)]
struct Given {
    /// Taken for a page the machine was writing, and those that took it back.
    written: u64,
    back: u64,
    /// Taken for a page at rest, and those that were made again.
    at_rest: u64,
    rebuilt: u64,
    /// Never taken: [`Hit::Lost`].
    lost: u64,
    late: u64,
    /// The addresses of those taken.
    at: Vec<u64>,
    took: Vec<u64>,
    stopped: Vec<u64>,
    heard: u64,
    /// The longest sleep of 1 ms of the machines, and of the server beside them.
    longest: u64,
    server: u64,
}

impl Given {
    fn taken(&self) -> u64 {
        self.written + self.at_rest
    }
}

/// Nothing here has a part in the damage: from outside this server a page's
/// bytes are destroyed and the processor that runs the machine takes a machine
/// check for it. The kernel's own handler takes that, marks the frame and signals
/// the vmm. A page the machine was writing takes it back to its safe step, one at
/// rest is made again, and it runs on, its work unbroken.
///
/// A check that the server's host loses on its way ends that machine's part, and
/// another machine takes its place: they are told apart by the kernel's own count
/// and by nothing the healing says, and how many there were is printed.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal with VIRTAX_TRY_MACHINE_CHECKS=1: needs what the others need, and try/machine-check outside this server"]
async fn machine_check_after_machine_check_the_machine_runs_on() {
    let rounds = number("VIRTAX_TRY_CHECKS", 100);
    let mut checks = Checks::new();
    let (mut given, mut machines, began) = (Given::default(), 0, Instant::now());
    while given.taken() < rounds {
        assert!(given.lost <= 10 + rounds / 2, "{} are lost", given.lost);
        machines += 1;
        machine_checks_on_one(&mut checks, &mut given, rounds).await;
    }
    let kernel = uncorrected();
    let logged = given.at.iter().filter(|at| kernel.contains(at)).count();
    println!(
        "\nvirtax-try: {} machine checks in {:.1} s, {logged} of them in the kernel's log at their address: of {} pages being written {} took the machine back, of {} at rest {} were made again, {} frames heard, its longest sleep of 1 ms {} us and the server's own {} us, {} tries too late, {} checks the server never took and as many machines given up for them, of {machines}",
        given.taken(),
        began.elapsed().as_secs_f64(),
        given.written,
        given.back,
        given.at_rest,
        given.rebuilt,
        given.heard,
        given.longest,
        given.server,
        given.late,
        given.lost,
    );
    println!(
        "virtax-try: back from a machine check, median/p99/largest us: {}; the server stopped for one: {}",
        spread(&mut given.took),
        spread(&mut given.stopped)
    );
    assert_eq!(
        logged,
        given.at.len(),
        "the kernel took other traps: {kernel:x?}"
    );
    // One of a step that ended as it was hit may have been safe already.
    assert!(given.back * 10 >= given.written * 9);
    assert_eq!(given.rebuilt, given.at_rest);
}

/// Boots a machine and gives it machine checks until `rounds` are taken in all or
/// one is lost.
async fn machine_checks_on_one(checks: &mut Checks, given: &mut Given, rounds: u64) {
    // Long enough that a page seen written at a step's start is hit within it.
    const STEP: u32 = 500;
    let mut tried = Try::boot().await;
    let numbered = Numbered::new();
    let most = Duration::from_millis(u64::from(3 * STEP));
    tried.vmm.stays();
    let witness = Witness::new();
    // How late is too late is judged here, against the server's own lateness.
    let mut asking = tried.works_losing(Some(&numbered), common::PATIENCE).await;
    tried.vmm.heal(STEP).await.expect("healing is turned on");
    let mut told = asking.sound(None, &tried.vmm.console);
    let mut heard = numbered.number();
    let frames = tried.vmm.frames();
    // The frame each page was last seen in, and for how many steps since.
    let mut known: Vec<(u64, u32)> = frames.now().into_iter().map(|frame| (frame, 0)).collect();
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64.wrapping_add(given.taken() + given.lost);
    while given.taken() < rounds {
        assert!(
            given.late < 20 * rounds + 100,
            "the machine is never found running"
        );
        seed = seed.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
        let made = tried.vmm.healing().await.steps_made;
        let before = tried
            .vmm
            .healing_until("a step begins", |healing| healing.steps_made > made)
            .await;
        // Two pages of three are ones written in this very step: seen in one
        // frame since it began, and then in another, to which the first write
        // copied them. Its freeze took every page out of the mappings, so that
        // one seen for the first time may be of a step before. The others have
        // long been where they are.
        let resting = given.taken() % 3 == 2;
        let (step, within) = (
            Instant::now(),
            Duration::from_millis(50 + (seed >> 20) % 200),
        );
        let mut now = frames.now();
        let mut pages = Vec::new();
        while step.elapsed() < within || (pages.is_empty() && step.elapsed().as_millis() < 250) {
            let later = frames.now();
            for (page, (before, after)) in now.iter_mut().zip(later).enumerate() {
                if after != 0 {
                    if *before != 0 && *before != after {
                        pages.push(page);
                    }
                    *before = after;
                }
            }
        }
        let mut times = std::collections::HashMap::new();
        for (frame, (known, steps)) in now.iter().zip(&mut known) {
            *times.entry(*frame).or_insert(0) += 1;
            if *frame != 0 {
                *steps = if known == frame { *steps + 1 } else { 0 };
                *known = *frame;
            }
        }
        if resting {
            // The page of zeros is many pages', and no one's to make again.
            pages = (0..now.len())
                .filter(|page| now[*page] != 0 && known[*page].1 >= 3 && times[&now[*page]] == 1)
                .collect();
        }
        if pages.is_empty() {
            given.late += 1;
            continue;
        }
        let page = pages[(seed >> 33) as usize % pages.len()];
        match checks.hit(now[page]) {
            Hit::Late => {
                given.late += 1;
                continue;
            }
            // The machine may have read what is no longer its bytes by now: what
            // it has said since the check before is not asked for.
            Hit::Lost => {
                given.lost += 1;
                tried.end().await;
                return;
            }
            Hit::Taken(stopped) => given.stopped.push(stopped),
        }
        given.at.push(now[page] * 4096);
        let healing = tried
            .vmm
            .healing_until("the loss is found", |healing| {
                healing.stepped_back > before.stepped_back || healing.rebuilt > before.rebuilt
            })
            .await;
        assert_eq!(healing.state(), State::On, "{healing:?}");
        let went = healing.stepped_back > before.stepped_back;
        if resting {
            given.at_rest += 1;
            given.rebuilt += u64::from(!went);
        } else {
            given.written += 1;
            given.back += u64::from(went);
        }
        // A step is safe again before the next.
        let healing = tried
            .vmm
            .healing_until("steps are taken again", |after| {
                after.steps_safe > healing.steps_safe + 1
            })
            .await;
        assert_eq!(healing.stopped, 0, "{healing:?}");
        if went {
            given.took.push(healing.back_us_last);
        }
        let wrong = numbered.wrong();
        assert!(wrong.is_empty(), "{wrong:?}: {healing:?}");
        // Whatever becomes of the next check, this one left its work unbroken.
        told = asking.sound(Some(told), &tried.vmm.console);
        let now = numbered.number();
        given.heard += now - heard;
        heard = now;
        given.longest = given.longest.max(told.late / 1000);
        given.server = given.server.max(witness.longest() / 1000);
        let may = u64::try_from(most.as_nanos()).expect("a while") + witness.longest();
        assert!(
            told.late <= may,
            "a sleep of 1 ms took the machine {} ns, and this server {} ns: {told:?}",
            told.late,
            witness.longest()
        );
    }
    tried
        .vmm
        .heal_no_more()
        .await
        .expect("healing is turned off");
    asking.sound(Some(told), &tried.vmm.console);
    let heard = numbered.number();
    numbered.beyond(heard + 100).await;
    tried.end().await;
}

/// The very same, of a machine that does not heal: its vmm is ended by the bus
/// error, and the machine with it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal with VIRTAX_TRY_MACHINE_CHECKS=1: needs what the others need, and try/machine-check outside this server"]
async fn machine_check_with_healing_off_ends_the_machine() {
    use std::os::unix::process::ExitStatusExt;
    let mut checks = Checks::new();
    let started = Instant::now();
    let mut given_up = 0;
    // A check that the server's host loses proves nothing: another machine.
    let mut tried = 'machines: loop {
        let mut tried = Try::boot().await;
        tried.vmm.stays();
        let mut asking = tried.works(None).await;
        asking.sound(None, &tried.vmm.console);
        let frames = tried.vmm.frames();
        loop {
            assert!(
                started.elapsed() < common::PATIENCE * 10,
                "no machine check is ever taken, {given_up} lost by the server's host"
            );
            // The kernel lies there, and its pages are no other's.
            let now = frames.now();
            let frame = now[0x1000..].iter().find(|frame| {
                **frame != 0 && now.iter().filter(|other| other == frame).count() == 1
            });
            match checks.hit(*frame.expect("a page of the machine's")) {
                Hit::Late => {}
                Hit::Lost => break,
                Hit::Taken(_) => break 'machines tried,
            }
        }
        given_up += 1;
        tried.end().await;
    };
    let ended = tried
        .vmm
        .exited(common::PATIENCE)
        .await
        .expect("the vmm ends");
    println!("\nvirtax-try: a machine check with healing off: its vmm ended with {ended}");
    assert_eq!(ended.signal(), Some(libc::SIGBUS), "{ended}");
    tried.end().await;
}

/// How many lines of the machine's kernel log tell of something gone wrong. A
/// boot that went well has some: what counts is that going back adds none.
async fn kernel_wrongs(tried: &Try) -> u64 {
    let said = tried
        .vmm
        .console
        .runs("dmesg | grep -ciE 'error|corrupt|BUG|stall' | sed 's/^/wrong=/'")
        .await;
    said.split("wrong=")
        .filter_map(|rest| {
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            digits.parse().ok()
        })
        .last()
        .unwrap_or_else(|| panic!("the kernel's log is not counted: {said}"))
}

/// The machine restarts itself, and what it did since the safe step is lost: it
/// has not restarted, and runs on from before.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn a_machine_that_ended_in_a_step_that_is_lost_goes_back_and_runs_on() {
    let mut tried = Try::boot().await;
    tried.vmm.heal(LONG).await.expect("healing is turned on");
    tried.vmm.console.runs("echo stands >/tmp/stands").await;
    let before = tried.vmm.healing().await.steps_safe;
    let healing = tried
        .vmm
        .healing_until("a step is safe", |healing| healing.steps_safe > before + 1)
        .await;
    let from = tried.vmm.console.seen().len();
    tried.vmm.console.type_line("reboot -f").await;
    // Its last step, taken as it ends.
    let waiting = Waiting::at("hold_heal_safe_read");
    waiting.reached().await;
    tried.hit_last("frozen");
    drop(waiting);
    tried
        .vmm
        .healing_until("steps are taken again", |now| {
            now.stepped_back > healing.stepped_back && now.steps_safe > healing.steps_safe
        })
        .await;
    let said = tried.vmm.console.runs("cat /tmp/stands").await;
    assert!(said.contains("stands"), "{said}");
    assert!(!tried.vmm.console.seen()[from..].contains("virtax-guest: up"));
    // And restarts when it asks again.
    let from = tried.vmm.console.seen().len();
    tried.vmm.console.type_line("reboot -f").await;
    tried.vmm.console.wait_since("virtax-guest: up", from).await;
    tried.end().await;
}

/// The storage server dies with writes of the step it was taking: they are of
/// no safe step, and the machine goes back, its disks joined to the next one.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn a_block_link_that_breaks_while_healing_steps_the_machine_back() {
    let mut tried = Try::boot().await;
    tried.vmm.heal(SHORT).await.expect("healing is turned on");
    tried
        .vmm
        .console
        .type_line("(i=0; while :; do i=$((i+1)); echo $i >/count; sync; done) &")
        .await;
    for round in 1..=3 {
        let said = tried
            .vmm
            .console
            .runs(&format!("echo before-{round} >/before-{round}; sync"))
            .await;
        assert!(!said.contains("rror"), "{said}");
        let healing = tried.vmm.healing().await;
        tried
            .vmm
            .healing_until("it is safe", |now| now.steps_safe > healing.steps_safe + 1)
            .await;
        tokio::time::sleep(Duration::from_millis(round * 70)).await;
        tried.stored.restarts().await;
        let back = tried
            .vmm
            .healing_until("it goes back", |now| {
                now.stepped_back > healing.stepped_back && now.steps_safe > healing.steps_safe + 2
            })
            .await;
        assert_eq!(back.state(), State::On, "{back:?}");
        let word = format!("after-{round}-{}", std::process::id());
        let said = tried
            .vmm
            .console
            .runs(&format!(
                "echo {word} >/after; sync; echo 3 >/proc/sys/vm/drop_caches; cat /before-{round} /after /count"
            ))
            .await;
        assert!(
            said.contains(&format!("\nbefore-{round}")) && said.contains(&format!("\n{word}")),
            "{said}"
        );
        let started = Instant::now();
        while !tried.stored.has(word.as_bytes()) {
            assert!(started.elapsed() < common::PATIENCE, "{word} never lands");
        }
    }
    let said = tried
        .vmm
        .console
        .runs("dmesg | grep -ciE 'I/O error|corrupt|EXT4-fs error' | sed 's/^/wrong=/'")
        .await;
    assert!(said.contains("wrong=0"), "{said}");
    tried.end().await;
}

/// A bus error sent to the vmm, or met outside the memory it heals, is as it is
/// for one that heals nothing.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn a_bus_error_that_is_not_ours_still_ends_the_vmm() {
    use std::os::unix::process::ExitStatusExt;
    let mut ends = Vec::new();
    for healed in [false, true] {
        let mut tried = Try::boot().await;
        if healed {
            tried.vmm.heal(100).await.expect("healing is turned on");
            // One it did heal is not taken for this one.
            tried.hit("safe", 0);
            tried
                .vmm
                .healing_until("a page is made again", |healing| healing.rebuilt > 0)
                .await;
        }
        let mut sent = 0;
        let ended = loop {
            tried.vmm.signals(libc::SIGBUS);
            sent += 1;
            assert!(sent < 10, "the vmm takes any bus error");
            if let Some(ended) = tried.vmm.exited(Duration::from_millis(500)).await {
                break ended;
            }
        };
        ends.push((sent, ended.signal()));
        tried.end().await;
    }
    println!("\nvirtax-try: bus errors sent, and how it ended: {ends:?}");
    assert_eq!(ends[0].1, Some(libc::SIGBUS));
    assert_eq!(ends[0], ends[1]);
}

/// Killed at any point of its steps, a vmm leaves a region another one runs a
/// machine on, over disks that have what was let out and nothing else.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by try/heal: needs root, KVM, the host module with its test hooks on a kernel that marks lost pages, and the VIRTAX_TRY_* files"]
async fn the_vmm_killed_while_healing_leaves_a_region_the_worker_can_use() {
    let mut tried = Try::boot().await;
    for round in 0..6u64 {
        tried.vmm.heal(50).await.expect("healing is turned on");
        let word = format!("safe-{round}");
        tried
            .vmm
            .console
            .runs(&format!("echo {word} >/{word}; sync"))
            .await;
        let steps = tried.vmm.healing().await.steps_safe;
        tried
            .vmm
            .healing_until("it is safe", |healing| healing.steps_safe > steps + 1)
            .await;
        tokio::time::sleep(Duration::from_millis(round * 9)).await;
        // One time in two as it goes back.
        if round % 2 == 1 {
            tried.hits_what_is_written(0).await;
        }
        tried.killed_and_boots_again().await;
        let said = tried.vmm.console.runs(&format!("cat /{word}")).await;
        assert!(said.contains(&format!("\n{word}")), "{said}");
    }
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
    let group = page % (common::memory_size() / 4096 / 8);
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
        let status = tried
            .vmm
            .heal_exactly(interval)
            .await
            .expect_err("no such step");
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

/// No healing, then the lengths of a step in milliseconds to measure with:
/// those `VIRTAX_TRY_LENGTHS` names, apart by commas, or the `usual` ones.
fn lengths(usual: &[u32]) -> Vec<Option<u32>> {
    let named = std::env::var("VIRTAX_TRY_LENGTHS").unwrap_or_default();
    let named: Vec<u32> = named
        .split(',')
        .filter(|length| !length.is_empty())
        .map(|length| length.parse().expect("a length in milliseconds"))
        .collect();
    let lengths = if named.is_empty() { usual } else { &named };
    std::iter::once(None)
        .chain(lengths.iter().copied().map(Some))
        .collect()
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
        let usual: &[u32] = if works {
            &[1000, 300, 100]
        } else {
            &[1000, 300, 100, 20]
        };
        for interval in lengths(usual) {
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
    // How much a connection of the machine may have sent and not heard of: a
    // step's worth goes out at once, so this bounds it. Linux gives a machine
    // of little memory little.
    if let most @ 1.. = number("VIRTAX_TRY_SEND_BUFFER", 0) {
        let said = tried
            .vmm
            .console
            .runs(&format!(
                "echo 4096 {most} {most} >/proc/sys/net/ipv4/tcp_wmem; cat /proc/sys/net/ipv4/tcp_wmem"
            ))
            .await;
        println!("virtax-try: the machine's send buffers: {}", said.trim());
    }
    for turn in 0..3 {
        for interval in lengths(&[1000, 300, 100]) {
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
