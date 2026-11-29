use std::cell::OnceCell;

use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskStatus};

use crate::OrbitRuntime;
use crate::application::task::TaskWorkspaceAutoPort;
use crate::application::task::{TaskJobPort, TaskListFilter};

use super::model::{BacklogDelivery, ExternalMergeSettlement, SETTLEABLE_STATUSES};
use super::{candidate, refusal};

impl OrbitRuntime {
    /// Settle every task whose delivery PR is among the forge's most recently
    /// merged ones (the owner pass; see the module docs). One task that cannot
    /// be written is logged and skipped; the others still settle.
    pub fn settle_externally_merged_tasks(
        &self,
    ) -> Result<Vec<ExternalMergeSettlement>, OrbitError> {
        self.ensure_coordination_task_write_permitted()?;
        let carried = crate::app::port::TaskWorkspaceAuto(self).live_leaf_task_ids()?;
        let mut candidates = Vec::new();
        let mut claims_cache = None;
        for status in SETTLEABLE_STATUSES {
            for task in self.settleable_tasks(status)? {
                if let Ok(candidate) =
                    self.settlement_candidate_with_claims(task, &carried, &mut claims_cache)
                {
                    candidates.push(candidate);
                }
            }
        }
        if candidates.is_empty() {
            return Ok(Vec::new());
        }

        let repo_root = self.paths().repo_root.clone();
        let forge = self.task_pr_forge();
        let merged = forge.merged_pull_requests(&repo_root)?;
        let authors = OnceCell::new();
        let mut settled = Vec::new();
        for candidate in candidates {
            match self
                .delivery_merge(&candidate, &merged, &authors)
                .and_then(|landing| {
                    landing
                        .map(|landing| self.write_settlement(&candidate, &landing))
                        .transpose()
                }) {
                Ok(Some(settlement)) => settled.push(settlement),
                Ok(None) => {}
                Err(error) => tracing::warn!(
                    target: "orbit.core.external_merge",
                    task_id = %candidate.task.id,
                    error = %error,
                    "could not settle a task from its merged delivery pull request"
                ),
            }
        }
        Ok(settled)
    }

    /// Settle task `id` from its merged delivery PR, reading each PR Orbit
    /// recorded for it (the operator command). Refuses, naming why, a task
    /// that cannot settle.
    pub fn settle_externally_merged_task(
        &self,
        id: &str,
    ) -> Result<ExternalMergeSettlement, OrbitError> {
        self.settle_externally_merged_task_as(id, None)
    }

    /// Like [`Self::settle_externally_merged_task`], recording `actor` in task
    /// history instead of the system label (the dashboard passes its own label).
    pub fn settle_externally_merged_task_as(
        &self,
        id: &str,
        actor: Option<&str>,
    ) -> Result<ExternalMergeSettlement, OrbitError> {
        self.ensure_coordination_task_write_permitted()?;
        let carried = crate::app::port::TaskWorkspaceAuto(self).live_leaf_task_ids()?;
        let task = self.get_task(id)?;
        let candidate = self
            .settlement_candidate(task, &carried)
            .map_err(|reason| refusal::refused(id, &reason))?;

        let repo_root = self.paths().repo_root.clone();
        let forge = self.task_pr_forge();
        let mut fetched = Vec::new();
        for number in candidate.pr_numbers() {
            fetched.extend(forge.merged_pull_request(&repo_root, number)?);
        }
        let Some(landing) = self.delivery_merge(&candidate, &fetched, &OnceCell::new())? else {
            let reason = match (&candidate.revoked, candidate.backlog_delivery) {
                (Some(revoked), _) => candidate::revoked_handoff_unmerged(
                    &self.settings().pr_settings().conventions.branch_name,
                    revoked,
                    fetched.first(),
                    id,
                ),
                (None, Some(BacklogDelivery::OwnerPublication(number))) => {
                    format!(
                        "pull request #{number} has no merge matching its preserved publication"
                    )
                }
                (None, _) => format!(
                    "none of its delivery pull requests is merged into its target branch {}",
                    self.delivery_target_branch(&candidate.task)
                ),
            };
            return Err(refusal::refused(id, &reason));
        };
        self.write_settlement_as(&candidate, &landing, actor)
    }

    pub(super) fn backlog_delivery(&self, task: &Task) -> Result<BacklogDelivery, OrbitError> {
        // The indexed envelope is enough to skip owner runs without a recorded
        // PR. The preservation check hydrates only tasks with a matching record.
        if task.github_pr_number().is_some()
            && let Some(number) =
                crate::app::port::TaskJob(self).preserved_owner_settlement_pr(task)?
        {
            return Ok(BacklogDelivery::OwnerPublication(number));
        }
        if let Some(receipt) = self.handoff_receipt(task)?
            && super::super::requeue::current_run_requeue_stands(
                task,
                &self.get_task_history(&task.id)?,
            )
            && self
                .get_task(&task.id)?
                .spec_digest_matches(&receipt.task_spec_digest)
            && let Ok(number) = receipt.pull_request.parse()
        {
            return Ok(BacklogDelivery::FailureHandoff(number));
        }
        Err(OrbitError::InvalidInput(
            "backlog task has no preserved delivery requeue".into(),
        ))
    }

    /// Tasks in `status` that external-merge settlement may consider.
    ///
    /// Backlog is the whole drain population, and a backlog task settles only
    /// when a requeue preserved its delivery. Listing it through the index
    /// envelopes avoids a bundle read per backlog task on every admission
    /// pass; the body is read later, and only when preservation evidence exists.
    /// The other settleable statuses stay on the hydrated list: each is a
    /// task a run is already touching, and settlement reads fields the
    /// envelope does not carry.
    fn settleable_tasks(&self, status: TaskStatus) -> Result<Vec<Task>, OrbitError> {
        if status != TaskStatus::Backlog {
            return self.stores().tasks().list_tasks_filtered(
                Some(status),
                None,
                None,
                None,
                None,
                None,
            );
        }
        let filter = TaskListFilter {
            statuses: Some(vec![TaskStatus::Backlog]),
            ..TaskListFilter::default()
        };
        super::super::listing::list_task_metadata_matching(self.stores().tasks(), &filter)
    }
}
