//! What a settlement candidate is, and the evidence and holds it is judged on.

use orbit_store::contract::ClaimInspection;
use orbit_types::task::{GITHUB_PR_EXTERNAL_REF_SYSTEM, Task, TaskHistoryEntry};
use orbit_types::workflow::handoff::{AcceptedHandoff, LandingAttempt, LandingStartState};
use orbit_types::workflow::{
    MetByPipelineRecord, ObservedEvidence, PostHandoffEvidence, UnmetCriteriaReport,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

use crate::app::task;
use crate::app::task::HandoffReceipt;
use crate::app::task::ensure_post_deploy_criteria_met;
use crate::app::task::external_merge::land::anticipated_landing_evidence;
use crate::app::task::external_merge::manual_link::LinkedManualDelivery;
use crate::app::task::external_merge::model::{BacklogDelivery, HeadObservedEvidence};
use crate::app::task::external_merge::persistence::OwnerPublicationRevision;
use crate::runtime::Stored;
use crate::runtime::task_pr_forge::MergedPullRequest;

/// Why a task with no recorded pull request is not a candidate.
pub(super) const NO_DELIVERY_PULL_REQUEST: &str = "Orbit recorded no delivery pull request for it";

/// Lazily-read claim ledger shared by one settlement pass: the outer
/// `None` means not read yet, the inner `None` means the read failed.
pub(in crate::app::task::external_merge) type SettlementClaimsCache =
    Option<Option<Vec<ClaimInspection>>>;

/// A task that may settle, with the PRs that may have delivered it.
pub(in crate::app::task::external_merge) struct Candidate {
    pub(in crate::app::task::external_merge) task: Task,
    /// Accepted handoff and released claim PRs, each with its landing branch.
    pub(in crate::app::task::external_merge::candidate) follower_prs: BTreeMap<u64, String>,
    pub(in crate::app::task::external_merge) backlog_delivery: Option<BacklogDelivery>,
    /// The task's handed-off claim whose landing stopped or whose completion
    /// authority was revoked. Only its candidate PR settles it with the claim.
    pub(in crate::app::task::external_merge) revoked: Option<RevokedHandoff>,
    pub(in crate::app::task::external_merge) interrupted_completion: bool,
    /// The operator's standing link to a pull request opened by hand. Only
    /// settlement reads it: Orbit never lands, refreshes or closes that pull
    /// request, so [`Self::pr_numbers`] leaves it out.
    pub(in crate::app::task::external_merge) manual_link: Option<LinkedManualDelivery>,
}

impl Candidate {
    /// Every PR Orbit recorded for the task, newest first. A stopped or revoked
    /// handoff's task has exactly one: the handoff's candidate PR.
    pub(in crate::app::task::external_merge) fn pr_numbers(&self) -> Vec<u64> {
        if let Some(revoked) = &self.revoked {
            return vec![revoked.pull_request];
        }
        if let Some(
            BacklogDelivery::FailureHandoff(number) | BacklogDelivery::OwnerPublication(number),
        ) = self.backlog_delivery
        {
            return vec![number];
        }
        let mut numbers = self
            .task
            .external_refs
            .iter()
            .filter(|reference| reference.system == GITHUB_PR_EXTERNAL_REF_SYSTEM)
            .filter_map(|reference| reference.id.parse::<u64>().ok())
            .chain(self.follower_prs.keys().copied())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        numbers.reverse();
        numbers
    }

    /// The PRs whose merge may settle the task: [`Self::pr_numbers`] and the
    /// pull request an operator linked by hand.
    pub(in crate::app::task::external_merge) fn settlement_pr_numbers(&self) -> Vec<u64> {
        let mut numbers = self.pr_numbers();
        if let Some(linked) = &self.manual_link
            && !numbers.contains(&linked.link.pull_request)
        {
            numbers.insert(0, linked.link.pull_request);
        }
        numbers
    }
}

/// A task hold standing alongside a completion hold.
#[derive(Debug, Clone)]
pub(super) struct StandingTaskHold {
    pub(super) reason: String,
    pub(super) until: String,
    pub(super) set_by: String,
    pub(super) release_command: String,
}

/// A standing unapproved completion hold blocking retry under automatic
/// workspace authorization.
#[derive(Debug, Clone)]
pub(super) struct StandingCompletionHold {
    pub(super) summary: String,
    pub(super) approve_and_merge: bool,
    pub(super) task_hold: Option<StandingTaskHold>,
}

/// A `handed_off` claim whose owner landing stopped or whose completion
/// authority an operator revoked, with the PR that handoff delivered.
#[derive(Debug, Clone)]
pub(in crate::app::task::external_merge) struct RevokedHandoff {
    pub(in crate::app::task::external_merge) claim_id: String,
    pub(in crate::app::task::external_merge) handoff_id: String,
    pub(in crate::app::task::external_merge) pull_request: u64,
    pub(in crate::app::task::external_merge) landing_branch: String,
    /// A stopped authorized handoff needs independent candidate/head verification.
    pub(in crate::app::task::external_merge) candidate:
        Option<orbit_types::workflow::handoff::HandoffCandidate>,
    /// What the owner accepted from the run, whatever became of its authority.
    pub(in crate::app::task::external_merge) accepted: AcceptedHandoff,
    /// An operator approved this handoff and that authority still stands, so
    /// the shortfall it reported is accepted.
    pub(in crate::app::task::external_merge) operator_approved: bool,
    /// The latest stopped attempt's readable cause, when authority is pending.
    pub(in crate::app::task::external_merge) stopped_reason: Option<String>,
    /// A standing unapproved `completion.hold` under automatic authorization
    /// that refuses landing retries.
    pub(super) completion_hold: Option<StandingCompletionHold>,
    /// The `orbit task retry-handoff` command for the stopped attempt.
    pub(super) retry_command: String,
}

impl RevokedHandoff {
    /// The post-handoff evidence this handoff's settlement can observe on its
    /// merge, judged before anything is read. Revoked authority observes
    /// nothing.
    pub(in crate::app::task::external_merge) fn anticipated_evidence(
        &self,
        history: &[TaskHistoryEntry],
    ) -> Vec<ObservedEvidence> {
        if self.candidate.is_none() {
            return Vec::new();
        }
        std::iter::once(merge_verified_on_write())
            .chain(anticipated_landing_evidence(history))
            .collect()
    }

    pub(in crate::app::task::external_merge) fn handoff_landing_refusal(&self) -> String {
        if self.candidate.is_some() {
            let reason = self
                .stopped_reason
                .as_deref()
                .unwrap_or("no readable stop reason was recorded");
            if let Some(hold) = &self.completion_hold {
                let hold_clause = if reason == hold.summary {
                    "that completion.hold stands under automatic workspace authorization"
                        .to_string()
                } else {
                    format!(
                        "completion.hold ({}) stands under automatic workspace authorization",
                        hold.summary
                    )
                };
                if hold.approve_and_merge {
                    return format!(
                        "its owner landing stopped: {reason}; {hold_clause}, so landing retries \
                         are refused. Review the changes, then choose Approve and merge in \
                         Delivery or For you in the dashboard for this exact version (required \
                         checks, review, open decisions and any other hold still apply)"
                    );
                }
                if let Some(task_hold) = &hold.task_hold {
                    return format!(
                        "its owner landing stopped: {reason}; {hold_clause}, so landing retries \
                         are refused. The task is also held: {} (until: {}; set by {}). Release \
                         that hold with `{}` when its conditions are met; once it is released, \
                         review the completion hold and use Approve and merge in Delivery or For \
                         you if offered",
                        task_hold.reason,
                        task_hold.until,
                        task_hold.set_by,
                        task_hold.release_command,
                    );
                }
                return format!(
                    "its owner landing stopped: {reason}; {hold_clause}, so landing retries are \
                     refused. Review it and merge pull request #{} on GitHub",
                    self.pull_request
                );
            }
            format!(
                "its owner landing stopped: {reason}; its handoff still holds completion \
                 authority. Resume it with the owner's Try landing again action, or give a reason \
                 and request key to `{}` (see `orbit task retry-handoff --help`)",
                self.retry_command
            )
        } else {
            "an operator revoked its handoff's completion authority".to_string()
        }
    }
}

/// Authority for a changed publication. Retain the certificate for a
/// local comparison after the forge read, before writing settlement.
pub(in crate::app::task::external_merge) struct Replacement {
    pub(in crate::app::task::external_merge) recorded: String,
    pub(in crate::app::task::external_merge) publisher: String,
    pub(in crate::app::task::external_merge) base_sha: String,
    pub(in crate::app::task::external_merge) review:
        Option<Box<orbit_types::workflow::ReviewCertificate>>,
}

/// The merged pull request that delivered a candidate.
pub(in crate::app::task::external_merge) struct DeliveryLanding {
    pub(in crate::app::task::external_merge) merged: MergedPullRequest,
    pub(in crate::app::task::external_merge) head_verified: bool,
    pub(in crate::app::task::external_merge) owner_revision: Option<OwnerPublicationRevision>,
    pub(in crate::app::task::external_merge) replacement: Option<Replacement>,
    /// The record of the failed run that handed this pull request over.
    pub(in crate::app::task::external_merge) handoff: Option<HandoffReceipt>,
    /// The verified starting head (the published head, or the authenticated
    /// final candidate of an accepted complete review) when the pull request
    /// merged at a clean base refresh of that head rather than at the head.
    pub(in crate::app::task::external_merge) refreshed_from: Option<String>,
    /// The operator link this merge matched, when the pull request was opened
    /// by hand. Its settlement proves the merged head's required checks.
    pub(in crate::app::task::external_merge) manual_link: Option<LinkedManualDelivery>,
}

impl DeliveryLanding {
    pub(in crate::app::task::external_merge) fn exact(merged: MergedPullRequest) -> Self {
        Self {
            merged,
            head_verified: true,
            owner_revision: None,
            replacement: None,
            handoff: None,
            refreshed_from: None,
            manual_link: None,
        }
    }
}

/// The reads a handed-off unsettled claim's refresh and revoke paths share.
pub(super) struct UnsettledHandoffState {
    pub(super) accepted: AcceptedHandoff,
    /// The handoff's landing start request state, `None` when it has none.
    pub(super) authority: Option<LandingStartState>,
    pub(super) attempt: Option<LandingAttempt>,
}

/// Locally observed prerequisites for returning an unclaimed `blocked` task
/// with a readable unmet-criteria hold back to work.
pub(in crate::app::task::external_merge::candidate) struct BlockedRecoveryContext {
    pub(in crate::app::task::external_merge::candidate) needs_plan: bool,
    pub(in crate::app::task::external_merge::candidate) has_published_pr: bool,
    pub(in crate::app::task::external_merge::candidate) local_backlog_refusal: Option<String>,
}

/// Whether a settlement candidate is selected before or after its pull
/// request merged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::app::task::external_merge) enum SettlementStage {
    /// The pull request is still open and a landing step would merge it, so
    /// any criterion the anticipated evidence leaves open refuses it.
    PreMerge,
    /// The pull request is merged, or the write verifies the merge before it
    /// records anything, so a hold that leaves a merge-proven criterion
    /// unrecorded still admits the candidate.
    PostMerge,
    /// The scheduled external-merge sweep: retains held tasks that have
    /// recorded delivery PRs so the sweep can match any merged PR and record
    /// the refusal once per distinct reason and merged head.
    PostMergeSweep,
}

/// The branch the task's own delivery targets: the base its linked run
/// was submitted against, else the workspace base branch.
pub(crate) fn delivery_target_branch(rt: &Stored, task: &Task) -> String {
    task.job_run_id
        .as_deref()
        .filter(|_| rt.task_run_is_local(task))
        .and_then(|run_id| rt.stores().jobs().get_job_run(run_id).ok().flatten())
        .and_then(|run| {
            run.input?
                .get("base_branch")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|branch| !branch.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| rt.base().workspace_base_branch().to_string())
}

/// The required-checks evidence a landing step checks before it asks the
/// forge to merge, anticipated while it selects the candidate.
pub(in crate::app::task::external_merge) fn landing_checks_required() -> ObservedEvidence {
    ObservedEvidence::new(
        PostHandoffEvidence::RequiredChecks,
        "the landing checks every required check passed before it merges",
    )
}

/// The merge every settlement verifies before it writes, anticipated while it
/// selects the candidate.
pub(super) fn merge_verified_on_write() -> ObservedEvidence {
    ObservedEvidence::new(
        PostHandoffEvidence::Merged,
        "the settlement verifies the merge before it writes",
    )
}

/// The merge a settlement verified, as post-handoff evidence.
pub(in crate::app::task::external_merge) fn merged_evidence(
    landing: &MergedPullRequest,
) -> ObservedEvidence {
    ObservedEvidence::new(
        PostHandoffEvidence::Merged,
        format!(
            "pull request #{} merged head {} into {} as {}",
            landing.pull.number, landing.head_sha, landing.base_branch, landing.merge_commit
        ),
    )
}

/// The criteria `observed` meets in `task_id`'s current unmet-criteria
/// report, to record beside its settlement. `None` when it meets none, when
/// every met criterion is already covered by an automation-written
/// met-by-pipeline entry for the current report (a repeated settlement records
/// each criterion once), or when the history or report is unreadable (which
/// holds the settlement anyway).
pub(in crate::app::task::external_merge) fn settlement_met(
    stored: &Stored,
    task_id: &str,
    observed: &[ObservedEvidence],
) -> Option<MetByPipelineRecord> {
    let history = task::get_task_history(stored, task_id).ok()?;
    UnmetCriteriaReport::current_unmet(&history)
        .ok()
        .flatten()?
        .settle_with(observed)
        .met
}

/// The pre-merge evidence Orbit recorded for the merges it made of
/// `task_id`'s delivery pull requests. Each binds to one pull request, head
/// and merge commit, so a settlement admits only the entries matching the
/// merge it verifies. Unreadable history yields none: the criteria it would
/// prove keep holding.
pub(in crate::app::task::external_merge) fn recorded_pre_merge(
    stored: &Stored,
    task_id: &str,
) -> Vec<HeadObservedEvidence> {
    task::get_task_history(stored, task_id)
        .map(|history| HeadObservedEvidence::recorded(&history, task::SYSTEM_ACTOR_LABEL))
        .unwrap_or_default()
}

/// The criteria a settlement hold leaves open that `observed` still proves
/// and that no record holds yet, so a settlement that stays in its status
/// records them. `None` when the post-deploy criteria are not all met: that
/// hold names more than the implementer's report.
pub(in crate::app::task::external_merge) fn proven_while_held(
    rt: &Stored,
    task_id: &str,
    observed: &[ObservedEvidence],
) -> Option<MetByPipelineRecord> {
    let task = task::get_task(rt, task_id).ok()?;
    ensure_post_deploy_criteria_met(rt, &task).ok()?;
    settlement_met(rt, task_id, observed)
}
