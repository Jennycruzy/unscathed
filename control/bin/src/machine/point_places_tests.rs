use virtax_cluster::proto::{NewDevice, NewNet, new_device};
use virtax_cluster::state::{Points, State};
use virtax_machine::proto::{
    BlockDevice, Device, FromEfi, FromPoint, Point, Shape, Start, device, start,
};

use super::at_the_point_s_places;

fn block(name: &str, at: Option<&str>) -> BlockDevice {
    BlockDevice {
        name: name.to_owned(),
        disk: format!("dsk_{name}"),
        mount_at: at.map(str::to_owned),
    }
}

/// The point p1, whose machine had `data` at /data and `logs` at no place.
fn a_point() -> State {
    let mut state = State::default();
    let Ok(_) = state.put::<Points>(Point {
        id: "p1".to_owned(),
        ready: true,
        shape: Some(Shape {
            devices: [
                block("boot", None),
                block("data", Some("/data")),
                block("logs", None),
            ]
            .into_iter()
            .map(|block| Device {
                kind: Some(device::Kind::Block(block)),
            })
            .collect(),
            ..Default::default()
        }),
        ..Default::default()
    });
    state
}

fn from(point: &str) -> Start {
    Start {
        from: Some(start::From::Point(FromPoint {
            point: point.to_owned(),
            disk: "dsk_boot".to_owned(),
        })),
    }
}

fn given(blocks: &[(&str, Option<&str>)]) -> Vec<NewDevice> {
    blocks
        .iter()
        .map(|(name, at)| NewDevice {
            kind: Some(new_device::Kind::Block(block(name, *at))),
        })
        .chain(std::iter::once(NewDevice {
            kind: Some(new_device::Kind::Net(NewNet {
                name: "eth0".to_owned(),
                ..Default::default()
            })),
        }))
        .collect()
}

fn places(devices: &[NewDevice]) -> Vec<(String, Option<String>)> {
    devices
        .iter()
        .filter_map(|device| match &device.kind {
            Some(new_device::Kind::Block(block)) => {
                Some((block.name.clone(), block.mount_at.clone()))
            }
            _ => None,
        })
        .collect()
}

fn placed(name: &str, at: Option<&str>) -> (String, Option<String>) {
    (name.to_owned(), at.map(str::to_owned))
}

#[test]
fn a_block_of_a_machine_from_a_point_given_without_a_place_is_at_the_place_the_point_s_block_had() {
    let state = a_point();
    let filled = at_the_point_s_places(
        &state,
        Some(&from("p1")),
        given(&[("data", None), ("logs", None)]),
    );
    assert_eq!(
        places(&filled),
        [placed("data", Some("/data")), placed("logs", None)]
    );
    assert_eq!(filled.last(), given(&[]).last(), "a net is left as given");
}

#[test]
fn a_block_of_a_machine_from_a_point_given_a_place_keeps_it_an_empty_one_too() {
    let state = a_point();
    let filled = at_the_point_s_places(
        &state,
        Some(&from("p1")),
        given(&[("data", Some("/other")), ("logs", Some("/logs"))]),
    );
    assert_eq!(
        places(&filled),
        [
            placed("data", Some("/other")),
            placed("logs", Some("/logs"))
        ]
    );
    let filled = at_the_point_s_places(&state, Some(&from("p1")), given(&[("data", Some(""))]));
    assert_eq!(places(&filled), [placed("data", Some(""))]);
}

#[test]
fn a_machine_not_from_a_point_or_from_a_point_not_held_is_left_as_given() {
    let state = a_point();
    let as_given = given(&[("data", None)]);
    assert_eq!(
        at_the_point_s_places(&state, Some(&from("p2")), as_given.clone()),
        as_given
    );
    assert_eq!(
        at_the_point_s_places(&state, None, as_given.clone()),
        as_given
    );
    let efi = Start {
        from: Some(start::From::Efi(FromEfi {
            disk: "dsk_boot".to_owned(),
            ..Default::default()
        })),
    };
    assert_eq!(
        at_the_point_s_places(&state, Some(&efi), as_given.clone()),
        as_given
    );
}
