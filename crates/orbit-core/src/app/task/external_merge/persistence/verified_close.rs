//! Close a task and its handoff from a verified merge, and record a refused one.

use orbit_common::OrbitError;
use orbit_store::contract::{ClaimInvocation, ClaimMutation};
use orbit_types::task::{Task, TaskHistoryEntry};
use orbit_types::workflow::handoff::ExternalMergeSettlementEvidence;
use orbit_types::workflow::{ObservedEvidence, PostHandoffEvidence, UnmetCriteriaReport};

use super::external_merge::landing_note;
use super::settlement::audited_rule_hold;
use crate::app::task;
use crate::app::task::SYSTEM_ACTOR_LABEL;
use crate::app::task::external_merge::candidate::{
    RevokedHandoff, merged_evidence, operator_approved,
};
use crate::app::task::external_merge::handoff::external_handoff_settlement_context;
use crate::app::task::external_merge::interrupted::open_settlement_decision;
use crate::app::task::external_merge::land::required_checks_evidence;
use crate::app::task::external_merge::model::{ExternalMergeSettlement, HeadObservedEvidence};
use crate::app::task::external_merge::refusal::{
    MergeSettlementRefusal, MergeSettlementRefusalCode, SweepMergeError,
};
use crate::app::task::external_merge::{follow_up, handoff, refusal};
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::task_pr_forge::MergedPullRequest;

pub(super) fn verified_close(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
    merge: &MergedPullRequest,
    evidence: &[ObservedEvidence],
    approved: bool,
    rule: Option<String>,
) -> Result<orbit_store::contract::VerifiedMergeClose, OrbitError> {
    let hold = if approved {
        None
    } else {
        match (
            orbit_types::workflow::current_completion_hold(task.status, history),
            rule,
        ) {
            (Some(hold), Some(rule)) => Some(format!("{}; {rule}", hold.summary())),
            (Some(hold), None) => Some(hold.summary()),
            (None, rule) => rule,
        }
    };
    let history = follow_up::close_records(rt, task, history, merge, evidence, hold)?;
    Ok(orbit_store::contract::VerifiedMergeClose {
        evidence: ExternalMergeSettlementEvidence {
            pr_number: merge.pull.number,
            base_branch: merge.base_branch.clone(),
            merge_commit: merge.merge_commit.clone(),
        },
        history,
    })
}

pub(crate) fn check_verified_close(rt: &Run, observed: &Task) -> Result<(), OrbitError> {
    let task = task::get_task(rt.stored(), &observed.id)?;
    let history = task::get_task_history(rt.stored(), &task.id)?;
    if let Some(reason) = open_settlement_decision(&task, &history) {
        return Err(refusal::refused(&task.id, &reason));
    }
    if task.status != observed.status {
        return Err(refusal::refused(
            &task.id,
            &format!(
                "its status changed to '{}' after the merge was matched",
                task.status
            ),
        ));
    }
    if task.updated_at != observed.updated_at {
        return Err(refusal::refused(
            &task.id,
            "its delivery changed after the merge was matched",
        ));
    }
    Ok(())
}

pub(crate) fn verify_owner_handoff_merge(
    rt: &Run,
    accepted: &orbit_types::workflow::handoff::AcceptedHandoff,
    completion_evidence: &str,
) -> Result<Option<MergedPullRequest>, OrbitError> {
    use orbit_types::workflow::handoff::HandoffDelivery;
    let task_id = &accepted.handoff.task_id;
    let candidate = &accepted.handoff.candidate;
    let HandoffDelivery::PullRequest { number } = candidate.delivery else {
        return Ok(None);
    };
    let merge = rt
        .host()
        .task_pr_forge()
        .merged_pull_request(&rt.base().paths().repo_root, number)?
        .ok_or_else(|| {
            refusal::refused(task_id, "its delivery pull request has no confirmed merge")
        })?;
    if candidate.landing_branch != merge.base_branch {
        return Err(refusal::refused(
            task_id,
            "the pull request merged into another target branch",
        ));
    }
    handoff::verify_merged_handoff(rt, candidate, &merge)
        .map_err(|error| refusal::refused(task_id, &error.to_string()))?;
    let delivery: serde_json::Value = serde_json::from_str(completion_evidence)
        .map_err(|error| refusal::refused(task_id, &error.to_string()))?;
    if delivery
        .pointer("/delivery/head_sha")
        .and_then(serde_json::Value::as_str)
        != Some(&merge.head_sha)
        || delivery
            .pointer("/delivery/merge_commit")
            .and_then(serde_json::Value::as_str)
            != Some(&merge.merge_commit)
    {
        return Err(refusal::refused(
            task_id,
            "its verified merge changed during landing",
        ));
    }
    Ok(Some(merge))
}

pub(crate) fn close_owner_merged_handoff(
    rt: &Run,
    task: &Task,
    accepted: &orbit_types::workflow::handoff::AcceptedHandoff,
    completion_evidence: &str,
) -> Result<Option<orbit_store::contract::VerifiedMergeClose>, OrbitError> {
    let Some(merge) = verify_owner_handoff_merge(rt, accepted, completion_evidence)? else {
        return Ok(None);
    };
    check_verified_close(rt, task)?;
    let history = task::get_task_history(rt.stored(), &task.id)?;
    let mut evidence = ObservedEvidence::from_completion_evidence(completion_evidence);
    evidence.push(merged_evidence(&merge));
    let (claim, current) = task::landing_claim(rt.stored(), &accepted.handoff_id)?;
    if current.handoff.candidate != accepted.handoff.candidate
        || claim.unresolved_merge_intent.is_some()
    {
        return Err(refusal::refused(
            &task.id,
            "its landing changed before completion",
        ));
    }
    let approved = operator_approved(rt.stored(), accepted);
    let rule = (!approved)
        .then(|| audited_rule_hold(rt, task, &merge))
        .flatten();
    verified_close(rt, task, &history, &merge, &evidence, approved, rule).map(Some)
}

pub(super) fn observed_merge_checks(
    rt: &Run,
    history: &[TaskHistoryEntry],
    merge: &MergedPullRequest,
) -> Vec<HeadObservedEvidence> {
    let Ok(Some(report)) = UnmetCriteriaReport::current_unmet(history) else {
        return Vec::new();
    };
    let owed = report.owed_kinds();
    let bubblewrap = owed.contains(&PostHandoffEvidence::BubblewrapTests);
    if !bubblewrap && !owed.contains(&PostHandoffEvidence::RequiredChecks) {
        return Vec::new();
    }
    let repo = &rt.base().paths().repo_root;
    let forge = rt.host().task_pr_forge();
    let number = merge.pull.number;
    let Some(checks) = forge
        .merged_pull_request_checks(repo, merge)
        .ok()
        .flatten()
        .filter(|checks| {
            checks.head_sha == merge.head_sha
                && checks.pull.number == number
                && checks.pull.head_branch == merge.pull.head_branch
                && checks
                    .merge_base
                    .as_ref()
                    .is_none_or(|base| base.base_branch == merge.base_branch)
        })
    else {
        return Vec::new();
    };
    let Some(proof) = required_checks_evidence(number, &checks, &merge.merge_commit).filter(|_| {
        checks.requires_status_checks == Some(true) && checks.merged_proof_gap.is_none()
    }) else {
        return Vec::new();
    };
    let mut evidence = vec![proof];
    if bubblewrap
        && let Ok(Some(observed)) =
            forge.hosted_bubblewrap_tests(repo, number, &merge.head_sha, false)
    {
        evidence.push(HeadObservedEvidence::new(
            number,
            &merge.head_sha,
            Some(merge.merge_commit.clone()),
            observed,
        ));
    }
    evidence
}

pub(super) fn classify_merged_refusal(
    task_id: &str,
    landing: &MergedPullRequest,
    error: OrbitError,
) -> SweepMergeError {
    if let OrbitError::InvalidInput(message) = &error {
        let reason = refusal::bare_reason(task_id, OrbitError::InvalidInput(message.clone()));
        return SweepMergeError::refused_with_error(
            MergeSettlementRefusal {
                code: if reason == "an operator decision is still open" {
                    MergeSettlementRefusalCode::OpenOperatorDecision
                } else {
                    MergeSettlementRefusalCode::SettlementRefused
                },
                pull_request: landing.pull.number,
                head_sha: landing.head_sha.clone(),
                merge_commit: Some(landing.merge_commit.clone()),
                reason,
            },
            error,
        );
    }
    SweepMergeError::other(error)
}

/// Record a merged-PR settlement refusal when it differs from the latest
/// refusal in `observed`'s current status episode. Returns `true` when appended.
pub(in crate::app::task::external_merge) fn record_sweep_refusal(
    rt: &Stored,
    observed: &Task,
    refusal: &MergeSettlementRefusal,
) -> Result<bool, OrbitError> {
    let id = observed.id.as_str();
    task::with_task_comment_write_locked(rt, id, || {
        let task = task::get_task(rt, id)?;
        if task.status != observed.status {
            return Ok(false);
        }
        let history = task::get_task_history(rt, id)?;
        if refusal::hold_refusal_already_recorded(
            &history,
            task.status,
            refusal.pull_request,
            Some(&refusal.head_sha),
            refusal.code,
            &refusal.reason,
        ) {
            return Ok(false);
        }
        let note = serde_json::to_string(refusal).map_err(|error| {
            OrbitError::Execution(format!("encode merge settlement refusal: {error}"))
        })?;
        rt.stores()
            .task_history()
            .record_merge_settlement_refusal(id, observed.status, note)?;
        Ok(true)
    })
}

/// Settle `observed` and its revoked handoff's claim from `landing` in one
/// owner store write: the claim ends `revoked` and the task moves
/// `review → done` with the landing note. The store rechecks, inside that
/// write, the claim's phase and the task's status, the handoff's revoked
/// authority, its candidate PR and landing branch, a dispatched landing
/// attempt and an unresolved merge intent, so a refused write leaves the
/// claim handed off and the task in review.
///
/// A handoff whose landing stopped under standing authority ends `landed`
/// instead. Once its merged head is verified, the evidence its report owes is
/// read and passed to that write, which weighs the report as it then stands.
pub(super) fn write_revoked_handoff_settlement_checked(
    rt: &Run,
    observed: &Task,
    revoked: &RevokedHandoff,
    landing: &MergedPullRequest,
    actor: Option<&str>,
) -> Result<ExternalMergeSettlement, SweepMergeError> {
    let id = observed.id.as_str();
    let number = landing.pull.number;
    let (_, mut note) = landing_note(landing, None);
    if revoked.candidate.is_some() {
        note.push_str(&format!(
            "; verified accepted candidate plus base merges at head {}",
            landing.head_sha
        ));
    }
    if let Some(live) = task::live_task_run(rt.stored(), observed) {
        return Err(SweepMergeError::other(refusal::refused(id, &live)));
    }
    task::ensure_resolves_are_workspace_local(rt.stored(), observed)?;
    let history_actor = actor.unwrap_or(SYSTEM_ACTOR_LABEL).to_string();
    let context = external_handoff_settlement_context(
        rt,
        revoked,
        landing,
        ClaimInvocation::trusted_operator(id.to_string(), revoked.claim_id.clone(), history_actor),
    )?;
    check_verified_close(rt, observed)
        .map_err(|error| classify_merged_refusal(id, landing, error))?;
    let history = task::get_task_history(rt.stored(), id)?;
    let checks = observed_merge_checks(rt, &history, landing);
    let history = task::get_task_history(rt.stored(), id)?;
    let evidence: Vec<_> = std::iter::once(merged_evidence(landing))
        .chain(checks.iter().map(|proof| proof.evidence().clone()))
        .collect();
    check_verified_close(rt, observed)
        .map_err(|error| classify_merged_refusal(id, landing, error))?;
    let approved = revoked.operator_approved;
    let rule = (!approved)
        .then(|| audited_rule_hold(rt, observed, landing))
        .flatten();
    let context = context.with_verified_merge_close(verified_close(
        rt, observed, &history, landing, &evidence, approved, rule,
    )?);
    task::mutate_execution_claim_guarded(
        rt.host(),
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
            verified_candidate_head: Some(landing.head_sha.clone()),
            observed: Vec::new(),
        },
        || check_verified_close(rt, observed),
    )
    .map_err(|error| classify_merged_refusal(id, landing, error))?;
    let task = task::get_task(rt.stored(), id)?;
    tracing::info!(
        target: "orbit.core.external_merge",
        task_id = id,
        pr = number,
        merge_commit = %landing.merge_commit,
        claim_id = %revoked.claim_id,
        "settled a revoked handoff and its task from the pull request merged outside Orbit"
    );
    task::record_resolves_side_effects(rt, observed.status, &task);
    task::close_task_prs_after_transition(rt.host(), observed.status, &task, Some(&note));
    Ok(ExternalMergeSettlement {
        task_id: task.id,
        previous_status: observed.status,
        pr_number: number,
        base_branch: landing.base_branch.clone(),
        merge_commit: landing.merge_commit.clone(),
    })
}
