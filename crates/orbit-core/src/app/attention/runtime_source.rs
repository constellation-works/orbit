//! Observational runtime sources. Never use run listing/show or resume planners
//! here: those entry points may reconcile owners or recover coordination journals.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_common::governance::attention::cursor;
use orbit_store::contract::{ClaimInspection, ExecutionClaimPhase, JobRunQuery, LocalPullPhase};
use orbit_types::task::{Task, TaskStatus};
use orbit_types::tool::{
    AttentionHost, AttentionItem, AttentionKind, AttentionNext, AttentionSeverity,
    AttentionWorkspace,
};
use orbit_types::workflow::{JobRun, JobRunState, JobRunStep, UnmetCriteriaReport};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use super::run_memory::MEMORY_PRESSURE_CAUSE;
use super::source::{
    AttentionCandidates, AttentionSourceContext, SharedOpenTasks, attention_reason_parts,
    attention_task, workspace_degraded,
};
use crate::app::run::failure_root_sentence;
use crate::app::run::load_v2_job_asset_by_name;
use crate::app::run::read_run_definition_snapshot;
use crate::app::run::run_stop_sentence;
use crate::app::run::{self, AuditStepOutcome, RunOwnerLiveness};
use crate::app::task;
use crate::runtime::{Host, Run};

pub(super) const RUNTIME_KINDS: [AttentionKind; 3] = [
    AttentionKind::RunFailed,
    AttentionKind::RunStuck,
    AttentionKind::ClaimStale,
];

/// How the reader can call `orbit.drain.claims` in this workspace.
#[derive(Clone, Copy)]
pub(super) enum ClaimInspectionAccess {
    Operator,
    Resident,
}

impl ClaimInspectionAccess {
    fn command_prefix(self) -> &'static str {
        match self {
            Self::Operator => "ORBIT_OPERATOR=1 orbit",
            Self::Resident => "orbit",
        }
    }
}

pub(super) struct RuntimeAttention<'a> {
    pub(super) runtime: &'a Host,
    /// The same runtime as `runtime`, for the run page's failure-root read.
    run_rt: &'a Run,
    pub(super) workspace: &'a AttentionWorkspace,
    pub(super) host: &'a AttentionHost,
    pub(super) now: DateTime<Utc>,
    pub(super) tasks: BTreeMap<String, Task>,
    /// Run-referenced tasks outside the shared open slice whose registry
    /// status is terminal, so a failed run for a settled task stays
    /// suppressed as it was when this map held every task.
    terminal_tasks: BTreeSet<String>,
    pub(super) claims: Vec<ClaimInspection>,
    claim_inspection: Option<ClaimInspectionAccess>,
}

impl RuntimeAttention<'_> {
    pub(super) fn item(
        &self,
        kind: AttentionKind,
        refs: Value,
        since: DateTime<Utc>,
        reason: &str,
        detail: Value,
        next: AttentionNext,
    ) -> AttentionItem {
        let subject = if kind == AttentionKind::ClaimStale {
            json!({"claim_id": refs["claim_id"]})
        } else {
            refs.clone()
        };
        let task = refs["task_id"].as_str().and_then(|id| self.tasks.get(id));
        let (reason, reason_full) = attention_reason_parts(reason);
        AttentionItem {
            id: cursor::attention_item_id(
                kind,
                &self.host.machine_id,
                &self.workspace.id,
                &subject,
            ),
            kind,
            awaits: Default::default(),
            severity: AttentionSeverity::Medium,
            workspace: self.workspace.clone(),
            host: self.host.clone(),
            refs,
            task: task.map(attention_task),
            since: Some(since),
            age_seconds: Some((self.now - since).num_seconds().max(0) as u64),
            expires_at: None,
            reason,
            reason_full,
            detail,
            next,
            cause: None,
            answers: Vec::new(),
            fingerprint: String::new(),
        }
    }

    pub(super) fn finish(
        &self,
        mut item: AttentionItem,
        state: Value,
        high: bool,
    ) -> AttentionItem {
        let aged = super::ATTENTION_AGE_BUMP_HOURS.iter().any(|hours| {
            item.age_seconds
                .is_some_and(|age| age >= u64::from(*hours) * 3600)
        });
        if high || aged {
            item.severity = AttentionSeverity::High;
        }
        item.fingerprint = cursor::attention_fingerprint(&item, state);
        item
    }

    fn run_next(&self, run: &JobRun, resume: bool) -> AttentionNext {
        AttentionNext {
            summary: if resume {
                "Resume from stored checkpoints"
            } else {
                "Inspect the run"
            }
            .into(),
            tool: Some("orbit.run".into()),
            input: Some(
                json!({"action": if resume { "resume" } else { "show" }, "id": run.run_id, "workspace": self.workspace.id}),
            ),
            command: format!(
                "orbit --workspace '{}' {} {}",
                self.workspace.id,
                if resume { "job resume" } else { "run show" },
                run.run_id
            ),
            needs: Vec::new(),
            also: Vec::new(),
        }
    }

    fn run_claim_state(&self, run: &JobRun) -> Result<(bool, bool), OrbitError> {
        let bindings = self
            .claims
            .iter()
            .filter(|claim| {
                claim.bound_run.as_ref().is_some_and(|bound| {
                    bound.run_id == run.run_id && bound.machine_id == self.host.machine_id
                })
            })
            .collect::<Vec<_>>();
        let local = self
            .runtime
            .stored()
            .stores()
            .jobs()
            .local_pull_for_run(&run.run_id)?;
        let bound = !bindings.is_empty() || local.is_some();
        let held = bindings
            .iter()
            .any(|claim| claim.claim.phase.is_unsettled())
            || local.is_some_and(|admission| {
                !matches!(
                    admission.phase,
                    LocalPullPhase::Settled | LocalPullPhase::Idle | LocalPullPhase::Refused
                )
            });
        Ok((bound, held))
    }

    // Advice is deliberately conservative. The ordinary resume endpoint still
    // performs all admission, checkpoint and lineage checks when an operator acts.
    fn run_resume_advice(&self, run: &JobRun, claimed: bool) -> Result<bool, OrbitError> {
        if claimed
            || run.input.as_ref().is_some_and(|input| {
                input
                    .get(orbit_types::workflow::SOURCE_REPAIR_KEY)
                    .is_some()
                    || orbit_types::workflow::run_input_declares_review_reconciliation(input)
                    || orbit_types::workflow::activity_job::run_input_declares_trusted_host(input)
            })
            || (run.state == JobRunState::Interrupted
                && run::run_owner_liveness(run) == RunOwnerLiveness::Alive)
        {
            return Ok(false);
        }
        Ok(
            read_run_definition_snapshot(self.runtime.base(), &run.run_id)?.is_some()
                || load_v2_job_asset_by_name(self.runtime, &run.job_id).is_ok(),
        )
    }

    // Verify a newer delivery for this task; a watch's parent predates it.
    fn superseded_watcher(&self, run: &JobRun, task_id: Option<&str>) -> Result<bool, OrbitError> {
        if run.job_id != "task_pr_watch_pipeline" {
            return Ok(false);
        }
        let Some((task_id, owner_id)) = task_id.and_then(|id| {
            self.tasks
                .get(id)
                .and_then(|task| task.job_run_id.as_deref().map(|owner| (id, owner)))
        }) else {
            return Ok(false);
        };
        let Some(owner) = self
            .runtime
            .stored()
            .stores()
            .jobs()
            .get_job_run(owner_id)?
        else {
            return Ok(false);
        };
        let names_task = owner.input.as_ref().is_some_and(|input| {
            input["task_id"].as_str() == Some(task_id)
                || input["task_ids"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(task_id)))
        });
        Ok(owner.job_id == orbit_types::workflow::TASK_PR_PIPELINE_JOB
            && owner.created_at > run.created_at
            && names_task)
    }

    /// Declared bound and last progress for a running run.
    ///
    /// The declared deadline is the one in force: a drain's stamped
    /// deadline (with any operator extension) from its pipeline state,
    /// else an explicit `deadline`/`deadline_at`/`expires_at` in the run
    /// input, else `started_at + for_seconds`/`window_seconds`/
    /// `timeout_seconds`/`ttl_seconds` from the input. `None` means the
    /// run declares no bound and the fixed fallback applies.
    ///
    /// Last progress is the newest of the pipeline state's `updated_at`,
    /// any recorded step start/finish, and the run's own start. Reading
    /// pipeline state here is a raw store read, like the run rows above:
    /// it never reconciles or resumes anything.
    fn run_stuck_bounds(
        &self,
        run: &JobRun,
        steps: &[JobRunStep],
    ) -> (Option<DateTime<Utc>>, DateTime<Utc>) {
        let state = self
            .runtime
            .stored()
            .stores()
            .jobs()
            .read_run_state(&run.run_id)
            .ok()
            .flatten();
        let base = run.started_at.unwrap_or(run.scheduled_at);
        let mut last_progress = base;
        if let Some(state) = &state {
            last_progress = last_progress.max(state.updated_at);
        }
        for step in steps {
            for at in [step.started_at, step.finished_at].into_iter().flatten() {
                last_progress = last_progress.max(at);
            }
        }
        let mut deadline = state.as_ref().and_then(run::drain_deadline);
        if let Some(input) = &run.input {
            for key in ["deadline", "deadline_at", "expires_at", "window_deadline"] {
                if let Some(text) = input.get(key).and_then(Value::as_str)
                    && let Ok(parsed) = DateTime::parse_from_rfc3339(text.trim())
                {
                    let parsed = parsed.with_timezone(&Utc);
                    deadline = Some(deadline.map_or(parsed, |current| current.max(parsed)));
                }
            }
            for key in [
                "for_seconds",
                "window_seconds",
                "timeout_seconds",
                "ttl_seconds",
                "duration_seconds",
            ] {
                let seconds = input.get(key).and_then(|value| match value {
                    Value::Number(number) => number.as_f64(),
                    Value::String(text) => text.trim().parse().ok(),
                    _ => None,
                });
                if let Some(seconds) = seconds.filter(|s| s.is_finite() && *s > 0.0)
                    && let Some(candidate) = Duration::try_milliseconds((seconds * 1000.0) as i64)
                        .and_then(|delta| base.checked_add_signed(delta))
                {
                    deadline = Some(deadline.map_or(candidate, |current| current.max(candidate)));
                }
            }
        }
        (deadline, last_progress)
    }

    /// The steps a stuck run has recorded: the stored run's rows, or the
    /// listed run's own when the store holds none. A raw read like the run
    /// rows above; it never reconciles or resumes anything.
    fn recorded_steps(&self, run: &JobRun) -> Vec<JobRunStep> {
        let recorded = self
            .runtime
            .stored()
            .stores()
            .jobs()
            .get_job_run(&run.run_id)
            .ok()
            .flatten();
        match recorded {
            Some(recorded) if !recorded.steps.is_empty() => recorded.steps,
            _ => run.steps.clone(),
        }
    }

    fn run_items(
        &self,
        kind: AttentionKind,
        runs: &[JobRun],
        folded: &BTreeSet<String>,
    ) -> Result<Vec<AttentionItem>, OrbitError> {
        let mut items = Vec::new();
        // Newest submission wins per (job, task), even if it is active or
        // successful. A newer attempt cannot resurrect an older failure.
        let mut newest = BTreeSet::new();
        for run in runs {
            let mut tasks = BTreeSet::new();
            if let Some(input) = &run.input {
                if let Some(id) = input["task_id"].as_str() {
                    tasks.insert(id.to_owned());
                }
                if let Some(ids) = input["task_ids"].as_array() {
                    tasks.extend(ids.iter().filter_map(Value::as_str).map(str::to_owned));
                }
            }
            let subjects = if tasks.is_empty() {
                vec![None]
            } else {
                tasks.into_iter().map(Some).collect()
            };
            for task_id in subjects {
                let is_newest = newest.insert((run.job_id.clone(), task_id.clone()));
                if folded.contains(&run.run_id)
                    || (kind == AttentionKind::RunFailed
                        && task_id.as_ref().is_some_and(|id| {
                            self.terminal_tasks.contains(id)
                                || self
                                    .tasks
                                    .get(id)
                                    .is_some_and(|task| task.status.is_terminal())
                        }))
                {
                    continue;
                }
                let mut declared_deadline: Option<DateTime<Utc>> = None;
                let mut last_progress_at: Option<DateTime<Utc>> = None;
                let mut current_step: Option<(String, Option<JobRunState>, &'static str)> = None;
                let mut owner_liveness = RunOwnerLiveness::Unknown;
                let (since, cause) = match kind {
                    AttentionKind::RunFailed
                        if is_newest
                            && matches!(
                                run.state,
                                JobRunState::Failed
                                    | JobRunState::Timeout
                                    | JobRunState::Interrupted
                            ) =>
                    {
                        let Some(finished) = run.finished_at else {
                            continue;
                        };
                        if finished
                            < self.now
                                - Duration::hours(i64::from(super::ATTENTION_RUN_WINDOW_HOURS))
                        {
                            continue;
                        }
                        // The failure window bounds candidates, not supersession:
                        // a newer long-running or completed submission can sit
                        // outside it. Consult the exact latest job/task row.
                        let latest = self
                            .runtime
                            .stored()
                            .stores()
                            .jobs()
                            .list_job_runs_filtered(&JobRunQuery {
                                job_id: Some(run.job_id.clone()),
                                task_id: task_id.clone(),
                                taskless_only: task_id.is_none(),
                                limit: Some(1),
                                include_steps: false,
                                ..Default::default()
                            })?;
                        if latest
                            .first()
                            .is_some_and(|latest| latest.run_id != run.run_id)
                        {
                            continue;
                        }
                        (finished, None)
                    }
                    AttentionKind::RunStuck
                        if matches!(run.state, JobRunState::Running | JobRunState::Pending) =>
                    {
                        let mut since = run.started_at.unwrap_or(run.scheduled_at);
                        let bound =
                            Duration::minutes(i64::from(super::ATTENTION_RUN_STUCK_AFTER_MINUTES));
                        let steps = self.recorded_steps(run);
                        // The latest recorded step: its id and status stand in
                        // for the operator-only run read. Ids and states only,
                        // no step output or log text.
                        current_step = steps
                            .iter()
                            .max_by_key(|step| step.step_index)
                            .map(|step| (step.target_id.to_string(), Some(step.state), "step_row"));
                        if current_step.is_none() {
                            match self.runtime.stored().collect_latest_audit_step(&run.run_id) {
                                Ok(Some(step)) => {
                                    let status = step.outcome.as_ref().map(|outcome| {
                                        AuditStepOutcome::job_run_state(Some(outcome))
                                    });
                                    current_step = Some((step.step_id, status, "audit"));
                                }
                                Ok(None) => {}
                                Err(error) => {
                                    tracing::warn!(
                                        run_id = %run.run_id,
                                        %error,
                                        "run_stuck omitted audit step fallback after read error",
                                    );
                                }
                            }
                        }
                        owner_liveness = run::run_owner_liveness(run);
                        let cause = if (run.pid.is_some() || run.state == JobRunState::Running)
                            && owner_liveness == RunOwnerLiveness::Stopped
                        {
                            "dead_owner"
                        } else if let Some(stalled) = self.memory_stalled_since(&run.run_id)? {
                            since = stalled;
                            MEMORY_PRESSURE_CAUSE
                        } else {
                            let (deadline, last_progress) = self.run_stuck_bounds(run, &steps);
                            declared_deadline = deadline;
                            last_progress_at = Some(last_progress);
                            match deadline {
                                // Inside its declared window a run is
                                // stuck only when progress has stalled
                                // for the bound; past the deadline the
                                // same bound is the grace before it is
                                // reported (dead owner above still wins).
                                Some(deadline)
                                    if self.now < deadline + bound
                                        && self.now - last_progress < bound =>
                                {
                                    continue;
                                }
                                Some(_) => "wall_clock_bound",
                                None if self.now - since >= bound => "wall_clock_bound",
                                None => continue,
                            }
                        };
                        (since, Some(cause))
                    }
                    _ => continue,
                };
                // `claimed_leaf` is "this run was a claimed leaf", including
                // after the claim settled. `held` is a live claim only.
                // Severity and `held_claim` follow the live claim: a settled
                // claim (`failed`, `landed`, `revoked`) must not read as one
                // that still needs recovery. Resume advice stays on
                // `claimed_leaf`; settlement and recovery are unchanged.
                let (claimed_leaf, held) = self.run_claim_state(run)?;
                let high = held;
                let superseded = kind == AttentionKind::RunFailed
                    && self.superseded_watcher(run, task_id.as_deref())?;
                let mut next = self.run_next(
                    run,
                    kind == AttentionKind::RunFailed
                        && !superseded
                        && self.run_resume_advice(run, claimed_leaf)?,
                );
                if superseded {
                    let id = task_id.as_deref().unwrap_or_default();
                    next = AttentionNext {
                        summary: "Inspect the current task".into(),
                        tool: Some("orbit.task.show".into()),
                        input: Some(json!({"id": id, "workspace": self.workspace.id})),
                        command: format!(
                            "orbit --workspace '{}' task show {}",
                            self.workspace.id, id
                        ),
                        needs: Vec::new(),
                        also: Vec::new(),
                    };
                }
                if kind == AttentionKind::RunFailed {
                    next.also.push(AttentionNext {
                        summary: "Read the run logs".into(),
                        tool: None,
                        input: None,
                        command: format!(
                            "orbit --workspace '{}' run logs {}",
                            self.workspace.id, run.run_id
                        ),
                        needs: vec![],
                        also: vec![],
                    });
                } else {
                    next.also.push(AttentionNext {
                        summary: "Cancel the run after inspection".into(),
                        tool: Some("orbit.pipeline.cancel".into()),
                        input: Some(json!({
                            "run_id": run.run_id,
                            "confirm": true,
                            "workspace": self.workspace.id,
                        })),
                        command: format!(
                            "orbit --workspace '{}' run cancel {}",
                            self.workspace.id, run.run_id
                        ),
                        needs: vec![],
                        also: vec![],
                    });
                }
                let mut refs = json!({"run_id": run.run_id});
                if let Some(id) = task_id {
                    refs["task_id"] = json!(id);
                }
                let recorded = if kind == AttentionKind::RunFailed {
                    self.runtime
                        .stored()
                        .stores()
                        .jobs()
                        .get_job_run(&run.run_id)?
                } else {
                    None
                };
                let failure = recorded.as_ref().and_then(|run| {
                    run.steps
                        .iter()
                        .rev()
                        .find_map(|step| step.error_message.as_deref())
                });
                let reason = failure.map(str::to_owned).unwrap_or_else(|| match cause {
                    Some("dead_owner") => "Recorded run owner process is gone".into(),
                    Some(MEMORY_PRESSURE_CAUSE) => {
                        self.memory_stall_reason(&run.run_id, self.host, since)
                    }
                    Some(_) => "Run exceeds the configured wall-clock bound".into(),
                    None => format!("Run ended {}", run.state),
                });
                let mut detail = json!({"job_id": run.job_id, "state": run.state, "cause": cause, "held_claim": held});
                if kind == AttentionKind::RunFailed {
                    detail["claimed_leaf"] = json!(claimed_leaf);
                    // The run's own step code first. A run that only passes
                    // its child's failure on takes the sentence the run page
                    // names as its root cause; the child walk runs only then.
                    detail["error_sentence"] = json!(recorded.as_ref().and_then(|failed| {
                        run_stop_sentence(failed)
                            .or_else(|| failure_root_sentence(self.run_rt, failed))
                    }));
                    if superseded {
                        detail["superseded"] = json!(true);
                    }
                }
                if kind == AttentionKind::RunStuck {
                    detail["owner_liveness"] = json!(match owner_liveness {
                        RunOwnerLiveness::Alive => "alive",
                        RunOwnerLiveness::Stopped => "stopped",
                        RunOwnerLiveness::Unknown => "unknown",
                    });
                    let (step_id, step_status, step_source) = match current_step.as_ref() {
                        Some((id, status, source)) => (Some(id), *status, *source),
                        None => (None, None, "none"),
                    };
                    detail["current_step_source"] = json!(step_source);
                    detail["current_step_id"] = json!(step_id);
                    detail["current_step_status"] = json!(step_status);
                }
                if let Some(deadline) = declared_deadline {
                    detail["declared_deadline"] =
                        json!(deadline.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
                }
                if let Some(progress) = last_progress_at {
                    detail["last_progress_at"] =
                        json!(progress.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
                }
                let item = self.item(kind, refs, since, &reason, detail, next);
                let state = if let Some(cause) = cause {
                    json!({
                        "run_id": run.run_id,
                        "cause": cause,
                        "owner_liveness": item.detail["owner_liveness"],
                        "current_step_id": item.detail["current_step_id"],
                        "current_step_status": item.detail["current_step_status"],
                        "current_step_source": item.detail["current_step_source"],
                    })
                } else {
                    json!({"run_id": run.run_id, "state": run.state})
                };
                items.push(self.finish(item, state, high));
            }
        }
        Ok(items)
    }

    fn claim_items(&self) -> Result<Vec<AttentionItem>, OrbitError> {
        let mut items = Vec::new();
        for inspection in &self.claims {
            let claim = &inspection.claim;
            if !claim.phase.is_unsettled() {
                continue;
            }
            let mut diagnostics = BTreeSet::new();
            let expiry = parse_claim_time(&claim.reservation_expires_at)?;
            if expiry <= self.now {
                diagnostics.insert("reservation_expired");
            }
            if let Some(bound) = &inspection.bound_run {
                // Remote absence is not local absence. Never judge another
                // host's PID or missing run from the owner's local store.
                if bound.machine_id == self.host.machine_id {
                    match self
                        .runtime
                        .stored()
                        .stores()
                        .jobs()
                        .get_job_run(&bound.run_id)?
                    {
                        None => {
                            diagnostics.insert("bound_run_absent");
                        }
                        Some(run) if run.state.is_terminal() => {
                            diagnostics.insert("bound_run_terminal");
                        }
                        _ => {}
                    }
                }
            }
            if inspection.unresolved_merge_intent.is_some() {
                diagnostics.insert("unresolved_merge_intent");
            }
            if inspection.landing_invalidated {
                diagnostics.insert("landing_invalidated");
            }
            if diagnostics.is_empty() {
                continue;
            }
            if claim.phase == ExecutionClaimPhase::HandedOff
                && is_quiet_handed_off_diagnostics(&diagnostics)
                && self.handed_off_hold_explains_wait(&claim.task_id)
            {
                continue;
            }
            let claims_input = json!({
                "workspace": self.workspace.id,
                "task_id": claim.task_id,
                "state": "active",
            });
            let recover = AttentionNext {
                // Operator-only, except for a resident cycle holding
                // `recover` once the reservation expired with no live run.
                summary: "Recover the possibly stale claim after inspection (needs an operator, \
                          or a resident cycle with `recover` once the reservation expired and \
                          the claiming host reports no live run)"
                    .into(),
                tool: Some("orbit.task.recover".into()),
                input: Some(
                    json!({"action": "recover_claim", "claim_id": claim.claim_id, "workspace": self.workspace.id}),
                ),
                command: format!(
                    "orbit --workspace '{}' task recover-claim {} --reason '<reason>' --request '<request_key>' --phase '<expected_phase>' --status '<status>'",
                    self.workspace.id, claim.claim_id
                ),
                needs: vec![
                    "reason".into(),
                    "request_key".into(),
                    "expected_phase".into(),
                    "status".into(),
                ],
                also: self
                    .claim_inspection
                    .map(|access| AttentionNext {
                        summary: "Inspect current claims and their observed phases".into(),
                        tool: Some("orbit.drain.claims".into()),
                        input: Some(claims_input.clone()),
                        command: format!(
                            "{} --workspace '{}' tool run orbit.drain.claims --input '{}'",
                            access.command_prefix(),
                            self.workspace.id,
                            claims_input
                        ),
                        needs: vec![],
                        also: vec![],
                    })
                    .into_iter()
                    .collect(),
            };
            // A reservation can run out under a run that is still working, and
            // recovering the claim would discard that work.
            let live_run = if diagnostics.contains("reservation_expired") {
                self.live_bound_run(inspection)?
            } else {
                None
            };
            let next = match &live_run {
                Some(run) => {
                    let mut inspect = self.inspect_run_next(run);
                    inspect.also.extend(recover.also);
                    inspect
                }
                None => recover,
            };
            let mut refs = json!({"claim_id": claim.claim_id, "task_id": claim.task_id});
            if let Some(bound) = &inspection.bound_run {
                refs["run_id"] = json!(bound.run_id);
            }
            let reason = format!(
                "Claim possibly stale: {}",
                diagnostics.iter().copied().collect::<Vec<_>>().join(", ")
            );
            let reason = if live_run.is_some() {
                format!("{reason}; its run is still alive")
            } else {
                reason
            };
            let mut detail = json!({
                "phase": claim.phase,
                "diagnostics": diagnostics,
                "reservation_expires_at": claim.reservation_expires_at,
            });
            let mut state = json!({
                "claim_id": claim.claim_id,
                "phase": claim.phase,
                "diagnostics": diagnostics,
            });
            if live_run.is_some() {
                detail["run_alive"] = json!(true);
                state["run_alive"] = json!(true);
            }
            let item = self.item(
                AttentionKind::ClaimStale,
                refs,
                parse_claim_time(&inspection.updated_at)?,
                &reason,
                detail,
                next,
            );
            items.push(self.finish(item, state, true));
        }
        Ok(items)
    }

    /// True when a `handed_off` claim's task is in `review` and a current
    /// review hold (`completion_hold`, `delivery_hold` or
    /// `unmet_criteria_held`) already explains the wait via `review_waiting`.
    /// Read errors keep `claim_stale` visible rather than hiding a stuck claim.
    fn handed_off_hold_explains_wait(&self, task_id: &str) -> bool {
        if !self
            .tasks
            .get(task_id)
            .is_some_and(|task| task.status == TaskStatus::Review)
        {
            return false;
        }
        let row = match task::observe_listed_task_row(self.runtime.stored(), task_id) {
            Ok(Some(row)) => row,
            Ok(None) => return false,
            Err(error) => {
                tracing::warn!(
                    task_id,
                    %error,
                    "claim_stale kept visible: task history unreadable while checking review hold",
                );
                return false;
            }
        };
        if row.task.status != TaskStatus::Review {
            return false;
        }
        match run::current_review_hold(self.runtime.stored(), &row.task, &row.history) {
            Ok(Some(_)) => return true,
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(
                    task_id,
                    %error,
                    "claim_stale kept visible: review hold unreadable",
                );
                return false;
            }
        }
        match UnmetCriteriaReport::current_hold(&row.history) {
            Ok(Some(_)) => true,
            Ok(None) => false,
            Err(error) => {
                tracing::warn!(
                    task_id,
                    %error,
                    "claim_stale kept visible: unmet-criteria hold unreadable",
                );
                false
            }
        }
    }
}

fn is_quiet_handed_off_diagnostics(diagnostics: &BTreeSet<&str>) -> bool {
    diagnostics.iter().all(|diagnostic| {
        matches!(
            *diagnostic,
            "reservation_expired" | "bound_run_terminal" | "bound_run_absent"
        )
    })
}

fn parse_claim_time(time: &str) -> Result<DateTime<Utc>, OrbitError> {
    DateTime::parse_from_rfc3339(time)
        .map(|time| time.with_timezone(&Utc))
        .map_err(|error| OrbitError::Store(format!("invalid claim timestamp: {error}")))
}

pub(super) fn read_runtime_attention(
    context: &AttentionSourceContext<'_>,
    reads_runtime: bool,
    claim_inspection: Option<ClaimInspectionAccess>,
    candidates: &mut AttentionCandidates,
    open_tasks: &SharedOpenTasks,
) {
    let runtime = context.runtime;
    let workspace = context.workspace;
    let host = context.host;
    let filter = context.filter;
    let now = context.now;
    let owner = runtime.stored().task().reads_visible();
    // Only the owner can inspect claims, and the aggregator's candidate read
    // asks the owner, so a replica stays silent about them there.
    let owner_answers = filter.candidate_read && !owner;
    let kinds = RUNTIME_KINDS
        .into_iter()
        .filter(|kind| filter.selected(*kind))
        .filter(|kind| !(owner_answers && *kind == AttentionKind::ClaimStale))
        .collect::<Vec<_>>();
    if kinds.is_empty() {
        return;
    }
    if !reads_runtime {
        candidates.degraded.extend(kinds.into_iter().map(|kind| {
            workspace_degraded(
                workspace,
                kind.as_str(),
                "capability",
                "This runtime source requires the Operator capability",
            )
        }));
        return;
    }
    let started = Instant::now();
    let sources = (|| {
        let tasks = if owner {
            open_tasks
                .get(runtime.stored())?
                .iter()
                .map(|task| (task.id.clone(), task.clone()))
                .collect()
        } else {
            BTreeMap::new()
        };
        let claims = if owner {
            task::inspect_execution_claims(runtime.stored())?
        } else {
            Vec::new()
        };
        Ok::<_, OrbitError>(RuntimeAttention {
            runtime: runtime.host(),
            run_rt: runtime,
            workspace,
            host,
            now,
            tasks,
            terminal_tasks: BTreeSet::new(),
            claims,
            claim_inspection,
        })
    })();
    let mut sources = match sources {
        Ok(sources) => sources,
        Err(error) => {
            candidates.degraded.extend(kinds.into_iter().map(|kind| {
                workspace_degraded(
                    workspace,
                    kind.as_str(),
                    "source_unavailable",
                    error.to_string(),
                )
            }));
            return;
        }
    };
    let run_read = Instant::now();
    let runs = if kinds.iter().any(|kind| *kind != AttentionKind::ClaimStale) {
        // Raw rows, not list_job_runs: observation must not mark an orphan interrupted.
        (|| {
            let mut runs = if filter.selected(AttentionKind::RunFailed) {
                runtime
                    .stored()
                    .stores()
                    .jobs()
                    .list_job_runs_filtered(&JobRunQuery {
                        recency_since: Some(
                            now - Duration::hours(i64::from(super::ATTENTION_RUN_WINDOW_HOURS)),
                        ),
                        include_steps: false,
                        ..Default::default()
                    })?
            } else {
                Vec::new()
            };
            // Active rows are not bounded by the failed-run window.
            if filter.selected(AttentionKind::RunStuck) {
                let seen = runs
                    .iter()
                    .map(|run| run.run_id.clone())
                    .collect::<BTreeSet<_>>();
                runs.extend(
                    runtime
                        .stored()
                        .stores()
                        .jobs()
                        .list_job_runs_filtered(&JobRunQuery {
                            active_only: true,
                            include_steps: false,
                            ..Default::default()
                        })?
                        .into_iter()
                        .filter(|run| !seen.contains(&run.run_id)),
                );
            }
            Ok::<_, OrbitError>(runs)
        })()
    } else {
        Ok(Vec::new())
    };
    let run_read_cost = run_read.elapsed();
    let common_cost = started.elapsed() - run_read_cost;
    let mut runs = runs;
    if let Ok(runs) = &mut runs {
        runs.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| a.run_id.cmp(&b.run_id))
        });
        runs.retain(|run| {
            run.executed_on
                .as_ref()
                .is_none_or(|origin| origin.machine_id == host.machine_id)
        });
    }
    // The shared slice holds only open tasks; a run naming a settled task
    // needs its terminal status from the registry projection (no envelope
    // read) so `run_failed` suppression keeps its former meaning.
    if owner && let Ok(runs) = &runs {
        let missing = runs
            .iter()
            .flat_map(|run| {
                let mut ids = Vec::new();
                if let Some(input) = &run.input {
                    if let Some(id) = input["task_id"].as_str() {
                        ids.push(id.to_owned());
                    }
                    if let Some(list) = input["task_ids"].as_array() {
                        ids.extend(list.iter().filter_map(Value::as_str).map(str::to_owned));
                    }
                }
                ids
            })
            .filter(|id| !sources.tasks.contains_key(id))
            .collect::<BTreeSet<_>>();
        if !missing.is_empty()
            && let Ok(index) = task::task_status_index_for(runtime.stored(), &missing)
        {
            sources.terminal_tasks = index
                .into_iter()
                .filter(|(_, status)| status.is_terminal())
                .map(|(id, _)| id)
                .collect();
        }
    }
    let folded = candidates
        .items
        .iter()
        .filter(|item| item.kind == AttentionKind::Blocked)
        .filter_map(|item| item.refs["run_id"].as_str().map(str::to_owned))
        .collect();
    for kind in kinds {
        let started = Instant::now();
        let result = if kind == AttentionKind::ClaimStale {
            if owner {
                sources.claim_items()
            } else {
                Err(OrbitError::Execution(
                    "Claim inspection is authoritative only on the workspace owner".into(),
                ))
            }
        } else {
            match &runs {
                Ok(runs) => sources.run_items(kind, runs, &folded).map(|mut items| {
                    if kind == AttentionKind::RunStuck {
                        items.extend(sources.remote_memory_stalls(&folded));
                    }
                    items
                }),
                Err(error) => Err(OrbitError::Store(error.to_string())),
            }
        };
        let elapsed = common_cost
            + started.elapsed()
            + if kind == AttentionKind::ClaimStale {
                std::time::Duration::ZERO
            } else {
                run_read_cost
            };
        candidates
            .timings
            .insert(kind.as_str().into(), elapsed.as_micros());
        if elapsed.as_secs() >= super::ATTENTION_SOURCE_TIMEOUT_SECONDS {
            candidates.degraded.push(workspace_degraded(
                workspace,
                kind.as_str(),
                "source_timeout",
                "Runtime source read budget exhausted",
            ));
        } else {
            match result {
                Ok(items) => {
                    // A replica has no read of the owner's task status:
                    // `task_status_index_for` is empty here, and the local
                    // task copy is not authoritative, so a terminal owner
                    // task cannot suppress the item. The run itself is
                    // authoritative on this host, so the item stays and the
                    // kind says the terminal check could not be applied.
                    // Candidate reads included: federated attention is the
                    // view that was listing these as unqualified failures.
                    if !owner
                        && kind == AttentionKind::RunFailed
                        && items.iter().any(|item| item.refs["task_id"].is_string())
                    {
                        candidates.degraded.push(workspace_degraded(
                            workspace,
                            kind.as_str(),
                            "source_unavailable",
                            "Task records on a replica are not authoritative; read the workspace owner",
                        ));
                    }
                    candidates.items.extend(items);
                }
                Err(error) => candidates.degraded.push(workspace_degraded(
                    workspace,
                    kind.as_str(),
                    "source_unavailable",
                    error.to_string(),
                )),
            }
        }
    }
}
