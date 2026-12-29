use super::*;
use virtax_cluster::proto::{MemoryRegion, Placed, PointTaken, Taken as Took};
use virtax_cluster::state::Machines;
use virtax_machine::proto::Phase;

const A: &str = "mch_0123456789abcdef0123";
const B: &str = "mch_fedcba9876543210fedc";

/// The point `point` of machine `machine`, its regions' layers bottom to top.
fn taken(state: &mut State, point: &str, machine: &str, regions: &[&[&str]]) {
    let Ok(_) = state.put::<Taken>(PointTaken {
        point: point.to_owned(),
        machine: machine.to_owned(),
        taken: Some(Took {
            memory: regions
                .iter()
                .enumerate()
                .map(|(at, layers)| MemoryRegion {
                    at: (at as u64) << 30,
                    size: 1 << 30,
                    layers: layers.iter().map(|layer| (*layer).to_owned()).collect(),
                })
                .collect(),
            disks: Vec::new(),
        }),
        kept: false,
    });
}

fn own(machine: &str, stamp: &str) -> String {
    format!("{machine}.{stamp}")
}

/// A point of A one of whose regions has B's own layer newest is said, with
/// both machines.
#[test]
fn a_point_with_a_region_whose_newest_layer_is_another_machine_s_own_is_said() {
    let mut state = State::default();
    let (mine, theirs, under) = (own(A, "18ed01"), own(B, "18ed02"), own(B, "18ed00"));
    taken(&mut state, "pnt_1", A, &[&[&mine], &[&under, &theirs]]);
    assert_eq!(
        borrowed(&state),
        vec![Borrowed {
            point: String::from("pnt_1"),
            machine: String::from(A),
            other: String::from(B),
            hibernation: false,
        }]
    );
}

/// A machine started from another machine's point stands on that machine's
/// layers, but every region's newest layer is its own: its points are sound,
/// and nothing is said of them.
#[test]
fn a_point_of_a_machine_started_from_another_machine_s_point_is_not_said() {
    let mut state = State::default();
    let (theirs, mine) = (own(B, "18ed00"), own(A, "18ed01"));
    taken(&mut state, "pnt_2", A, &[&["base", &theirs, &mine]]);
    assert_eq!(borrowed(&state), Vec::new());
}

/// A layer whose name is not one the worker gives an own layer (a provided
/// layer, or any other) names no machine: nothing is said.
#[test]
fn a_newest_layer_not_named_as_an_own_layer_is_not_said() {
    let mut state = State::default();
    taken(
        &mut state,
        "pnt_3",
        A,
        &[
            &["lyr_base"],
            &["mch_short.18ed"],
            &[&format!("{B}.notHex")],
        ],
    );
    assert_eq!(borrowed(&state), Vec::new());
}

/// A machine's hibernation taken this way is said as one not to wake.
#[test]
fn a_hibernation_taken_this_way_is_said_as_one_not_to_wake() {
    let mut state = State::default();
    let (mine, theirs) = (own(A, "18ed01"), own(B, "18ed02"));
    taken(&mut state, "pnt_h", A, &[&[&mine], &[&theirs]]);
    let mut machine = Placed {
        id: A.to_owned(),
        from: Some(String::from("pnt_h")),
        ..Default::default()
    };
    machine.set_wanted(Phase::Hibernated);
    machine.set_phase(Phase::Hibernated);
    let Ok(_) = state.put::<Machines>(machine);
    let found = borrowed(&state);
    assert_eq!(found.len(), 1);
    assert!(found[0].hibernation, "{found:?}");
}

/// Each point is said once when first found, and again only after
/// SAID_AGAIN while it is there; one gone is forgotten.
#[test]
fn each_point_is_said_once_and_again_only_after_a_while() {
    let found = vec![Borrowed {
        point: String::from("pnt_1"),
        machine: String::from(A),
        other: String::from(B),
        hibernation: false,
    }];
    let mut said = BTreeMap::new();
    let now = Instant::now();
    say(&mut said, &found, now);
    let first = said["pnt_1"];
    say(&mut said, &found, now + std::time::Duration::from_secs(60));
    assert_eq!(said["pnt_1"], first, "not said again within SAID_AGAIN");
    let later = now + virtax_cluster::proposer::SAID_AGAIN;
    say(&mut said, &found, later);
    assert_eq!(said["pnt_1"], later, "said again after it");
    say(&mut said, &[], later);
    assert!(said.is_empty(), "a point gone is forgotten");
}
