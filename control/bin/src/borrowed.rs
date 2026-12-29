//! A point that holds another machine's memory: one taken of a machine whose
//! record, after its host module was loaded anew, named a region the module
//! had made since for another machine (public 2966). Known by a region of the
//! point's memory whose newest layer was made as another machine's own: the
//! worker makes every own layer as the machine's id, a dot and a stamp, so a
//! sound point's every region has its own machine's layer newest, whatever
//! points of other machines lie under it. The leader says each such point;
//! it changes nothing.

use std::collections::BTreeMap;
use std::time::Instant;

use virtax_cluster::state::{Machines, Points, State, Taken};
use virtax_machine::proto::Phase;

/// A point some region of whose memory is another machine's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Borrowed {
    pub point: String,
    pub machine: String,
    pub other: String,
    /// The point is its machine's hibernation: a wake of it would hand the
    /// other machine's memory to it.
    pub hibernation: bool,
}

/// The machine an own layer named `layer` was made for, as the worker names
/// every own layer: a machine's id (`mch_` and twenty hex digits), a dot and
/// a stamp in hex. None for any other name.
fn made_for(layer: &str) -> Option<&str> {
    let (machine, stamp) = layer.split_once('.')?;
    let id = machine.strip_prefix("mch_")?;
    let hex = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_hexdigit());
    (id.len() == 20 && hex(id) && hex(stamp)).then_some(machine)
}

/// Every point of the record some region of whose memory has, newest, a layer
/// made as another machine's own: by point.
pub fn borrowed(state: &State) -> Vec<Borrowed> {
    let mut found = Vec::new();
    for taken in state.table::<Taken>().in_order() {
        let machine = match taken.machine.is_empty() {
            false => taken.machine.clone(),
            true => match state.table::<Points>().get(&taken.point) {
                Some(point) => point.of.clone(),
                None => continue,
            },
        };
        let other = taken
            .taken
            .iter()
            .flat_map(|of| &of.memory)
            .filter_map(|region| region.layers.last())
            .filter_map(|newest| made_for(newest))
            .find(|other| *other != machine);
        let Some(other) = other else {
            continue;
        };
        let hibernation = state
            .table::<Machines>()
            .get(&machine)
            .is_some_and(|known| {
                known.from.as_deref() == Some(taken.point.as_str())
                    && known.wanted() == Phase::Hibernated
            });
        found.push(Borrowed {
            point: taken.point.clone(),
            machine,
            other: String::from(other),
            hibernation,
        });
    }
    found
}

/// Says, at warn, each point [`borrowed`] finds: once when it is first seen,
/// and once every [`virtax_cluster::proposer::SAID_AGAIN`] while it is there.
pub fn say(said: &mut BTreeMap<String, Instant>, found: &[Borrowed], now: Instant) {
    said.retain(|point, _| found.iter().any(|found| found.point == *point));
    for found in found {
        if said.get(&found.point).is_some_and(|at| {
            now.saturating_duration_since(*at) < virtax_cluster::proposer::SAID_AGAIN
        }) {
            continue;
        }
        match found.hibernation {
            true => tracing::warn!(
                point = found.point,
                machine = found.machine,
                other = found.other,
                "this point, the machine's hibernation, holds memory of another machine, taken with it after a host restart (public 2966): do not wake the machine; stop it, which boots it from its disks, and remove the point"
            ),
            false => tracing::warn!(
                point = found.point,
                machine = found.machine,
                other = found.other,
                "this point holds memory of another machine, taken with it after a host restart (public 2966): whoever can start from it can read that memory; remove the point"
            ),
        }
        said.insert(found.point.clone(), now);
    }
}

#[cfg(test)]
mod tests;
