use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_types::record::OrbitEvent;
use orbit_types::task::{
    NO_AUTO_APPROVE_TAG, NO_DRAIN_TAG, TaskDecision, TaskHistoryEntry, TaskStatus,
};
use orbit_types::workflow::{
    DeliveryRefusal, MERGE_QUOTA_RECOVERY_EVENT, MergeQuotaRecoveryRecord, current_completion_hold,
    pr_completion_has_merge_provenance,
};
use serde_json::{Value, json};

use super::ResumePlan;
use super::{plan_completion_repair_resume, plan_job_run_resume};
use crate::app::run::held_refusal;
use crate::app::run::reconcile_stale_job_runs;
use crate::app::run::submit_persisted_pipeline_run;
use crate::app::run::{PipelineInvokeResult, PipelineSubmission, SubmittedDefinition};
use crate::app::task::{self, SYSTEM_ACTOR_LABEL, TaskRecordUpdateParams, TaskRecords};
use crate::runtime::Run;
use crate::runtime::Stored;

pub(crate) struct MergeQuotaRecovery {
    pub(crate) task_id: String,
    pub(crate) pr_number: String,
    pub(crate) reset_epoch_seconds: u64,
    pub(crate) reset_at: DateTime<Utc>,
    pub(crate) batch_id: String,
    pub(crate) attempt: usize,
    pub(crate) drain_run_id: String,
}

impl MergeQuotaRecovery {
    /// Write the audit before a worker can act on the recovered publication.
    pub(crate) fn record(
        &self,
        rt: &Stored,
        source_run_id: &str,
        resumed_run_id: &str,
    ) -> Result<(), OrbitError> {
        rt.ensure_coordination_task_write_permitted()?;
        let record = MergeQuotaRecoveryRecord {
            pr_number: self.pr_number.clone(),
            source_run_id: source_run_id.to_string(),
            resumed_run_id: resumed_run_id.to_string(),
            reset_epoch_seconds: self.reset_epoch_seconds,
            reset_at: self.reset_at,
            attempt: self.attempt,
            drain_run_id: self.drain_run_id.clone(),
        };
        // Older readers decode the note, so it keeps the record's JSON.
        let note = serde_json::to_string(&record).map_err(std::io::Error::other)?;
        rt.stores()
            .tasks()
            .with_task_write_lock(&self.task_id, &mut || {
                let task = task::get_task(rt, &self.task_id)?;
                let history = task::get_task_history(rt, &self.task_id)?;
                if task.status != TaskStatus::Review
                    || task.job_run_id.as_deref() != Some(&self.batch_id)
                    || task.github_pr_number() != Some(&self.pr_number)
                    || task.hold.is_some()
                    || task
                        .tags
                        .iter()
                        .any(|tag| matches!(tag.as_str(), NO_DRAIN_TAG | NO_AUTO_APPROVE_TAG))
                    || current_completion_hold(task.status, &history).is_some()
                    || pr_completion_has_merge_provenance(&history)
                {
                    return Err(OrbitError::PolicyDenied(
                        "the held delivery or its completion authority changed before recovery"
                            .into(),
                    ));
                }
                rt.base().with_mutation(|| {
                    rt.stores().task_records().update(
                        &self.task_id,
                        TaskRecordUpdateParams {
                            actor: SYSTEM_ACTOR_LABEL.into(),
                            append_history: vec![
                                TaskHistoryEntry::new(
                                    merge_quota_recovery_now(),
                                    SYSTEM_ACTOR_LABEL,
                                    MERGE_QUOTA_RECOVERY_EVENT,
                                )
                                .with_note(Some(note.clone()))
                                .with_decision(Some(
                                    TaskDecision::MergeQuotaRecovery(record.clone()),
                                )),
                            ],
                            ..Default::default()
                        },
                    )?;
                    Ok((
                        (),
                        OrbitEvent::TaskUpdated {
                            id: self.task_id.clone(),
                        },
                    ))
                })
            })
    }
}

#[cfg(feature = "test-support")]
thread_local! {
    static RECOVERY_TIME: std::cell::Cell<Option<DateTime<Utc>>> =
        const { std::cell::Cell::new(None) };
}

/// The reason a drain is resuming an existing delivery.
pub(crate) enum DrainResume<'a> {
    Repair(&'a Value),
    MergeQuota(MergeQuotaRecovery),
}

/// Surface compatibility profile for a resume submission receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeSubmissionProfile {
    /// The native CLI's detached one-shot dispatch fields, shared with
    /// `orbit run job`.
    Cli,
    /// The `orbit.workflow` resume tool and `POST /job-runs/:id/resume` HTTP
    /// receipt.
    Envelope,
}

/// One accepted resume submission, projected consistently across surfaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeSubmissionReceipt {
    job_id: String,
    run_id: String,
    state: &'static str,
    queued: bool,
    submitted_at: String,
    source_run_id: String,
    profile: ResumeSubmissionProfile,
}

impl ResumeSubmissionReceipt {
    /// Capture the receipt of the run `submit_resume_run`
    /// accepted as a resume of `source_run_id`.
    #[must_use]
    pub fn new(
        invoke: &PipelineInvokeResult,
        source_run_id: &str,
        profile: ResumeSubmissionProfile,
    ) -> Self {
        Self {
            job_id: invoke.job_name.clone(),
            run_id: invoke.run_id.clone(),
            state: invoke.submission_state(),
            queued: invoke.queued,
            submitted_at: invoke.submitted_at.clone(),
            source_run_id: source_run_id.to_string(),
            profile,
        }
    }

    /// The submission state: `queued` while waiting for a concurrency slot,
    /// otherwise `submitted`.
    #[must_use]
    pub const fn state(&self) -> &'static str {
        self.state
    }

    /// Project the receipt for its surface profile.
    #[must_use]
    pub fn to_json(&self) -> Value {
        match self.profile {
            ResumeSubmissionProfile::Cli => json!({
                "job_id": self.job_id,
                "run_id": self.run_id,
                "state": self.state,
                "queued": self.queued,
                "submitted_at": self.submitted_at,
                "waited": false,
            }),
            ResumeSubmissionProfile::Envelope => json!({
                "workflow": "resume",
                "job_id": self.job_id,
                "run_id": self.run_id,
                "retry_source_run_id": self.source_run_id,
                "state": self.state,
                "submitted_at": self.submitted_at,
            }),
        }
    }
}

/// [ORB-10470] Submit a resume of a terminal run as a detached run.
///
/// It persists the resumed run (seeded with the source's checkpoints),
/// reconciles the retry lineage's task ownership, spawns the detached
/// pipeline worker, and returns the new run id as soon as the run is
/// durable. Nothing about the resumed execution happens on the caller's
/// thread, so run list / status / cancel stay answerable for its whole
/// duration (F2026-07-122 defect 3) and the run is cancellable by pid like
/// any other submitted run.
///
/// [ORB-10709] Resuming creates another managed run, so it is a governed
/// workflow operation and takes the same workspace-claim gate as
/// [`crate::app::run::submit_ship_run`] — checked here, on the shared path, rather than
/// in the adapters.
///
/// At most one run per retry lineage is live. Every run in a lineage reuses
/// the same checkpointed worktree and task claims, so while one is pending
/// or running, a further resume of any member is refused with
/// [`OrbitError::ResumeRunInFlight`] naming it. The check is part of the
/// store insert, so concurrent requests from the dashboard, MCP, and CLI
/// admit exactly one. Once that run is terminal, resuming is allowed again
/// and chains from the run the caller names — its checkpoints and attempt
/// number — not from the lineage's latest attempt.
///
/// [ORB-13559] A snapshot-backed source copies its pinned definition onto
/// the new run, so a later retry of that run keeps the same YAML. A
/// catalog-backed source still resolves its job name from the catalog.
pub fn submit_resume_run(
    rt: &Run,
    source_run_id: &str,
    actor: Option<&str>,
    claim_token: Option<&str>,
) -> Result<PipelineInvokeResult, OrbitError> {
    rt.stored()
        .require_workspace_claim("orbit.workflow.run.resume", claim_token)?;
    let plan = prepare_checkpoint_resume(plan_job_run_resume(rt, source_run_id)?, None)?;
    submit_planned_resume(rt, &plan, actor)
}

/// Submit a checkpoint resume that must still be the source's first retry
/// when admitted.
pub(super) fn submit_first_resume(
    rt: &Run,
    source_run_id: &str,
    actor: &str,
) -> Result<PipelineInvokeResult, OrbitError> {
    rt.stored()
        .require_workspace_claim("orbit.workflow.run.resume", None)?;
    let mut plan = prepare_checkpoint_resume(plan_job_run_resume(rt, source_run_id)?, None)?;
    plan.first_retry_only = true;
    submit_planned_resume(rt, &plan, Some(actor))
}

/// Both drain resume routes use the ordinary claim and retry-lineage gates.
pub(crate) fn submit_drain_resume(
    rt: &Run,
    source_run_id: &str,
    reason: DrainResume<'_>,
    actor: Option<&str>,
) -> Result<PipelineInvokeResult, OrbitError> {
    rt.stored()
        .require_workspace_claim("orbit.workflow.run.resume", None)?;
    let plan = match reason {
        DrainResume::Repair(repair) => plan_completion_repair_resume(rt, source_run_id, repair)?,
        DrainResume::MergeQuota(recovery) => {
            prepare_checkpoint_resume(plan_job_run_resume(rt, source_run_id)?, Some(recovery))?
        }
    };
    submit_planned_resume(rt, &plan, actor)
}

fn prepare_checkpoint_resume(
    mut plan: ResumePlan,
    recovery: Option<MergeQuotaRecovery>,
) -> Result<ResumePlan, OrbitError> {
    let quota_held = held_refusal(&plan.source) == Some(DeliveryRefusal::MergeQuotaUnsent);
    if let Some(recovery) = recovery {
        if !quota_held
            || plan.checkpoint_batch_id.as_deref() != Some(&recovery.batch_id)
            || plan.resume_state.as_ref().is_none_or(|state| {
                state.pipeline["pr_open"]["pr_number"].as_str() != Some(&recovery.pr_number)
            })
        {
            return Err(OrbitError::InvalidInput(
                "the held delivery no longer has its original completion checkpoints".into(),
            ));
        }
        plan.merge_quota_recovery = Some(recovery);
    }
    if quota_held
        && let Some(state) = plan.resume_state.as_mut()
        && let Some(pr_number) = state.pipeline["pr_open"]["pr_number"].as_str()
    {
        // The wait can outlast the stopped watch's deadline. The new watch
        // asks again and reuses the original review pins.
        state.completion_deadlines.remove(pr_number);
    }
    Ok(plan)
}

/// Run merge-quota recovery passes on this thread at `now`, restoring the
/// previous time on return or unwind. Other threads keep the real clock, and
/// a resumed completion still reads the real clock for its reset.
#[cfg(feature = "test-support")]
pub fn with_merge_quota_recovery_time<T>(now: DateTime<Utc>, operation: impl FnOnce() -> T) -> T {
    struct Restore(Option<DateTime<Utc>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            RECOVERY_TIME.set(self.0);
        }
    }
    let _restore = Restore(RECOVERY_TIME.replace(Some(now)));
    operation()
}

pub(crate) fn merge_quota_recovery_now() -> DateTime<Utc> {
    #[cfg(feature = "test-support")]
    if let Some(now) = RECOVERY_TIME.get() {
        return now;
    }
    Utc::now()
}

/// Submit a resume `plan` made under the workspace claim.
pub(super) fn submit_planned_resume(
    rt: &Run,
    plan: &ResumePlan,
    actor: Option<&str>,
) -> Result<PipelineInvokeResult, OrbitError> {
    // Before anything is inserted or any task is readmitted.
    plan.refuse_missing_reused_worktree()?;
    plan.refuse_blocked_task_readmission(rt.stored())?;
    let job_id = plan.source.job_id.clone();
    // Settle orphans first: a lineage run whose worker died (a host reboot)
    // still reads as running and would otherwise refuse the resume that
    // exists to recover it.
    reconcile_stale_job_runs(rt, Some(&job_id))?;
    let pinned = plan.pinned_definition.clone();
    let input = plan.input.clone();
    match &pinned {
        Some(pinned) => submit_persisted_pipeline_run(
            rt,
            PipelineSubmission {
                definition: SubmittedDefinition::Snapshot {
                    spec: &pinned.spec,
                    yaml: &pinned.yaml,
                },
                resume: Some(plan),
                ..PipelineSubmission::catalog(&job_id, input, actor)
            },
        ),
        None => submit_persisted_pipeline_run(
            rt,
            PipelineSubmission {
                resume: Some(plan),
                ..PipelineSubmission::catalog(&job_id, input, actor)
            },
        ),
    }
}
