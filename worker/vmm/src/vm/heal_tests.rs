use super::*;

/// A step so long that none is due while a test runs.
const NOT_DUE: Duration = Duration::from_secs(3600);

/// What a fake part answers instead of doing what it is asked.
type Answers = Box<dyn Fn(&str, u64) -> Result<(), Halt> + Send + Sync>;

/// The parts of a machine that note each thing they are asked, in order. A
/// state is the number of the step it was read at.
struct Noted {
    calls: Arc<Mutex<Vec<String>>>,
    answers: Answers,
    frozen: AtomicU64,
    /// The step from which on the machine's processors are found ended.
    ends_at: u64,
    shared: Option<Arc<Shared>>,
}

impl Noted {
    fn note(&self, what: &str, step: u64) -> Result<(), Halt> {
        lock(&self.calls).push(match step {
            0 => what.to_owned(),
            step => format!("{what} {step}"),
        });
        (self.answers)(what, step)
    }
}

impl Parts for Noted {
    type State = u64;

    fn turn_on(&self) -> Result<(), Halt> {
        self.note("turn on", 0)
    }
    fn build(&self) -> Result<(), Halt> {
        self.note("build", 0)
    }
    fn keep_output(&self) -> Result<(), Halt> {
        self.note("keep output", 0)
    }
    fn look(&self) -> Result<(), Halt> {
        (self.answers)("look", self.frozen.load(Ordering::Relaxed) + 1)
    }
    fn stand(&self, step: u64) -> Result<(), Halt> {
        self.note("stand", step)
    }
    fn park(&self) -> vcpu::Paused {
        let _noted = self.note("park", 0);
        match self.frozen.load(Ordering::Relaxed) + 1 >= self.ends_at {
            true => vcpu::Paused::Ended,
            false => vcpu::Paused::Whole,
        }
    }
    fn read(&self, step: u64, parked: vcpu::Paused) -> Result<Option<u64>, Halt> {
        self.note("read", step)?;
        Ok((parked == vcpu::Paused::Whole).then_some(step))
    }
    fn freeze(&self) -> Result<u64, Halt> {
        let step = self.frozen.fetch_add(1, Ordering::Relaxed) + 1;
        self.note("freeze", step).map(|()| step)
    }
    fn run(&self) {
        let _noted = self.note("run", 0);
        if let Some(shared) = &self.shared {
            assert!(
                !lock(&shared.turn).paused || lock(&shared.turn).under_way,
                "a machine an order paused is run"
            );
        }
    }
    fn go(&self) -> Result<(), Halt> {
        self.note("go", 0)
    }
    fn make_safe(&self, step: u64) -> Result<(), Halt> {
        self.note("make safe", step)
    }
    fn commit(&self, step: u64) -> Result<(), Halt> {
        self.note("commit", step)
    }
    fn send(&self, step: u64) -> Result<(), Halt> {
        self.note("send", step)
    }
    fn patrol(&self) -> Result<(), Halt> {
        (self.answers)("patrol", self.frozen.load(Ordering::Relaxed))
    }
    fn turn_off(&self) -> Result<(), Halt> {
        self.note("turn off", 0)
    }
    fn abandon(&self, safe: u64) {
        let _noted = self.note("abandon", safe);
    }
    fn stop(&self, reason: String) {
        lock(&self.calls).push(format!("stop: {reason}"));
    }
}

type Calls = Arc<Mutex<Vec<String>>>;

fn steps(answers: Answers) -> (Steps<Noted>, Calls) {
    let calls = Calls::default();
    let parts = Noted {
        calls: calls.clone(),
        answers,
        frozen: AtomicU64::new(0),
        ends_at: u64::MAX,
        shared: None,
    };
    (Steps::new(parts, Arc::default()), calls)
}

fn all_well() -> Answers {
    Box::new(|_, _| Ok(()))
}

/// Answers `halt` when `what` is asked at `step`.
fn failing(what: &'static str, step: u64, halt: Halt) -> Answers {
    Box::new(move |asked, at| match asked == what && at == step {
        true => Err(halt.clone()),
        false => Ok(()),
    })
}

fn back() -> Halt {
    Halt::Back(String::from("a page was lost"))
}

fn taken(calls: &Calls) -> Vec<String> {
    std::mem::take(&mut lock(calls))
}

fn after<'a>(calls: &'a [String], what: &str) -> &'a [String] {
    let at = calls
        .iter()
        .position(|call| call == what)
        .unwrap_or_else(|| panic!("{what} is not in {calls:?}"));
    &calls[at + 1..]
}

/// Everything stands before the machine is parked and its state read, and all
/// of it is let go only once the step is frozen; the writes are committed only
/// once the step is safe, and the frames sent only once they are.
#[test]
fn a_step_lets_out_what_it_did_only_once_it_is_safe_and_its_writes_before_its_frames() {
    let (mut steps, calls) = steps(all_well());
    assert_eq!(steps.begin(), Ok(vcpu::Paused::Whole));
    assert_eq!(
        taken(&calls),
        [
            "turn on",
            "build",
            "keep output",
            "stand 1",
            "park",
            "read 1",
            "freeze 1",
            "run",
            "go",
            "make safe 1",
            "commit 1",
            "send 1"
        ]
    );
    assert_eq!(steps.take(Then::Runs), Ok(vcpu::Paused::Whole));
    assert_eq!(
        taken(&calls),
        [
            "stand 2",
            "park",
            "read 2",
            "freeze 2",
            "run",
            "go",
            "make safe 2",
            "commit 2",
            "send 2"
        ]
    );
    assert_eq!(steps.kept, [(2, 2)], "only the safe step's state is kept");
}

/// Until the step under way is safe, the machine can only go back to the one
/// before: its state is there at every moment a step may be lost.
#[test]
fn the_state_of_the_safe_step_is_kept_until_the_next_one_is_safe_and_let_out() {
    for (what, at, safe) in [
        ("look", 3, 2),
        ("stand", 3, 2),
        ("read", 3, 2),
        ("freeze", 3, 2),
        ("make safe", 3, 2),
        ("commit", 3, 3),
        ("patrol", 3, 3),
    ] {
        let (mut steps, calls) = steps(failing(what, at, back()));
        assert_eq!(steps.begin(), Ok(vcpu::Paused::Whole));
        assert_eq!(steps.take(Then::Runs), Ok(vcpu::Paused::Whole));
        taken(&calls);
        let halt = steps.take(Then::Runs).expect_err("the step is lost");
        assert_eq!(steps.safe, safe, "{what}");
        assert!(
            steps.kept.contains(&(safe, safe)),
            "{what}: the state of step {safe} is not in {:?}",
            steps.kept
        );
        let reason = steps.halted(halt);
        assert_eq!(
            reason,
            format!(
                "a page was lost: the machine would have to go back to step {safe}, its last safe one, which this vmm cannot do yet"
            )
        );
        let calls = taken(&calls);
        let halted = after(&calls, &format!("abandon {safe}"));
        assert_eq!(halted, [format!("stop: {reason}")], "{what}");
    }
}

#[test]
fn a_machine_whose_safe_state_is_not_kept_says_so_as_it_stops() {
    let (mut steps, _calls) = steps(all_well());
    assert_eq!(steps.begin(), Ok(vcpu::Paused::Whole));
    steps.kept.clear();
    assert_eq!(
        steps.halted(back()),
        "a page was lost, and the state the machine had at step 1 is not kept"
    );
}

/// Whatever fails at whatever point: nothing of a step not known safe is
/// committed or sent, the machine is parked when it stops, and it never runs
/// again.
#[test]
fn a_step_that_cannot_go_on_never_lets_the_machine_run_on_nor_its_output_out() {
    let stop = Halt::Stop(String::from("no more"));
    for (what, unsafe_yet) in [
        ("look", true),
        ("stand", true),
        ("read", true),
        ("freeze", true),
        ("make safe", true),
        ("commit", false),
        ("send", false),
        ("patrol", false),
    ] {
        for halt in [back(), stop.clone()] {
            let shared = Arc::new(Shared::new(Duration::ZERO, Arc::default()).expect("an event"));
            let (mut steps, calls) = steps(failing(what, 2, halt));
            serve(&mut steps, &shared);
            assert!(
                matches!(shared.stage(), Stage::Stopped(_)),
                "{what}: {:?}",
                shared.stage()
            );
            let calls = taken(&calls);
            let step = after(&calls, "send 1");
            if unsafe_yet {
                assert!(
                    !step
                        .iter()
                        .any(|call| call.starts_with("commit") || call.starts_with("send")),
                    "{what}: {step:?}"
                );
            }
            if what == "commit" {
                assert!(!step.contains(&String::from("send 2")), "{step:?}");
            }
            let last_run = step.iter().rposition(|call| call == "run");
            let last_park = step.iter().rposition(|call| call == "park");
            assert!(last_park > last_run, "{what}: it runs on: {step:?}");
            assert!(step.last().is_some_and(|call| call.starts_with("stop: ")));
        }
    }
}

#[test]
fn a_step_frozen_under_another_number_stops_the_machine() {
    let (mut steps, calls) = steps(all_well());
    assert_eq!(steps.begin(), Ok(vcpu::Paused::Whole));
    steps.parts.frozen.store(7, Ordering::Relaxed);
    taken(&calls);
    let Err(Halt::Stop(reason)) = steps.take(Then::Runs) else {
        panic!("the step goes on");
    };
    assert!(
        reason.contains("step 8") && reason.contains("step 2"),
        "{reason}"
    );
    assert!(!taken(&calls).iter().any(|call| call == "run"));
}

#[test]
fn healing_that_cannot_be_turned_on_leaves_the_machine_running() {
    for what in ["turn on", "build"] {
        let shared = Shared::new(Duration::ZERO, Arc::default()).expect("an event");
        let (mut steps, calls) = steps(failing(what, 0, Halt::Refused(String::from("not here"))));
        serve(&mut steps, &shared);
        assert_eq!(shared.stage(), Stage::Off(Some(String::from("not here"))));
        let calls = taken(&calls);
        assert_eq!(calls.last().map(String::as_str), Some(what), "{calls:?}");
    }
}

/// Serves steps of `interval` on a thread of its own until `over`.
fn served(interval: Duration, ends_at: u64) -> (Arc<Shared>, Calls, JoinHandle<()>) {
    let shared = Arc::new(Shared::new(interval, Arc::default()).expect("an event"));
    let calls = Calls::default();
    let parts = Noted {
        calls: calls.clone(),
        answers: all_well(),
        frozen: AtomicU64::new(0),
        ends_at,
        shared: Some(shared.clone()),
    };
    let its = shared.clone();
    let serving = std::thread::spawn(move || serve(&mut Steps::new(parts, Arc::default()), &its));
    assert!(shared.wait_while(None, |turn| turn.stage == Stage::Starting));
    (shared, calls, serving)
}

#[test]
fn turned_off_the_last_step_is_let_out_before_the_machine_runs_again() {
    let (shared, calls, serving) = served(NOT_DUE, u64::MAX);
    taken(&calls);
    shared.change(|turn| turn.over = Some(Over::Off));
    serving.join().expect("the steps end");
    assert_eq!(shared.stage(), Stage::Off(None));
    assert_eq!(
        taken(&calls),
        [
            "stand 2",
            "park",
            "read 2",
            "freeze 2",
            "make safe 2",
            "commit 2",
            "send 2",
            "turn off",
            "run",
            "go"
        ]
    );
}

#[test]
fn a_machine_that_is_over_has_its_last_step_let_out_and_runs_no_more() {
    let (shared, calls, serving) = served(NOT_DUE, u64::MAX);
    taken(&calls);
    shared.change(|turn| turn.over = Some(Over::Machine { whole: true }));
    serving.join().expect("the steps end");
    let calls = taken(&calls);
    assert_eq!(
        after(&calls, "make safe 2"),
        ["commit 2", "send 2", "turn off"]
    );
    assert!(!calls.contains(&String::from("run")), "{calls:?}");
}

#[test]
fn what_a_machine_that_crashed_did_since_its_safe_step_is_forgotten() {
    let (shared, calls, serving) = served(NOT_DUE, u64::MAX);
    taken(&calls);
    shared.change(|turn| turn.over = Some(Over::Machine { whole: false }));
    serving.join().expect("the steps end");
    assert_eq!(taken(&calls), ["park", "abandon 1"]);
}

/// A machine that switched itself off takes no step but its last, which comes
/// with its end.
#[test]
fn a_machine_whose_processors_ended_is_cut_once_more_as_it_is_let_go() {
    let (shared, calls, serving) = served(Duration::ZERO, 3);
    assert!(shared.wait_while(None, |turn| turn.under_way));
    while !lock(&calls).contains(&String::from("send 3")) {
        std::thread::yield_now();
    }
    assert!(shared.pause(LONGEST), "its last step ends");
    shared.resume();
    shared.change(|turn| turn.over = Some(Over::Machine { whole: true }));
    serving.join().expect("the steps end");
    let calls = taken(&calls);
    assert_eq!(
        after(&calls, "send 3"),
        [
            "stand 4",
            "park",
            "read 4",
            "freeze 4",
            "make safe 4",
            "commit 4",
            "send 4",
            "turn off"
        ]
    );
}

/// An order that pauses the machine waits for the step under way; while it has
/// it paused no step is taken and nothing runs the processors, and steps go on
/// at the resume.
#[test]
fn a_machine_an_order_paused_takes_no_step_until_it_is_resumed() {
    let (shared, calls, serving) = served(Duration::ZERO, u64::MAX);
    for _ in 0..200 {
        assert!(shared.pause(LONGEST), "the step under way ends");
        let seen = taken(&calls);
        assert!(
            seen.last().is_none_or(|last| last.starts_with("send")),
            "paused in the middle of a step: {seen:?}"
        );
        // The module's event wakes the thread, which looks and takes no step.
        shared.wake.write(1).expect("the event");
        while shared.wake.read().is_ok() {
            shared.wake.write(1).expect("the event");
            std::thread::yield_now();
        }
        assert_eq!(taken(&calls), [""; 0]);
        shared.resume();
        while lock(&calls).is_empty() {
            std::thread::yield_now();
        }
    }
    shared.change(|turn| turn.over = Some(Over::Off));
    serving.join().expect("the steps end");
}

#[test]
fn a_pause_gives_up_on_a_step_that_does_not_end_and_the_steps_go_on() {
    let shared = Shared::new(INTERVAL, Arc::default()).expect("an event");
    assert!(lock(&shared.turn).under_way);
    assert!(!shared.pause(Duration::from_millis(1)));
    assert!(!lock(&shared.turn).paused, "the order did not pause it");
    shared.done();
    assert!(shared.pause(Duration::from_millis(1)));
}

fn volume() -> VolumeName {
    VolumeName::from("disk")
}

#[test]
fn an_order_the_storage_server_does_not_answer_is_asked_until_it_does() {
    let shared = Shared::new(INTERVAL, Arc::default()).expect("an event");
    let asked = AtomicU64::new(0);
    let answered = asked_until_answered(&shared, || match asked.fetch_add(1, Ordering::Relaxed) {
        0..3 => Err(Undone::Unanswered {
            volume: volume(),
            status: tonic::Status::unavailable("not now"),
        }),
        _ => Ok(5),
    });
    assert_eq!(answered, Ok(5));
    assert_eq!(asked.load(Ordering::Relaxed), 4);
}

/// What the storage server lost says what becomes of the machine: writes of no
/// safe step, and it can go back; of a safe one, or damaged, and it stops.
#[test]
fn what_the_storage_server_lost_takes_the_machine_back_or_stops_it() {
    let shared = Shared::new(INTERVAL, Arc::default()).expect("an event");
    let halted = |undone: fn() -> Undone| {
        asked_until_answered(&shared, || Err::<(), _>(undone())).expect_err("it is halted")
    };
    assert!(matches!(
        halted(|| Undone::Gone {
            volume: volume(),
            committed: 3
        }),
        Halt::Back(_)
    ));
    let Halt::Stop(reason) = halted(|| Undone::Lost {
        volume: volume(),
        step: 4,
    }) else {
        panic!("a lost commit does not stop the machine");
    };
    assert!(
        reason.starts_with("the storage server was lost in the middle of a commit: "),
        "{reason}"
    );
    for undone in [
        || Undone::Damaged {
            volume: volume(),
            reason: String::from("a sum is wrong"),
        },
        || Undone::Refused {
            volume: volume(),
            reason: String::from("no"),
        },
        || Undone::NotKept(volume()),
    ] as [fn() -> Undone; 3]
    {
        assert!(matches!(halted(undone), Halt::Stop(_)));
    }
}

#[test]
fn a_page_lost_for_good_is_told_in_words() {
    use virtax_host_module::HealState;
    let counts = |stopped_for| HealCounts {
        state: HealState::Stopped,
        stopped_for: Some(stopped_for),
        step: 0,
        safe_step: 0,
        steps_made: 0,
        steps_safe: 0,
        hits_found: 0,
        rebuilt: 0,
        parity_made: 0,
        stepped_back: 0,
        stopped: 1,
        silent: 0,
        not_ours: 0,
        before_on: 0,
        patrolled: 0,
        retired_frames: 0,
        parity_pages: 0,
        heal_layers: 0,
        last_bad_frame: 0,
        last_bad_index: 17,
        walk_us_last: 0,
        fold_us_max: 0,
        folds_given_up: 0,
    };
    for (why, words) in [
        (
            HealStop::TwoOfAGroup,
            "two pages of one group were lost at once, one of them page 17",
        ),
        (
            HealStop::PageAndParity,
            "the parity of a group and one of its pages were lost at once: page 17",
        ),
        (
            HealStop::ZeroPage,
            "the page of zeros that every machine of this host shares was lost",
        ),
        (HealStop::BeforeOn, "a page was lost before healing was on"),
    ] {
        assert_eq!(stopped(Ok(counts(why))), Halt::Stop(String::from(words)));
    }
}
