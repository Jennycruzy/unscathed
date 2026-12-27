//! The devices of machines' nets on this worker: each net has one of its
//! own, its name allotted by the worker and kept with the net, across the
//! worker's own restart, so that two nets never share one, whatever their
//! machines and their own names are.
//!
//! A name is the taps' prefix and the first hex digits of a hash of the
//! net's machine and name. The first tried for a net is the one builds
//! before allotting gave it, so that a machine running through an upgrade
//! keeps its device; a name held by another net, or that of a device on the
//! host the worker did not allot to the net, is passed over for the next.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::Context;

/// Linux's longest name of a device, less its nul.
pub const DEVICE_NAME: usize = 15;

/// A net of a machine, under the taps' prefix it is named with.
type Key = (String, String, String);

fn key(prefix: &str, machine: &str, net: &str) -> Key {
    (prefix.to_owned(), machine.to_owned(), net.to_owned())
}

/// The first name a net may be given: the one builds before allotting gave
/// it.
pub fn first(prefix: &str, machine: &str, net: &str) -> String {
    candidate(prefix, machine, net, 0)
}

/// The `tries`-th name a net may be given.
fn candidate(prefix: &str, machine: &str, net: &str, tries: u32) -> String {
    let named = match tries {
        0 => format!("{machine}/{net}"),
        tries => format!("{machine}/{net}#{tries}"),
    };
    let hash = named.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });
    let mut name = format!("{prefix}{hash:08x}");
    name.truncate(DEVICE_NAME);
    name
}

/// The names allotted, and where they are kept.
pub struct Table {
    names: BTreeMap<Key, String>,
    kept: Option<PathBuf>,
    /// Whether the host has a device of that name.
    there: fn(&str) -> bool,
}

fn on_the_host(name: &str) -> bool {
    Path::new("/sys/class/net").join(name).exists()
}

impl Table {
    pub const fn new(there: fn(&str) -> bool) -> Self {
        Self {
            names: BTreeMap::new(),
            kept: None,
            there,
        }
    }

    /// Keeps the table at `path` from now on, taking what it holds: what
    /// the worker allotted before its restart.
    pub fn keep_at(&mut self, path: &Path) -> anyhow::Result<()> {
        match std::fs::read(path) {
            Ok(bytes) => {
                let kept: Vec<(String, String, String, String)> = serde_json::from_slice(&bytes)
                    .with_context(|| format!("{} holds no taps' names", path.display()))?;
                for (prefix, machine, net, name) in kept {
                    self.names.insert((prefix, machine, net), name);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("cannot read {}", path.display()));
            }
        }
        self.kept = Some(path.to_owned());
        Ok(())
    }

    fn keep(&self) -> anyhow::Result<()> {
        let Some(path) = &self.kept else {
            return Ok(());
        };
        let kept: Vec<(&str, &str, &str, &str)> = self
            .names
            .iter()
            .map(|((prefix, machine, net), name)| {
                (
                    prefix.as_str(),
                    machine.as_str(),
                    net.as_str(),
                    name.as_str(),
                )
            })
            .collect();
        let written = path.with_extension("new");
        std::fs::write(&written, serde_json::to_vec(&kept)?)
            .with_context(|| format!("cannot write {}", written.display()))?;
        std::fs::rename(&written, path).with_context(|| format!("cannot keep {}", path.display()))
    }

    /// The name the net would be given now: none another net holds, and
    /// none of a device on the host, but for the first a net may be given
    /// when `adopted`.
    fn free(&self, prefix: &str, machine: &str, net: &str, adopted: bool) -> String {
        let held = |name: &str| self.names.values().any(|held| held == name);
        (0..)
            .map(|tries| (tries, candidate(prefix, machine, net, tries)))
            .find(|(tries, name)| !held(name) && ((adopted && *tries == 0) || !(self.there)(name)))
            .map(|(_, name)| name)
            .unwrap_or_default()
    }

    /// The name of the device of net `net` of `machine`: the one allotted
    /// to it, or the one it would be given now. Nothing is allotted.
    pub fn name(&self, prefix: &str, machine: &str, net: &str) -> String {
        match self.names.get(&key(prefix, machine, net)) {
            Some(name) => name.clone(),
            None => self.free(prefix, machine, net, false),
        }
    }

    /// Allots the net a device's name, kept with it from now on, unless it
    /// has one. A device on the host under the first name it may be given
    /// is taken as its own only when `adopted`: a machine found running at
    /// the worker's start has the device a build before made for it.
    pub fn allot(
        &mut self,
        prefix: &str,
        machine: &str,
        net: &str,
        adopted: bool,
    ) -> anyhow::Result<String> {
        let key = key(prefix, machine, net);
        if let Some(name) = self.names.get(&key) {
            return Ok(name.clone());
        }
        let name = self.free(prefix, machine, net, adopted);
        self.names.insert(key, name.clone());
        self.keep()?;
        Ok(name)
    }

    /// Lets the name `name` go, with its net's device.
    pub fn release(&mut self, name: &str) -> anyhow::Result<()> {
        let before = self.names.len();
        self.names.retain(|_, held| held != name);
        match self.names.len() == before {
            true => Ok(()),
            false => self.keep(),
        }
    }
}

static TABLE: Mutex<Table> = Mutex::new(Table::new(on_the_host));

/// This worker's table.
pub fn table() -> std::sync::MutexGuard<'static, Table> {
    TABLE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The name of the device of net `net` of `machine` on this worker.
pub fn name(prefix: &str, machine: &str, net: &str) -> String {
    table().name(prefix, machine, net)
}

#[cfg(test)]
#[path = "taps_tests.rs"]
mod tests;
