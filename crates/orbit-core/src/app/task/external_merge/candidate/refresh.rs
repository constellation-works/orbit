//! The settlement candidate a delivery refresh builds from a task, its history and its claims.

use orbit_store::TaskV2Store;
use orbit_store::contract::{
    AdmissionIdentity, AdmissionLookup, ClaimInspection, ExecutionClaimPhase,
};
use orbit_types::task::{
    GITHUB_PR_EXTERNAL_REF_SYSTEM, Task, TaskHistoryEntry, TaskStatus, reopening_hold_reason,
    reopening_holds,
};
use orbit_types::workflow::handoff::{
    AcceptedHandoff, HandoffAuthorizationSource, HandoffDelivery, LandingAttempt,
    LandingAttemptState, LandingStartState, LandingStopEvidence,
};
use orbit_types::workflow::{
    MetByPipelineRecord, ObservedEvidence, PostHandoffEvidence, UnmetCriteriaReport,
    current_completion_hold,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

use super::landing::settlement_hold_detail;
use crate::app::port::{TaskDistributed, TaskJob};
use crate::app::task;
use crate::app::task::HandoffReceipt;
use crate::app::task::TaskDistributedPort;
use crate::app::task::TaskPublicationPort;
use crate::app::task::ensure_post_deploy_criteria_met;
use crate::app::task::execution_claim_phase_label;
use crate::app::task::external_merge::base_ci_scope::criteria_missing_scope;
use crate::app::task::external_merge::entry::backlog_delivery;
use crate::app::task::external_merge::interrupted;
use crate::app::task::external_merge::land::anticipated_landing_evidence;
use crate::app::task::external_merge::manual_link::{self, LinkedManualDelivery};
use crate::app::task::external_merge::model::{
    BacklogDelivery, HeadObservedEvidence, SETTLEABLE_STATUSES,
};
use crate::app::task::external_merge::persistence::OwnerPublicationRevision;
use crate::app::task::external_merge::refusal::reason;
use crate::app::task::external_merge::refusal::{
    MergeSettlementRefusalCode, hold_refusal_already_recorded,
};
use crate::app::task::unsettled_claim_reason;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::task_pr_forge::MergedPullRequest;

/// Why a task with no recorded pull request is not a candidate.
const NO_DELIVERY_PULL_REQUEST: &str = "Orbit recorded no delivery pull request for it";

/// Lazily-read claim ledger shared by one settlement pass: the outer
/// `None` means not read yet, the inner `None` means the read failed.
pub(in crate::app::task::external_merge) type SettlementClaimsCache =
    Option<Option<Vec<ClaimInspection>>>;

/// A task that may settle, with the PRs that may have delivered it.
pub(in crate::app::task::external_merge) struct Candidate {
    pub(in crate::app::task::external_merge) task: Task,
    /// Accepted handoff and released claim PRs, each with its landing branch.
    pub(super) follower_prs: BTreeMap<u64, String>,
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
struct StandingTaskHold {
    reason: String,
    until: String,
    set_by: String,
    release_command: String,
}

/// A standing unapproved completion hold blocking retry under automatic
/// workspace authorization.
#[derive(Debug, Clone)]
struct StandingCompletionHold {
    summary: String,
    approve_and_merge: bool,
    task_hold: Option<StandingTaskHold>,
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
    completion_hold: Option<StandingCompletionHold>,
    /// The `orbit task retry-handoff` command for the stopped attempt.
    retry_command: String,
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
struct UnsettledHandoffState {
    accepted: AcceptedHandoff,
    /// The handoff's landing start request state, `None` when it has none.
    authority: Option<LandingStartState>,
    attempt: Option<LandingAttempt>,
}

/// Locally observed prerequisites for returning an unclaimed `blocked` task
/// with a readable unmet-criteria hold back to work.
pub(super) struct BlockedRecoveryContext {
    pub(super) needs_plan: bool,
    pub(super) has_published_pr: bool,
    pub(super) local_backlog_refusal: Option<String>,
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
fn merge_verified_on_write() -> ObservedEvidence {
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

/// The pass-shared ledger, reading it on first use. `None` when the
/// ledger cannot be read; callers keep their own failure semantics.
fn settlement_claims<'a>(
    rt: &Stored,
    cache: &'a mut SettlementClaimsCache,
) -> Option<&'a [ClaimInspection]> {
    if cache.is_none() {
        *cache = Some(rt.stores().tasks().inspect_execution_claims().ok());
    }
    cache.as_ref().and_then(|claims| claims.as_deref())
}

/// `task` as a settlement candidate, or why it is not one. `pre_merge` is
/// the post-handoff evidence the caller's landing step checks, or checked,
/// before the merge; see [`settlement_candidate_with_claims`].
pub(in crate::app::task::external_merge) fn settlement_candidate(
    rt: &Run,
    task: Task,
    carried: &BTreeSet<String>,
    pre_merge: &[ObservedEvidence],
    stage: SettlementStage,
) -> Result<Candidate, String> {
    let mut cache = None;
    settlement_candidate_with_claims(rt, task, carried, pre_merge, stage, &mut cache)
}

/// [`settlement_candidate`] reusing `cache`'s one ledger read.
///
/// Every settlement verifies the merge before it writes, so a `partial`
/// criterion owed to the merge does not refuse the candidate, nor does one
/// owed to `pre_merge` evidence, nor does a hold that leaves one of them
/// unrecorded, when `stage` is [`SettlementStage::PostMerge`]. Nor does a
/// hold refuse what the merged head's checks decide where the write reads
/// them: an interrupted completion or a preserved backlog delivery after the
/// merge, an authenticated replacement, and a linked delivery in a targeted settlement. A
/// [`SettlementStage::PreMerge`] selection refuses every hold, so a landing
/// never merges an open pull request that leaves any criterion open. The
/// write rechecks against the evidence it actually observed. A stopped
/// handoff anticipates the kinds its claim settlement reads on the merge; a
/// revoked one anticipates nothing.
pub(in crate::app::task::external_merge) fn settlement_candidate_with_claims(
    rt: &Run,
    task: Task,
    carried: &BTreeSet<String>,
    pre_merge: &[ObservedEvidence],
    stage: SettlementStage,
    claims_cache: &mut SettlementClaimsCache,
) -> Result<Candidate, String> {
    if !SETTLEABLE_STATUSES.contains(&task.status) {
        return Err(format!(
            "it is '{}'; only a blocked, in-progress, review or backlog task with a preserved delivery settles",
            task.status
        ));
    }
    if task.status == TaskStatus::Review
        && reopening_holds(&task::get_task_history(rt.stored(), &task.id).map_err(reason)?)
    {
        return Err(reopening_hold_reason(&task.id));
    }
    let backlog_delivery = if task.status == TaskStatus::Backlog {
        Some(backlog_delivery(rt, &task).map_err(reason)?)
    } else {
        None
    };
    if let Some(live) = task::live_task_run(rt.stored(), &task) {
        return Err(format!(
            "{live}; wait for its current step and check the owning run before retrying"
        ));
    }
    if carried.contains(&task.id) {
        return Err(
            "a live `run auto` leaf carries it; that run lands or fails the task itself"
                .to_string(),
        );
    }
    let claims = settlement_claims(rt.stored(), claims_cache);
    if stage == SettlementStage::PreMerge
        && matches!(backlog_delivery, Some(BacklogDelivery::OwnerPublication(_)))
        && let Some(claim) = task::unsettled_task_claim_with_claims(&task, claims)?
    {
        return Err(unsettled_claim_reason(&claim));
    }
    let revoked = merged_handoff_with_claims(
        rt.stored(),
        &task,
        claims,
        stage != SettlementStage::PreMerge,
    )?;
    let interrupted_completion =
        revoked.is_none() && interrupted::interrupted_completion(rt, &task).map_err(reason)?;
    let mut anticipated: Vec<ObservedEvidence> = match &revoked {
        Some(_) if stage == SettlementStage::PreMerge => Vec::new(),
        // Unreadable history anticipates nothing; the hold below names it.
        Some(handoff) => task::get_task_history(rt.stored(), &task.id)
            .map(|history| handoff.anticipated_evidence(&history))
            .unwrap_or_default(),
        None => std::iter::once(merge_verified_on_write())
            .chain(pre_merge.iter().cloned())
            .collect(),
    };
    // A manual link settles only a task none of these three already decides.
    let linked = if revoked.is_none() && backlog_delivery.is_none() && !interrupted_completion {
        manual_link::standing_manual_link(rt, &task)
    } else {
        Ok(None)
    };
    let has_stopped_publication = stage != SettlementStage::PreMerge
        && revoked.is_none()
        && backlog_delivery.is_none()
        && !interrupted_completion
        && TaskJob(rt)
            .stopped_publication_for_settlement(&task)
            .ok()
            .flatten()
            .is_some();
    // A publication, an accepted handoff or a standing link can verify the
    // delivered head. Ask the forge before applying the legacy criteria gate.
    if stage != SettlementStage::PreMerge
        && (revoked.is_some()
            || backlog_delivery.is_some()
            || interrupted_completion
            || has_stopped_publication
            || matches!(linked, Ok(Some(_))))
    {
        return build_settlement_candidate(
            rt,
            task,
            claims,
            backlog_delivery,
            revoked,
            interrupted_completion,
            linked,
        );
    }
    if stage != SettlementStage::PreMerge {
        revoked_handoff_with_claims(rt.stored(), &task, claims)?;
    }
    let mut hold =
        settlement_hold_detail(rt, &task.id, task.status, revoked.as_ref(), &anticipated);
    if hold.is_some() && revoked.is_none() {
        // A merge Orbit made after observing its required checks recorded
        // that evidence; the write admits it only for that same merge.
        let recorded = recorded_pre_merge(rt.stored(), &task.id);
        if !recorded.is_empty() {
            anticipated.extend(recorded.iter().map(|bound| bound.evidence().clone()));
            hold = settlement_hold_detail(rt, &task.id, task.status, None, &anticipated);
        }
    }
    if let Some(owed) = hold {
        // A held task still settles far enough to record the criteria the
        // verified merge proves, so it stays a candidate when one is unrecorded.
        // The write verifies the merge before it records anything. A landing
        // has not merged yet, so it keeps every hold.
        // A targeted settlement also goes on when the report owes base CI
        // without a scope: its refusal shows the base CI of the merge, so the
        // merge is read and verified first.
        let nothing_to_prove = stage == SettlementStage::PreMerge
            || ((revoked.is_some()
                || proven_while_held(rt.stored(), &task.id, &anticipated).is_none())
                && !(stage == SettlementStage::PostMerge
                    && owed.code == MergeSettlementRefusalCode::UnmetCriteriaHeld
                    && !criteria_missing_scope(rt.stored(), &task.id).is_empty()));
        if nothing_to_prove {
            if stage != SettlementStage::PostMergeSweep {
                return Err(owed.message);
            }
            // Keep a held task in the sweep only until this hold has been
            // recorded against its current delivery PR, so later sweeps do not
            // re-poll the forge for an already-recorded hold.
            let candidate = build_settlement_candidate(
                rt,
                task,
                claims,
                backlog_delivery,
                revoked,
                interrupted_completion,
                linked,
            )?;
            let refusal_pr = candidate.settlement_pr_numbers().first().copied();
            if refusal_pr.is_some_and(|pr| {
                task::get_task_history(rt.stored(), &candidate.task.id)
                    .map(|history| {
                        hold_refusal_already_recorded(
                            &history,
                            candidate.task.status,
                            pr,
                            None,
                            owed.code,
                            &owed.message,
                        )
                    })
                    .unwrap_or(false)
            }) {
                return Err(owed.message);
            }
            return Ok(candidate);
        }
    }
    build_settlement_candidate(
        rt,
        task,
        claims,
        backlog_delivery,
        revoked,
        interrupted_completion,
        linked,
    )
}

/// [`build_candidate`] for a settlement, which also follows `linked`, the
/// operator's manual delivery link or why it went stale. A stopped or revoked
/// handoff, a preserved backlog delivery and an interrupted completion settle
/// only from their own pull request, so they carry none. A stale link refuses
/// the task only when Orbit recorded no delivery of its own.
fn build_settlement_candidate(
    rt: &Run,
    task: Task,
    claims: Option<&[ClaimInspection]>,
    backlog_delivery: Option<BacklogDelivery>,
    revoked: Option<RevokedHandoff>,
    interrupted_completion: bool,
    linked: Result<Option<LinkedManualDelivery>, String>,
) -> Result<Candidate, String> {
    let (manual_link, stale) = match linked {
        Ok(linked) => (linked, None),
        Err(stale) => (None, Some(stale)),
    };
    let id = task.id.clone();
    build_candidate(
        rt.stored().stores().tasks(),
        task,
        claims,
        backlog_delivery,
        revoked,
        interrupted_completion,
        manual_link,
    )
    .map_err(|reason| {
        if reason != NO_DELIVERY_PULL_REQUEST {
            return reason;
        }
        stale.unwrap_or_else(|| {
            format!(
                "{reason}; when its pull request was opened by hand, an operator links it \
                 with `orbit task update {id} --delivery-pr <number> --delivery-head <commit>` \
                 (see `orbit task update --help`)"
            )
        })
    })
}

/// `task` as a refresh candidate (held/blocked or review delivery PR with
/// no live run or active claim owning it), or why it cannot be refreshed.
pub(in crate::app::task::external_merge) fn refresh_candidate(
    rt: &Stored,
    task: Task,
    carried: &BTreeSet<String>,
) -> Result<Candidate, String> {
    if !matches!(task.status, TaskStatus::Review | TaskStatus::Blocked) {
        return Err(format!(
            "it is '{}'; only a held (blocked) or review delivery task can be refreshed",
            task.status
        ));
    }
    if let Some(live) = task::live_task_run(rt, &task) {
        return Err(format!("{live}; that run owns the delivery pull request"));
    }
    if carried.contains(&task.id) {
        return Err(
            "a live `run auto` leaf carries it; that run owns the delivery pull request"
                .to_string(),
        );
    }
    let mut claims_cache = None;
    let claims = settlement_claims(rt, &mut claims_cache);
    let handoff = refresh_handoff_with_claims(rt, &task, claims)?;
    build_candidate(
        rt.stores().tasks(),
        task,
        claims,
        None,
        handoff,
        false,
        None,
    )
}

/// Assembles a candidate for `task` with its follower PRs: the single
/// revoked handoff's PR when there is one, else the released and accepted
/// claim PRs. Refuses a candidate that has no delivery PR at all, recorded
/// or linked by an operator.
fn build_candidate(
    tasks: &TaskV2Store,
    task: Task,
    claims: Option<&[ClaimInspection]>,
    backlog_delivery: Option<BacklogDelivery>,
    revoked: Option<RevokedHandoff>,
    interrupted_completion: bool,
    manual_link: Option<LinkedManualDelivery>,
) -> Result<Candidate, String> {
    let follower_prs = match &revoked {
        Some(revoked) => BTreeMap::from([(revoked.pull_request, revoked.landing_branch.clone())]),
        None => {
            let mut prs = released_claim_pull_requests_with_claims(tasks, &task.id, claims);
            prs.extend(task::accepted_handoff_pull_requests_with_claims(
                tasks, &task.id, claims,
            ));
            prs
        }
    };
    let candidate = Candidate {
        task,
        follower_prs,
        backlog_delivery,
        revoked,
        interrupted_completion,
        manual_link,
    };
    if candidate.settlement_pr_numbers().is_empty() {
        return Err(NO_DELIVERY_PULL_REQUEST.to_string());
    }
    Ok(candidate)
}

/// Reads the accepted handoff and its landing authority and attempt for an
/// unsettled `claim`, refusing an unresolved merge intent. The caller has
/// already admitted the claim's phase and applies its own authority checks.
fn load_unsettled_handoff_state(
    tasks: &TaskV2Store,
    claim: &ClaimInspection,
    unsettled: &str,
) -> Result<UnsettledHandoffState, String> {
    let unreadable = |_| format!("{unsettled}, and its handoff cannot be read");
    let accepted = tasks
        .find_accepted_handoff(&claim.claim.claim_id)
        .map_err(unreadable)?
        .ok_or_else(|| format!("{unsettled}, and it has no accepted handoff"))?;
    if claim.unresolved_merge_intent.is_some() {
        return Err(format!(
            "{unsettled}, and its merge intent is unresolved; reconcile that merge first"
        ));
    }
    let authority = tasks
        .landing_start_requests()
        .map_err(unreadable)?
        .into_iter()
        .find(|request| request.handoff_id == accepted.handoff_id)
        .map(|request| request.state);
    let attempt = tasks
        .landing_attempts()
        .map_err(unreadable)?
        .into_iter()
        .find(|attempt| attempt.handoff_id == accepted.handoff_id);
    Ok(UnsettledHandoffState {
        accepted,
        authority,
        attempt,
    })
}

/// The task's unsettled claim when it is a held/stopped/revoked or
/// unapproved handoff with no live landing job owning it; `None` when it
/// has no unsettled claim; or why a live claim refuses refresh.
fn refresh_handoff_with_claims(
    rt: &Stored,
    task: &Task,
    claims: Option<&[ClaimInspection]>,
) -> Result<Option<RevokedHandoff>, String> {
    let Some(claim) = task::unsettled_task_claim_with_claims(task, claims)? else {
        return Ok(None);
    };
    let unsettled = unsettled_claim_reason(&claim);
    if claim.claim.phase != ExecutionClaimPhase::HandedOff {
        return Err(format!(
            "{unsettled}; that live claim owns the delivery pull request"
        ));
    }
    let UnsettledHandoffState {
        accepted,
        authority,
        attempt,
    } = load_unsettled_handoff_state(rt.stores().tasks(), &claim, &unsettled)?;
    if attempt
        .as_ref()
        .is_some_and(|attempt| attempt.state == LandingAttemptState::Dispatched)
    {
        return Err(format!(
            "{unsettled}: an owner landing job is live on its pull request"
        ));
    }
    match authority {
        Some(LandingStartState::Completed) => {
            return Err(format!(
                "{unsettled}: its handoff's landing already completed"
            ));
        }
        Some(LandingStartState::Pending)
            if !attempt
                .as_ref()
                .is_some_and(|attempt| attempt.state == LandingAttemptState::Stopped) =>
        {
            return Err(format!(
                "{unsettled}: its handoff's owner landing is pending"
            ));
        }
        None | Some(LandingStartState::Revoked) | Some(LandingStartState::Pending) => {}
    }
    let retry_command = stopped_retry_command(rt, &accepted, attempt.as_ref());
    let operator_approved = operator_approved(rt, &accepted);
    let candidate = accepted.handoff.candidate.clone();
    let HandoffDelivery::PullRequest { number } = candidate.delivery else {
        return Err(format!(
            "{unsettled}: its handoff delivered no pull request"
        ));
    };
    Ok(Some(RevokedHandoff {
        claim_id: claim.claim.claim_id,
        handoff_id: accepted.handoff_id.clone(),
        pull_request: number,
        landing_branch: candidate.landing_branch.clone(),
        candidate: (authority == Some(LandingStartState::Pending)).then(|| candidate.clone()),
        accepted,
        operator_approved,
        stopped_reason: None,
        completion_hold: None,
        retry_command,
    }))
}

/// The task's unsettled claim as a stopped or revoked handoff that may
/// settle, `None` when it has no unsettled claim, or why its claim refuses.
pub(in crate::app::task::external_merge) fn revoked_handoff_with_claims(
    rt: &Stored,
    task: &Task,
    claims: Option<&[ClaimInspection]>,
) -> Result<Option<RevokedHandoff>, String> {
    merged_handoff_with_claims(rt, task, claims, false)
}

fn merged_handoff_with_claims(
    rt: &Stored,
    task: &Task,
    claims: Option<&[ClaimInspection]>,
    post_merge: bool,
) -> Result<Option<RevokedHandoff>, String> {
    let Some(claim) = task::unsettled_task_claim_with_claims(task, claims)? else {
        return Ok(None);
    };
    let unsettled = unsettled_claim_reason(&claim);
    let phase = execution_claim_phase_label(claim.claim.phase);
    if claim.claim.phase != ExecutionClaimPhase::HandedOff {
        if post_merge {
            return Ok(None);
        }
        return Err(format!(
            "{unsettled}; that run lands or fails the task itself; if the attempt is over, \
             recover it with `orbit task recover-claim {} --phase {phase} --status blocked --reason <reason> \
             --request <key>` (see `orbit task recover-claim --help`)",
            claim.claim.claim_id
        ));
    }
    let UnsettledHandoffState {
        accepted,
        authority,
        attempt,
    } = load_unsettled_handoff_state(rt.stores().tasks(), &claim, &unsettled)?;
    match authority {
        Some(LandingStartState::Revoked) => {}
        None if post_merge => {}
        None => {
            return Err(format!(
                "{unsettled}: its handoff awaits completion approval, which completes it; \
                 to withdraw it instead, use `orbit task revoke-handoff {} --candidate \
                 <commit> --base <commit> --reason <reason> --request <key>`, then \
                 `orbit task recover-claim {} --phase {phase} --status blocked --reason <reason> --request \
                 <key>`",
                accepted.handoff_id, claim.claim.claim_id
            ));
        }
        Some(LandingStartState::Pending)
            if post_merge
                || attempt
                    .as_ref()
                    .is_some_and(|attempt| attempt.state == LandingAttemptState::Stopped) => {}
        Some(LandingStartState::Pending) => {
            return Err(format!(
                "{unsettled}: its handoff holds completion authority, and the owner's \
                 landing job completes it; to withdraw it instead, use `orbit task \
                 revoke-handoff {} --candidate <commit> --base <commit> --reason <reason> \
                 --request <key>`, then `orbit task recover-claim {} --phase {phase} --status blocked \
                 --reason <reason> --request <key>`",
                accepted.handoff_id, claim.claim.claim_id
            ));
        }
        Some(LandingStartState::Completed) => {
            return Err(format!(
                "{unsettled}: its handoff's landing already completed"
            ));
        }
    }
    if attempt
        .as_ref()
        .is_some_and(|attempt| attempt.state == LandingAttemptState::Dispatched)
    {
        return Err(format!(
            "{unsettled}: an owner landing job still carries its revoked handoff"
        ));
    }
    let retry_command = stopped_retry_command(rt, &accepted, attempt.as_ref());
    let operator_approved = operator_approved(rt, &accepted);
    let completion_hold = if authority == Some(LandingStartState::Pending) && !operator_approved {
        standing_completion_hold(rt, task, &claim, &accepted, attempt.as_ref(), &unsettled)?
    } else {
        None
    };
    let candidate = accepted.handoff.candidate.clone();
    let HandoffDelivery::PullRequest { number } = candidate.delivery else {
        return Err(format!(
            "{unsettled}: its revoked handoff delivered no pull request; recover the claim \
             to blocked or backlog with `orbit task recover-claim {} --phase {phase} --status blocked \
             --reason <reason> --request <key>`",
            claim.claim.claim_id
        ));
    };
    Ok(Some(RevokedHandoff {
        claim_id: claim.claim.claim_id,
        handoff_id: accepted.handoff_id.clone(),
        pull_request: number,
        landing_branch: candidate.landing_branch.clone(),
        candidate: (authority == Some(LandingStartState::Pending)).then(|| candidate.clone()),
        accepted,
        operator_approved,
        stopped_reason: (authority == Some(LandingStartState::Pending))
            .then(|| attempt.and_then(|attempt| attempt.evidence))
            .flatten()
            .map(|evidence| match LandingStopEvidence::parse(&evidence) {
                LandingStopEvidence::JsonString { decoded, .. } => decoded,
                other => other.operator_reason().to_string(),
            }),
        completion_hold,
        retry_command,
    }))
}

fn is_current_claim(history: &[TaskHistoryEntry], claim_id: &str) -> bool {
    history
        .iter()
        .rev()
        .find(|entry| entry.event == "pulled_by")
        .and_then(|entry| serde_json::from_str::<Value>(entry.note.as_deref()?).ok())
        .is_some_and(|note| note["claim_id"].as_str() == Some(claim_id))
}

fn standing_completion_hold(
    rt: &Stored,
    task: &Task,
    claim: &ClaimInspection,
    accepted: &AcceptedHandoff,
    attempt: Option<&LandingAttempt>,
    unsettled: &str,
) -> Result<Option<StandingCompletionHold>, String> {
    let history = task::get_task_history(rt, &task.id)
        .map_err(|error| format!("{unsettled}: its history cannot be read: {error}"))?;
    let Some(hold) = current_completion_hold(task.status, &history) else {
        return Ok(None);
    };
    let task_hold = task.hold.as_ref().map(|hold| StandingTaskHold {
        reason: hold.reason.clone(),
        until: hold.until.clone(),
        set_by: hold.set_by.clone(),
        release_command: format!("orbit task update {} --release-hold", task.id),
    });
    let coordination = rt.stores().task_coordination();
    let Ok(auth) = coordination.observe_current_landing_authorization(accepted) else {
        return Ok(Some(StandingCompletionHold {
            summary: hold.summary(),
            approve_and_merge: false,
            task_hold,
        }));
    };
    if matches!(auth.source, HandoffAuthorizationSource::Operator) {
        return Ok(None);
    }
    let approval = coordination.observe_approved_completion_hold(&auth);
    if matches!(&approval, Ok(Some(approved)) if approved == hold) {
        return Ok(None);
    }
    let approve_and_merge = matches!(approval, Ok(None))
        && is_current_claim(&history, &claim.claim.claim_id)
        && !claim.landing_invalidated
        && claim.unresolved_merge_intent.is_none()
        && task.hold.is_none()
        && matches!(
            accepted.handoff.candidate.delivery,
            HandoffDelivery::PullRequest { .. }
        )
        && matches!(
            &auth.source,
            HandoffAuthorizationSource::OwnerPolicy { reference }
                if TaskDistributed(rt.base())
                    .external_merge_completion_authority()
                    .as_ref()
                    == Some(reference)
        )
        && attempt.is_some_and(|attempt| {
            attempt.state == LandingAttemptState::Stopped
                && attempt.job_run_id.as_ref() == Some(&hold.run_id)
        });
    Ok(Some(StandingCompletionHold {
        summary: hold.summary(),
        approve_and_merge,
        task_hold,
    }))
}

/// Whether the handoff's standing completion authority is an operator's own
/// approval. Absent, revoked or unreadable authority is not.
pub(crate) fn operator_approved(rt: &Stored, accepted: &AcceptedHandoff) -> bool {
    rt.stores()
        .task_coordination()
        .current_landing_authorization(accepted)
        .is_ok_and(|authorization| {
            matches!(authorization.source, HandoffAuthorizationSource::Operator)
        })
}

/// The retry command a stopped handoff's refusal names on this owner.
fn stopped_retry_command(
    rt: &Stored,
    accepted: &AcceptedHandoff,
    attempt: Option<&LandingAttempt>,
) -> String {
    let workspace = rt
        .base()
        .workspace_id()
        .unwrap_or_else(|_| "<owner-workspace-id>".into());
    let landing = attempt.and_then(|attempt| task::StoppedLanding::of(accepted, attempt));
    task::retry_handoff_command(&workspace, landing.as_ref())
}

/// PRs kept with this task's released or failed claim candidates. The
/// original admission must still prove which branch each claim targeted;
/// missing, expired or unreadable receipts contribute no authority.
pub(super) fn released_claim_pull_requests_with_claims(
    tasks: &TaskV2Store,
    task_id: &str,
    claims: Option<&[ClaimInspection]>,
) -> BTreeMap<u64, String> {
    let Some(claims) = claims else {
        return BTreeMap::new();
    };
    claims
        .iter()
        .filter(|state| {
            state.claim.task_id == task_id
                && matches!(
                    state.claim.phase,
                    ExecutionClaimPhase::Revoked | ExecutionClaimPhase::Failed
                )
        })
        .filter_map(|state| {
            let number = state
                .preserved_candidate
                .as_ref()?
                .candidate
                .pull_request
                .as_ref()?
                .parse::<u64>()
                .ok()?;
            let claim = state.claim.clone();
            let AdmissionLookup::Found { receipt, .. } = tasks
                .lookup_admission(
                    &AdmissionIdentity::trusted_local(claim.executed_on.clone()),
                    &claim.request_id,
                )
                .ok()?
            else {
                return None;
            };
            let original = receipt.claim.as_ref()?;
            if original.claim_id != claim.claim_id
                || original.task_id != task_id
                || original.request_id != claim.request_id
                || original.executed_on != claim.executed_on
                || receipt.machine_id != claim.executed_on.machine_id
                || receipt.request.request_id != claim.request_id
                || receipt.request.ship.landing_branch.trim().is_empty()
            {
                return None;
            }
            Some((number, receipt.request.ship.landing_branch))
        })
        .collect()
}
