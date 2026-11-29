use orbit_common::OrbitError;
use orbit_store::contract::{ClaimInvocation, ClaimMutation};
use orbit_types::plugin::is_sha1_commit_id;
use orbit_types::task::{ExternalRef, Task, TaskStatus, push_external_ref_if_missing};

use crate::OrbitRuntime;
use crate::application::task::helpers::SYSTEM_ACTOR_LABEL;
use crate::application::task::lifecycle::EXTERNAL_MERGE_SETTLED_EVENT;
use crate::application::task::{
    TaskJobPort, TaskRecordUpdateParams, TaskRecords, TaskWorkspaceAutoPort,
};
use crate::runtime::task_pr_forge::MergedPullRequest;

use super::candidate::{Candidate, DeliveryLanding, RevokedHandoff};
use super::model::{BacklogDelivery, ExternalMergeSettlement};
use super::{refusal, rescued};

/// What a settlement's landing note records besides the merge.
pub(super) enum SettlementNote<'a> {
    /// An operator-rescued follower claim's merge.
    Rescued(&'a rescued::RecoveredMerge),
    /// A recorded delivery's merge. When the pull request merged at a clean
    /// base refresh, this names the verified starting head: the published
    /// head, or an accepted complete review's authenticated final candidate.
    Landing {
        refreshed_from: Option<&'a str>,
        backlog_delivery: Option<BacklogDelivery>,
        owner_revision: Option<&'a OwnerPublicationRevision>,
    },
}

/// The mutable records used to authenticate an exact owner publication.
/// Comparing them under the write lock needs no Git or forge call.
#[derive(PartialEq, Eq)]
pub(super) struct OwnerPublicationRevision {
    run: blake3::Hash,
    history: String,
}

impl OrbitRuntime {
    pub(super) fn owner_publication_revision(
        &self,
        task: &Task,
    ) -> Result<Option<OwnerPublicationRevision>, OrbitError> {
        let Some(run) = crate::app::port::TaskJob(self).current_publication_run_digest(task)?
        else {
            return Ok(None);
        };
        let history = match self.stores().task_history().task_history_stamp(&task.id)? {
            Some(stamp) => stamp,
            None => {
                let history =
                    serde_json::to_vec(&self.get_task_history(&task.id)?).map_err(|error| {
                        OrbitError::Store(format!("could not encode task history: {error}"))
                    })?;
                blake3::hash(&history).to_hex().to_string()
            }
        };
        Ok(Some(OwnerPublicationRevision { run, history }))
    }

    /// Settle `candidate` from `landing`, through its revoked handoff's claim
    /// when it has one.
    pub(super) fn write_settlement(
        &self,
        candidate: &Candidate,
        landing: &DeliveryLanding,
    ) -> Result<ExternalMergeSettlement, OrbitError> {
        self.write_settlement_as(candidate, landing, None)
    }

    pub(super) fn write_settlement_as(
        &self,
        candidate: &Candidate,
        landing: &DeliveryLanding,
        actor: Option<&str>,
    ) -> Result<ExternalMergeSettlement, OrbitError> {
        match &candidate.revoked {
            Some(revoked) => self.write_revoked_handoff_settlement(
                &candidate.task,
                revoked,
                &landing.merged,
                actor,
            ),
            None => self.write_external_merge_settlement_as(
                &candidate.task,
                &landing.merged,
                actor,
                SettlementNote::Landing {
                    refreshed_from: landing.refreshed_from.as_deref(),
                    backlog_delivery: candidate.backlog_delivery,
                    owner_revision: landing.owner_revision.as_ref(),
                },
            ),
        }
    }

    /// Settle `observed` and its revoked handoff's claim from `landing` in one
    /// owner store write: the claim ends `revoked` and the task moves
    /// `review → done` with the landing note. The store rechecks, inside that
    /// write, the claim's phase and the task's status, the handoff's revoked
    /// authority, its candidate PR and landing branch, a dispatched landing
    /// attempt and an unresolved merge intent, so a refused write leaves the
    /// claim handed off and the task in review.
    fn write_revoked_handoff_settlement(
        &self,
        observed: &Task,
        revoked: &RevokedHandoff,
        landing: &MergedPullRequest,
        actor: Option<&str>,
    ) -> Result<ExternalMergeSettlement, OrbitError> {
        let id = observed.id.as_str();
        let number = landing.pull.number;
        let (_, mut note) = landing_note(landing, None);
        if revoked.candidate.is_some() {
            note.push_str(&format!(
                "; verified accepted candidate plus base merges at head {}",
                landing.head_sha
            ));
        }
        if let Some(live) = self.live_task_run(observed) {
            return Err(refusal::refused(id, &live));
        }
        if let Some(owed) = self.owed_settlement_hold(id) {
            return Err(refusal::refused(id, &owed));
        }
        self.ensure_mutation_proposals_applied(observed)
            .map_err(|error| refusal::refused(id, &error.to_string()))?;
        self.ensure_resolves_are_workspace_local(observed)?;
        let history_actor = actor.unwrap_or(SYSTEM_ACTOR_LABEL).to_string();
        let context = self.external_handoff_settlement_context(
            revoked,
            landing,
            ClaimInvocation::trusted_operator(
                id.to_string(),
                revoked.claim_id.clone(),
                history_actor,
            ),
        )?;
        self.mutate_execution_claim(
            Some(&context),
            &format!(
                "external-merge:{}:{number}:{}",
                revoked.handoff_id, landing.merge_commit
            ),
            &ClaimMutation::SettleExternalMerge {
                handoff_id: revoked.handoff_id.clone(),
                pull_request: number,
                base_branch: landing.base_branch.clone(),
                merge_commit: landing.merge_commit.clone(),
                note: note.clone(),
                verified_candidate_head: revoked
                    .candidate
                    .as_ref()
                    .map(|_| landing.head_sha.clone()),
            },
        )
        .map_err(|error| refusal::refused(id, &error.to_string()))?;
        let task = self.get_task(id)?;
        tracing::info!(
            target: "orbit.core.external_merge",
            task_id = id,
            pr = number,
            merge_commit = %landing.merge_commit,
            claim_id = %revoked.claim_id,
            "settled a revoked handoff and its task from the pull request merged outside Orbit"
        );
        self.record_resolves_side_effects(observed.status, &task);
        self.close_task_prs_after_transition(observed.status, &task, Some(&note));
        Ok(ExternalMergeSettlement {
            task_id: task.id,
            previous_status: observed.status,
            pr_number: number,
            base_branch: landing.base_branch.clone(),
            merge_commit: landing.merge_commit.clone(),
        })
    }

    /// Write `observed` to `done` from `landing`, re-checking under the task
    /// lock that it has not moved and that nothing of it went live since.
    pub(super) fn write_external_merge_settlement_as(
        &self,
        observed: &Task,
        landing: &MergedPullRequest,
        actor: Option<&str>,
        source: SettlementNote<'_>,
    ) -> Result<ExternalMergeSettlement, OrbitError> {
        let history_actor = actor.unwrap_or(SYSTEM_ACTOR_LABEL).to_string();
        let id = observed.id.as_str();
        let number = landing.pull.number;
        let (landed, note, rescue, backlog_delivery, owner_revision) = match source {
            SettlementNote::Rescued(rescue) => {
                let (landed, note) = rescue.landing_note(landing);
                (landed, note, Some(rescue), None, None)
            }
            SettlementNote::Landing {
                refreshed_from,
                backlog_delivery,
                owner_revision,
            } => {
                let (landed, note) = landing_note(landing, refreshed_from);
                (landed, note, None, backlog_delivery, owner_revision)
            }
        };
        let task = self.with_task_write_locked(id, || {
            let task = self.get_task(id)?;
            if task.status != observed.status {
                return Err(refusal::refused(
                    id,
                    &format!(
                        "its status changed to '{}' after the merge was matched",
                        task.status
                    ),
                ));
            }
            if (task.status != TaskStatus::Backlog
                || matches!(backlog_delivery, Some(BacklogDelivery::OwnerPublication(_))))
                && task.updated_at != observed.updated_at
            {
                return Err(refusal::refused(
                    id,
                    "the task changed after the merge was matched",
                ));
            }
            if let Some(live) = self.live_task_delivery(&task) {
                return Err(refusal::refused(id, &live));
            }
            if task.status == TaskStatus::Backlog {
                // Recheck the narrow backlog exception under the write lock:
                // a later rewrite, discard or run binding must invalidate it.
                let current = self
                    .settlement_candidate(
                        task.clone(),
                        &crate::app::port::TaskWorkspaceAuto(self).live_leaf_task_ids()?,
                    )
                    .map_err(|reason| refusal::refused(id, &reason))?;
                let matches_landing = match current.backlog_delivery {
                    Some(BacklogDelivery::OwnerPublication(_)) => {
                        owner_revision.is_some()
                            && self.owner_publication_revision(&task)?.as_ref() == owner_revision
                    }
                    Some(BacklogDelivery::FailureHandoff(_)) => {
                        self.delivery_target_branch(&task) == landing.base_branch
                    }
                    None => false,
                };
                if current.backlog_delivery != backlog_delivery
                    || task.job_run_id != observed.job_run_id
                    || task.job_run_machine != observed.job_run_machine
                    || !current.pr_numbers().contains(&number)
                    || !matches_landing
                {
                    return Err(refusal::refused(
                        id,
                        "the preserved delivery changed after the merge was matched",
                    ));
                }
            }
            if let Some(rescue) = rescue {
                self.check_recovered_merge(&task, rescue, landing)?;
            }
            if let Some(owed) = self.owed_settlement_hold(id) {
                return Err(refusal::refused(id, &owed));
            }
            self.ensure_mutation_proposals_applied(&task)
                .map_err(|error| refusal::refused(id, &error.to_string()))?;
            self.ensure_resolves_are_workspace_local(&task)?;
            let mut external_refs = task.external_refs.clone();
            push_external_ref_if_missing(
                &mut external_refs,
                ExternalRef::github_pr(number.to_string())?,
            );
            let execution_summary = task
                .execution_summary
                .trim()
                .is_empty()
                .then(|| format!("Delivered by {landed}."));
            let updated = self.stores().task_records().update(
                id,
                TaskRecordUpdateParams {
                    actor: history_actor.clone(),
                    execution_summary,
                    status: Some(TaskStatus::Done),
                    external_refs: Some(external_refs),
                    status_event: Some(EXTERNAL_MERGE_SETTLED_EVENT.to_string()),
                    status_note: Some(note.clone()),
                    expected_status: Some(vec![task.status]),
                    ..TaskRecordUpdateParams::default()
                },
            )?;
            Ok(updated)
        })?;
        tracing::info!(
            target: "orbit.core.external_merge",
            task_id = id,
            pr = number,
            merge_commit = %landing.merge_commit,
            from = %observed.status,
            "settled a task from its delivery pull request merged outside Orbit"
        );
        self.record_resolves_side_effects(observed.status, &task);
        self.close_task_prs_after_transition(observed.status, &task, Some(&note));
        Ok(ExternalMergeSettlement {
            task_id: task.id,
            previous_status: observed.status,
            pr_number: number,
            base_branch: landing.base_branch.clone(),
            merge_commit: landing.merge_commit.clone(),
        })
    }
}

/// How the task landed (`pull request #N, merged into B at T as C outside Orbit`),
/// and the landing note its settlement records. A merge at a verified clean
/// base refresh of the published head, or of an accepted complete review's
/// authenticated final candidate, names both heads. The merged head is the
/// delivered candidate.
fn landing_note(landing: &MergedPullRequest, refreshed_from: Option<&str>) -> (String, String) {
    let refresh = refreshed_from
        .map(|published| {
            format!(
                " (verified head {published}; delivered head {} adds only base merges)",
                landing.head_sha
            )
        })
        .unwrap_or_default();
    let landed = format!(
        "pull request #{}{refresh}, merged into {} at {} as {} outside Orbit",
        landing.pull.number,
        landing.base_branch,
        landing
            .merged_at
            .to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true),
        landing.merge_commit
    );
    let note = format!("settled from {landed}");
    (landed, note)
}

/// The full merge commit a settlement note from [`landing_note`] records;
/// `None` for any other note or an abbreviated commit.
pub(crate) fn settled_merge_commit(note: &str) -> Option<&str> {
    let landed = note.strip_prefix("settled from pull request #")?;
    let (_, merged) = landed.split_once(", merged into ")?;
    let merged = merged
        .strip_suffix(" outside Orbit")
        .or_else(|| merged.strip_suffix(" by owner decision"))?;
    let (_, commit) = merged.rsplit_once(" as ")?;
    is_sha1_commit_id(commit).then_some(commit)
}
