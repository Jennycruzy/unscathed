//! A worker that stops while a machine's start is under way leaves the vmm
//! it took for it as it is, holding the machine and never having started
//! it. At its next start that vmm is no run of the machine that ended: the
//! machine is started again, and nothing of it is reported stopped, so a
//! capture asked of it is not failed for a stop that never was.

use super::run::{kill_vmm, point_of, until_captures_let_go};
use super::*;

/// Whether a vmm runs `machine`: holds it and has started it.
fn vmm_runs(staged: &Staged, machine: &str) -> bool {
    staged
        .processes
        .running
        .lock()
        .unwrap()
        .values()
        .any(|(_, vmm)| {
            vmm.0
                .lock()
                .unwrap()
                .holding
                .as_ref()
                .is_some_and(|(held, phase)| {
                    held.id == machine && *phase == i32::from(machine::Phase::Running)
                })
        })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_left_unfinished_by_a_worker_that_stopped_is_started_again_and_no_stop_is_reported()
{
    let mut staged = Staged::up_applying(69, cluster::Applies { from: 5, to: 12 }).await;
    let machine = "mch-unfinished";
    staged.machine(machine, SMALL).await;
    staged.stop_worker().await;
    kill_vmm(&staged, machine).await;
    staged
        .propose(cluster::change::Change::CaptureMachine(
            cluster::CaptureMachine {
                machine: machine.into(),
                point: "pnt-unfinished".into(),
                made: None,
                described: None,
                disks: vec![cluster::CapturedDisk {
                    name: "boot".into(),
                    disk: "dsk-pnt-unfinished".into(),
                    live: "lyr-pnt-unfinished".into(),
                }],
            },
        ))
        .await;
    // The start again is held in its vmm, which holds the machine and has not
    // started it, and the worker stops then.
    let processes = Arc::clone(&staged.processes);
    let gate = &processes.starts.gate;
    *gate.at.lock().unwrap() = Some(crate::work::tests::overtaken::Step::Start);
    staged.start_worker();
    tokio::time::timeout(PATIENCE, gate.reached.cancelled())
        .await
        .expect("the start again reaches its vmm");
    staged.stop_worker().await;
    staged.start_worker();
    tokio::time::timeout(PATIENCE, async {
        while !vmm_runs(&staged, machine) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the machine runs again");
    until_captures_let_go(&staged, machine).await;
    let point = point_of(&staged, "pnt-unfinished").expect("the point is there");
    assert_eq!(
        point.failed, None,
        "no stop of the machine is reported, so the point is not failed for one: {point:?}"
    );
    assert!(!point.ready, "agreed before the new run, it is never taken");
    assert_eq!(
        staged.placed(machine).map(|placed| placed.phase()),
        Some(model::Phase::Running)
    );
    staged.down().await;
}

/// A wake cut the same way: the vmm holds the machine and has not yet taken
/// its state. At the worker's next start the machine is woken again from the
/// same point, as it was hibernated: it is never reported stopped, which
/// would start it afresh without its memory.
#[tokio::test(flavor = "multi_thread")]
async fn a_wake_left_unfinished_by_a_worker_that_stopped_is_woken_again_from_its_point() {
    let mut staged = Staged::up_applying(70, cluster::Applies { from: 5, to: 12 }).await;
    let machine = "mch-unwoken";
    staged.machine(machine, SMALL).await;
    staged.hibernate(machine).await;
    staged.until_phase(machine, model::Phase::Hibernated).await;
    let restored = staged.states.restored_of(machine).len();
    let processes = Arc::clone(&staged.processes);
    let gate = &processes.starts.gate;
    *gate.at.lock().unwrap() = Some(crate::work::tests::overtaken::Step::Start);
    staged.wake(machine).await;
    tokio::time::timeout(PATIENCE, gate.reached.cancelled())
        .await
        .expect("the wake reaches its vmm");
    staged.stop_worker().await;
    staged.start_worker();
    staged.until_phase(machine, model::Phase::Running).await;
    assert_eq!(
        staged.memories.wrong(),
        Vec::<String>::new(),
        "its memory came back as saved"
    );
    let now = staged.states.restored_of(machine);
    assert!(
        now.len() > restored,
        "it was taken from a state, not started afresh"
    );
    assert_eq!(
        now.last(),
        staged.states.last(machine).as_ref(),
        "from the last state saved of it: its point is whole"
    );
    staged.down().await;
}

/// A start of a machine wanted paused, cut the same way, is started again,
/// and the machine is paused as it was wanted, never reported stopped.
#[tokio::test(flavor = "multi_thread")]
async fn a_paused_start_left_unfinished_by_a_worker_that_stopped_is_started_again_paused() {
    let mut staged = Staged::up_applying(71, cluster::Applies { from: 5, to: 12 }).await;
    let machine = "mch-unpaused";
    staged.machine(machine, SMALL).await;
    staged.stop_worker().await;
    kill_vmm(&staged, machine).await;
    staged
        .propose(cluster::change::Change::PauseMachine(
            cluster::PauseMachine {
                machine: machine.into(),
            },
        ))
        .await;
    let processes = Arc::clone(&staged.processes);
    let gate = &processes.starts.gate;
    *gate.at.lock().unwrap() = Some(crate::work::tests::overtaken::Step::Start);
    staged.start_worker();
    tokio::time::timeout(PATIENCE, gate.reached.cancelled())
        .await
        .expect("the start again reaches its vmm");
    staged.stop_worker().await;
    staged.start_worker();
    staged.until_phase(machine, model::Phase::Paused).await;
    assert!(
        staged
            .processes
            .running
            .lock()
            .unwrap()
            .values()
            .any(|(_, vmm)| vmm
                .0
                .lock()
                .unwrap()
                .holding
                .as_ref()
                .is_some_and(|(held, phase)| held.id == machine
                    && *phase == i32::from(machine::Phase::Paused))),
        "its vmm holds it paused"
    );
    staged.down().await;
}
