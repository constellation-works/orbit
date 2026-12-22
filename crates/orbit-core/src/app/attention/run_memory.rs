//! Runs stalled on their own memory limit, and claims whose run is still
//! alive: what the runtime sources know of a run beyond its row.
//!
//! A run on this host is judged from the stall its worker recorded. A claimed
//! run on another machine is judged only from that machine's own report, held
//! beside the claim, because its row and process are not visible here.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::governance::attention::cursor::attention_item_id;
use orbit_common::process::shell::quote_posix_arg_if_needed;
use orbit_store::contract::{ClaimInspection, ExecutionClaimPhase, LeafObservation};
use orbit_types::tool::{AttentionHost, AttentionItem, AttentionKind, AttentionNext};
use serde_json::json;
use std::collections::BTreeSet;

use super::runtime_source::RuntimeAttention;
use crate::app::run::{RunOwnerLiveness, run_owner_liveness};

/// `detail.cause` of a `run_stuck` item for a run stalled on its memory limit.
pub(super) const MEMORY_PRESSURE_CAUSE: &str = "memory_pressure";

/// A claim's run that is known to be alive, and the machine it runs on.
pub(super) struct LiveRun {
    run_id: String,
    host: AttentionHost,
}

impl RuntimeAttention<'_> {
    /// When this host's worker for `run_id` last began a memory stall that
    /// still holds.
    pub(super) fn memory_stalled_since(
        &self,
        run_id: &str,
    ) -> Result<Option<DateTime<Utc>>, OrbitError> {
        let stores = self.runtime.stored().stores();
        Ok(stores
            .host_store()
            .read()?
            .run_memory_pressure()
            .get(stores.jobs().workspace_id(), run_id)?
            .and_then(|record| record.stalled_at(self.now)))
    }

    pub(super) fn memory_stall_reason(
        &self,
        run_id: &str,
        host: &AttentionHost,
        since: DateTime<Utc>,
    ) -> String {
        format!(
            "Run {run_id} on {} has been stalled on its own memory limit for {} minutes: it is \
             doing almost nothing but waiting for memory",
            host.name,
            (self.now - since).num_minutes().max(0)
        )
    }

    /// `run_stuck` items for claimed runs on other machines whose machine
    /// reports them stalled. Each has the identity that machine gives its own
    /// item, so a federated read lists the run once.
    pub(super) fn remote_memory_stalls(&self, folded: &BTreeSet<String>) -> Vec<AttentionItem> {
        self.claims
            .iter()
            .filter_map(|inspection| {
                let observation = self.fresh_remote_observation(inspection)?;
                let since = observation.memory_stalled_since?;
                if folded.contains(&observation.run_id) {
                    return None;
                }
                let claim = &inspection.claim;
                let run = LiveRun {
                    run_id: observation.run_id.clone(),
                    host: executing_host(inspection, &observation.machine_id),
                };
                let mut item = self.item(
                    AttentionKind::RunStuck,
                    json!({"run_id": run.run_id, "task_id": claim.task_id}),
                    since,
                    &self.memory_stall_reason(&run.run_id, &run.host, since),
                    json!({
                        "cause": MEMORY_PRESSURE_CAUSE,
                        "held_claim": true,
                        "claim_id": claim.claim_id,
                        "owner_liveness": "alive",
                        "reported_at": observation.received_at,
                    }),
                    self.inspect_run_next(&run),
                );
                // The run's own machine, not the one answering, owns the item.
                item.id = attention_item_id(
                    item.kind,
                    &run.host.machine_id,
                    &self.workspace.id,
                    &item.refs,
                );
                item.host = run.host;
                let state = json!({"run_id": run.run_id, "cause": MEMORY_PRESSURE_CAUSE});
                Some(self.finish(item, state, true))
            })
            .collect()
    }

    /// The claim's bound run, when it is known to be alive: probed here for a
    /// run on this host, recently reported for one elsewhere. Silence from
    /// another machine is not evidence either way.
    pub(super) fn live_bound_run(
        &self,
        inspection: &ClaimInspection,
    ) -> Result<Option<LiveRun>, OrbitError> {
        let Some(bound) = &inspection.bound_run else {
            return Ok(None);
        };
        let alive = if bound.machine_id == self.host.machine_id {
            self.runtime
                .stored()
                .stores()
                .jobs()
                .get_job_run(&bound.run_id)?
                .is_some_and(|run| {
                    !run.state.is_terminal() && run_owner_liveness(&run) == RunOwnerLiveness::Alive
                })
        } else {
            self.fresh_remote_observation(inspection).is_some()
        };
        Ok(alive.then(|| LiveRun {
            run_id: bound.run_id.clone(),
            host: executing_host(inspection, &bound.machine_id),
        }))
    }

    /// Inspect a run where it executes. Run rows stay on their machine, so a
    /// run elsewhere is named by a machine-qualified workspace.
    pub(super) fn inspect_run_next(&self, run: &LiveRun) -> AttentionNext {
        let local = run.host.machine_id == self.host.machine_id;
        let workspace = if local {
            self.workspace.id.clone()
        } else {
            format!("{}/{}", run.host.machine_id, self.workspace.id)
        };
        let show = json!({"action": "show", "id": run.run_id}).to_string();
        let args = if local {
            vec!["run", "show", &run.run_id]
        } else {
            vec!["tool", "run", "orbit.run", "--input", &show]
        };
        let command = ["orbit", "--workspace", &workspace]
            .into_iter()
            .chain(args)
            .map(quote_posix_arg_if_needed)
            .collect::<Vec<_>>()
            .join(" ");
        AttentionNext {
            summary: format!("Inspect the run on {}", run.host.name),
            tool: Some("orbit.run".into()),
            input: Some(json!({"action": "show", "id": run.run_id, "workspace": workspace})),
            command,
            needs: Vec::new(),
            also: Vec::new(),
        }
    }

    /// The executing machine's report of a live claim's bound run, while it
    /// still speaks for the run.
    fn fresh_remote_observation<'c>(
        &self,
        inspection: &'c ClaimInspection,
    ) -> Option<&'c LeafObservation> {
        let bound = inspection.bound_run.as_ref()?;
        let observation = inspection.leaf_observation.as_ref()?;
        (matches!(
            inspection.claim.phase,
            ExecutionClaimPhase::Claimed | ExecutionClaimPhase::Running
        ) && bound.machine_id != self.host.machine_id
            && observation.machine_id == bound.machine_id
            && observation.run_id == bound.run_id
            && observation.fresh(self.now))
        .then_some(observation)
    }
}

fn executing_host(inspection: &ClaimInspection, machine_id: &str) -> AttentionHost {
    let location = &inspection.claim.executed_on;
    AttentionHost {
        machine_id: machine_id.to_owned(),
        name: location
            .machine_name
            .clone()
            .filter(|name| location.machine_id == machine_id && !name.is_empty())
            .unwrap_or_else(|| machine_id.to_owned()),
    }
}
