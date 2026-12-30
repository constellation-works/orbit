use orbit_common::OrbitError;
use orbit_types::workflow::{JobRun, JobV2, PipelineState};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

use super::ownership::{
    preflight_readmission, reclaim_target_for_task, unreconcilable_readmission_error,
};
use crate::app::run::get_job_run_backend;
use crate::app::run::resume::{MergeQuotaRecovery, task_ids_from_input};
use crate::app::task;
use crate::runtime::Stored;

pub(crate) struct ResumePlan {
    pub(crate) source: JobRun,
    pub(crate) input: Value,
    pub(crate) attempt: u32,
    /// The quota clock only admits the source's first retry.
    pub(crate) first_retry_only: bool,
    /// Source checkpoints to seed the resumed run with, when the source has at
    /// least one successful top-level step. `None` degrades to a full replay.
    pub(crate) resume_state: Option<PipelineState>,
    /// The source run, its retry ancestors, and their descendants.
    pub(crate) lineage: BTreeSet<String>,
    /// Ancestors only: a superseding descendant cannot donate review authority.
    pub(in crate::app::run::resume) ancestors: BTreeSet<String>,
    /// Successful host promotion checkpoints in the reused prefix.
    pub(in crate::app::run::resume) review_checkpoints: BTreeMap<String, Value>,
    /// The batch id the reused checkpoints will keep handing to delivery steps.
    /// `None` when nothing is reused (`worktree_setup` re-runs and re-claims).
    pub(crate) checkpoint_batch_id: Option<String>,
    /// Delivery targets recorded by holds in the reused checkpoint ancestry.
    pub(in crate::app::run::resume) quota_delivery_task_ids: BTreeSet<String>,
    /// Audit required before an automatically recovered merge can run.
    pub(crate) merge_quota_recovery: Option<MergeQuotaRecovery>,
    /// Definition pinned beside the source run. `None` for a catalog-backed
    /// source, which keeps resolving `source.job_id` at admission.
    pub(crate) pinned_definition: Option<PinnedRunDefinition>,
    /// An out-of-run auto-fix: the resume reruns the source's last completion
    /// round with repair authority, and readmits a task its lineage shelved
    /// in `backlog` as well as one it blocked.
    pub(in crate::app::run::resume) completion_repair: bool,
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
    /// delivery steps accept are left to [`super::reconcile_resume_task_ownership`].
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
    pub(super) fn scoped_task_ids(&self) -> Option<BTreeSet<String>> {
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
