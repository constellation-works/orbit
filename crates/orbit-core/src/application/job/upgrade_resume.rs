//! [ORB-14273] Clock auto-resume of runs an Orbit upgrade interrupted.
//!
//! An upgrade interrupts a pipeline worker at a step boundary
//! (`upgrade_quiesce`) or refuses its startup (`upgrade admission refused`).
//! Once the generation settles, the clock tick resumes such a run at most
//! once — but only a run the *current* upgrade interrupted, and only while
//! resuming it still means what it meant when it was interrupted.
//!
//! [ORB-14320] The 30-minute interruption window prevents replaying earlier
//! upgrade history, while a recency-ordered page keeps each tick's scan
//! bounded. A run is skipped when:
//!
//! - it was interrupted more than [`UPGRADE_RESUME_WINDOW`] ago, which an
//!   interruption by the upgrade that just settled never is;
//! - it is a claimed execution, which only the owner's claim recovery may
//!   re-admit (a claim that cannot be read is not a decision: the run is left
//!   for a later tick, as a live worker is). The same deferral covers one
//!   run whose retries, earlier decision, or skip check cannot be read: that
//!   run is left, no decision is recorded, and the rest of the page continues;
//! - it is a drain whose admissions were stopped or whose window has
//!   elapsed — a resumed drain's first pass
//!   admits before it re-reads the window;
//! - a newer run of the same drain, or of the same routine, superseded it;
//! - generic resume refuses it.
//!
//! Each run is decided once. A resume leaves a retry descendant; every
//! decision, resume or skip, leaves an [`UPGRADE_RESUME_AUDIT`] record naming
//! its reason, and a later tick does not reconsider a decided run.

use std::ffi::OsStr;

use chrono::{DateTime, TimeDelta, Utc};
use orbit_common::OrbitError;
use orbit_common::fs::generation::{
    ParticipantRole, PendingSwitch, RESUME_DRAIN_ADOPT, handover_target, process_participation,
    reexec,
};
use orbit_store::contract::{
    AuditEventFilter, JobRunOrder, JobRunQuery, TaskReservationReleaseReason,
};
use orbit_types::record::OrbitEvent;
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workflow::{DRAIN_JOBS, JobRun, JobRunState, PipelineState};
use serde_json::{Value, json};

use crate::OrbitRuntime;
use crate::app::run::{RunOwnerLiveness, run_owner_liveness};
use crate::application::job::ReviewAdmissionHook;
use crate::runtime::upgrade_handover::{
    ADOPT_RUN_ENV, UPGRADE_QUIESCE_ERROR_CODE, bound_worker_run, pending_switch_for_worker,
};

/// Audit tool name of every auto-resume decision about an interrupted run.
pub(crate) const UPGRADE_RESUME_AUDIT: &str = "pipeline.run.upgrade_resume";

/// How long after its interruption a run still belongs to the current
/// upgrade. A worker yields within the quiesce bound and the clock resumes it
/// on the first tick after the generation settles, so an older interruption
/// is from an earlier upgrade; `orbit job resume` still continues it by hand.
const UPGRADE_RESUME_WINDOW: TimeDelta = TimeDelta::minutes(30);

/// Interrupted rows (including their steps) loaded by one clock tick.
const UPGRADE_RESUME_SCAN_LIMIT: usize = 256;

/// Successful run submissions allowed during one clock tick.
const UPGRADE_RESUME_TICK_LIMIT: usize = 32;

/// Newest runs of a job scanned for one that supersedes the candidate.
const SUPERSEDE_SCAN_LIMIT: usize = 50;

const CLOCK_ACTOR: &str = "clock";

/// Why the clock leaves an upgrade-interrupted run alone.
struct Skip {
    reason: &'static str,
    detail: String,
}

impl Skip {
    fn new(reason: &'static str, detail: impl Into<String>) -> Option<Self> {
        Some(Self {
            reason,
            detail: detail.into(),
        })
    }
}

/// The worker's side of an upgrade: yielding the run it owns to a pending
/// generation switch, and handing a drain over to a replaced installation.
///
/// - **Yield.** At every top-level step boundary, and at every admission
///   pass of a drain coordinator, the worker asks whether a newer,
///   incompatible generation is pending on its authority. When one is, the
///   run it owns is recorded `interrupted` under
///   [`UPGRADE_QUIESCE_ERROR_CODE`] and the process exits, releasing its
///   share of the generation.
/// - **Hand over.** A drain coordinator whose installed executable was
///   replaced by a build that can adopt its run execs that executable in
///   place with the same arguments and [`ADOPT_RUN_ENV`] naming the run.
impl OrbitRuntime {
    /// Step-boundary check: yield this worker's run to a pending switch.
    /// Returns only when there is nothing to yield to.
    pub fn yield_run_at_step_boundary(&self, run_id: &str) {
        if let Some((owned, switch)) = pending_switch_for_worker()
            && owned == run_id
        {
            self.yield_to_pending_switch(owned, &switch);
        }
    }

    /// Admission-pass check for a drain coordinator: yield to a pending
    /// switch, or hand over to a replaced installation that can adopt the
    /// run. Neither returns; a failed handover is logged and the drain keeps
    /// running the replaced image.
    pub fn drain_upgrade_boundary(&self, args: impl FnOnce() -> Vec<std::ffi::OsString>) {
        let Some(run_id) = bound_worker_run() else {
            return;
        };
        if !matches!(process_participation(), Some((_, ParticipantRole::Drain))) {
            return;
        }
        if let Some((owned, switch)) = pending_switch_for_worker() {
            self.yield_to_pending_switch(owned, &switch);
        }
        let Some(installed) = handover_target(self.env(), Some(RESUME_DRAIN_ADOPT)) else {
            return;
        };
        tracing::info!(
            target: "orbit.generation",
            run_id,
            installed = %installed.display(),
            "the installed Orbit executable was replaced; handing this drain over to it",
        );
        let error = reexec(&installed, &args(), &[(ADOPT_RUN_ENV, OsStr::new(run_id))]);
        tracing::warn!(
            target: "orbit.generation",
            run_id,
            %error,
            "drain handover failed; this drain keeps running the replaced image",
        );
    }

    /// Record `run_id` interrupted for `switch` and exit the process.
    fn yield_to_pending_switch(&self, run_id: &str, switch: &PendingSwitch) -> ! {
        self.record_upgrade_interruption(run_id, switch.pid, switch.role);
        orbit_common::observability::logging::exit(0)
    }

    /// Record `run_id` interrupted so the process `pid` can switch the store
    /// generation. A failure to record is logged and otherwise ignored:
    /// reconciliation records a run whose owner is gone as interrupted all the
    /// same.
    pub(crate) fn record_upgrade_interruption(
        &self,
        run_id: &str,
        pid: u32,
        role: ParticipantRole,
    ) {
        let message = self.upgrade_interruption_message(run_id, pid, role);
        tracing::warn!(target: "orbit.generation", run_id, "{message}");
        if let Err(error) = self.interrupt_worker_run(run_id, &message) {
            tracing::warn!(
                target: "orbit.generation",
                run_id,
                %error,
                "could not record the upgrade interruption",
            );
        }
    }

    /// [`Self::record_upgrade_interruption`] for a fixture, which has no worker
    /// process to yield and exit.
    #[cfg(any(test, feature = "test-support"))]
    pub fn record_upgrade_interruption_for_test(
        &self,
        run_id: &str,
        pid: u32,
        role: ParticipantRole,
    ) {
        self.record_upgrade_interruption(run_id, pid, role);
    }

    /// The diagnostic recorded on an upgrade-interrupted run.
    ///
    /// A claimed leaf is refused by generic resume, so it must not be pointed
    /// at `orbit job resume`: its recovery is on the owner, which re-admits it
    /// through a later drain. When the store cannot say whether the run is a
    /// claimed leaf, the wording stays neutral instead of guessing a command
    /// that may be refused.
    fn upgrade_interruption_message(
        &self,
        run_id: &str,
        pid: u32,
        role: ParticipantRole,
    ) -> String {
        let claimed = self
            .stores()
            .jobs()
            .local_pull_for_run(run_id)
            .map(|admission| admission.is_some());
        let next = match claimed {
            Ok(false) => {
                format!("resume it with `orbit job resume {run_id}` once the upgrade completes")
            }
            Ok(true) => {
                "this claimed leaf cannot be resumed directly; once the upgrade completes, \
                 recover the claim on the owner and let a drain re-admit it"
                    .to_string()
            }
            Err(_) => {
                "once the upgrade completes, inspect the run before choosing how to recover it"
                    .to_string()
            }
        };
        format!(
            "interrupted at a step boundary by an Orbit upgrade so a newer Orbit (pid {pid}, {role}) \
             can switch the store generation; {next}"
        )
    }

    fn interrupt_worker_run(&self, run_id: &str, message: &str) -> Result<(), OrbitError> {
        let Some(run) = self.stores().jobs().get_job_run(run_id)? else {
            return Ok(());
        };
        let finished_at = Utc::now();
        let started_at = run.started_at.unwrap_or(run.scheduled_at);
        let duration_ms = u64::try_from(
            finished_at
                .signed_duration_since(started_at)
                .num_milliseconds()
                .max(0),
        )
        .ok();
        let changed = crate::app::run::finalize_job_run_with_reservation_cleanup_and_diagnostic(
            self,
            run_id,
            JobRunState::Interrupted,
            finished_at,
            duration_ms,
            TaskReservationReleaseReason::RunTerminal,
            Some((UPGRADE_QUIESCE_ERROR_CODE, message)),
        )?;
        if !changed {
            return Ok(());
        }
        crate::app::run::record_pipeline_diagnostic_step(
            self,
            &run,
            started_at,
            finished_at,
            Some(UPGRADE_QUIESCE_ERROR_CODE),
            message,
            JobRunState::Interrupted,
        )?;
        self.record_event(OrbitEvent::JobRunCompleted {
            job_id: run.job_id.clone(),
            run_id: run.run_id.clone(),
            state: JobRunState::Interrupted.to_string(),
        })
    }
}

impl OrbitRuntime {
    /// Resume current-upgrade interruptions once, up to the per-tick cap;
    /// audit and skip eligible rows in the scanned page. Returns resumed ids.
    pub(crate) fn auto_resume_upgrade_interrupted_runs(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<String>, OrbitError> {
        if self.is_write_free() {
            return Ok(Vec::new());
        }
        let query = JobRunQuery {
            state: Some(JobRunState::Interrupted),
            // Age eligibility is based on finished_at below. created_since
            // filters created_at and could omit a long-running run interrupted
            // during this upgrade, so keep current interruptions first with
            // the store's indexed recency ordering instead.
            order_by: JobRunOrder::Recency,
            limit: Some(UPGRADE_RESUME_SCAN_LIMIT),
            include_steps: true,
            ..JobRunQuery::default()
        };
        let interrupted = self.stores().jobs().list_job_runs_filtered(&query)?;
        let mut resumed = Vec::new();

        for run in interrupted {
            if resumed.len() >= UPGRADE_RESUME_TICK_LIMIT {
                break;
            }
            if !upgrade_interrupted(&run) {
                continue;
            }
            // A store error on one run is not a decision and must not drop
            // the runs still waiting later in this recency page.
            let retries = match self.stores().jobs().job_run_retries(&run.run_id, 1) {
                Ok(retries) => retries,
                Err(error) => {
                    tracing::warn!(
                        target: "orbit.core.sweep",
                        source_run_id = %run.run_id,
                        error = %error,
                        "could not read an upgrade-interrupted run's retries; deferred to the next tick",
                    );
                    continue;
                }
            };
            if !retries.is_empty() {
                continue;
            }
            match self.upgrade_resume_decided(&run.run_id) {
                Ok(true) => continue,
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(
                        target: "orbit.core.sweep",
                        source_run_id = %run.run_id,
                        error = %error,
                        "could not read an upgrade-interrupted run's resume decision; deferred to the next tick",
                    );
                    continue;
                }
            }
            // A live worker is a passing condition, not a decision; checked first
            // because generic resume refuses it, which would read as a skip.
            if run_owner_liveness(&run) == RunOwnerLiveness::Alive {
                tracing::debug!(
                    target: "orbit.core.sweep",
                    run_id = %run.run_id,
                    "skipping upgrade-interrupted run whose worker process is still alive",
                );
                continue;
            }
            // An unreadable claim is not a decision: the run waits for a tick that can read it.
            let claimed = match self.is_claimed_execution(&run.run_id) {
                Ok(claimed) => claimed,
                Err(error) => {
                    tracing::warn!(
                        target: "orbit.core.sweep",
                        source_run_id = %run.run_id,
                        error = %error,
                        "could not read an upgrade-interrupted run's claim; deferred to the next tick",
                    );
                    continue;
                }
            };
            let skip = match self.upgrade_resume_skip(&run, now, claimed) {
                Ok(skip) => skip,
                Err(error) => {
                    tracing::warn!(
                        target: "orbit.core.sweep",
                        source_run_id = %run.run_id,
                        error = %error,
                        "could not read an upgrade-interrupted run's skip check; deferred to the next tick",
                    );
                    continue;
                }
            };
            if let Some(skip) = skip {
                tracing::info!(
                    target: "orbit.core.sweep",
                    run_id = %run.run_id,
                    reason = skip.reason,
                    detail = %skip.detail,
                    "clock tick skipped upgrade-interrupted run",
                );
                self.audit_upgrade_resume(
                    &run,
                    AuditEventStatus::Success,
                    json!({
                        "decision": "skipped",
                        "reason": skip.reason,
                        "detail": skip.detail,
                    }),
                );
                continue;
            }

            match crate::app::run::submit_resume_run(self, &run.run_id, Some(CLOCK_ACTOR), None) {
                Ok(invoke) => {
                    tracing::info!(
                        target: "orbit.core.sweep",
                        source_run_id = %run.run_id,
                        resumed_run_id = %invoke.run_id,
                        "clock tick resumed upgrade-interrupted run",
                    );
                    self.audit_upgrade_resume(
                        &run,
                        AuditEventStatus::Success,
                        json!({
                            "decision": "resumed",
                            "reason": "interrupted_by_current_upgrade",
                            "resumed_run_id": invoke.run_id,
                        }),
                    );
                    resumed.push(invoke.run_id);
                }
                // Not a decision: the next tick inside the window retries.
                Err(error) => {
                    tracing::warn!(
                        target: "orbit.core.sweep",
                        source_run_id = %run.run_id,
                        error = %error,
                        "failed to resume upgrade-interrupted run",
                    );
                    self.audit_upgrade_resume(
                        &run,
                        AuditEventStatus::Failure,
                        json!({
                            "decision": "resume_failed",
                            "error": error.to_string(),
                        }),
                    );
                }
            }
        }

        Ok(resumed)
    }

    /// A claimed follower leaf or a run bound to an execution claim.
    pub(crate) fn is_claimed_execution(&self, run_id: &str) -> Result<bool, OrbitError> {
        if self.stores().jobs().local_pull_for_run(run_id)?.is_some() {
            return Ok(true);
        }
        Ok(self.resolve_execution_claims()?.iter().any(|claim| {
            claim
                .bound_run
                .as_ref()
                .is_some_and(|bound| bound.run_id == run_id)
        }))
    }

    /// Whether an earlier tick already resumed or skipped `run_id`.
    fn upgrade_resume_decided(&self, run_id: &str) -> Result<bool, OrbitError> {
        let decisions =
            self.stores()
                .host_store()
                .read()?
                .audit_event()
                .list(&AuditEventFilter {
                    tool_name: Some(UPGRADE_RESUME_AUDIT.to_string()),
                    status: Some(AuditEventStatus::Success),
                    job_run_id: Some(run_id.to_string()),
                    limit: 1,
                    ..AuditEventFilter::default()
                })?;
        Ok(!decisions.is_empty())
    }

    fn upgrade_resume_skip(
        &self,
        run: &JobRun,
        now: DateTime<Utc>,
        claimed: bool,
    ) -> Result<Option<Skip>, OrbitError> {
        match run.finished_at {
            Some(at) if now.signed_duration_since(at) <= UPGRADE_RESUME_WINDOW => {}
            at => {
                return Ok(Skip::new(
                    "interrupted_before_current_upgrade",
                    format!(
                        "interrupted at {}; only a run interrupted within the last {} minutes \
                         belongs to the upgrade that just settled",
                        at.map_or_else(|| "an unrecorded time".to_string(), |at| at.to_rfc3339()),
                        UPGRADE_RESUME_WINDOW.num_minutes(),
                    ),
                ));
            }
        }
        if claimed {
            return Ok(Skip::new(
                "claimed_execution",
                "a claimed execution is re-admitted by the owner's claim recovery",
            ));
        }

        if let Some(detail) = crate::app::port::JobReview(self).upgrade_resume_review_mismatch(run)
        {
            return Ok(Skip::new("review_admission_changed", detail));
        }

        let state = crate::app::run::read_run_state(self, &run.run_id)?;
        if DRAIN_JOBS.contains(&run.job_id.as_str()) {
            if state
                .as_ref()
                .is_some_and(|state| state.admissions_stopped() || state.drain_cancelling())
            {
                return Ok(Skip::new(
                    "drain_admissions_stopped",
                    "an operator stopped this drain's admissions",
                ));
            }
            let deadline = drain_window_deadline(run, state.as_ref());
            if deadline <= now {
                return Ok(Skip::new(
                    "drain_window_elapsed",
                    format!("the drain window closed at {}", deadline.to_rfc3339()),
                ));
            }
            if let Some(newer) = self.superseding_run(run, None)? {
                return Ok(Skip::new(
                    "superseded",
                    format!("a newer drain run '{newer}' superseded it"),
                ));
            }
        } else if let Some(routine) = state
            .as_ref()
            .and_then(|state| state.trigger.as_ref())
            .and_then(|trigger| trigger.routine.as_deref())
            && let Some(newer) = self.superseding_run(run, Some(routine))?
        {
            return Ok(Skip::new(
                "superseded",
                format!("a newer run '{newer}' of routine '{routine}' superseded it"),
            ));
        }

        if let Err(error) = crate::app::run::plan_job_run_resume(self, &run.run_id) {
            return Ok(Skip::new("not_resumable", error.to_string()));
        }
        Ok(None)
    }

    /// A run of the same job created after `run`, fired by `routine` when one
    /// is named.
    fn superseding_run(
        &self,
        run: &JobRun,
        routine: Option<&str>,
    ) -> Result<Option<String>, OrbitError> {
        let newer = self.stores().jobs().list_job_runs_filtered(&JobRunQuery {
            job_id: Some(run.job_id.clone()),
            created_since: Some(run.created_at),
            limit: Some(SUPERSEDE_SCAN_LIMIT),
            include_steps: false,
            ..JobRunQuery::default()
        })?;
        for candidate in newer {
            if candidate.run_id == run.run_id || candidate.created_at <= run.created_at {
                continue;
            }
            let same_routine = match routine {
                None => true,
                Some(routine) => crate::app::run::read_run_state(self, &candidate.run_id)?
                    .and_then(|state| state.trigger)
                    .and_then(|trigger| trigger.routine)
                    .is_some_and(|name| name == routine),
            };
            if same_routine {
                return Ok(Some(candidate.run_id));
            }
        }
        Ok(None)
    }

    fn audit_upgrade_resume(&self, run: &JobRun, status: AuditEventStatus, decision: Value) {
        let mut arguments = json!({
            "run_id": run.run_id,
            "job_id": run.job_id,
            "interrupted_at": run.finished_at.map(|at| at.to_rfc3339()),
        });
        if let (Some(arguments), Value::Object(decision)) = (arguments.as_object_mut(), decision) {
            arguments.extend(decision);
        }
        super::log_best_effort(
            "record upgrade resume audit",
            &run.run_id,
            crate::app::run::record_pipeline_audit(
                self,
                UPGRADE_RESUME_AUDIT,
                Some(&run.run_id),
                Some(CLOCK_ACTOR),
                status,
                arguments,
                None,
            ),
        );
    }
}

/// The deadline the drain stamped when it opened its window, or the later one
/// an operator extended it to [ORB-15383]. A run that never stamped one gets a
/// window opened at its start, so replaying `open_window` cannot stretch it.
fn drain_window_deadline(run: &JobRun, state: Option<&PipelineState>) -> DateTime<Utc> {
    if let Some(deadline) = state.and_then(crate::app::run::drain_deadline) {
        return deadline;
    }
    let opened = run.started_at.unwrap_or(run.created_at);
    let seconds = run
        .input
        .as_ref()
        .and_then(|input| input.get("for_seconds"))
        .and_then(|value| match value {
            Value::Number(number) => number.as_f64(),
            Value::String(text) => text.trim().parse().ok(),
            _ => None,
        })
        .filter(|seconds: &f64| seconds.is_finite() && *seconds > 0.0)
        .unwrap_or(0.0);
    TimeDelta::try_milliseconds((seconds * 1000.0).round() as i64)
        .and_then(|window| opened.checked_add_signed(window))
        .unwrap_or(opened)
}

/// Whether an upgrade quiesced the run or refused its worker's admission.
pub(super) fn upgrade_interrupted(run: &JobRun) -> bool {
    run.steps.iter().any(|step| {
        step.error_code.as_deref() == Some(UPGRADE_QUIESCE_ERROR_CODE)
            || step.error_message.as_deref().is_some_and(|message| {
                let message = orbit_types::workflow::failure_classification_text(message);
                message.contains(UPGRADE_QUIESCE_ERROR_CODE)
                    || message.contains("upgrade admission refused")
            })
    })
}
