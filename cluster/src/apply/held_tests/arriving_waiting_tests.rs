//! From the fourteenth rules the worker a machine arrives from says why the
//! machine waits, as the worker it is on does: the later word of the two is
//! the machine's, and once the machine arrives no more neither stands.
//! Below them the worker it arrives from is not the machine's worker.

use super::*;

fn at(rules: u32) -> State {
    let mut state = State::from(proto::State {
        rules,
        ..Default::default()
    });
    for (name, at) in [("w1", "10.0.0.1"), ("w2", "10.0.0.2")] {
        done::<proto::Member>(apply(
            &mut state,
            change(Change::Join(proto::JoinNode {
                name: String::from(name),
                at: String::from(at),
                kind: proto::NodeKind::Worker as i32,
                applies: Some(crate::APPLIES),
                has: Some(virtax_machine::proto::Has {
                    architecture: virtax_machine::proto::Architecture::X8664 as i32,
                    interrupt_controllers: Vec::new(),
                }),
            })),
        ));
    }
    done::<model::Network>(apply(
        &mut state,
        change(Change::CreateNetwork(proto::CreateNetwork {
            id: String::from("n1"),
            ..Default::default()
        })),
    ));
    disk(&mut state, "d1");
    done::<proto::Placed>(apply(&mut state, efi_machine("m1", "d1", "10.1.0.2")));
    // Switched from w1 to w2, and not yet run there.
    state.update::<Machines, _>(&String::from("m1"), |machine| {
        machine.on = Some(String::from("w2"));
        machine.arriving = Some(proto::Arriving {
            from: String::from("w1"),
        });
    });
    state
}

/// The words `why` on m1, as `by` reports them, its `sequence`-th report.
fn waits(state: &mut State, by: &str, sequence: u64, why: &str) -> Outcome {
    apply(
        state,
        change(Change::Reported(proto::Reported {
            reported: Some(Reported::Waiting(proto::reported::Waiting {
                machine: String::from("m1"),
                why: Some(String::from(why)),
            })),
            by: String::from(by),
            incarnation: 1,
            sequence,
            made_of: None,
        })),
    )
}

fn waiting(state: &State) -> Option<String> {
    held::machine(state, 0).waiting.clone()
}

#[test]
fn from_the_fourteenth_rules_the_worker_a_machine_arrives_from_says_why_it_waits() {
    let mut state = at(13);
    let Outcome::Refused(refusal) = waits(&mut state, "w1", 1, "sent again") else {
        panic!("taken below the fourteenth");
    };
    assert_eq!(refusal.detail_type, "virtax.cluster.NotItsWorker");
    assert_eq!(waiting(&state), None);

    let mut state = at(14);
    done::<proto::Placed>(waits(&mut state, "w1", 1, "held still, sent again"));
    assert_eq!(waiting(&state).as_deref(), Some("held still, sent again"));
    done::<proto::Placed>(waits(&mut state, "w2", 1, "taking it over"));
    assert_eq!(
        waiting(&state).as_deref(),
        Some("taking it over"),
        "the later word of the two"
    );
    done::<proto::Placed>(waits(&mut state, "w1", 2, "held still, asked back"));
    assert_eq!(waiting(&state).as_deref(), Some("held still, asked back"));
    done::<proto::Placed>(report(
        &mut state,
        Reported::Transition(proto::Transition {
            machine: String::from("m1"),
            to: Phase::Running as i32,
            on: String::from("w2"),
        }),
    ));
    assert_eq!(held::machine(&state, 0).arriving, None);
    assert_eq!(
        waiting(&state),
        None,
        "once it arrives no more, neither stands"
    );
    let Outcome::Refused(refusal) = waits(&mut state, "w1", 3, "late") else {
        panic!("a word of the worker it no longer arrives from was taken");
    };
    assert_eq!(refusal.detail_type, "virtax.cluster.NotItsWorker");
}
