use std::cell::RefCell;
use std::time::Duration;

use crate::control_api::{Asked, leader_among};

fn names() -> Vec<String> {
    ["ctl-0", "ctl-1", "ctl-2"].map(String::from).to_vec()
}

/// Asks node `i` its answers in turn, the last answer again once they run out,
/// and counts every ask.
fn answering(answers: Vec<Vec<Asked>>) -> (RefCell<Vec<Vec<Asked>>>, RefCell<Vec<usize>>) {
    (RefCell::new(answers), RefCell::new(Vec::new()))
}

#[tokio::test]
async fn a_first_control_node_that_cannot_be_reached_is_passed_over_for_the_next() {
    let (answers, asked) = answering(vec![
        vec![Asked::Unreached(String::from(
            "ssh: connect to host: timed out",
        ))],
        vec![Asked::Leader(String::from("ctl-2"))],
        vec![Asked::Leader(String::from("ctl-2"))],
    ]);
    let found = leader_among(
        &names(),
        |i| {
            asked.borrow_mut().push(i);
            let mut answers = answers.borrow_mut();
            let mine = &mut answers[i];
            let said = if mine.len() > 1 {
                mine.remove(0)
            } else {
                mine[0].clone()
            };
            async move { said }
        },
        Duration::from_secs(5),
        Duration::from_millis(1),
    )
    .await
    .expect("ctl-1 names the leader");
    assert_eq!(found, (1, String::from("ctl-2")));
    assert_eq!(
        *asked.borrow(),
        [0, 1],
        "asked once each, in the file's order"
    );
}

#[tokio::test]
async fn a_refused_key_fails_at_once_naming_the_node() {
    let (answers, asked) = answering(vec![
        vec![Asked::Refused(String::from(
            "Unauthenticated: the key is not known",
        ))],
        vec![Asked::Leader(String::from("ctl-1"))],
        vec![Asked::Leader(String::from("ctl-1"))],
    ]);
    let refused = leader_among(
        &names(),
        |i| {
            asked.borrow_mut().push(i);
            let said = answers.borrow()[i][0].clone();
            async move { said }
        },
        Duration::from_secs(60),
        Duration::from_millis(1),
    )
    .await
    .expect_err("a refused key is never waited out");
    let refused = format!("{refused:#}");
    assert!(
        refused.contains("control node 'ctl-0' refused the installer's API key")
            && refused.contains("Unauthenticated: the key is not known"),
        "{refused}"
    );
    assert_eq!(*asked.borrow(), [0], "no other node is asked");
}

#[tokio::test]
async fn no_leader_named_within_the_bound_says_what_each_node_answered() {
    let (answers, _) = answering(vec![
        vec![Asked::Unreached(String::from("ssh: no route to host"))],
        vec![Asked::NoLeaderYet],
        vec![Asked::Unreached(String::from(
            "Cluster/Nodes RPC failed: deadline",
        ))],
    ]);
    let timed_out = leader_among(
        &names(),
        |i| {
            let said = answers.borrow()[i][0].clone();
            async move { said }
        },
        Duration::from_millis(30),
        Duration::from_millis(5),
    )
    .await
    .expect_err("no node names a leader");
    let timed_out = format!("{timed_out:#}");
    assert!(
        timed_out.contains("no control node named a leader within 0s")
            && timed_out.contains("ctl-0: ssh: no route to host")
            && timed_out.contains("ctl-1: it answers and names no leader yet")
            && timed_out.contains("ctl-2: Cluster/Nodes RPC failed: deadline"),
        "{timed_out}"
    );
}

#[tokio::test]
async fn a_node_that_names_no_leader_yet_is_asked_again_in_the_next_round() {
    let (answers, asked) = answering(vec![
        vec![Asked::NoLeaderYet, Asked::Leader(String::from("ctl-0"))],
        vec![Asked::NoLeaderYet],
        vec![Asked::NoLeaderYet],
    ]);
    let found = leader_among(
        &names(),
        |i| {
            asked.borrow_mut().push(i);
            let mut answers = answers.borrow_mut();
            let mine = &mut answers[i];
            let said = if mine.len() > 1 {
                mine.remove(0)
            } else {
                mine[0].clone()
            };
            async move { said }
        },
        Duration::from_secs(5),
        Duration::from_millis(1),
    )
    .await
    .expect("a leader is elected meanwhile");
    assert_eq!(found, (0, String::from("ctl-0")));
    assert_eq!(*asked.borrow(), [0, 1, 2, 0]);
}

#[test]
fn a_refused_key_is_told_apart_from_a_node_that_cannot_be_asked() {
    use anyhow::Context as _;
    use tonic::Status;
    use virtax_control_api::cluster::NodesAnswer;

    use crate::control_api::classified;
    let failed = |status: Status| -> anyhow::Result<NodesAnswer> {
        Err(status).context("Cluster/Nodes RPC failed")
    };
    for status in [
        Status::unauthenticated("the key is not known"),
        Status::permission_denied("the key may not ask this"),
    ] {
        assert!(matches!(classified(failed(status)), Asked::Refused(_)));
    }
    assert!(matches!(
        classified(failed(Status::unavailable("no leader to forward to"))),
        Asked::Unreached(_)
    ));
    assert!(matches!(
        classified(Err(anyhow::anyhow!("connection refused"))),
        Asked::Unreached(_)
    ));
    let answer = |leader: Option<&str>| NodesAnswer {
        leader: leader.map(String::from),
        ..Default::default()
    };
    assert_eq!(
        classified(Ok(answer(Some("ctl-1")))),
        Asked::Leader(String::from("ctl-1"))
    );
    assert_eq!(classified(Ok(answer(Some("")))), Asked::NoLeaderYet);
    assert_eq!(classified(Ok(answer(None))), Asked::NoLeaderYet);
}
