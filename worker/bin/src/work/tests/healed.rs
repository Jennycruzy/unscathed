//! A machine wanted healed is, and is not for as long as its vmm saves it,
//! pauses it or changes its devices.

use super::alter::{
    captured, change_named, data_plugged, running_named, settled_in, until_did, wanted_in,
};
use super::*;

fn healed_in(trial: &super::alter::Trial, name: &str, healed: bool) {
    change_named(&trial.local, name, &|m| m.healed = healed);
}

/// The last thing done is that healing came on.
fn on_at_the_end(did: &[Did]) -> bool {
    did.iter()
        .rev()
        .find(|did| !matches!(did, Did::Began { .. }))
        == Some(&Did::Healed(true))
}

fn healing_of(did: &[Did]) -> Vec<bool> {
    did.iter()
        .filter_map(|did| match did {
            Did::Healed(on) => Some(*on),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_machine_is_healed_while_it_is_wanted_to_be() {
    let name = "healed-on-and-off";
    let trial = running_named(name, None).await;
    healed_in(&trial, name, true);
    until_did(&trial.processes, name, on_at_the_end).await;
    healed_in(&trial, name, false);
    let did = until_did(&trial.processes, name, |did| {
        did.contains(&Did::Healed(false))
    })
    .await;
    assert_eq!(healing_of(&did), [true, false]);
    trial.end().await;
}

#[tokio::test]
async fn a_healed_machine_is_given_a_disk_with_its_healing_off_and_heals_again() {
    let name = "healed-and-plugged";
    let trial = running_named(name, None).await;
    healed_in(&trial, name, true);
    until_did(&trial.processes, name, on_at_the_end).await;
    data_plugged(&trial, name);
    let did = until_did(&trial.processes, name, |did| {
        did.contains(&Did::Plugged("data".into())) && on_at_the_end(did)
    })
    .await;
    assert_eq!(healing_of(&did), [true, false, true]);
    trial.end().await;
}

#[tokio::test]
async fn a_healed_machine_is_captured_and_heals_again() {
    let name = "healed-and-captured";
    let trial = running_named(name, None).await;
    healed_in(&trial, name, true);
    until_did(&trial.processes, name, on_at_the_end).await;
    captured(&trial, name, "p-healed").await;
    let did = until_did(&trial.processes, name, |did| {
        did.iter().any(|did| matches!(did, Did::Saved(_))) && on_at_the_end(did)
    })
    .await;
    assert_eq!(healing_of(&did), [true, false, true]);
    trial.end().await;
}

#[tokio::test]
async fn a_healed_machine_is_paused_resumed_and_hibernated() {
    let name = "healed-and-put-away";
    let trial = running_named(name, None).await;
    healed_in(&trial, name, true);
    until_did(&trial.processes, name, on_at_the_end).await;
    wanted_in(&trial, name, Phase::Paused).await;
    settled_in(&trial, name, Phase::Paused, Phase::Paused).await;
    wanted_in(&trial, name, Phase::Running).await;
    let did = until_did(&trial.processes, name, |did| healing_of(did).len() == 3).await;
    assert_eq!(healing_of(&did), [true, false, true]);
    wanted_in(&trial, name, Phase::Hibernated).await;
    settled_in(&trial, name, Phase::Hibernated, Phase::Hibernated).await;
    trial.end().await;
}

/// One its vmm cannot heal runs on and says why.
#[tokio::test]
async fn a_machine_that_cannot_be_healed_runs_on_and_says_why() {
    let name = "cannot-heal";
    let trial = running_named(name, None).await;
    healed_in(&trial, name, true);
    let id = MachineId::from(name);
    let said = tokio::time::timeout(Duration::from_secs(9), async {
        loop {
            if let Some(words) = waiting::reason(&id, waiting::Source::Healing) {
                return words;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("it says why");
    assert_eq!(
        said,
        "its memory is not healed: the vmm refused to heal its memory: this host cannot heal memory"
    );
    assert_eq!(
        trial.local.state().machines[&id].phase,
        Phase::Running,
        "it runs on"
    );
    healed_in(&trial, name, false);
    tokio::time::timeout(Duration::from_secs(9), async {
        while waiting::holds(&id, waiting::Source::Healing) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("it no longer says so");
    trial.end().await;
}
