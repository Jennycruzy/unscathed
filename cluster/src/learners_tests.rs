use std::collections::{BTreeMap, BTreeSet};

use openraft::{BasicNode, Membership};

use super::{Learners, NodeName, learners_wanted, proto, raft, state};

fn id(name: &str) -> u64 {
    raft::id(&NodeName::from(name.to_owned()))
}

fn worker(state: &mut state::State, name: &str, at: &str) {
    let Ok(_) = state.put::<state::Members>(proto::Member {
        node: Some(proto::Learner {
            kind: Some(proto::learner::Kind::Worker(proto::Worker {
                name: name.to_owned(),
                at: at.to_owned(),
            })),
        }),
        ..Default::default()
    });
}

/// Control nodes ctl-0 and ctl-1 are the voters; `learners` the raft's
/// learners, by name and address.
fn membership(learners: &[(&str, &str)]) -> Membership<u64, BasicNode> {
    let voters: BTreeSet<u64> = [id("ctl-0"), id("ctl-1")].into();
    let mut nodes: BTreeMap<u64, BasicNode> = voters
        .iter()
        .map(|voter| (*voter, BasicNode::new("10.0.0.1")))
        .collect();
    for (name, at) in learners {
        nodes.insert(id(name), BasicNode::new(*at));
    }
    Membership::new(vec![voters], nodes).expect("a membership")
}

/// The learners are set to the members: a learner that is no member is
/// taken out, a member that is no learner is put in, and one whose learner
/// is at another address is set at its member's.
#[test]
fn the_learners_wanted_are_the_members_at_their_addresses() {
    let mut state = state::State::default();
    worker(&mut state, "w-kept", "10.0.1.1");
    worker(&mut state, "w-new", "10.0.1.2");
    worker(&mut state, "w-moved", "10.0.1.3");
    let learners = learners_wanted(
        &state,
        &membership(&[
            ("w-kept", "10.0.1.1"),
            ("w-moved", "10.0.9.9"),
            ("w-left", "10.0.1.4"),
        ]),
    );
    assert_eq!(
        learners,
        Learners {
            out: [id("w-left")].into(),
            in_: [(id("w-new"), BasicNode::new("10.0.1.2"))].into(),
            moved: [(id("w-moved"), BasicNode::new("10.0.1.3"))].into(),
        }
    );
}

/// A voter, a control node, is never taken out, put in or moved, whatever
/// the members are; and nothing is wanted when the learners are the members.
#[test]
fn a_voter_is_never_touched_and_nothing_is_wanted_when_all_agree() {
    let mut state = state::State::default();
    worker(&mut state, "w-0", "10.0.1.1");
    // A member under a control node's name is no learner to make.
    worker(&mut state, "ctl-1", "10.0.1.9");
    let learners = learners_wanted(&state, &membership(&[("w-0", "10.0.1.1")]));
    assert!(learners.is_empty(), "{learners:?}");
}
