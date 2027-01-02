//! Whether a machine's memory is healed, as the cluster wants it: the label
//! [`virtax_machine::HEAL_LABEL`] of the machine, which goes where it goes.
//! The vmm heals (`heal/docs/steps.md`); the worker tells it to.
//!
//! A healed machine cannot be saved and its devices stay as they are, so
//! healing is turned off before each and on again at the next pass that finds
//! the machine running and nothing of it changing. A paused machine is not
//! healed: nothing it holds would change, but a pause may be followed by a
//! save, and healing is turned off only while the machine runs.

use std::time::{Duration, Instant};

use anyhow::bail;
use virtax_vmm as vmm;

use super::{Hand, refused};
use crate::cluster::Cluster;
use crate::names::MachineId;
use crate::state::{Machine, Phase};
use crate::vmm::Processes;
use crate::waiting::{self, Source};

/// How long until the vmm is asked again how healing stands: a machine that
/// restarted by itself is no longer healed, and a refusal may pass.
const LOOKED_AGAIN: Duration = Duration::from_secs(5);
/// The longest the vmm may take to turn healing on, building the parity of all
/// the memory, or off.
const TURNING: Duration = Duration::from_secs(120);

/// What this worker knows of a vmm's healing.
#[derive(Debug, Default)]
pub(super) struct Healed {
    /// Unknown of a vmm found again until it is asked.
    on: Option<bool>,
    looked: Option<Instant>,
    /// The pages made again and the times the machine went back, as last said.
    said: (u64, u64),
}

impl Healed {
    /// Of a vmm that was just given its machine.
    pub(super) fn not() -> Self {
        Self {
            on: Some(false),
            ..Self::default()
        }
    }

    /// Says what was made again since it was last said, if anything was.
    fn says(&mut self, id: &MachineId, stands: &vmm::HealingAnswer) {
        let now = (stands.rebuilt, stands.stepped_back);
        if now == self.said {
            return;
        }
        let (rebuilt, back) = std::mem::replace(&mut self.said, now);
        tracing::warn!(
            %id,
            rebuilt = now.0.saturating_sub(rebuilt),
            went_back = now.1.saturating_sub(back),
            rebuilt_in_all = now.0,
            went_back_in_all = now.1,
            "memory of this server was lost under the machine, and it is healed: the kernel's log names the frames"
        );
    }
}

impl<C: Cluster, P: Processes> Hand<C, P> {
    /// Has the machine healed or not, as it is wanted. What the vmm refuses is
    /// said on the machine, which runs on, and asked again later.
    pub(super) async fn keep_healed(&mut self, id: &MachineId, wanted: &Machine) {
        let Some(running) = self.running.as_mut() else {
            return;
        };
        if running.phase != Phase::Running {
            return;
        }
        if !wanted.healed {
            waiting::over(id, Source::Healing);
            if running.healed.on != Some(false)
                && let Err(error) = self.not_healed(id).await
            {
                tracing::warn!(%id, "the machine's healing is not turned off yet: {error:#}");
            }
            return;
        }
        let healed = &mut running.healed;
        if healed.looked.is_some_and(|at| at.elapsed() < LOOKED_AGAIN) {
            return;
        }
        healed.looked = Some(Instant::now());
        match self.healed_now(id).await {
            Ok(()) => waiting::over(id, Source::Healing),
            Err(error) => {
                tracing::warn!(%id, "the machine is not healed: {error:#}");
                waiting::says(
                    id,
                    Source::Healing,
                    format!("its memory is not healed: {error:#}"),
                );
            }
        }
    }

    async fn healed_now(&mut self, id: &MachineId) -> anyhow::Result<()> {
        use vmm::healing_answer::State;
        let Some(running) = self.running.as_mut() else {
            return Ok(());
        };
        let stands = running
            .orders
            .healing(vmm::HealingRequest {})
            .await
            .map_err(refused("say how it heals"))?
            .into_inner();
        match stands.state() {
            State::On | State::TurningOn => {
                running.healed.on = Some(true);
                running.healed.says(id, &stands);
            }
            State::Stopped => bail!("healing stopped: {}", stands.reason),
            State::Off | State::Unspecified => {
                // Known only once it answers: one that does not may heal.
                running.healed.on = None;
                let request = vmm::HealRequest {
                    on: true,
                    interval_ms: None,
                };
                let asked = running.orders.heal(request);
                let Ok(answer) = tokio::time::timeout(TURNING, asked).await else {
                    bail!("the vmm does not say that healing is on");
                };
                if let Err(status) = answer {
                    return Err(refused("heal its memory")(status));
                }
                running.healed.on = Some(true);
                running.healed.said = (0, 0);
                tracing::info!(%id, "the machine's memory is healed");
            }
        }
        Ok(())
    }

    /// Has the machine, if it runs, not healed from here on: before it is
    /// paused or saved, or its devices change.
    pub(super) async fn not_healed(&mut self, id: &MachineId) -> anyhow::Result<()> {
        use vmm::healing_answer::State;
        let Some(running) = self.running.as_mut() else {
            return Ok(());
        };
        if running.phase != Phase::Running || running.healed.on == Some(false) {
            return Ok(());
        }
        match running.orders.healing(vmm::HealingRequest {}).await {
            // A vmm of a build that does not heal.
            Err(status) if status.code() == tonic::Code::Unimplemented => {}
            Err(status) => return Err(refused("say how it heals")(status)),
            Ok(stands) if stands.get_ref().state() == State::Off => {}
            Ok(stands) => {
                // Nobody can ask for these once healing is off.
                running.healed.says(id, stands.get_ref());
                let request = vmm::HealRequest {
                    on: false,
                    interval_ms: None,
                };
                let asked = running.orders.heal(request);
                match tokio::time::timeout(TURNING, asked).await {
                    Ok(answer) => answer.map_err(refused("stop healing"))?,
                    Err(_) => bail!("the vmm does not say that healing is off"),
                };
                tracing::info!(%id, "the machine's memory is no longer healed");
            }
        }
        running.healed = Healed::not();
        Ok(())
    }

    /// Whether the machine is healed, as far as this worker knows.
    pub(super) fn is_healed(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|running| running.healed.on != Some(false))
    }
}
