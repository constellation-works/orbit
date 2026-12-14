use orbit_common::OrbitError;
use orbit_store::TaskV2Store;
use orbit_store::contract::{
    AdmissionIdentity, AdmissionLookup, ClaimInspection, ExecutionClaimPhase,
};
use orbit_types::task::{
    GITHUB_PR_EXTERNAL_REF_SYSTEM, Task, TaskHistoryEntry, TaskStatus,
    names_task_delivery_pull_request,
};
use orbit_types::workflow::handoff::{
    AcceptedHandoff, HandoffDelivery, LandingAttempt, LandingAttemptState, LandingStartState,
    LandingStopEvidence,
};
use orbit_types::workflow::{
    ConventionTemplate, MetByPipelineRecord, ObservedEvidence, PostHandoffEvidence,
    UnmetCriteriaReport,
};
use serde_json::Value;
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};

use super::entry::backlog_delivery;
use super::model::{BacklogDelivery, HeadObservedEvidence, SETTLEABLE_STATUSES};
use super::persistence::OwnerPublicationRevision;
use super::persistence::owner_publication_revision;
use crate::app::task;
use crate::app::task::unsettled_claim_reason;
use crate::app::task::{TaskPublicationPort, TaskReviewPort, TaskRunReadPort};
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::task_pr_forge::{ForgePullRequest, MergedPullRequest};

/// A task that may settle, with the PRs that may have delivered it.
pub(super) struct Candidate {
    pub(super) task: Task,
    /// Accepted handoff and released claim PRs, each with its landing branch.
    follower_prs: BTreeMap<u64, String>,
    pub(super) backlog_delivery: Option<BacklogDelivery>,
    /// The task's handed-off claim whose landing stopped or whose completion
    /// authority was revoked. Only its candidate PR settles it with the claim.
    pub(super) revoked: Option<RevokedHandoff>,
    pub(super) interrupted_completion: bool,
}

impl Candidate {
    /// Every PR Orbit recorded for the task, newest first. A stopped or revoked
    /// handoff's task has exactly one: the handoff's candidate PR.
    pub(super) fn pr_numbers(&self) -> Vec<u64> {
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
}

/// A `handed_off` claim whose owner landing stopped or whose completion
/// authority an operator revoked, with the PR that handoff delivered.
#[derive(Debug, Clone)]
pub(super) struct RevokedHandoff {
    pub(super) claim_id: String,
    pub(super) handoff_id: String,
    pub(super) pull_request: u64,
    pub(super) landing_branch: String,
    /// A stopped authorized handoff needs independent candidate/head verification.
    pub(super) candidate: Option<orbit_types::workflow::handoff::HandoffCandidate>,
    /// The latest stopped attempt's readable cause, when authority is pending.
    pub(super) stopped_reason: Option<String>,
}

impl RevokedHandoff {
    pub(super) fn handoff_landing_refusal(&self) -> String {
        if self.candidate.is_some() {
            format!(
                "its owner landing stopped: {}; its handoff still holds completion authority. \
                 Resume it with the owner's Retry landing action or `orbit task retry-handoff` \
                 (see `orbit task retry-handoff --help`)",
                self.stopped_reason
                    .as_deref()
                    .unwrap_or("no readable stop reason was recorded")
            )
        } else {
            "an operator revoked its handoff's completion authority".to_string()
        }
    }
}

/// The merged pull request that delivered a candidate.
pub(super) struct DeliveryLanding {
    pub(super) merged: MergedPullRequest,
    pub(super) owner_revision: Option<OwnerPublicationRevision>,
    /// The verified starting head (the published head, or the authenticated
    /// final candidate of an accepted complete review) when the pull request
    /// merged at a clean base refresh of that head rather than at the head.
    pub(super) refreshed_from: Option<String>,
}

impl DeliveryLanding {
    fn exact(merged: MergedPullRequest) -> Self {
        Self {
            merged,
            owner_revision: None,
            refreshed_from: None,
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
struct BlockedRecoveryContext {
    needs_plan: bool,
    has_published_pr: bool,
    local_backlog_refusal: Option<String>,
}

/// Lazily-read claim ledger shared by one settlement pass: the outer
/// `None` means not read yet, the inner `None` means the read failed.
pub(super) type SettlementClaimsCache = Option<Option<Vec<ClaimInspection>>>;

/// Whether a settlement candidate is selected before or after its pull
/// request merged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SettlementStage {
    /// The pull request is still open and a landing step would merge it, so
    /// any criterion the anticipated evidence leaves open refuses it.
    PreMerge,
    /// The pull request is merged, or the write verifies the merge before it
    /// records anything, so a hold that leaves a merge-proven criterion
    /// unrecorded still admits the candidate.
    PostMerge,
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
pub(super) fn settlement_candidate(
    rt: &Run,
    task: Task,
    carried: &BTreeSet<String>,
    pre_merge: &[ObservedEvidence],
    stage: SettlementStage,
) -> Result<Candidate, String> {
    let mut cache = None;
    settlement_candidate_with_claims(rt, task, carried, pre_merge, stage, &mut cache)
}

/// The required-checks evidence a landing step checks before it asks the
/// forge to merge, anticipated while it selects the candidate.
pub(super) fn landing_checks_required() -> ObservedEvidence {
    ObservedEvidence::new(
        PostHandoffEvidence::RequiredChecks,
        "the landing checks every required check passed before it merges",
    )
}

/// The merge a settlement verified, as post-handoff evidence.
pub(super) fn merged_evidence(landing: &MergedPullRequest) -> ObservedEvidence {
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
pub(super) fn settlement_met(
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
pub(super) fn recorded_pre_merge(stored: &Stored, task_id: &str) -> Vec<HeadObservedEvidence> {
    task::get_task_history(stored, task_id)
        .map(|history| HeadObservedEvidence::recorded(&history, task::SYSTEM_ACTOR_LABEL))
        .unwrap_or_default()
}

/// The criteria a settlement hold leaves open that `observed` still proves
/// and that no record holds yet, so a settlement that stays in its status
/// records them. `None` when the post-deploy criteria are not all met: that
/// hold names more than the implementer's report.
pub(super) fn proven_while_held(
    rt: &Stored,
    task_id: &str,
    observed: &[ObservedEvidence],
) -> Option<MetByPipelineRecord> {
    let task = task::get_task(rt, task_id).ok()?;
    crate::app::task::ensure_post_deploy_criteria_met(rt, &task).ok()?;
    settlement_met(rt, task_id, observed)
}

/// `task` as a refresh candidate (held/blocked or review delivery PR with
/// no live run or active claim owning it), or why it cannot be refreshed.
pub(super) fn refresh_candidate(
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
    build_candidate(rt.stores().tasks(), task, claims, None, handoff, false)
}

/// Assembles a candidate for `task` with its follower PRs: the single
/// revoked handoff's PR when there is one, else the released and accepted
/// claim PRs. Refuses a candidate that has no delivery PR at all.
fn build_candidate(
    tasks: &TaskV2Store,
    task: Task,
    claims: Option<&[ClaimInspection]>,
    backlog_delivery: Option<BacklogDelivery>,
    revoked: Option<RevokedHandoff>,
    interrupted_completion: bool,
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
    };
    if candidate.pr_numbers().is_empty() {
        return Err("Orbit recorded no delivery pull request for it".to_string());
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
    let candidate = accepted.handoff.candidate;
    let HandoffDelivery::PullRequest { number } = candidate.delivery else {
        return Err(format!(
            "{unsettled}: its handoff delivered no pull request"
        ));
    };
    Ok(Some(RevokedHandoff {
        claim_id: claim.claim.claim_id,
        handoff_id: accepted.handoff_id,
        pull_request: number,
        landing_branch: candidate.landing_branch.clone(),
        candidate: (authority == Some(LandingStartState::Pending)).then_some(candidate),
        stopped_reason: None,
    }))
}

/// [`settlement_candidate`] reusing `cache`'s one ledger read.
///
/// Every settlement verifies the merge before it writes, so a `partial`
/// criterion owed to the merge does not refuse the candidate, nor does one
/// owed to `pre_merge` evidence, nor does a hold that leaves one of them
/// unrecorded, when `stage` is [`SettlementStage::PostMerge`]. A
/// [`SettlementStage::PreMerge`] selection refuses every hold, so a landing
/// never merges an open pull request that leaves any criterion open. The
/// write rechecks against the evidence it actually observed. A stopped or
/// revoked handoff anticipates nothing: its claim settlement records no
/// criterion met.
pub(super) fn settlement_candidate_with_claims(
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
    let backlog_delivery = if task.status == TaskStatus::Backlog {
        Some(backlog_delivery(rt, &task).map_err(super::refusal::reason)?)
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
    if matches!(backlog_delivery, Some(BacklogDelivery::OwnerPublication(_)))
        && let Some(claim) = task::unsettled_task_claim_with_claims(&task, claims)?
    {
        return Err(unsettled_claim_reason(&claim));
    }
    let revoked = revoked_handoff_with_claims(rt.stored(), &task, claims)?;
    let interrupted_completion = revoked.is_none()
        && super::interrupted::interrupted_completion(rt, &task).map_err(super::refusal::reason)?;
    let mut anticipated: Vec<ObservedEvidence> = match revoked {
        Some(_) => Vec::new(),
        None => std::iter::once(ObservedEvidence::new(
            PostHandoffEvidence::Merged,
            "the settlement verifies the merge before it writes",
        ))
        .chain(pre_merge.iter().cloned())
        .collect(),
    };
    if interrupted_completion && stage == SettlementStage::PostMerge {
        anticipated.extend(super::land::anticipated_landing_evidence(
            &task::get_task_history(rt.stored(), &task.id).map_err(super::refusal::reason)?,
        ));
    }
    let mut hold = settlement_hold(rt, &task.id, task.status, revoked.as_ref(), &anticipated);
    if hold.is_some() && revoked.is_none() {
        // A merge Orbit made after observing its required checks recorded
        // that evidence; the write admits it only for that same merge.
        let recorded = recorded_pre_merge(rt.stored(), &task.id);
        if !recorded.is_empty() {
            anticipated.extend(recorded.iter().map(|bound| bound.evidence().clone()));
            hold = settlement_hold(rt, &task.id, task.status, None, &anticipated);
        }
    }
    if let Some(owed) = hold {
        // A held task still settles far enough to record the criteria the
        // verified merge proves, so it stays a candidate when one is unrecorded.
        // The write verifies the merge before it records anything. A landing
        // has not merged yet, so it keeps every hold.
        if stage == SettlementStage::PreMerge
            || revoked.is_some()
            || proven_while_held(rt.stored(), &task.id, &anticipated).is_none()
        {
            return Err(owed);
        }
    }
    build_candidate(
        rt.stored().stores().tasks(),
        task,
        claims,
        backlog_delivery,
        revoked,
        interrupted_completion,
    )
}

/// The task's unsettled claim as a stopped or revoked handoff that may
/// settle, `None` when it has no unsettled claim, or why its claim refuses.
fn revoked_handoff_with_claims(
    rt: &Stored,
    task: &Task,
    claims: Option<&[ClaimInspection]>,
) -> Result<Option<RevokedHandoff>, String> {
    let Some(claim) = task::unsettled_task_claim_with_claims(task, claims)? else {
        return Ok(None);
    };
    let unsettled = unsettled_claim_reason(&claim);
    let phase = crate::app::task::execution_claim_phase_label(claim.claim.phase);
    if claim.claim.phase != ExecutionClaimPhase::HandedOff {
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
            if attempt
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
    let candidate = accepted.handoff.candidate;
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
        handoff_id: accepted.handoff_id,
        pull_request: number,
        landing_branch: candidate.landing_branch.clone(),
        candidate: (authority == Some(LandingStartState::Pending)).then_some(candidate),
        stopped_reason: (authority == Some(LandingStartState::Pending))
            .then(|| attempt.and_then(|attempt| attempt.evidence))
            .flatten()
            .map(|evidence| match LandingStopEvidence::parse(&evidence) {
                LandingStopEvidence::JsonString { decoded, .. } => decoded,
                other => other.operator_reason().to_string(),
            }),
    }))
}

/// PRs kept with this task's released or failed claim candidates. The
/// original admission must still prove which branch each claim targeted;
/// missing, expired or unreadable receipts contribute no authority.
fn released_claim_pull_requests_with_claims(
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

/// The delivery identities, or none when they cannot be read: only
/// recorded claim and accepted handoff pull requests then prove
/// themselves Orbit's.
pub(super) fn settlement_authors(rt: &Host, repo_root: &std::path::Path) -> Vec<String> {
    task::delivery_authors(rt.base(), rt.task_pr_forge(), repo_root).unwrap_or_else(|error| {
        tracing::warn!(
            target: "orbit.core.external_merge",
            error = %error,
            "could not read the delivery identity; only recorded claim and \
             accepted handoff pull requests can settle a task"
        );
        Vec::new()
    })
}

/// Every PR Orbit recorded for `task`, whether or not it may settle: those
/// on the task and those its accepted handoffs and kept claims delivered.
pub(super) fn recorded_pull_requests(rt: &Stored, task: &Task) -> BTreeSet<u64> {
    let claims = rt
        .stores()
        .tasks()
        .inspect_task_execution_claims(&task.id)
        .ok();
    let claims = claims.as_deref();
    let tasks = rt.stores().tasks();
    task.external_refs
        .iter()
        .filter(|reference| reference.system == GITHUB_PR_EXTERNAL_REF_SYSTEM)
        .filter_map(|reference| reference.id.parse::<u64>().ok())
        .chain(released_claim_pull_requests_with_claims(tasks, &task.id, claims).into_keys())
        .chain(
            task::accepted_handoff_pull_requests_with_claims(tasks, &task.id, claims).into_keys(),
        )
        .collect()
}

/// Whether a PR of `author` into `base` may deliver the candidate.
pub(super) fn delivers_candidate(
    rt: &Stored,
    candidate: &Candidate,
    number: u64,
    author: &str,
    base: &str,
    authors: &[String],
) -> bool {
    match candidate.follower_prs.get(&number) {
        Some(landing) => base == landing,
        None => {
            candidate.revoked.is_none()
                && authors.contains(&author.to_ascii_lowercase())
                && base == delivery_target_branch(rt, &candidate.task)
        }
    }
}

/// A stopped native publication, or else the newest recorded delivery
/// that proves itself through the existing claim and author checks.
///
/// Eligible non-backlog settlement accepts the exact published head, the
/// authenticated final candidate of an accepted complete review, or a
/// verified clean base refresh of either starting point. A preserved
/// backlog owner publication accepts only its exact published head. Any
/// other commit on these pinned publications does not settle.
pub(super) fn delivery_merge(
    rt: &Run,
    candidate: &Candidate,
    merged: &[MergedPullRequest],
    authors: &OnceCell<Vec<String>>,
) -> Result<Option<DeliveryLanding>, OrbitError> {
    let task = &candidate.task;
    let recorded = candidate.pr_numbers();
    let mut matching = merged
        .iter()
        .filter(|merged| recorded.contains(&merged.pull.number))
        .peekable();
    if matching.peek().is_none() {
        return Ok(None);
    }
    if matches!(
        candidate.backlog_delivery,
        Some(BacklogDelivery::OwnerPublication(_))
    ) {
        let task = task::get_task(rt.stored(), &task.id)?;
        let Some(owner_revision) = owner_publication_revision(rt, &task)? else {
            return Ok(None);
        };
        let proof = crate::app::port::TaskJob(rt).stopped_publication_identity(&task)?;
        return Ok(matching
            .find(|merged| {
                proof
                    .as_ref()
                    .is_some_and(|proof| proof.matches_exact_merge(merged))
            })
            .cloned()
            .map(|merged| DeliveryLanding {
                merged,
                owner_revision: Some(owner_revision),
                refreshed_from: None,
            }));
    }
    if candidate.revoked.is_none()
        && candidate.backlog_delivery.is_none()
        && let Some(proof) = crate::app::port::TaskJob(rt).stopped_publication_identity(task)?
    {
        let number = proof
            .number
            .parse::<u64>()
            .map_err(|_| super::refusal::refused(&task.id, "publication PR number is invalid"))?;
        let Some(merged) = matching.find(|merged| {
            merged.pull.number == number
                && Some(merged.url.as_str()) == proof.url.as_deref()
                && merged.pull.head_branch == proof.branch
                && merged.base_branch == proof.base_branch
        }) else {
            return Ok(None);
        };
        if merged.head_sha == proof.head {
            return Ok(Some(DeliveryLanding::exact(merged.clone())));
        }
        let reviewed = crate::app::port::TaskReview(rt).accepted_review_candidate(task)?;
        if reviewed.as_deref() == Some(&merged.head_sha) {
            return Ok(Some(DeliveryLanding::exact(merged.clone())));
        }
        // A base refresh (such as the forge's branch update) is measured
        // from the review's authenticated final candidate when one exists,
        // else from the published head. It settles only when every added
        // commit is a clean merge of target-branch commits. When that
        // candidate does not verify, the published head is tried alone.
        let refresh_from = reviewed.as_deref().unwrap_or(&proof.head);
        let verify = |head: &str| {
            orbit_engine::verify_merged_base_refresh(
                rt.base().env(),
                &rt.base().paths().repo_root,
                &orbit_engine::MergedBaseRefresh {
                    published_head: head,
                    merged_head: &merged.head_sha,
                    source_branch: &merged.pull.head_branch,
                    landing_branch: &merged.base_branch,
                    pull_request: number,
                    merge_commit: &merged.merge_commit,
                },
            )
        };
        return match verify(refresh_from)
            .map(|()| refresh_from)
            .or_else(|error| {
                if refresh_from != proof.head {
                    verify(&proof.head).map(|()| proof.head.as_str())
                } else {
                    Err(error)
                }
            }) {
            Ok(verified_from) => Ok(Some(DeliveryLanding {
                merged: merged.clone(),
                owner_revision: None,
                refreshed_from: Some(verified_from.to_string()),
            })),
            Err(error) => Err(super::refusal::refused(
                &task.id,
                &format!(
                    "pull request #{number} merged, but its refreshed head could not be verified: {error}"
                ),
            )),
        };
    }
    if candidate.interrupted_completion {
        return Err(super::refusal::refused(
            &task.id,
            "the interrupted run's publication could not be authenticated",
        ));
    }
    Ok(matching
        .filter(|merged| {
            names_delivery(
                &rt.base().settings().pr_settings().conventions.branch_name,
                merged,
                &task.id,
            )
        })
        .filter(|merged| {
            let authors: &[String] = if candidate.follower_prs.contains_key(&merged.pull.number) {
                &[]
            } else {
                authors.get_or_init(|| settlement_authors(rt.host(), &rt.base().paths().repo_root))
            };
            delivers_candidate(
                rt.stored(),
                candidate,
                merged.pull.number,
                &merged.pull.author,
                &merged.base_branch,
                authors,
            )
        })
        .max_by_key(|merged| merged.pull.number)
        .cloned()
        .map(DeliveryLanding::exact))
}

/// What differs between a stopped native run's authenticated publication
/// and the open pull request the owner is about to merge, or `None` when
/// they are the same revision or the task has no such publication. The
/// owner merges the exact published head or a verified clean base refresh
/// of that head. Settlement after a merge done elsewhere
/// ([`delivery_merge`]) also accepts the authenticated final
/// candidate of an accepted complete review, or a verified clean base
/// refresh of either that candidate or the published head.
pub(super) fn stopped_publication_mismatch(
    rt: &Run,
    candidate: &Candidate,
    pull: &ForgePullRequest,
    base_branch: Option<&str>,
    head_sha: &str,
) -> Result<Option<String>, OrbitError> {
    if candidate.revoked.is_some() || candidate.backlog_delivery.is_some() {
        return Ok(None);
    }
    let Some(proof) =
        crate::app::port::TaskJob(rt).stopped_publication_identity(&candidate.task)?
    else {
        return Ok(None);
    };
    let mut differs = Vec::new();
    if proof.number != pull.number.to_string() {
        differs.push(format!(
            "number #{} (published #{})",
            pull.number, proof.number
        ));
    }
    if proof.branch != pull.head_branch {
        differs.push(format!(
            "branch {} (published {})",
            pull.head_branch, proof.branch
        ));
    }
    if proof.head != head_sha
        && orbit_engine::verify_refreshed_head_from_base(
            rt.base().env(),
            &rt.base().paths().repo_root,
            &proof.head,
            head_sha,
            &proof.base_branch,
            Some(&proof.branch),
            proof.number.parse::<u64>().ok(),
        )
        .is_err()
    {
        differs.push(format!("head {head_sha} (published {})", proof.head));
    }
    if base_branch != Some(proof.base_branch.as_str()) {
        differs.push(format!(
            "base {} (published {})",
            base_branch.unwrap_or("unknown"),
            proof.base_branch
        ));
    }
    Ok((!differs.is_empty()).then(|| differs.join(", ")))
}

/// Why a delivered task stays in its status though its pull request merged,
/// or `None` when nothing holds it: it still owes criteria after deploy, or
/// its implementer handed off an acceptance criterion unmet or partly met. An
/// unreadable history or unmet-criteria report holds it too, except for an
/// unclaimed `review` task that no authorized completion has held on its
/// current report and whose newest delivery run (single-task or multi-task)
/// never carried completion authority (the operator's merge decides). Approval
/// (a `review` task only), or a later handoff that reports every criterion met,
/// releases an unclaimed task; a blocked one must first move back to work; a
/// `handed_off` claim must be recovered instead. A `partial` criterion owed to
/// evidence in `observed` does not hold.
pub(super) fn settlement_hold(
    rt: &Run,
    task_id: &str,
    status: TaskStatus,
    revoked: Option<&RevokedHandoff>,
    observed: &[ObservedEvidence],
) -> Option<String> {
    let task = match task::get_task(rt.stored(), task_id) {
        Ok(task) => task,
        Err(error) => return Some(error.to_string()),
    };
    if let Err(error) = crate::app::task::ensure_post_deploy_criteria_met(rt.stored(), &task) {
        return Some(error.to_string());
    }
    let blocked_recovery =
        (revoked.is_none() && status == TaskStatus::Blocked).then(|| BlockedRecoveryContext {
            needs_plan: task::ensure_task_has_execution_plan(&task.id, &task.plan).is_err(),
            has_published_pr: task::run_published_through_pipeline(rt, &task).unwrap_or(false)
                || task::handoff_receipt(rt, &task).ok().flatten().is_some(),
            local_backlog_refusal: task::requeue::backlog_return_refused_locally(rt, &task)
                .map(|override_kind| override_kind.command(&task.id)),
        });
    let history = match task::get_task_history(rt.stored(), task_id) {
        Ok(history) => history,
        Err(error) => {
            return Some(match revoked {
                Some(revoked) => format!(
                    "held for review: unreadable task history: {error}; {}",
                    recover_handed_off_claim_hint(&revoked.claim_id, "blocked", "to diagnose")
                ),
                None => format!("held for review: unreadable task history: {error}"),
            });
        }
    };
    let hold = unmet_criteria_hold(
        &history,
        &task.id,
        status,
        revoked,
        blocked_recovery.as_ref(),
        observed,
    )?;
    // The merge of a `review` task's pull request is the operator's own
    // decision when no claim owns it, no authorized completion has already held
    // it on its current report (`unmet_criteria_held`, including owner-landed
    // distributed claims and batch completions), and its newest delivery run
    // (single-task or multi-task) never carried completion authority (the owner
    // pass records `completion_not_authorized`: "an operator merges it"). The
    // hold keeps Orbit from completing a task its run or owner policy was
    // authorised to complete; it is no veto over an operator who merged the
    // pull request. A failed read keeps the hold.
    let operator_merged = status == TaskStatus::Review
        && revoked.is_none()
        && !UnmetCriteriaReport::has_completion_hold(&history)
        && matches!(
            crate::app::port::TaskJob(rt).delivery_run_authorized_completion(task_id),
            Ok(false)
        );
    (!operator_merged).then_some(hold)
}

fn recover_handed_off_claim_hint(claim_id: &str, primary_status: &str, detail: &str) -> String {
    format!(
        "recover the claim with `orbit task recover-claim {claim_id} --phase handed_off \
         --status {primary_status} --reason <reason> --request <key>` {detail}"
    )
}

/// Runnable recovery commands and prerequisites for an unclaimed `blocked` task
/// held by a readable unmet-criteria report.
fn blocked_unmet_criteria_remedy(task_id: &str, context: &BlockedRecoveryContext) -> String {
    let in_progress_remedy = if context.needs_plan {
        format!(
            "`orbit task update {task_id} --status in-progress --plan \"<plan>\"` \
             (moving from `blocked` to `in-progress` requires a non-empty execution plan)"
        )
    } else {
        format!(
            "`orbit task update {task_id} --status in-progress` \
             (requires a non-empty execution plan)"
        )
    };
    let backlog_remedy = match context.local_backlog_refusal.as_deref() {
        Some(command) if command.starts_with("orbit run cancel ") => format!(
            "cancel the active run with `{command}` before running \
             `orbit task update {task_id} --status backlog --discard-candidate`"
        ),
        Some(command) => {
            format!("`{command}` (plain `--status backlog` cannot preserve the stopped candidate)")
        }
        None if context.has_published_pr => format!(
            "`orbit task update {task_id} --status backlog --discard-candidate` \
             (or plain `--status backlog` only while its published pull request stays open with \
             passing required checks; it refuses once merged)"
        ),
        None => format!(
            "`orbit task update {task_id} --status backlog` \
             (add `--discard-candidate` to discard any preserved candidate)"
        ),
    };
    format!("{in_progress_remedy} or {backlog_remedy}")
}

/// Why the newest unmet-criteria report holds settlement, or `None` when it
/// names no criterion.
///
/// An active `handed_off` claim (`revoked.is_some()`) rejects ordinary
/// approval and cannot receive a later handoff until recovered, so the
/// suggested remedy names `orbit task recover-claim` in that state. An
/// unclaimed `blocked` task cannot be approved, so a readable shortfall
/// names runnable routes back to work with their plan and preservation
/// prerequisites; an unreadable report on an unclaimed task returns only
/// the unreadability reason. Only the criteria `observed` does not meet
/// hold, and only they are named.
fn unmet_criteria_hold(
    history: &[TaskHistoryEntry],
    task_id: &str,
    status: TaskStatus,
    revoked: Option<&RevokedHandoff>,
    blocked_recovery: Option<&BlockedRecoveryContext>,
    observed: &[ObservedEvidence],
) -> Option<String> {
    let current = UnmetCriteriaReport::current_unmet(history)
        .map(|report| report.and_then(|report| report.settle_with(observed).remaining));
    match current {
        Ok(None) => None,
        Ok(Some(report)) => Some(match revoked {
            Some(revoked) => format!(
                "held for review: the implementer of run {} handed off {}; {}",
                report.run_id,
                report.summary(),
                recover_handed_off_claim_hint(
                    &revoked.claim_id,
                    "done",
                    "to accept the shortfall, or use `--status blocked` or `--status backlog` \
                     to follow it up",
                ),
            ),
            None if status == TaskStatus::Blocked => {
                let remedy = blocked_recovery
                    .map(|context| blocked_unmet_criteria_remedy(task_id, context))
                    .unwrap_or_else(|| {
                        format!(
                            "`orbit task update {task_id} --status in-progress --plan \"<plan>\"` \
                             or `orbit task update {task_id} --status backlog --discard-candidate`"
                        )
                    });
                format!(
                    "held: the implementer of run {} handed off {}; the task stays blocked, and \
                     approval applies only to a review task, so move it back to work with {} and \
                     have a later handoff report every criterion met",
                    report.run_id,
                    report.summary(),
                    remedy,
                )
            }
            None if status == TaskStatus::Review => format!(
                "held for review: the implementer of run {} handed off {}; approve the task or \
                 have a later handoff report every criterion met",
                report.run_id,
                report.summary(),
            ),
            None if status == TaskStatus::Backlog => format!(
                "held: the implementer of run {} handed off {}; the task stays backlog; start \
                 work with `orbit task update {} --status in-progress` and have a later handoff \
                 report every criterion met",
                report.run_id,
                report.summary(),
                task_id,
            ),
            None => format!(
                "held: the implementer of run {} handed off {}; the task stays {}; continue \
                 work and have a later handoff report every criterion met",
                report.run_id,
                report.summary(),
                status,
            ),
        }),
        Err(reason) => Some(match revoked {
            Some(revoked) => format!(
                "held for review: {reason}; {}",
                recover_handed_off_claim_hint(
                    &revoked.claim_id,
                    "blocked",
                    "to diagnose, or `--status done` to accept it",
                ),
            ),
            None => format!("held for review: {reason}"),
        }),
    }
}

/// Why a stopped or revoked handoff's task did not settle: its candidate PR, as the
/// forge returned it (`None` when it is not merged), is not merged, names
/// another task, or merged into another branch.
pub(super) fn revoked_handoff_unmerged(
    branch_template: &ConventionTemplate,
    revoked: &RevokedHandoff,
    fetched: Option<&MergedPullRequest>,
    task_id: &str,
) -> String {
    let number = revoked.pull_request;
    if revoked.candidate.is_some() && fetched.is_none() {
        return format!(
            "{}; the handoff's pull request #{number} is not merged",
            revoked.handoff_landing_refusal()
        );
    }
    let prefix = if revoked.candidate.is_some() {
        "its authorized owner landing stopped, and"
    } else {
        "its handed-off claim's completion authority was revoked, and"
    };
    match fetched {
        None => format!(
            "{prefix} the handoff's pull request #{number} is not merged; if it will not merge, \
             recover the claim to blocked or backlog"
        ),
        Some(merged) if !names_delivery(branch_template, merged, task_id) => format!(
            "{prefix} the handoff's pull request #{number} does not name it as its delivery"
        ),
        Some(merged) => format!(
            "{prefix} the handoff's pull request #{number} merged into {}, not its landing \
             branch {}",
            merged.base_branch, revoked.landing_branch
        ),
    }
}

/// Whether `merged` is on the task's delivery branch, as `branch_template`
/// names it, and names the task.
pub(super) fn names_delivery(
    branch_template: &ConventionTemplate,
    merged: &MergedPullRequest,
    task_id: &str,
) -> bool {
    names_task_delivery_pull_request(
        branch_template,
        &merged.pull.head_branch,
        &merged.pull.body,
        task_id,
    )
}
