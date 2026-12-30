use orbit_common::{ClaimRefusalKind, OrbitError};
use orbit_store::contract::JobRunQuery;
use orbit_types::record::OrbitEvent;
use orbit_types::task::{Task, TaskDecision, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::activity_job::run_input_declares_trusted_host;
use orbit_types::workflow::{
    DeliveryRefusal, JobRun, JobRunState, JobV2, PipelineState, RunCompletion, is_operator_stopped,
    is_task_blocked_by_agent, run_completion, task_blocked_by_agent_kind,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

use super::binding::{
    blocking_run_id, checkpoint_ownership_id, foreign_binding_message, requeuing_run_id,
    resume_binding_task_ids, review_checkpoints, task_ids_from_input,
};
use super::completion_repair::{grant_completion_repair, rewind_to_completion};
use super::quota_scope::{quota_delivery_task_ids, read_resume_state};
use crate::app::run::auto_fix_stopped;
use crate::app::run::get_job_run_backend;
use crate::app::run::handed_back_hold;
use crate::app::run::held_refusal;
use crate::app::run::load_v2_job_asset_by_name;
use crate::app::run::read_run_definition_snapshot;
use crate::app::run::read_run_state;
use crate::app::run::show_job_run;
use crate::app::run::show_job_run_observed;
use crate::app::run::unrepaired_check_repair;
use crate::app::run::{RunOwnerLiveness, run_owner_liveness};
use crate::app::task;
use crate::app::task::TaskRecords;
use crate::app::task::{RunResumableCheck, SYSTEM_ACTOR_LABEL, TaskRecordUpdateParams};
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::run::task_coupling::resumed_task_run_id;

/// Maximum `retry_source_run_id` hops walked upward from the resume source.
/// A lineage this deep is pathological; the bound keeps a corrupted cycle from
/// turning resume planning into an unbounded scan.
pub(super) const RESUME_LINEAGE_MAX_HOPS: usize = 64;

/// How many of the job's most recent runs are scanned for lineage descendants.
pub(super) const RESUME_LINEAGE_SCAN_LIMIT: usize = 500;

pub(crate) struct ResumePlan {
    pub(crate) source: JobRun,
    pub(crate) input: Value,
    pub(crate) attempt: u32,
    /// Source checkpoints to seed the resumed run with, when the source has at
    /// least one successful top-level step. `None` degrades to a full replay.
    pub(crate) resume_state: Option<PipelineState>,
    /// The source run, its retry ancestors, and their descendants.
    pub(crate) lineage: BTreeSet<String>,
    /// Ancestors only: a superseding descendant cannot donate review authority.
    pub(super) ancestors: BTreeSet<String>,
    /// Successful host promotion checkpoints in the reused prefix.
    pub(super) review_checkpoints: BTreeMap<String, Value>,
    /// The batch id the reused checkpoints will keep handing to delivery steps.
    /// `None` when nothing is reused (`worktree_setup` re-runs and re-claims).
    pub(crate) checkpoint_batch_id: Option<String>,
    /// Delivery targets recorded by holds in the reused checkpoint ancestry.
    pub(super) quota_delivery_task_ids: BTreeSet<String>,
    /// Audit required before an automatically recovered merge can run.
    pub(crate) merge_quota_recovery: Option<super::submit::MergeQuotaRecovery>,
    /// Definition pinned beside the source run. `None` for a catalog-backed
    /// source, which keeps resolving `source.job_id` at admission.
    pub(crate) pinned_definition: Option<PinnedRunDefinition>,
    /// An out-of-run auto-fix: the resume reruns the source's last completion
    /// round with repair authority, and readmits a task its lineage shelved
    /// in `backlog` as well as one it blocked.
    pub(super) completion_repair: bool,
}

impl ResumePlan {
    /// Refuse a resume whose reused checkpoints name a worktree that no
    /// longer exists. Checkpoint reuse skips `worktree_setup`, so every step
    /// the resume reruns would start in that missing directory and fail,
    /// after the task was already readmitted for it. Checked before the run
    /// is inserted, so a refusal changes neither the task nor the lineage.
    pub(crate) fn refuse_missing_reused_worktree(&self) -> Result<(), OrbitError> {
        let Some(path) = self
            .resume_state
            .as_ref()
            .and_then(|state| state.pipeline.get("worktree"))
            .and_then(|worktree| worktree.get("workspace_path"))
            .and_then(Value::as_str)
        else {
            return Ok(());
        };
        if std::path::Path::new(path).is_dir() {
            return Ok(());
        }
        Err(OrbitError::JobValidation(format!(
            "job run '{}' cannot be resumed: the worktree its checkpoints reuse ({path}) no \
             longer exists, so the steps it would rerun cannot start. Nothing was changed. A \
             blocked task whose run published a pull request is requeued instead (`orbit task \
             requeue`), and its next run sets up a fresh worktree on the published branch",
            self.source.run_id
        )))
    }

    /// Refuse a resume when a task in a status delivery steps refuse
    /// (`blocked`, or `backlog` on a completion repair) cannot be readmitted
    /// right now — for example because its footprint overlaps another live
    /// execution claim. Checked before the run is inserted so nothing is
    /// written and no recovery agent starts. Tasks already in a status
    /// delivery steps accept are left to [`reconcile_resume_task_ownership`].
    pub(crate) fn refuse_blocked_task_readmission(&self, rt: &Stored) -> Result<(), OrbitError> {
        if self
            .input
            .get(orbit_types::workflow::SOURCE_REPAIR_KEY)
            .is_some()
        {
            return Ok(());
        }
        let scoped = self.scoped_task_ids();
        let mut visited = BTreeSet::new();
        for lineage_run_id in &self.lineage {
            if lineage_run_id != &self.source.run_id
                && get_job_run_backend(rt, lineage_run_id)?
                    .is_some_and(|run| !run.state.is_terminal())
            {
                continue;
            }
            for task in task::list_run_tasks(rt, lineage_run_id)? {
                if !visited.insert(task.id.clone())
                    || scoped
                        .as_ref()
                        .is_some_and(|task_ids| !task_ids.contains(&task.id))
                    || task.status.accepts_delivery_handoff()
                {
                    continue;
                }
                let history = task::get_task_history(rt, &task.id)?;
                let Some(target) =
                    reclaim_target_for_task(self, &task, &history, lineage_run_id, None)
                else {
                    continue;
                };
                if let Err(error) = preflight_readmission(rt, &task.id, &target) {
                    return Err(unreconcilable_readmission_error(
                        &self.source.run_id,
                        &task.id,
                        task.status,
                        &error,
                        true,
                    ));
                }
            }
        }
        Ok(())
    }

    /// Tasks this resume scopes readmission and ownership checks to: the run
    /// input's own `task_ids`, extended with any recorded `pr_open` GraphQL
    /// quota-hold `delivery_task_ids` when the input names tasks. `None` means
    /// the input named no task list, so all lineage-owned tasks are in scope.
    fn scoped_task_ids(&self) -> Option<BTreeSet<String>> {
        let mut scoped = task_ids_from_input(&self.input);
        if let Some(scoped) = scoped.as_mut() {
            scoped.extend(self.quota_delivery_task_ids.iter().cloned());
        }
        scoped
    }
}

/// Exact job definition a snapshot-backed run must keep across resumes.
#[derive(Clone)]
pub(crate) struct PinnedRunDefinition {
    pub(crate) spec: JobV2,
    pub(crate) yaml: String,
}

/// Whether resume planning is admitting a real resume (which may reconcile
/// stale runs and replay pending coordination commits) or checking
/// resumability without side effects.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ResumePlanMode {
    /// Real submission path: reconciles stale runs and settles pending claims.
    Admit,
    /// Strict no-mutation read on an already-stopped run.
    Observe,
    /// Strict no-mutation read from `final_recovery` while the run itself may
    /// still be `Running` just before finalization marks it `Failed`.
    ObserveFinalRecovery,
}

impl ResumePlanMode {
    fn is_observational(self) -> bool {
        !matches!(self, Self::Admit)
    }
}

struct ReclaimTarget {
    restored: Option<TaskStatus>,
    blocking_run: Option<String>,
    reused_promotion: bool,
    restamp: Option<String>,
    owner: String,
}

/// Resolve the source run, its checkpoints, and its retry lineage.
///
/// Shared by production detached submission and the in-process test
/// fixtures, so admission and checkpoint rules stay aligned.
pub(crate) fn plan_job_run_resume(rt: &Run, source_run_id: &str) -> Result<ResumePlan, OrbitError> {
    plan_resume(rt, source_run_id, None, ResumePlanMode::Admit)
}

/// Check without side effects whether `orbit job resume <source_run_id>` would
/// be admitted right now: reads stored run/claim/task records without
/// reconciling stale runs or replaying pending coordination commits, checks
/// active lineage runs and reused worktree presence.
pub(crate) fn observe_job_run_resumable(rt: &Run, source_run_id: &str) -> RunResumableCheck {
    observe_resumable_with_mode(rt, source_run_id, ResumePlanMode::Observe)
}

/// [`observe_job_run_resumable`] for `final_recovery`, which runs before the
/// failing run's finalization flips its state from `Running` to `Failed`.
pub(crate) fn observe_job_run_resumable_for_final_recovery(
    rt: &Run,
    source_run_id: &str,
) -> RunResumableCheck {
    observe_resumable_with_mode(rt, source_run_id, ResumePlanMode::ObserveFinalRecovery)
}

fn observe_resumable_with_mode(
    rt: &Run,
    source_run_id: &str,
    mode: ResumePlanMode,
) -> RunResumableCheck {
    match plan_resume(rt, source_run_id, None, mode)
        .and_then(|plan| plan.refuse_missing_reused_worktree())
    {
        Ok(()) => RunResumableCheck::Resumable,
        Err(OrbitError::JobValidation(reason)) => RunResumableCheck::NotResumable(reason),
        Err(error @ OrbitError::NotFound { .. }) => {
            RunResumableCheck::NotResumable(error.to_string())
        }
        Err(error) => RunResumableCheck::Unavailable(error.to_string()),
    }
}

/// [`observe_job_run_resumable`] for integration tests: `Err` carries the
/// verdict's reason.
#[cfg(feature = "test-support")]
pub fn observe_job_run_resumable_for_test(rt: &Run, source_run_id: &str) -> Result<(), String> {
    match observe_job_run_resumable(rt, source_run_id) {
        RunResumableCheck::Resumable => Ok(()),
        RunResumableCheck::NotResumable(reason) | RunResumableCheck::Unavailable(reason) => {
            Err(reason)
        }
    }
}

/// Plan an out-of-run auto-fix of the pull request `source_run_id`
/// opened: the ordinary resume, rewound to rerun the last completion
/// round the source reached and everything after it, with `auto_fix`
/// granted, the footprint deferred
/// to the first editing agent, and `repair` recorded on the run input.
/// The run's own `completion` grant is unchanged, so a run that never
/// held `--complete` still never merges.
pub(crate) fn plan_completion_repair_resume(
    rt: &Run,
    source_run_id: &str,
    repair: &Value,
) -> Result<ResumePlan, OrbitError> {
    plan_resume(rt, source_run_id, Some(repair), ResumePlanMode::Admit)
}

fn plan_resume(
    rt: &Run,
    source_run_id: &str,
    repair: Option<&Value>,
    mode: ResumePlanMode,
) -> Result<ResumePlan, OrbitError> {
    // Refuse before show_job_run can reconcile local liveness. Settled claims
    // retain immutable bindings, so even a revoked attempt cannot resume.
    let recorded = get_job_run_backend(rt.stored(), source_run_id)?;
    if rt
        .stored()
        .stores()
        .jobs()
        .local_pull_for_run(source_run_id)?
        .is_some()
    {
        return Err(OrbitError::JobValidation(
            "claimed execution cannot use generic resume; deliberately recover and admit a new attempt"
                .into(),
        ));
    }
    // [ORB-12575] Read the claims as an ordinary participant, not through
    // the doctor's non-repairing inspection. A worker killed mid-commit
    // leaves its task's commit lease behind, and resume is the
    // command the operator reaches for next; it must replay that journal
    // like every other runtime read does, not refuse until something
    // unrelated happens to. Observational checks stay strictly non-repairing.
    let claims = if mode.is_observational() {
        task::inspect_live_execution_claims(rt.stored())
    } else {
        task::resolve_execution_claims(rt.stored())
    }
    .map_err(|error| {
        let partition = rt
            .base()
            .workspace_id()
            .unwrap_or_else(|_| "<unresolved>".to_string());
        OrbitError::Store(format!(
            "task partition '{partition}' could not settle its execution claims before \
                 resuming '{source_run_id}': {error}. An interrupted coordination commit stays \
                 pending until its journal replays; inspect the partition with `orbit doctor`, \
                 repair it, then retry `orbit job resume {source_run_id}`"
        ))
    })?;
    if claims.iter().any(|claim| {
        claim.bound_run.as_ref().is_some_and(|run| {
            run.run_id == source_run_id
                && recorded
                    .as_ref()
                    .and_then(|r| r.executed_on.as_ref())
                    .is_none_or(|origin| origin.machine_id == run.machine_id)
        })
    }) {
        return Err(OrbitError::JobValidation(
            "claimed execution cannot use generic resume; deliberately recover and admit a new attempt"
                .into(),
        ));
    }
    // `show_job_run` reconciles a stale Running owner first, so a run
    // orphaned by SIGKILL flips to Interrupted before the state guard.
    // Observational checks read stored state without mutating it.
    let mut source = if mode.is_observational() {
        show_job_run_observed(rt.stored(), source_run_id)?
    } else {
        show_job_run(rt, source_run_id)?
    };
    let in_final_recovery =
        mode == ResumePlanMode::ObserveFinalRecovery && source.state == JobRunState::Running;
    if in_final_recovery {
        source.state = JobRunState::Failed;
    }
    if source.input.as_ref().is_some_and(|input| {
        input
            .get(orbit_types::workflow::SOURCE_REPAIR_KEY)
            .is_some()
    }) {
        return Err(OrbitError::JobValidation(
            "operator source-repair authority covers one attempt only; inspect and submit a new explicit recovery request"
                .into(),
        ));
    }
    // [ORB-11354] A resume reuses the source run's persisted input, which
    // for a trusted-host invocation would carry its admission forward into
    // a run nobody authorized now. The mode is per-invocation on purpose,
    // so resume refuses rather than re-admitting; submitting again is the
    // operator's explicit re-authorization.
    if source
        .input
        .as_ref()
        .is_some_and(orbit_types::workflow::run_input_declares_review_reconciliation)
    {
        return Err(OrbitError::JobValidation(format!(
            "job run '{source_run_id}' was an operator-admitted review reconciliation and \
                 cannot be resumed; its admission covered that attempt only. Submit its request \
                 key again with `orbit task reconcile-review submit` to admit another attempt"
        )));
    }
    if source
        .input
        .as_ref()
        .is_some_and(run_input_declares_trusted_host)
    {
        return Err(OrbitError::JobValidation(format!(
            "job run '{source_run_id}' was an operator-admitted trusted host invocation and \
                 cannot be resumed; its admission covered that invocation only. Use \
                 a task workflow instead"
        )));
    }
    // [ORB-14617] A run held because the forge refused its push resumes
    // from its checkpoints, and [ORB-19430] so does one held because
    // completion could not read the forge. Every other hold names its own
    // resumption (an evidence hold queues a fresh review on receipt).
    let forge_held = source.state == JobRunState::Held
        && (held_refusal(&source) == Some(DeliveryRefusal::ForgeObservationUnavailable)
            || read_resume_state(rt.stored(), &source.run_id)?
                .is_some_and(|state| state.pull_drain.forge_hold.is_some()));
    // Completion can safely re-observe the PR after a failed-job log
    // became unreadable. The typed refusal also covers throttled reads;
    // a fresh completion still enforces its head and evidence checks.
    // Finalization records the refusal on a Job diagnostic, whose target
    // is the job id rather than the completion activity or step id.
    let check_evidence_held =
        held_refusal(&source) == Some(DeliveryRefusal::CheckEvidenceInconclusive);
    let merge_quota_held = held_refusal(&source) == Some(DeliveryRefusal::MergeQuotaUnsent);
    // What else may have stopped the delivery during the wait, the merge step
    // a resume goes back to does not ask. A person finishes it instead.
    if stopped_at_task_hold(&source) {
        return Err(task_hold_resume_refusal(source_run_id, source_run_id));
    }
    // A moving-base yield is resumable through the same certified
    // checkpoints; recovery attempts are scoped to the new run.
    let base_chase_held = held_refusal(&source) == Some(DeliveryRefusal::BaseChaseExhausted);
    // A local review-reset renews the ledger, then this same lineage
    // resumes. Admission still enforces the ledger on every retry; a
    // claimed leaf is already refused above and needs a fresh claim.
    let review_budget_held = held_refusal(&source) == Some(DeliveryRefusal::ReviewBudgetExhausted);
    // [ORB-23003] A delivery that succeeded at review handed its pull
    // request to nobody: no completion step ran, so a red or conflicting
    // PR it left is repaired by rewinding it to that step, exactly as a
    // stopped delivery is. Only the completion-repair route admits it; a
    // generic resume of a succeeded run stays refused.
    let review_handoff = repair.is_some() && source.state == JobRunState::Success;
    // [ORB-23809] A delivery held on a refusal a fresh forge read can
    // clear is handed back to its completion step the same way, through
    // the completion-repair route only.
    let held_handback = repair.is_some() && held_refusal(&source).is_some_and(handed_back_hold);
    let held_handback = held_handback
        || (repair.is_some() && (auto_fix_stopped(&source) || unrepaired_check_repair(&source)));
    // A host-manager stop is held, and the interruption note tells the
    // operator to resume it. The alive-owner guard below covers it too:
    // an observer writes the hold, the same way it writes `interrupted`.
    let operator_stopped = is_operator_stopped(
        source.state,
        source
            .steps
            .last()
            .and_then(|step| step.error_code.as_deref()),
    );
    if !forge_held
        && !check_evidence_held
        && !merge_quota_held
        && !base_chase_held
        && !review_budget_held
        && !review_handoff
        && !held_handback
        && !operator_stopped
        && !matches!(
            source.state,
            JobRunState::Interrupted | JobRunState::Failed | JobRunState::Timeout
        )
    {
        if let Some(refusal) = agent_blocker_resume_refusal(rt.stored(), &source)? {
            return Err(OrbitError::JobValidation(refusal));
        }
        return Err(OrbitError::JobValidation(format!(
            "job run '{}' is {} — resume requires an interrupted, failed, or timed-out run, \
                 one held because the host manager stopped its worker, or one held because the \
                 forge refused its push, could not be read, a merge was held on local quota, \
                 check evidence was inconclusive, \
                 the base chase exhausted, review admission exhausted its budget, an auto-fix \
                 stop's pull request now reports green required checks, or an unrepaired check \
                 repair is handed back for another attempt",
            source_run_id, source.state
        )));
    }

    // [ORB-10597] For `interrupted`, a terminal state is not proof the
    // source stopped working. `interrupted` is the one resumable state
    // written by an *observer* rather than by the run itself — the orphan
    // sweep condemns a run it believes is dead, and attaches no teardown —
    // so a run condemned in error is still executing. Resuming then starts
    // a second execution against the same worktree, the same task claims,
    // and the same delivery tail as the first.
    //
    // Scoped to `interrupted` deliberately. `failed` and `timeout` are
    // rt-reported: the worker writes them and then exits, so its PID is
    // routinely still alive for the moment after (and for the blocking
    // `execute_job` path the recorded owner is the caller's own process,
    // which stays alive by design). Treating those as concurrent execution
    // would refuse the most common resume there is.
    //
    // CLI, dashboard, and workflow tools all reach this planner through
    // `submit_resume_run`, so re-verifying here covers all of them.
    // Fail-safe direction is the opposite of the sweep's: refuse only on a
    // *confirmed*-alive owner, so an unprobeable one (foreign PID
    // namespace, non-Unix) does not make a legitimately dead run
    // unresumable.
    if (source.state == JobRunState::Interrupted || operator_stopped)
        && run_owner_liveness(&source) == RunOwnerLiveness::Alive
    {
        return Err(OrbitError::JobValidation(format!(
            "job run '{}' is {} but its recorded worker process (pid {}) is still alive — \
                 resuming would run alongside it; stop that process or wait for the run to finish",
            source_run_id,
            source.state,
            source
                .pid
                .map(|pid| pid.to_string())
                .unwrap_or_else(|| "-".to_string()),
        )));
    }

    let mut input = source
        .input
        .clone()
        .unwrap_or_else(|| Value::Object(Default::default()));
    // [ORB-20158] An auto-task run's checkpoint is kept even before any
    // step succeeded: it carries the frozen definitions, the admission
    // time and deadline, task bindings and succeeded branches, which a
    // resume must preserve rather than remint or reset.
    let mut resume_state = read_resume_state(rt.stored(), &source.run_id)?.filter(|state| {
        state.auto_task.is_some()
            || state
                .step_states
                .values()
                .any(|step_state| *step_state == JobRunState::Success)
    });
    if merge_quota_held
        && resume_state
            .as_ref()
            .is_none_or(|state| state.pipeline["pr_open"]["pr_number"].as_str().is_none())
    {
        return Err(OrbitError::JobValidation(format!(
            "job run '{source_run_id}' is missing the published pull request checkpoint required to resume its merge quota hold"
        )));
    }
    // [ORB-13559] A direct-YAML run already pinned its definition. Requiring
    // a catalog asset here would refuse a resume after the source file is
    // gone, and a later catalog submission would let a different same-name
    // asset replace that snapshot. Catalog-backed runs still resolve by name.
    let pinned_definition = read_run_definition_snapshot(rt.base(), &source.run_id)?
        .map(|(spec, yaml)| PinnedRunDefinition { spec, yaml });
    let mut definition = match &pinned_definition {
        Some(pinned) => pinned.spec.clone(),
        None => load_v2_job_asset_by_name(rt.host(), &source.job_id)?.1,
    };
    orbit_engine::resolve_job_catalog_refs_for_execution(
        &mut definition,
        &rt.host()
            .v2_activity_catalog()
            .map_err(|error| OrbitError::JobValidation(error.to_string()))?,
    )
    .map_err(orbit_engine::dispatch_error_to_orbit)?;
    if let Some(repair) = repair {
        rewind_to_completion(&definition, resume_state.as_mut())?;
        grant_completion_repair(&mut input, repair);
    }
    // A repair resume reruns completion with auto-fix, which leaves the
    // task in review like a completion run does.
    let reaches_completion =
        repair.is_some() || run_completion(&input) == Some(RunCompletion::Done);
    let review_checkpoints = resume_state
        .as_ref()
        .filter(|state| {
            state.run_id == source.run_id && state.job_id == source.job_id && reaches_completion
        })
        .map(|state| review_checkpoints(&definition, state))
        .unwrap_or_default();
    let (ancestors, lineage) = resume_lineage_run_ids(rt.stored(), &source)?;
    if let Some(held) = lineage_run_stopped_at_task_hold(rt.stored(), &source)? {
        return Err(task_hold_resume_refusal(source_run_id, &held));
    }
    if mode.is_observational() {
        for member in &lineage {
            if in_final_recovery && member == &source.run_id {
                continue;
            }
            if let Some(run) = get_job_run_backend(rt.stored(), member)?
                && !run.state.is_terminal()
            {
                return Err(OrbitError::JobValidation(format!(
                    "job run '{source_run_id}' cannot be resumed while lineage run '{}' is {}",
                    run.run_id, run.state
                )));
            }
        }
    }
    let checkpoint_batch_id = resume_state.as_ref().and_then(checkpoint_ownership_id);
    let quota_delivery_task_ids = match resume_state.as_ref() {
        Some(state) => quota_delivery_task_ids(rt.stored(), &definition, &source, state)?,
        None => BTreeSet::new(),
    };
    let attempt = source.attempt.saturating_add(1);
    // Before the plan exists, so neither submission path can seed
    // checkpoints or start a step for a binding this lineage does not own.
    refuse_foreign_resume_binding(
        rt.stored(),
        &source,
        &input,
        resume_state.as_ref(),
        &lineage,
        &quota_delivery_task_ids,
        mode.is_observational(),
    )?;

    Ok(ResumePlan {
        source,
        input,
        attempt,
        resume_state,
        lineage,
        ancestors,
        review_checkpoints,
        checkpoint_batch_id,
        quota_delivery_task_ids,
        merge_quota_recovery: None,
        pinned_definition,
        completion_repair: repair.is_some(),
    })
}

/// The run ids that make up this resume's retry lineage: the source, every
/// `retry_source_run_id` ancestor, and every run descended from one of
/// them. Descendants matter because a task is commonly re-stamped by a
/// *later* short-lived attempt (F2026-07-121: the task ended up owned by
/// `jrun-…-2343`, a grandchild of the run being resumed).
pub(crate) fn resume_lineage_run_ids(
    rt: &Stored,
    source: &JobRun,
) -> Result<(BTreeSet<String>, BTreeSet<String>), OrbitError> {
    let mut lineage = BTreeSet::from([source.run_id.clone()]);

    let mut cursor = source.retry_source_run_id.clone();
    for _ in 0..RESUME_LINEAGE_MAX_HOPS {
        let Some(run_id) = cursor.take() else { break };
        if !lineage.insert(run_id.clone()) {
            break;
        }
        cursor = get_job_run_backend(rt, &run_id)?.and_then(|run| run.retry_source_run_id);
    }

    let ancestors = lineage.clone();
    let candidates = rt.stores().jobs().list_job_runs_filtered(&JobRunQuery {
        job_id: Some(source.job_id.clone()),
        state: None,
        terminal_only: false,
        created_since: None,
        limit: Some(RESUME_LINEAGE_SCAN_LIMIT),
        ..Default::default()
    })?;
    // Descendants can appear in any order relative to their parents, so
    // grow the set to a fixpoint rather than in a single pass.
    loop {
        let mut grew = false;
        for run in &candidates {
            if run
                .retry_source_run_id
                .as_deref()
                .is_some_and(|parent| lineage.contains(parent))
                && lineage.insert(run.run_id.clone())
            {
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }

    Ok((ancestors, lineage))
}

fn stopped_at_task_hold(run: &JobRun) -> bool {
    held_refusal(run) == Some(DeliveryRefusal::TaskHeld)
}

/// The run of `source`'s retry lineage that stopped at a task's hold: an
/// ancestor, or a run descended from one. Each run of a lineage goes back to
/// the same delivery, so resuming another one would pass that stop by.
///
/// The answer needs the whole lineage. Both walks are therefore exact and
/// unbounded, and a run that is missing or a list of children that may be cut
/// off refuses the resume.
fn lineage_run_stopped_at_task_hold(
    rt: &Stored,
    source: &JobRun,
) -> Result<Option<String>, OrbitError> {
    let incomplete = |missing: String| {
        OrbitError::JobValidation(format!(
            "job run '{}' cannot be resumed: {missing}, so a stop at a task's hold cannot be \
             ruled out for this delivery",
            source.run_id
        ))
    };
    let mut seen = BTreeSet::from([source.run_id.clone()]);
    let mut parent = source.retry_source_run_id.clone();
    while let Some(run_id) = parent.take().filter(|run_id| seen.insert(run_id.clone())) {
        let run = get_job_run_backend(rt, &run_id)?.ok_or_else(|| {
            incomplete(format!("run '{run_id}' of its retry lineage has no record"))
        })?;
        if stopped_at_task_hold(&run) {
            return Ok(Some(run_id));
        }
        parent = run.retry_source_run_id;
    }
    let mut unread: Vec<String> = seen.iter().cloned().collect();
    while let Some(run_id) = unread.pop() {
        let children = rt
            .stores()
            .jobs()
            .job_run_retries(&run_id, RESUME_LINEAGE_SCAN_LIMIT)?;
        if children.len() >= RESUME_LINEAGE_SCAN_LIMIT {
            return Err(incomplete(format!("run '{run_id}' has too many retries")));
        }
        for child in children {
            if stopped_at_task_hold(&child) {
                return Ok(Some(child.run_id));
            }
            if seen.insert(child.run_id.clone()) {
                unread.push(child.run_id);
            }
        }
    }
    Ok(None)
}

/// `held` is the run that stopped at the hold: the source or another run of
/// its lineage.
fn task_hold_resume_refusal(source_run_id: &str, held: &str) -> OrbitError {
    let stop = if held == source_run_id {
        format!("job run '{source_run_id}' stopped at a task's hold and cannot be resumed.")
    } else {
        format!(
            "job run '{source_run_id}' cannot be resumed: run '{held}' of the same delivery \
             stopped at a task's hold."
        )
    };
    OrbitError::JobValidation(format!(
        "{stop} {}",
        DeliveryRefusal::TaskHeld.operator_next_step(source_run_id)
    ))
}

/// [ORB-29000] The refusal for a run an implementer's blocker held. Resume
/// stays fail-closed; the message only says what the operator keeps. The
/// candidate is uncommitted in the run's worktree and no later run reuses
/// it, so the way forward is to save it, attach it and requeue the task.
/// `None` for every other refused run.
fn agent_blocker_resume_refusal(
    rt: &Stored,
    source: &JobRun,
) -> Result<Option<String>, OrbitError> {
    let Some(step) = source.steps.last() else {
        return Ok(None);
    };
    if source.state != JobRunState::Held
        || !is_task_blocked_by_agent(step.error_code.as_deref(), step.error_message.as_deref())
    {
        return Ok(None);
    }
    let state = read_run_state(rt, &source.run_id)?;
    let handoff = state
        .as_ref()
        .and_then(|state| state.failure_activity_checkpoint.as_ref())
        .map(|checkpoint| &checkpoint.output);
    let handoff_text = |key: &str| {
        handoff
            .and_then(|output| output.get(key))
            .and_then(Value::as_str)
    };
    let kind = task_blocked_by_agent_kind(step.error_message.as_deref().unwrap_or_default())
        .unwrap_or("unspecified");
    let task = handoff_text("task_id").unwrap_or("<task-id>");
    let worktree = state
        .as_ref()
        .and_then(|state| state.pipeline.get("worktree"))
        .and_then(|worktree| worktree.get("workspace_path"))
        .and_then(Value::as_str);
    let location = match worktree {
        Some(path) => format!("in worktree {path}"),
        None => format!(
            "in the run's worktree (`orbit run show {} --json` names it)",
            source.run_id
        ),
    };
    let branch = handoff_text("branch")
        .map(|branch| format!(" on branch {branch}"))
        .unwrap_or_default();
    let head = handoff_text("head_sha")
        .map(|head| format!(" at {head}"))
        .unwrap_or_default();
    let path = worktree.unwrap_or("<worktree>");
    let patch = format!(".orbit/tmp/{task}-salvage.patch");
    Ok(Some(format!(
        "job run '{}' is held by an agent's blocker (kind {kind}), which resume does not \
             continue. Its candidate is uncommitted {location}{branch}{head}, and no later run reuses \
             it. To keep it: leave that worktree in place, inspect its changes and stage only the \
             intended paths with `git -C {path} add -A -- <paths>`, then save them with \
             `git -C {path} diff --cached --binary HEAD > <your checkout>/{patch}`, attach the patch \
             with `orbit task artifact put {task} {patch}` and name it in a task comment, then return \
             the task to backlog with `orbit task requeue {task} --discard-candidate --reason '<why it \
             can continue>'` once the run has stopped (requeue is refused while it runs, and a plain \
             requeue refuses while the recorded worktree stays dirty); the next run starts fresh.",
        source.run_id
    )))
}

/// Refuse a resume whose targeted task is bound outside this lineage.
///
/// Checkpoint reuse skips `worktree_setup`, which is the step that would
/// notice another machine's claim and continue its candidate on a new
/// attempt. Reusing the old checkpoints instead renders validation for the
/// old run, and the attach guard then rejects evidence the run does not
/// own. That rejection is unchanged and still final. This check stops the
/// resume before a run is inserted, so no checkpoint, worktree, or
/// validation input is copied. A lineage binding is restamped only by
/// [`reclaim_task_for_resumed_run`].
fn refuse_foreign_resume_binding(
    rt: &Stored,
    source: &JobRun,
    input: &Value,
    resume_state: Option<&PipelineState>,
    lineage: &BTreeSet<String>,
    quota_delivery_task_ids: &BTreeSet<String>,
    observational: bool,
) -> Result<(), OrbitError> {
    let mut refused = Vec::new();
    let mut task_ids = resume_binding_task_ids(input, resume_state);
    task_ids.extend(quota_delivery_task_ids.iter().cloned());
    for task_id in task_ids {
        let task_result = if observational {
            task::observe_task(rt, &task_id)
        } else {
            task::get_task(rt, &task_id)
        };
        let task = match task_result {
            Ok(task) => task,
            Err(OrbitError::NotFound { .. }) => continue,
            Err(error) => return Err(error),
        };
        if resume_binding_is_lineage(rt, &task, lineage)? {
            continue;
        }
        refused.push(foreign_binding_message(
            &task.id,
            &source.run_id,
            task.job_run_id.as_deref(),
            task.job_run_machine.as_ref(),
        ));
    }
    if refused.is_empty() {
        return Ok(());
    }
    Err(OrbitError::JobValidation(refused.join("; ")))
}

/// A lineage resume may keep this binding. An absent machine is a local
/// binding recorded before locations existed. A recorded machine must be
/// the machine that lineage run executed on: run ids are unique only
/// per machine, so the same id on another host is a different run.
fn resume_binding_is_lineage(
    rt: &Stored,
    task: &Task,
    lineage: &BTreeSet<String>,
) -> Result<bool, OrbitError> {
    let Some(run_id) = task.job_run_id.as_deref() else {
        return Ok(task.job_run_machine.is_none());
    };
    if !lineage.contains(run_id) {
        return Ok(false);
    }
    let Some(bound) = &task.job_run_machine else {
        return Ok(true);
    };
    let executed_on = get_job_run_backend(rt, run_id)?.and_then(|run| run.executed_on);
    Ok(executed_on.is_some_and(|origin| origin.machine_id == bound.machine_id))
}

/// Re-admit and re-claim the tasks this resume owns, so the resumed run
/// can reach its delivery tail.
///
/// Scope is deliberately narrow: only tasks currently stamped with a run id
/// from `plan.lineage`, further intersected with the run input's own
/// `task_ids` and recorded quota-hold delivery tasks when input names any,
/// and never a task still owned by a
/// *live* run in that lineage (an earlier resume that is still executing
/// keeps its claim). Per-task write failures are logged and skipped — one
/// task must not strand the rest of the bundle — and the downstream
/// admission/ownership checks still fail closed on anything this pass could
/// not repair.
///
/// Idempotent: a second call against already-reconciled tasks writes
/// nothing and returns an empty list.
pub(crate) fn reconcile_resume_task_ownership(
    rt: &Stored,
    plan: &ResumePlan,
    resumed_run_id: &str,
) -> Result<Vec<String>, OrbitError> {
    let scoped = plan.scoped_task_ids();
    let mut visited = BTreeSet::new();
    let mut reconciled = Vec::new();

    for lineage_run_id in &plan.lineage {
        if lineage_run_id != &plan.source.run_id
            && get_job_run_backend(rt, lineage_run_id)?.is_some_and(|run| !run.state.is_terminal())
        {
            tracing::info!(
                target: "orbit.core.job_run",
                run_id = resumed_run_id,
                owner_run_id = %lineage_run_id,
                "resume leaves tasks claimed by a still-live run in the same lineage alone",
            );
            continue;
        }
        let owned = task::list_run_tasks(rt, lineage_run_id)?;
        for task in owned {
            if !visited.insert(task.id.clone()) {
                continue;
            }
            if scoped
                .as_ref()
                .is_some_and(|task_ids| !task_ids.contains(&task.id))
            {
                continue;
            }
            match reclaim_task_for_resumed_run(rt, &task.id, lineage_run_id, plan, resumed_run_id) {
                Ok(true) => reconciled.push(task.id),
                Ok(false) => {}
                Err(error) => {
                    let current_status = task::get_task(rt, &task.id)
                        .map(|current| current.status)
                        .unwrap_or(task.status);
                    if !current_status.accepts_delivery_handoff() {
                        tracing::warn!(
                            target: "orbit.core.job_run",
                            run_id = resumed_run_id,
                            source_run_id = %plan.source.run_id,
                            task_id = %task.id,
                            task_status = %current_status,
                            error = %error,
                            "resume refused because task could not be readmitted from a status \
                             delivery steps refuse",
                        );
                        return Err(unreconcilable_readmission_error(
                            &plan.source.run_id,
                            &task.id,
                            current_status,
                            &error,
                            false,
                        ));
                    }
                    tracing::warn!(
                        target: "orbit.core.job_run",
                        run_id = resumed_run_id,
                        source_run_id = %plan.source.run_id,
                        task_id = %task.id,
                        task_status = %current_status,
                        error = %error,
                        "resume could not reconcile task ownership; task is already in a status \
                         delivery steps accept, so downstream admission and handoff checks stay \
                         authoritative",
                    );
                }
            }
        }
    }

    Ok(reconciled)
}

fn reclaim_status_event(restored: Option<TaskStatus>) -> &'static str {
    if restored == Some(TaskStatus::Review) {
        "resume_review_restored"
    } else {
        "resume_readmitted"
    }
}

fn reclaim_target_for_task(
    plan: &ResumePlan,
    task: &Task,
    history: &[TaskHistoryEntry],
    expected_owner: &str,
    resumed_run_id: Option<&str>,
) -> Option<ReclaimTarget> {
    // Only a completion repair readmits a task its lineage's final recovery
    // requeued to `backlog`.
    let shelved = task.status == TaskStatus::Blocked
        || (plan.completion_repair && task.status == TaskStatus::Backlog);
    if task.job_run_id.as_deref() != Some(expected_owner)
        || !(shelved || matches!(task.status, TaskStatus::InProgress | TaskStatus::Review))
    {
        return None;
    }
    let block = history.iter().rev().find(|entry| entry.to_status.is_some());
    let blocking_run = block.and_then(|entry| {
        if task.status == TaskStatus::Backlog {
            requeuing_run_id(entry)
        } else {
            blocking_run_id(entry)
        }
    });
    // A manual block or requeue is a decision, not a failed-run admission to
    // undo.
    if shelved && !blocking_run.is_some_and(|run| plan.lineage.contains(run)) {
        return None;
    }
    // A completion repair reruns completion on a prefix that promoted the
    // task, whatever stage the shelving found it in.
    let checkpoint = plan.review_checkpoints.get(&task.id).filter(|output| {
        plan.ancestors.contains(expected_owner)
            && plan
                .checkpoint_batch_id
                .as_ref()
                .is_some_and(|batch| plan.ancestors.contains(batch))
            && blocking_run.is_some_and(|run| plan.ancestors.contains(run))
            && (plan.completion_repair
                || block.is_some_and(|entry| entry.from_status == Some(TaskStatus::Review)))
            && (output.get("no_diff_expected").and_then(Value::as_bool) == Some(true)
                || output
                    .get("pr_number")
                    .and_then(Value::as_str)
                    .is_some_and(|number| task.github_pr_number() == Some(number)))
    });
    let restored = shelved.then_some(if checkpoint.is_some() {
        TaskStatus::Review
    } else {
        TaskStatus::InProgress
    });
    let restamp = plan
        .checkpoint_batch_id
        .as_ref()
        .filter(|batch| task.job_run_id.as_ref() != Some(batch))
        .cloned();
    let owner = plan
        .checkpoint_batch_id
        .as_deref()
        .unwrap_or(expected_owner)
        .to_string();
    // The batch binding is needed by handoff checks; the history entry couples
    // cleanup to this attempt without changing that binding.
    let recouple = task.status == TaskStatus::InProgress
        && resumed_run_id
            .is_some_and(|resumed| resumed_task_run_id(history, &owner) != Some(resumed));
    if restored.is_none() && restamp.is_none() && !recouple {
        return None;
    }
    Some(ReclaimTarget {
        restored,
        blocking_run: blocking_run.map(ToOwned::to_owned),
        reused_promotion: checkpoint.is_some(),
        restamp,
        owner,
    })
}

fn preflight_readmission(rt: &Stored, id: &str, target: &ReclaimTarget) -> Result<(), OrbitError> {
    rt.ensure_coordination_task_write_permitted()?;
    task::ensure_task_not_closing(rt, id)?;
    if target.restored == Some(TaskStatus::InProgress) {
        rt.stores()
            .task_history()
            .check_ordinary_work_start_footprint(
                id,
                Some(TaskStatus::InProgress),
                Some(reclaim_status_event(target.restored)),
                None,
            )?;
    }
    Ok(())
}

fn unreconcilable_readmission_error(
    source_run_id: &str,
    task_id: &str,
    status: TaskStatus,
    error: &OrbitError,
    pre_insert: bool,
) -> OrbitError {
    let detail = match error {
        OrbitError::InvalidInput(message) | OrbitError::ClaimRefused { message, .. } => {
            message.clone()
        }
        other => other.to_string(),
    };
    let outcome = if pre_insert {
        "Nothing was changed."
    } else {
        "No step was started."
    };
    let clearance = if error.claim_refusal() == Some(ClaimRefusalKind::FootprintOverlap) {
        format!(
            "Wait for the holding run to finish (or recover its execution claim), then retry \
             `orbit job resume {source_run_id}`."
        )
    } else {
        format!(
            "Resolve what prevented readmission, then retry `orbit job resume {source_run_id}`."
        )
    };
    OrbitError::JobValidation(format!(
        "job run '{source_run_id}' cannot be resumed: task '{task_id}' is '{status}' \
         (which delivery steps refuse) and could not be readmitted: {detail}. {outcome} \
         {clearance}"
    ))
}

/// Recheck ownership, withdrawal and stage evidence under the task lock.
/// History is append-only; restoration grants no completion authority.
fn reclaim_task_for_resumed_run(
    rt: &Stored,
    id: &str,
    expected_owner: &str,
    plan: &ResumePlan,
    resumed_run_id: &str,
) -> Result<bool, OrbitError> {
    rt.ensure_coordination_task_write_permitted()?;
    let mut changed = false;
    rt.stores().tasks().with_task_write_lock(id, &mut || {
        task::ensure_task_not_closing(rt, id)?;
        let task = task::get_task(rt, id)?;
        let history = task::get_task_history(rt, id)?;
        let Some(target) =
            reclaim_target_for_task(plan, &task, &history, expected_owner, Some(resumed_run_id))
        else {
            return Ok(());
        };
        let stage = target.restored.unwrap_or(task.status);
        let note = format!(
            "resume lineage reconciliation: run '{resumed_run_id}' resumes '{}'; stage={stage}; blocking_run={}; reused_promotion={}; owner_run_id={}{}",
            plan.source.run_id,
            target.blocking_run.as_deref().unwrap_or("-"),
            target.reused_promotion,
            target.owner,
            if plan.completion_repair {
                "; out_of_run_auto_fix=true"
            } else {
                ""
            },
        );
        rt.base().with_mutation(|| {
            let updated = rt.stores().task_records().update(
                id,
                TaskRecordUpdateParams {
                    actor: SYSTEM_ACTOR_LABEL.to_string(),
                    status: target.restored,
                    job_run_id: target.restamp.clone().map(Some),
                    status_event: Some(reclaim_status_event(target.restored).to_string()),
                    status_note: Some(note.clone()),
                    status_decision: Some(TaskDecision::ResumeCoupling {
                        owner_run_id: target.owner.clone(),
                        resumed_run_id: resumed_run_id.to_string(),
                    }),
                    expected_status: Some(vec![task.status]),
                    ..Default::default()
                },
            )?;
            let event = if target.restored == Some(TaskStatus::InProgress) {
                OrbitEvent::TaskStarted {
                    id: id.to_string(),
                    started_by: SYSTEM_ACTOR_LABEL.to_string(),
                    approved_from_proposed: false,
                }
            } else {
                OrbitEvent::TaskUpdated { id: id.to_string() }
            };
            Ok((updated, event))
        })?;
        changed = true;
        Ok(())
    })?;
    Ok(changed)
}
