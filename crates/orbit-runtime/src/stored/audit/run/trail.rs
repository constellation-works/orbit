use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::process::identity::{ProcessLiveness, probe_process_liveness};
use orbit_common::storage::blob_store::BlobStore;
use orbit_store::V2AuditEventFilter;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use super::body::{RunTrailBody, RunTrailRow};
use super::outcome::AuditStepOutcome;
use super::projection::{
    audit_step_attempts_from_events, audit_steps_from_events, cli_invocation_record,
    latest_audit_step_from_events, latest_timestamp_from_envelope_rows,
    provider_processes_from_events, recovery_attempts_from_partitioned_rows, run_audit_event,
    step_index_by_id,
};
use crate::RuntimeKernel;
use crate::base::Base;
use crate::stored::Stored;

pub const MAX_RECOVERY_ATTEMPTS: usize = 8;

/// One extra recovery row per run so `truncated` is visible without a
/// page-wide LIMIT that would starve later runs [ORB-11625].
pub const RECOVERY_FETCH_PER_RUN: usize = MAX_RECOVERY_ATTEMPTS + 1;

/// Provider children carried on the progress projection. A run spawns a
/// handful per step; the budget only bites on a long retry history.
pub(super) const MAX_PROVIDER_PROCESSES: usize = 8;

/// Rows per store read while reconstructing a complete run audit trail.
///
/// This is a paging size, not an evidence limit. Safety decisions such as
/// orphan reconciliation must see provider spawns even in unusually long
/// trails, while each SQLite read should remain bounded.
#[cfg(not(test))]
const RUN_AUDIT_PAGE_SIZE: usize = 50_000;

#[cfg(test)]
const RUN_AUDIT_PAGE_SIZE: usize = 8;

/// Payload `body_kind`s the step projections read. Shared with the bounded
/// run-detail reader so the two cannot drift.
pub(super) const STEP_LIFECYCLE_KINDS: [&str; 4] = [
    "step_started",
    "step_finished",
    "step_skipped",
    "step_denied",
];

#[derive(Clone, Debug, PartialEq)]
pub struct RunAuditEvent {
    pub raw: Value,
    pub event_id: String,
    pub parent_event_id: Option<String>,
    pub event_type: Option<String>,
    /// The payload's body, parsed once when the row was read.
    pub body: RunTrailBody,
    pub timestamp: Option<DateTime<Utc>>,
    pub step_id: Option<String>,
}

impl RunAuditEvent {
    pub fn json_with_step_id(&self) -> Value {
        let mut raw = self.raw.clone();
        if let Some(step_id) = &self.step_id
            && raw.get("step_id").is_none()
            && let Some(object) = raw.as_object_mut()
        {
            object.insert("step_id".to_string(), Value::String(step_id.clone()));
        }
        raw
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RunAuditStep {
    /// Acquisition wait in the synchronous leaf, absent for historical steps.
    pub lock_wait_ms: Option<u64>,
    pub step_index: u32,
    pub step_id: String,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    /// Recorded ending. Absent until the step finishes, is skipped or is denied.
    pub outcome: Option<AuditStepOutcome>,
    pub error_message: Option<String>,
    /// Structured detail recorded independently of the readable error.
    pub error_diagnostic: Option<Value>,
}

impl RunAuditStep {
    /// Display state derived from [`Self::outcome`].
    ///
    /// Denied is `failed`; every other recorded outcome uses its own spelling.
    /// Absent until the step records an outcome.
    pub fn state(&self) -> Option<&str> {
        self.outcome.as_ref().map(AuditStepOutcome::display_state)
    }
}

/// A bounded, operator-facing recovery attempt reconstructed from the v2 audit
/// trail. It intentionally excludes activity input and provider transcript
/// blobs: those can contain unrelated or unbounded material and are not needed
/// to distinguish a recovery failure from the original failed workflow step.
#[derive(Clone, Debug, PartialEq)]
pub struct RunRecoveryAttempt {
    pub run_id: String,
    pub event_id: String,
    pub attempted_at: Option<DateTime<Utc>>,
    pub failed_step_id: String,
    pub recovery_activity: String,
    /// Whether the recovery activity completed (`succeeded`) or not
    /// (`failed`); final recovery uses `skipped`, `resume`, `settled` or
    /// `escalated`. Completion alone is not a repair.
    pub outcome: String,
    pub failure_phase: Option<String>,
    pub diagnostic: Option<String>,
    pub diagnostic_truncated: bool,
    /// [ORB-14152] The durable decision the executor read back, absent for
    /// historical events and attempts without a decision slot.
    pub decision: Option<RunRecoveryDecision>,
    /// Whether the executor made its single post-recovery attempt of the
    /// failed step. That attempt's own outcome is the
    /// `step.post_recovery_attempt` audit event.
    pub retry_admitted: bool,
}

/// The read-back recovery decision, bounded like the attempt diagnostic.
#[derive(Clone, Debug, PartialEq)]
pub struct RunRecoveryDecision {
    /// `verified`, `absent`, `invalid` or `unavailable`.
    pub status: String,
    /// `retry` or `not_recovered` when `verified`.
    pub verdict: Option<String>,
    pub detail: Option<String>,
}

/// The recovery portion of a run's persisted audit trail.
///
/// `unavailable` means the run has no v2 audit evidence (common for legacy
/// runs), while `not_attempted` means audit evidence exists but records no
/// recovery attempt. Neither state is a successful recovery.
#[derive(Clone, Debug, PartialEq)]
pub struct RunRecoveryAttempts {
    pub state: &'static str,
    pub attempts: Vec<RunRecoveryAttempt>,
    pub limit: usize,
    pub truncated: bool,
}

impl RunRecoveryAttempts {
    /// Shared CLI and tool projection of bounded recovery evidence.
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "state": self.state,
            "limit": self.limit,
            "truncated": self.truncated,
            "items": self.attempts.iter().map(|attempt| serde_json::json!({
                "run_id": attempt.run_id,
                "event_id": attempt.event_id,
                "attempted_at": attempt.attempted_at.map(|value| value.to_rfc3339()),
                "failed_step_id": attempt.failed_step_id,
                "recovery_activity": attempt.recovery_activity,
                "outcome": attempt.outcome,
                "failure_phase": attempt.failure_phase,
                "diagnostic": attempt.diagnostic,
                "diagnostic_truncated": attempt.diagnostic_truncated,
                "decision": attempt.decision.as_ref().map(|decision| serde_json::json!({
                    "status": decision.status,
                    "verdict": decision.verdict,
                    "detail": decision.detail,
                })),
                "retry_admitted": attempt.retry_admitted,
            })).collect::<Vec<_>>(),
        })
    }

    pub fn unavailable() -> Self {
        Self {
            state: "unavailable",
            attempts: Vec::new(),
            limit: MAX_RECOVERY_ATTEMPTS,
            truncated: false,
        }
    }

    pub fn not_attempted() -> Self {
        Self {
            state: "not_attempted",
            attempts: Vec::new(),
            limit: MAX_RECOVERY_ATTEMPTS,
            truncated: false,
        }
    }
}

/// Recovery evidence for a list page, plus the query counts the list
/// projection uses to prove it did not scan one full envelope per run.
#[derive(Clone, Debug, PartialEq)]
pub struct RunRecoveryAttemptsPage {
    pub by_run_id: HashMap<String, RunRecoveryAttempts>,
    pub event_queries: usize,
    pub presence_queries: usize,
    pub per_run_fetch_limit: usize,
}

/// One finished CLI invocation. Surfaces render it through a named
/// [`super::logs::RunCliInvocationProfile`].
#[derive(Clone, Debug, PartialEq)]
pub struct RunCliInvocationRecord {
    pub run_id: String,
    pub event_id: String,
    pub ts: Option<DateTime<Utc>>,
    pub step_id: Option<String>,
    pub step_index: Option<u32>,
    pub provider: Option<String>,
    pub stdout_blob_ref: Option<String>,
    pub stderr_blob_ref: Option<String>,
    pub stdout: String,
    pub stderr: String,
    /// True when
    /// `read_blob_text_preview_best_effort`
    /// cut the blob before its end. Independent of the preview profile's own
    /// truncation ([`super::logs::RunCliInvocationProfile`]), which cannot
    /// see past whatever window was read here.
    pub stdout_blob_truncated: bool,
    pub stderr_blob_truncated: bool,
    pub exit_code: Option<i64>,
    pub timed_out: bool,
    pub duration_ms: Option<u64>,
}

/// [ORB-10496] One provider subprocess spawned by a CLI-backed agent step.
///
/// Reconstructed from the run's audit trail by pairing each
/// `cli.invocation.process` event with the `cli.invocation.finished` event that
/// closes it. A record with `finished == false` is a child that had not exited
/// when the trail was last written; `liveness` says whether it is still there.
#[derive(Clone, Debug, PartialEq)]
pub struct RunProviderProcess {
    pub run_id: String,
    pub event_id: String,
    pub ts: Option<DateTime<Utc>>,
    pub step_id: Option<String>,
    pub step_index: Option<u32>,
    pub provider: Option<String>,
    pub pid: u32,
    pub pid_start_time: Option<String>,
    pub finished: bool,
    pub exit_code: Option<i64>,
    pub timed_out: bool,
    pub duration_ms: Option<u64>,
    pub liveness: ProcessLiveness,
    /// [ORB-13899] When the child last produced output, from its newest
    /// `cli.invocation.activity` event. `None` until the first one.
    pub last_activity_at: Option<DateTime<Utc>>,
    /// The newest assistant message any of those events carried, bounded and
    /// redacted at the source.
    pub latest_message: Option<String>,
    pub latest_message_truncated: bool,
    /// The complete captured stdout, once the child finished. Readable after a
    /// failed step too, whose output never reaches the pipeline state.
    pub stdout_blob_ref: Option<String>,
    /// Cumulative admission waits, including a timed-out invocation whose
    /// failed step never checkpointed an output.
    pub build_budget_waits: Option<orbit_common::process::build_budget::BuildBudgetWaits>,
    /// Descendants the supervisor found stopped past its threshold, from
    /// `cli.invocation.stopped_descendant` events, oldest first.
    pub stopped_descendants: Vec<RunStoppedDescendant>,
}

impl RunProviderProcess {
    /// The stopped descendant an open, live child is blocked on: one the
    /// supervisor found stopped past its threshold that is still stopped now.
    /// Such a child is alive but not making progress.
    pub fn blocked_on_stopped_descendant(&self) -> Option<&RunStoppedDescendant> {
        if self.finished || self.liveness != ProcessLiveness::Alive {
            return None;
        }
        self.stopped_descendants
            .iter()
            .rev()
            .find(|descendant| descendant.still_stopped)
    }

    /// The operator-facing projection of one provider child.
    ///
    /// Shared by the CLI and the registered/MCP run-show surfaces so both
    /// readers name the same process with the same keys; a child that is alive
    /// in one and absent from the other is the failure this projection exists
    /// to prevent. `run_id` is omitted: every caller already knows the run it
    /// asked about.
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "event_id": self.event_id,
            "ts": self.ts.map(|ts| ts.to_rfc3339()),
            "step_id": self.step_id,
            "step_index": self.step_index,
            "provider": self.provider,
            "pid": self.pid,
            "pid_start_time": self.pid_start_time,
            "finished": self.finished,
            "liveness": self.liveness.as_str(),
            "exit_code": self.exit_code,
            "timed_out": self.timed_out,
            "duration_ms": self.duration_ms,
            "last_activity_at": self.last_activity_at.map(|ts| ts.to_rfc3339()),
            "latest_message": self.latest_message,
            "latest_message_truncated": self.latest_message_truncated,
            "stdout_blob_ref": self.stdout_blob_ref,
            "build_budget_waits": self.build_budget_waits,
            "stopped_descendants": self
                .stopped_descendants
                .iter()
                .map(RunStoppedDescendant::to_json)
                .collect::<Vec<_>>(),
            "blocked_on_stopped_descendant": self
                .blocked_on_stopped_descendant()
                .map(RunStoppedDescendant::to_json),
        })
    }
}

/// A descendant of a provider child that stayed stopped (state `T`) past the
/// supervisor's threshold, and what the supervisor did about it.
#[derive(Clone, Debug, PartialEq)]
pub struct RunStoppedDescendant {
    pub ts: Option<DateTime<Utc>>,
    pub pid: u32,
    pub pid_start_time: Option<String>,
    pub command: Option<String>,
    pub stopped_ms: Option<u64>,
    /// The supervisor delivered `SIGKILL` to it.
    pub ended: bool,
    pub error: Option<String>,
    /// The same process was still stopped when this projection was read.
    pub still_stopped: bool,
}

impl RunStoppedDescendant {
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "ts": self.ts.map(|ts| ts.to_rfc3339()),
            "pid": self.pid,
            "pid_start_time": self.pid_start_time,
            "command": self.command,
            "stopped_ms": self.stopped_ms,
            "ended": self.ended,
            "error": self.error,
            "still_stopped": self.still_stopped,
        })
    }
}

/// [ORB-11752] What a run is doing *right now*: the activity step that is open
/// and the provider children it spawned, each with a liveness verdict.
///
/// This is the evidence that separates a healthy implementation agent from an
/// abandoned wrapper. `state` is `observed` when the run has a v2 audit trail
/// and `unavailable` when it has none — a legacy run, or one whose trail was
/// never written. An `observed` progress with no active step and no open child
/// is a run between steps, which is a different fact from having no evidence.
///
/// The projection is served from bounded audit windows, so a long trail can
/// outgrow them: `steps_complete` is false when the step-lifecycle prefix
/// does not include every lifecycle row (the active step may then be missing,
/// so a null `active_step` must not be read as "no open step"), and
/// `complete` is false when any window overflowed (a provider child spawned
/// before the structural window may then be absent even though it is still
/// open). Both are true for `unavailable`, whose `state` already says there
/// is no evidence.
#[derive(Clone, Debug, PartialEq)]
pub struct RunExecutionProgress {
    pub state: &'static str,
    pub active_step: Option<RunAuditStep>,
    pub provider_processes: Vec<RunProviderProcess>,
    pub limit: usize,
    pub truncated: bool,
    /// Whether the bounded lifecycle prefix includes every step-lifecycle
    /// row; false means `active_step` may be missing rather than absent.
    pub steps_complete: bool,
    /// Whether every bounded window was complete; false means older
    /// provider children, their samples, step positions or the active step
    /// may be missing.
    pub complete: bool,
}

impl RunExecutionProgress {
    /// The empty projection: no v2 audit trail, or one this reader could not
    /// open. Never confused with "nothing is running".
    pub fn unavailable() -> Self {
        Self {
            state: "unavailable",
            active_step: None,
            provider_processes: Vec::new(),
            limit: MAX_PROVIDER_PROCESSES,
            truncated: false,
            steps_complete: true,
            complete: true,
        }
    }
}

/// What one scan of a run's v2 audit trail says about its execution: every
/// step it started, and every provider child those steps spawned.
///
/// Unlike [`RunExecutionProgress`], the step list is complete rather than
/// narrowed to the open step, and the provider list is unbounded — this is the
/// evidence `orbit run show` renders, not a live-progress summary.
#[derive(Clone, Debug, PartialEq)]
pub struct RunAuditView {
    /// Structured terminal failure, including errors before a step starts.
    pub error_diagnostic: Option<Value>,
    pub steps: Vec<RunAuditStep>,
    pub provider_processes: Vec<RunProviderProcess>,
    /// Every script-step attempt, refusals included, oldest first.
    pub script_executions: Vec<super::RunScriptExecution>,
}

impl RuntimeKernel {
    /// Provider subprocesses recorded for a run, oldest first, each with a
    /// liveness verdict for the ones that have not reported an exit.
    ///
    /// Ship-pipeline (`workflow_ship`) implementation agents run as children of
    /// the pipeline worker; observe them through the paired process/finish
    /// events surfaced here and `orbit run show`, which prints one `Agent:`
    /// line per still-open child.
    pub fn collect_run_provider_processes(
        &self,
        run_id: &str,
    ) -> Result<Vec<RunProviderProcess>, OrbitError> {
        self.collect_run_provider_processes_with(run_id, probe_process_liveness)
    }

    pub fn collect_run_provider_processes_with<P>(
        &self,
        run_id: &str,
        probe: P,
    ) -> Result<Vec<RunProviderProcess>, OrbitError>
    where
        P: Fn(u32, Option<&str>) -> ProcessLiveness,
    {
        self.stored()
            .collect_run_provider_processes_with(run_id, probe)
    }

    pub fn collect_run_audit_view(&self, run_id: &str) -> Result<RunAuditView, OrbitError> {
        self.stored().collect_run_audit_view(run_id)
    }

    pub fn collect_run_execution_progress(
        &self,
        run_id: &str,
    ) -> Result<RunExecutionProgress, OrbitError> {
        self.stored().collect_run_execution_progress(run_id)
    }

    pub fn collect_run_audit_events(&self, run_id: &str) -> Result<Vec<RunAuditEvent>, OrbitError> {
        self.stored().collect_run_audit_events(run_id)
    }

    pub fn latest_run_audit_timestamp(
        &self,
        run_id: &str,
    ) -> Result<Option<DateTime<Utc>>, OrbitError> {
        self.stored().latest_run_audit_timestamp(run_id)
    }

    pub fn collect_run_audit_steps(&self, run_id: &str) -> Result<Vec<RunAuditStep>, OrbitError> {
        self.stored().collect_run_audit_steps(run_id)
    }

    pub fn collect_latest_audit_step(
        &self,
        run_id: &str,
    ) -> Result<Option<RunAuditStep>, OrbitError> {
        self.stored().collect_latest_audit_step(run_id)
    }

    pub fn collect_run_audit_step_attempts(
        &self,
        run_id: &str,
    ) -> Result<Vec<RunAuditStep>, OrbitError> {
        self.stored().collect_run_audit_step_attempts(run_id)
    }

    pub fn collect_run_recovery_attempts(
        &self,
        run_id: &str,
    ) -> Result<RunRecoveryAttempts, OrbitError> {
        self.stored().collect_run_recovery_attempts(run_id)
    }

    pub fn collect_run_recovery_attempts_for_runs(
        &self,
        run_ids: &[String],
    ) -> Result<RunRecoveryAttemptsPage, OrbitError> {
        self.stored()
            .collect_run_recovery_attempts_for_runs(run_ids)
    }

    pub fn collect_run_cli_invocations_bounded(
        &self,
        run_id: &str,
        limit: Option<usize>,
        blob_preview_max_bytes: Option<usize>,
    ) -> Result<Vec<RunCliInvocationRecord>, OrbitError> {
        self.stored()
            .collect_run_cli_invocations_bounded(run_id, limit, blob_preview_max_bytes)
    }

    pub fn collect_new_run_cli_invocations(
        &self,
        run_id: &str,
        step_id: Option<&str>,
        seen_event_ids: &HashSet<String>,
    ) -> Result<Vec<RunCliInvocationRecord>, OrbitError> {
        self.stored()
            .collect_new_run_cli_invocations(run_id, step_id, seen_event_ids)
    }
}

impl Stored {
    /// Inner, testable form of [`RuntimeKernel::collect_run_provider_processes`] with the
    /// liveness probe injected, so pairing and projection can be asserted
    /// without depending on real live PIDs.
    pub fn collect_run_provider_processes_with<P>(
        &self,
        run_id: &str,
        probe: P,
    ) -> Result<Vec<RunProviderProcess>, OrbitError>
    where
        P: Fn(u32, Option<&str>) -> ProcessLiveness,
    {
        Ok(self
            .collect_run_audit_view_with(run_id, probe)?
            .provider_processes)
    }

    /// Both audit-derived halves of a run inspection — its reconstructed steps
    /// and the provider children its activities spawned — from one scan.
    ///
    /// `orbit run show` needs the steps because a v2 pipeline run keeps them
    /// only here: its job-run record's `steps` are empty while the same trail
    /// answers `orbit run events` in full [ORB-12113]. Paying for one read
    /// rather than two is the same reason [`RuntimeKernel::collect_run_execution_progress`]
    /// exists.
    pub fn collect_run_audit_view(&self, run_id: &str) -> Result<RunAuditView, OrbitError> {
        self.collect_run_audit_view_with(run_id, probe_process_liveness)
    }

    /// Inner, testable form of [`Self::collect_run_audit_view`] with the
    /// liveness probe injected, so pairing and projection can be asserted
    /// without depending on real live PIDs.
    pub(crate) fn collect_run_audit_view_with<P>(
        &self,
        run_id: &str,
        probe: P,
    ) -> Result<RunAuditView, OrbitError>
    where
        P: Fn(u32, Option<&str>) -> ProcessLiveness,
    {
        let events = self.collect_run_audit_events(run_id)?;
        let steps = audit_steps_from_events(&events);
        let script_executions = super::scripts::script_executions_from_events(run_id, &events);
        // The newest run finish decides, even when it carries no diagnostic.
        let error_diagnostic = events
            .iter()
            .rev()
            .find_map(|event| match &event.body {
                RunTrailBody::RunFinished { error_diagnostic } => Some(error_diagnostic.clone()),
                _ => None,
            })
            .flatten();
        let provider_processes =
            provider_processes_from_events(run_id, events, &step_index_by_id(&steps), probe);
        Ok(RunAuditView {
            error_diagnostic,
            steps,
            provider_processes,
            script_executions,
        })
    }

    pub fn collect_run_audit_events(&self, run_id: &str) -> Result<Vec<RunAuditEvent>, OrbitError> {
        let mut rows = Vec::new();
        let mut offset = 0;
        loop {
            let page = self.list_v2_audit_events(V2AuditEventFilter {
                workspace_id: String::new(),
                run_id: Some(run_id.to_string()),
                source: Some("v2_envelope".to_string()),
                limit: Some(RUN_AUDIT_PAGE_SIZE),
                offset: Some(offset),
                ..Default::default()
            })?;
            let page_len = page.len();
            rows.extend(page);
            if page_len < RUN_AUDIT_PAGE_SIZE {
                break;
            }
            offset += page_len;
        }
        Ok(run_audit_events_from_rows(rows.into_iter().rev()))
    }

    pub fn collect_run_audit_steps(&self, run_id: &str) -> Result<Vec<RunAuditStep>, OrbitError> {
        Ok(audit_steps_from_events(
            &self.collect_step_lifecycle_events(run_id)?,
        ))
    }

    /// Recovery evidence for a list page from one audit-store handle.
    ///
    /// [ORB-11625] The previous list path scanned each run's full v2 envelope
    /// (`limit: 50_000`) and opened the audit store once per row. This loads
    /// only step- and final-recovery rows, each capped per run at
    /// `RECOVERY_FETCH_PER_RUN`, and a presence set for `unavailable` vs
    /// `not_attempted`. A page-wide LIMIT is not used: it would starve later
    /// runs with shorter histories. Store-handle reuse is ORB-11632; this
    /// method must not add a per-run `Store::open`.
    pub fn collect_run_recovery_attempts_for_runs(
        &self,
        run_ids: &[String],
    ) -> Result<RunRecoveryAttemptsPage, OrbitError> {
        if run_ids.is_empty() {
            return Ok(RunRecoveryAttemptsPage {
                by_run_id: HashMap::new(),
                event_queries: 0,
                presence_queries: 0,
                per_run_fetch_limit: RECOVERY_FETCH_PER_RUN,
            });
        }

        let workspace_id = self.base().workspace_id()?;
        let snapshot = self.stores().host_store().read()?;
        let v2 = snapshot.v2_audit();
        let mut rows = v2.list_for_runs_partitioned(
            &workspace_id,
            run_ids,
            Some("v2_envelope"),
            Some("step_recovery_attempted"),
            RECOVERY_FETCH_PER_RUN,
        )?;
        rows.extend(v2.list_for_runs_partitioned(
            &workspace_id,
            run_ids,
            Some("v2_envelope"),
            Some("final_recovery_attempted"),
            RECOVERY_FETCH_PER_RUN,
        )?);
        // Merge newest first before applying the shared per-run display limit.
        rows.sort_by(|a, b| b.ts.cmp(&a.ts).then_with(|| b.id.cmp(&a.id)));
        let present = v2.run_ids_with_events(&workspace_id, run_ids, Some("v2_envelope"))?;

        let mut grouped: HashMap<String, Vec<orbit_store::V2AuditEventRow>> = HashMap::new();
        for row in rows {
            grouped.entry(row.run_id.clone()).or_default().push(row);
        }

        let mut by_run_id = HashMap::new();
        for run_id in run_ids {
            let attempts = match grouped.get(run_id) {
                Some(run_rows) => recovery_attempts_from_partitioned_rows(run_id, run_rows),
                None if present.contains(run_id) => RunRecoveryAttempts::not_attempted(),
                None => RunRecoveryAttempts::unavailable(),
            };
            by_run_id.insert(run_id.clone(), attempts);
        }

        Ok(RunRecoveryAttemptsPage {
            by_run_id,
            event_queries: 2,
            presence_queries: 1,
            per_run_fetch_limit: RECOVERY_FETCH_PER_RUN,
        })
    }

    /// Reconstruct the current in-flight or latest finished step from a run's
    /// step-lifecycle audit trail, preferring an active started step over
    /// closed ones.
    pub fn collect_latest_audit_step(
        &self,
        run_id: &str,
    ) -> Result<Option<RunAuditStep>, OrbitError> {
        Ok(latest_audit_step_from_events(
            &self.collect_step_lifecycle_events(run_id)?,
        ))
    }

    /// Read every finished step attempt, retaining failures overwritten by a
    /// later retry in the final-step projection.
    pub fn collect_run_audit_step_attempts(
        &self,
        run_id: &str,
    ) -> Result<Vec<RunAuditStep>, OrbitError> {
        Ok(audit_step_attempts_from_events(
            &self.collect_step_lifecycle_events(run_id)?,
        ))
    }

    /// The newest valid timestamp carried by the newest v2 envelope rows for
    /// a run. This deliberately reads the envelope payload rather than the
    /// audit row ordering: imports and delayed writers can persist rows out of
    /// timestamp order.
    pub fn latest_run_audit_timestamp(
        &self,
        run_id: &str,
    ) -> Result<Option<DateTime<Utc>>, OrbitError> {
        let rows = self.list_v2_audit_events(V2AuditEventFilter {
            workspace_id: String::new(),
            run_id: Some(run_id.to_string()),
            source: Some("v2_envelope".to_string()),
            limit: Some(RUN_AUDIT_PAGE_SIZE),
            ..Default::default()
        })?;

        Ok(latest_timestamp_from_envelope_rows(rows))
    }

    /// [ORB-11752] The run's live progress: open activity step plus a bounded,
    /// liveness-probed view of the provider children it spawned.
    ///
    /// One audit scan answers both halves, so an observer asking "is my
    /// implementation agent still there" pays for a single read rather than
    /// three overlapping ones.
    pub fn collect_run_execution_progress(
        &self,
        run_id: &str,
    ) -> Result<RunExecutionProgress, OrbitError> {
        self.collect_run_execution_progress_with(run_id, probe_process_liveness)
    }

    /// Inner, testable form of [`Self::collect_run_execution_progress`] with the
    /// liveness probe injected. Served from the bounded audit windows in
    /// [`super::detail`]: at most `512 + 256 + 256 + 256 + 3` rows are loaded
    /// however long the trail has grown, `truncated` is also set when the
    /// structural window overflowed, and the active step is reported only
    /// when the lifecycle prefix is complete. The returned progress carries
    /// that completeness (`complete`/`steps_complete` from the bounded read)
    /// so a caller never reads a missing active step or provider child as
    /// proof that none exists.
    pub(crate) fn collect_run_execution_progress_with<P>(
        &self,
        run_id: &str,
        probe: P,
    ) -> Result<RunExecutionProgress, OrbitError>
    where
        P: Fn(u32, Option<&str>) -> ProcessLiveness,
    {
        Ok(self
            .collect_bounded_run_progress_with(run_id, probe)?
            .progress)
    }

    /// Lifecycle rows for one run, oldest first, paging until the trail ends.
    ///
    /// The store filter keeps the rows the step projections would have kept
    /// from [`Self::collect_run_audit_events`]: valid JSON, a string
    /// `event_id`, and one of [`STEP_LIFECYCLE_KINDS`]. Order is `ts ASC, id
    /// ASC`, the order left after that reader reverses its newest-first pages.
    /// A repeated `event_id` keeps the last payload in that order, as the full
    /// trail does. Paging bounds each read; it is not a row cap.
    fn collect_step_lifecycle_events(
        &self,
        run_id: &str,
    ) -> Result<Vec<RunAuditEvent>, OrbitError> {
        let mut rows = Vec::new();
        let mut offset = 0;
        loop {
            let page = self.list_v2_audit_events(V2AuditEventFilter {
                workspace_id: String::new(),
                run_id: Some(run_id.to_string()),
                source: Some("v2_envelope".to_string()),
                oldest_first: true,
                body_kinds: STEP_LIFECYCLE_KINDS.map(str::to_string).to_vec(),
                limit: Some(RUN_AUDIT_PAGE_SIZE),
                offset: Some(offset),
                ..Default::default()
            })?;
            let page_len = page.len();
            rows.extend(page);
            if page_len < RUN_AUDIT_PAGE_SIZE {
                break;
            }
            offset += page_len;
        }

        Ok(run_audit_events_from_rows(rows))
    }

    /// Recover the most recent bounded recovery-attempt evidence for a run.
    ///
    /// The event writer independently redacts and bounds its diagnostic, but
    /// the projection applies the same safety boundary again because durable
    /// audit rows can predate that writer behavior.
    pub fn collect_run_recovery_attempts(
        &self,
        run_id: &str,
    ) -> Result<RunRecoveryAttempts, OrbitError> {
        let page = self.collect_run_recovery_attempts_for_runs(&[run_id.to_string()])?;
        Ok(page
            .by_run_id
            .get(run_id)
            .cloned()
            .unwrap_or_else(RunRecoveryAttempts::unavailable))
    }

    /// Collect full CLI invocation records for a run that are not in
    /// `seen_event_ids`, optionally limited to one `step_id`.
    ///
    /// The step and seen-set filters apply to event metadata before any blob
    /// is opened, so a caller that polls a live run and records the returned
    /// `event_id`s reads each invocation's stdout/stderr at most once.
    pub fn collect_new_run_cli_invocations(
        &self,
        run_id: &str,
        step_id: Option<&str>,
        seen_event_ids: &HashSet<String>,
    ) -> Result<Vec<RunCliInvocationRecord>, OrbitError> {
        self.collect_run_cli_invocations_filtered(run_id, None, None, step_id, seen_event_ids)
    }

    fn collect_run_cli_invocations_filtered(
        &self,
        run_id: &str,
        limit: Option<usize>,
        blob_preview_max_bytes: Option<usize>,
        step_id: Option<&str>,
        seen_event_ids: &HashSet<String>,
    ) -> Result<Vec<RunCliInvocationRecord>, OrbitError> {
        if limit == Some(0) {
            return Ok(Vec::new());
        }
        let events = self.collect_run_audit_events(run_id)?;
        let blob_store = BlobStore::new(self.base().v2_audit_blob_root());
        let step_index_by_id = step_index_by_id(&audit_steps_from_events(&events));
        let mut records = Vec::new();

        for event in events {
            if !matches!(event.body, RunTrailBody::CliInvocationFinished { .. })
                || seen_event_ids.contains(&event.event_id)
                || step_id.is_some_and(|step_id| event.step_id.as_deref() != Some(step_id))
            {
                continue;
            }
            records.extend(cli_invocation_record(
                run_id,
                event,
                &blob_store,
                blob_preview_max_bytes,
                &step_index_by_id,
            ));
            if limit.is_some_and(|limit| records.len() >= limit) {
                break;
            }
        }

        Ok(records)
    }

    /// Collect CLI invocation records for a run, optionally stopping after
    /// `limit` invocations and reading only a preview window of each blob.
    ///
    /// Passing `None` for both bounds loads every invocation's full
    /// stdout/stderr. Callers that only render a truncated preview should
    /// pass both bounds so a long run is not charged a full multi-MB blob
    /// read per invocation.
    pub fn collect_run_cli_invocations_bounded(
        &self,
        run_id: &str,
        limit: Option<usize>,
        blob_preview_max_bytes: Option<usize>,
    ) -> Result<Vec<RunCliInvocationRecord>, OrbitError> {
        self.collect_run_cli_invocations_filtered(
            run_id,
            limit,
            blob_preview_max_bytes,
            None,
            &HashSet::new(),
        )
    }
}

impl Base {
    pub(super) fn v2_audit_blob_root(&self) -> PathBuf {
        self.data_root().join("state").join("audit").join("blobs")
    }
}

/// Parse trail rows given in trail order into events. Rows that are not JSON
/// or carry no string `event_id` are dropped; a repeated `event_id` keeps its
/// last payload at every position it appears.
fn run_audit_events_from_rows(
    rows: impl IntoIterator<Item = orbit_store::V2AuditEventRow>,
) -> Vec<RunAuditEvent> {
    let mut events_by_id = HashMap::new();
    let mut ordered_ids = Vec::new();
    for row in rows {
        let Some(parsed) = RunTrailRow::parse(&row.payload_json) else {
            continue;
        };
        let Some(event_id) = parsed.envelope.event_id.clone() else {
            continue;
        };
        ordered_ids.push(event_id.clone());
        events_by_id.insert(event_id, parsed);
    }

    ordered_ids
        .into_iter()
        .filter_map(|event_id| {
            let row = events_by_id.get(&event_id).cloned()?;
            Some(run_audit_event(event_id, row, &events_by_id))
        })
        .collect()
}
