//! Stop new admissions on this workspace's live auto drain [ORB-11283].
//!
//! Cancellation of the coordinator cannot implement this: auto children are
//! detached so they outlive the parent step, but cancelling a parent still
//! terminalizes *that* run, and a blocking dispatch would cascade. This
//! control writes a flag the admission path reads. The coordinator keeps its
//! run id, deadline, completion authorization, and already-dispatched
//! children. Those children keep running under the authority they were
//! admitted with.
//!
//! Stopping already-running workers is a separate, explicit
//! `orbit run cancel <child-run-id> --confirm` of each child, or a stop with
//! `force`, which also cancels each live drain the way
//! `orbit run cancel <drain> --force` does.

use orbit_common::OrbitError;
use orbit_common::observability::audit_id::audit_execution_id;
use orbit_store::contract::{DrainIntentRecord, DrainIntentState};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workflow::{JobRun, JobRunState, PipelineState};
use serde_json::{Value, json};

use super::state_write::{RunStateCreation, terminal_run_error};
use crate::app::port::JobDrain;
use crate::app::port::JobPullSettlement;
use crate::app::run::PULL_DRAIN_JOB;
use crate::app::run::PullSettlementEntry;
use crate::app::run::{JobDrainPort, JobPullSettlementPort};
use crate::runtime::Run;
use crate::runtime::Stored;

const STOP_REQUEST_AUDIT: &str = "pipeline.run.admissions_stop.requested";

const STOP_COMPLETION_AUDIT: &str = "pipeline.run.admissions_stop.completed";

const STOP_OPERATION: &str = "orbit.workflow.auto";

/// One operator request to stop this workspace's auto admissions.
#[derive(Debug, Clone, Copy)]
pub struct DrainAdmissionsStopRequest<'a> {
    pub actor: &'a str,
    pub source: &'a str,
    pub reason: Option<&'a str>,
    pub claim_token: Option<&'a str>,
    /// Also cancel each live drain and stop the work it has in flight: a
    /// pull drain's claimed leaves, whose claims go back to the owner's
    /// backlog, or a local drain's detached children, whose tasks return to
    /// backlog as well.
    pub force: bool,
}

/// A child this coordinator still has in flight after admissions stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemainingDrainChild {
    pub run_id: String,
    pub job_name: String,
    pub phase: String,
    pub child_status: Option<String>,
}

/// Result of stopping drain admissions.
///
/// Serialized as the existing snake_case response tokens. Unknown response
/// tokens are rejected on deserialization; persisted audit records remain separate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DrainAdmissionsStopOutcome {
    Idle,
    Stopped,
    Unchanged,
    CancelledQueued,
    ForceCancelled,
}

impl DrainAdmissionsStopOutcome {
    /// The stable response and audit token.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Stopped => "stopped",
            Self::Unchanged => "unchanged",
            Self::CancelledQueued => "cancelled_queued",
            Self::ForceCancelled => "force_cancelled",
        }
    }
}

impl std::fmt::Display for DrainAdmissionsStopOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Outcome for one auto coordinator this workspace owns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrainAdmissionsStopChange {
    pub run_id: String,
    pub job_id: String,
    /// `stopped` when the flag was newly written, `unchanged` when it was
    /// already set, `cancelled_queued` when a never-started coordinator was
    /// cancelled so it cannot admit later, `force_cancelled` when a forced
    /// stop cancelled it and stopped its in-flight work.
    pub outcome: DrainAdmissionsStopOutcome,
    pub remaining_children: Vec<RemainingDrainChild>,
    /// Runs a forced stop cancelled under this coordinator.
    pub forced_runs: Vec<String>,
    /// Claimed leaves a forced stop could not confirm it stopped; each keeps
    /// its claim on the owner.
    pub unstopped_leaves: Vec<super::types::UnstoppedLeaf>,
    /// Detached children a forced stop could not confirm stopped.
    pub unstopped_children: Vec<super::types::UnstoppedChild>,
}

/// Standing drain intent before and after a stop request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrainAdmissionsStopIntent {
    /// Intent state before the request; `None` means `off` when known.
    pub previous: Option<DrainIntentState>,
    /// Whether the previous state could be read.
    pub previous_known: bool,
    /// The intent record after the request; `None` means `off` when known.
    pub current: Option<DrainIntentRecord>,
    /// Whether the current state could be confirmed.
    pub current_known: bool,
    /// Whether the recorded intent state changed; `None` means it is unknown.
    pub changed: Option<bool>,
}

/// Workspace-scoped result of `orbit run auto --stop`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrainAdmissionsStopResult {
    /// `idle` when this workspace has no auto coordinator, `stopped` when at
    /// least one running coordinator was acknowledged, `cancelled_queued`
    /// when only queued never-started coordinators were removed,
    /// `force_cancelled` when a forced stop cancelled at least one.
    pub outcome: DrainAdmissionsStopOutcome,
    pub coordinators: Vec<DrainAdmissionsStopChange>,
    /// [ORB-13663] Pull settlements the stop's settle-only pass carried, for
    /// every owner this replica pulls from: recorded settlements delivered,
    /// and the unlaunched admissions of drains that are no longer running
    /// ended. Empty on a workspace that never pulled.
    pub pull_settlements: Vec<PullSettlementEntry>,
    /// The owner machine when this checkout is a replica, so a report can say
    /// "no pull drain" rather than "no auto coordinator" there.
    pub replica_owner_machine_id: Option<String>,
    /// The standing drain intent and whether this request changed its state.
    pub drain_intent: DrainAdmissionsStopIntent,
}

impl DrainAdmissionsStopResult {
    /// The stop result CLI, MCP and the dashboard return: the workspace
    /// outcome, the pull settlements the stop carried, and one entry per
    /// coordinator naming what changed, which children are still in flight
    /// under it, and which runs a forced stop cancelled. Each surface adds
    /// only its own envelope keys.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut drain_intent = if self.drain_intent.current_known {
            super::standing_drain::drain_intent_json(self.drain_intent.current.as_ref())
        } else {
            json!({ "intent": "unknown" })
        };
        drain_intent["previous_intent"] = json!(if self.drain_intent.previous_known {
            self.drain_intent
                .previous
                .map_or("off", DrainIntentState::as_str)
        } else {
            "unknown"
        });
        drain_intent["changed"] = json!(self.drain_intent.changed);
        json!({
            "outcome": self.outcome,
            "drain_intent": drain_intent,
            "pull_settlements": serde_json::to_value(&self.pull_settlements)
                .unwrap_or_else(|_| Value::Array(Vec::new())),
            "coordinators": self.coordinators.iter().map(|change| json!({
                "run_id": change.run_id,
                "job_id": change.job_id,
                "outcome": change.outcome,
                "remaining_children": change.remaining_children.iter().map(|child| json!({
                    "run_id": child.run_id,
                    "job_name": child.job_name,
                    "phase": child.phase,
                    "child_status": child.child_status,
                })).collect::<Vec<_>>(),
                "forced_runs": change.forced_runs,
            })).collect::<Vec<_>>(),
        })
    }
}

/// Stop new admissions for every live auto coordinator in this workspace.
///
/// The selected workspace is the runtime's own: other workspaces and other
/// jobs are not inspected. A missing coordinator is success (`idle`). A
/// repeated stop is success (`unchanged` per coordinator).
pub fn stop_workspace_auto_admissions(
    rt: &Run,
    request: DrainAdmissionsStopRequest<'_>,
) -> Result<DrainAdmissionsStopResult, OrbitError> {
    rt.stored()
        .require_workspace_claim(STOP_OPERATION, request.claim_token)?;
    let (previous_drain_intent_known, previous_drain_intent) =
        match super::standing_drain::workspace_drain_intent(rt.stored()) {
            Ok(intent) => (true, intent),
            Err(error) => {
                tracing::warn!(%error, "could not read drain intent before admissions stop");
                (false, None)
            }
        };
    let request_id = audit_execution_id("admissions_stop");
    let drain_job_id = orbit_types::workflow::WORKSPACE_AUTO_PIPELINE_JOB;
    let mut coordinators = rt
        .stored()
        .stores()
        .jobs()
        .list_pending_or_running_job_runs(drain_job_id)?;
    // [ORB-13625] A replica's pull drain is this workspace's coordinator
    // too; stopping it closes its window while its leaves keep running
    // and it keeps settling them with the owner. [ORB-13663] The stop
    // then runs a settle-only pass of its own, so settlements a cancelled
    // drain left behind reach the owner without starting another drain.
    coordinators.extend(
        rt.stored()
            .stores()
            .jobs()
            .list_pending_or_running_job_runs(PULL_DRAIN_JOB)?,
    );

    record_stop_request(
        rt.stored(),
        &request_id,
        request,
        drain_job_id,
        coordinators.len(),
    )?;

    if coordinators.is_empty() {
        super::audit_record::record_drain_control_completion(
            rt.stored(),
            STOP_COMPLETION_AUDIT,
            None,
            &request_id,
            "idle",
            json!({ "coordinator_count": 0 }),
            None,
        )?;
        let drain_intent = record_stop_drain_intent(
            rt.stored(),
            request,
            previous_drain_intent_known,
            previous_drain_intent,
        );
        return Ok(DrainAdmissionsStopResult {
            outcome: DrainAdmissionsStopOutcome::Idle,
            coordinators: Vec::new(),
            pull_settlements: JobPullSettlement(rt).settle_workspace_pulls(),
            replica_owner_machine_id: rt.base().role().replica_owner().map(str::to_owned),
            drain_intent,
        });
    }

    let mut changes = Vec::with_capacity(coordinators.len());
    for run in coordinators {
        match apply_stop_to_coordinator(rt, &run, request) {
            Ok(change) => {
                super::audit_record::record_drain_control_completion(
                    rt.stored(),
                    STOP_COMPLETION_AUDIT,
                    Some(&change.run_id),
                    &request_id,
                    change.outcome.as_str(),
                    json!({
                        "job_id": change.job_id,
                        "remaining_children": change
                            .remaining_children
                            .iter()
                            .map(|child| json!({
                                "run_id": child.run_id,
                                "job_name": child.job_name,
                                "phase": child.phase,
                                "child_status": child.child_status,
                            }))
                            .collect::<Vec<_>>(),
                    }),
                    None,
                )?;
                changes.push(change);
            }
            Err(error) => {
                super::audit_record::record_drain_control_completion(
                    rt.stored(),
                    STOP_COMPLETION_AUDIT,
                    Some(&run.run_id),
                    &request_id,
                    "rejected",
                    json!({ "job_id": run.job_id }),
                    Some(error.to_string()),
                )?;
                return Err(error);
            }
        }
    }

    let outcome = if changes
        .iter()
        .any(|change| change.outcome == DrainAdmissionsStopOutcome::ForceCancelled)
    {
        DrainAdmissionsStopOutcome::ForceCancelled
    } else if changes
        .iter()
        .any(|change| change.outcome == DrainAdmissionsStopOutcome::Stopped)
    {
        DrainAdmissionsStopOutcome::Stopped
    } else if changes
        .iter()
        .any(|change| change.outcome == DrainAdmissionsStopOutcome::CancelledQueued)
    {
        DrainAdmissionsStopOutcome::CancelledQueued
    } else {
        DrainAdmissionsStopOutcome::Unchanged
    };
    let drain_intent = record_stop_drain_intent(
        rt.stored(),
        request,
        previous_drain_intent_known,
        previous_drain_intent,
    );
    Ok(DrainAdmissionsStopResult {
        outcome,
        coordinators: changes,
        pull_settlements: JobPullSettlement(rt).settle_workspace_pulls(),
        replica_owner_machine_id: rt.base().role().replica_owner().map(str::to_owned),
        drain_intent,
    })
}

/// [ORB-25965] A hand stop that succeeded means "pause" until someone
/// starts a drain again, whether or not a drain was live to stop. The
/// request's `actor` names the surface (`cli`, `dashboard`, `mcp`),
/// the same word a start records.
fn record_stop_drain_intent(
    rt: &Stored,
    request: DrainAdmissionsStopRequest<'_>,
    previous_known: bool,
    previous: Option<DrainIntentRecord>,
) -> DrainAdmissionsStopIntent {
    let current = super::standing_drain::record_hand_drain_intent(
        rt,
        orbit_store::contract::DrainIntentState::Paused,
        request.actor,
        request.reason,
    )
    .or_else(|| previous.clone());
    let previous_state = previous.as_ref().map(|record| record.intent);
    let current_state = current.as_ref().map(|record| record.intent);
    let current_known = current.is_some() || previous_known;
    DrainAdmissionsStopIntent {
        previous: previous_state,
        previous_known,
        current,
        current_known,
        changed: (previous_known && current_known).then_some(previous_state != current_state),
    }
}

/// Whether this run's persisted control forbids further auto admissions.
pub(crate) fn drain_admissions_stopped(rt: &Stored, run_id: &str) -> bool {
    super::action::read_run_state(rt, run_id)
        .ok()
        .flatten()
        .is_some_and(|state| state.admissions_stopped())
}

fn apply_stop_to_coordinator(
    rt: &Run,
    run: &JobRun,
    request: DrainAdmissionsStopRequest<'_>,
) -> Result<DrainAdmissionsStopChange, OrbitError> {
    if run.state == JobRunState::Pending
        && super::action::read_run_state(rt.stored(), &run.run_id)?.is_none()
    {
        super::action::cancel_job_run_with_reason(
            rt,
            &run.run_id,
            request.actor,
            request.source,
            request.reason,
        )?;
        return Ok(DrainAdmissionsStopChange {
            run_id: run.run_id.clone(),
            job_id: run.job_id.clone(),
            outcome: DrainAdmissionsStopOutcome::CancelledQueued,
            remaining_children: Vec::new(),
            forced_runs: Vec::new(),
            unstopped_leaves: Vec::new(),
            unstopped_children: Vec::new(),
        });
    }
    if run.state.is_terminal() {
        return Err(terminal_run_error(&run.run_id, run.state));
    }

    let mut unchanged = false;
    let mut update = |run_state: JobRunState, state: &mut PipelineState| {
        if run_state.is_terminal() {
            return Err(terminal_run_error(&run.run_id, run_state));
        }
        if state.admissions_stopped() {
            unchanged = true;
            return Ok(());
        }
        state.set_drain_admissions_stop(
            request.actor.to_string(),
            request.reason.map(str::to_string),
        );
        Ok(())
    };

    super::state_write::update_or_create_run_state(
        rt.stored(),
        &run.run_id,
        &run.job_id,
        run.input.as_ref(),
        RunStateCreation::CreateIfMissing,
        &mut update,
    )?;

    let mut change = DrainAdmissionsStopChange {
        run_id: run.run_id.clone(),
        job_id: run.job_id.clone(),
        outcome: if unchanged {
            DrainAdmissionsStopOutcome::Unchanged
        } else {
            DrainAdmissionsStopOutcome::Stopped
        },
        remaining_children: Vec::new(),
        forced_runs: Vec::new(),
        unstopped_leaves: Vec::new(),
        unstopped_children: Vec::new(),
    };
    if request.force {
        // Admissions are already stopped, so nothing new starts while the
        // drain and its in-flight work are cancelled.
        let forced = super::drain_cancel::cancel_job_run_with_options_and_policy(
            rt,
            &run.run_id,
            request.actor,
            request.source,
            request.reason,
            true,
            false,
        )?;
        change.outcome = DrainAdmissionsStopOutcome::ForceCancelled;
        change.forced_runs = forced.forced_runs;
        change.unstopped_leaves = forced.unstopped_leaves;
        change.unstopped_children = forced.unstopped_children;
    }
    change.remaining_children = remaining_children(rt, &run.run_id)?;
    Ok(change)
}

/// A local drain's open child dispatches, or the claimed leaves a pull
/// drain is still carrying (it dispatches none: its leaves are recorded
/// as pull admissions).
fn remaining_children(rt: &Run, run_id: &str) -> Result<Vec<RemainingDrainChild>, OrbitError> {
    let mut remaining = JobDrain(rt)
        .drain_claimed_leaves(run_id)?
        .into_iter()
        .map(|leaf| RemainingDrainChild {
            run_id: leaf.leaf_run_id,
            job_name: leaf.job_id,
            phase: format!(
                "claimed:{}:{}",
                leaf.task_id.as_deref().unwrap_or("-"),
                leaf.settlement_phase
            ),
            child_status: Some(leaf.leaf_state),
        })
        .collect::<Vec<_>>();
    let Some(state) = super::action::read_run_state(rt.stored(), run_id)? else {
        return Ok(remaining);
    };
    for dispatch in state.open_child_dispatches() {
        let Some(child) = super::query::get_job_run_backend(rt.stored(), &dispatch.child_run_id)?
        else {
            continue;
        };
        if child.state.is_terminal() {
            continue;
        }
        remaining.push(RemainingDrainChild {
            run_id: dispatch.child_run_id.clone(),
            job_name: dispatch.job_name.clone(),
            phase: dispatch.phase.as_str().to_string(),
            child_status: Some(child.state.to_string()),
        });
    }
    Ok(remaining)
}

fn record_stop_request(
    rt: &Stored,
    request_id: &str,
    request: DrainAdmissionsStopRequest<'_>,
    drain_job_id: &str,
    coordinator_count: usize,
) -> Result<(), OrbitError> {
    super::audit_record::record_pipeline_audit(
        rt,
        STOP_REQUEST_AUDIT,
        None,
        Some(request.actor),
        AuditEventStatus::Success,
        json!({
            "request_id": request_id,
            "job_id": drain_job_id,
            "coordinator_count": coordinator_count,
            "reason": request.reason,
            "actor": request.actor,
            "source": request.source,
            "requested_at": chrono::Utc::now().to_rfc3339(),
        }),
        None,
    )
}
