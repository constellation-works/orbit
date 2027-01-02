//! Explicit operator reconciliation for an ambiguous completed reviewer
//! publication (`landing_push`) whose durable `completion_hold_pending` gate
//! outlived a missing `pr_auto_fix_pushed` receipt.
//!
//! Write intent plus a matching remote head never proves authorship, so this
//! path NEVER mints `pr_auto_fix_pushed` and NEVER pushes again. Instead, once
//! the repair run is conclusively stopped, an authenticated operator inspects
//! the live pull request and submits an explicit disposition pinning
//! `reconcile_observed_head`. Live forge and remote-ref checks execute outside
//! `with_task_write_lock`; under the lock, local git objects and current
//! `[[completion.hold]]` rules settle the gate idempotently while preserving
//! exact provenance (`observed_publication_operator_disposition` vs
//! `verified_publication`).

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_common::fs::git::{GIT_REMOTE_TIMEOUT, run_git, run_git_within};
use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_types::plugin::is_sha1_commit_id;
use orbit_types::task::{Task, TaskDecision, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    COMPLETION_HELD_EVENT, COMPLETION_HOLD_RECONCILED_EVENT, CompletionHoldGateSettlement,
    CompletionHoldPublicationGate, CompletionHoldReconciliationProvenance, JobRun,
    PrAutoFixBlocker, PrAutoFixPush, SOURCE_REPAIR_LINKED, SOURCE_REPAIR_READMITTED,
    SOURCE_REPAIR_RECONCILED, SOURCE_REPAIR_RESERVED, SourceRepairAdmission, SourceRepairLink,
    TASK_PR_PIPELINE_JOB, current_completion_hold, is_claimed_run,
    latest_pending_completion_hold_gate, pr_auto_fix_pushes,
    settled_completion_hold_reconciliation, source_repair_authorizations,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;

use super::submit::{MAX_UNMET_ACCEPTANCE_BYTES, Request};
use super::{refuse, run_finished_and_owner_stopped, task_pr_association};
use crate::app::run::{get_job_run_backend, read_run_state};
use crate::app::task::{self, EngineHostPort};
use crate::runtime::Run;
use crate::runtime::run_input::carried_task_ids;

struct AuthenticatedPendingGate {
    gate: CompletionHoldPublicationGate,
    reservation: SourceRepairAdmission,
    expected_base_branch: String,
    repair_run: JobRun,
}

struct ObservedPendingPublication {
    remote_url: String,
    pull_request_url: String,
    base_branch: String,
    head_sha: String,
    forge_base_sha: String,
    remote_base_sha: String,
}

/// Reconcile an ambiguous pending reviewer-publication completion-hold gate
/// using explicit operator disposition (`reconcile_observed_head` +
/// `disposition`).
///
/// Performs all live forge and remote git probes outside `with_task_write_lock`
/// and runs all state validation and persistence inside the lock. Strictly
/// idempotent on repeated calls and never fabricates `pr_auto_fix_pushed`.
pub(super) fn reconcile_ambiguous_landing_publication(
    rt: &Run,
    requested_run_id: &str,
    request: &Request,
    actor: &str,
) -> Result<Value, OrbitError> {
    let observed_head = request
        .reconcile_observed_head
        .as_deref()
        .map(str::trim)
        .filter(|sha| is_sha1_commit_id(sha))
        .ok_or_else(|| {
            OrbitError::InvalidInput(
                "reconcile_observed_head must be an exact 40-character lowercase SHA-1 commit id"
                    .into(),
            )
        })?;
    let disposition = request
        .disposition
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty() && text.len() <= MAX_UNMET_ACCEPTANCE_BYTES)
        .ok_or_else(|| {
            OrbitError::InvalidInput(
                "disposition must record the operator's inspection rationale (1-32768 bytes)"
                    .into(),
            )
        })?;

    // Pre-lock read: authenticate gate/lineage and short-circuit idempotently
    // if already settled so repeat calls need zero network probes.
    let pre_task = task::get_task(rt.stored(), &request.task_id)?;
    let pre_history = task::get_task_history(rt.stored(), &request.task_id)?;
    let pre_auth =
        authenticate_pending_gate(rt, requested_run_id, &pre_task, &pre_history, observed_head)?;
    if settled_completion_hold_reconciliation(
        &pre_history,
        &pre_auth.gate.run_id,
        &pre_auth.gate.pr_number,
        &pre_auth.gate.from_head_sha,
        &pre_auth.gate.to_head_sha,
    )
    .is_some()
    {
        return settle_locked(
            rt,
            requested_run_id,
            &request.task_id,
            observed_head,
            disposition,
            actor,
            None,
        );
    }

    // Live forge and remote ref probes execute strictly outside the task write lock.
    let observed = observe_live_pending_publication(rt, &pre_auth)?;
    settle_locked(
        rt,
        requested_run_id,
        &request.task_id,
        observed_head,
        disposition,
        actor,
        Some(&observed),
    )
}

fn settle_locked(
    rt: &Run,
    requested_run_id: &str,
    task_id: &str,
    observed_head: &str,
    disposition: &str,
    actor: &str,
    observed: Option<&ObservedPendingPublication>,
) -> Result<Value, OrbitError> {
    let mut result = None;
    rt.stored()
        .stores()
        .tasks()
        .with_task_write_lock(task_id, &mut || {
            result = Some(settle_pending_gate_in_lock(
                rt,
                requested_run_id,
                task_id,
                observed_head,
                disposition,
                actor,
                observed,
            )?);
            Ok(())
        })?;
    result.ok_or_else(|| refuse("reconciliation lock did not execute"))
}

fn settle_pending_gate_in_lock(
    rt: &Run,
    requested_run_id: &str,
    task_id: &str,
    observed_head: &str,
    disposition: &str,
    actor: &str,
    observed: Option<&ObservedPendingPublication>,
) -> Result<Value, OrbitError> {
    let task = task::get_task(rt.stored(), task_id)?;
    let history = task::get_task_history(rt.stored(), task_id)?;
    let auth = authenticate_pending_gate(rt, requested_run_id, &task, &history, observed_head)?;
    let gate = &auth.gate;
    let has_push_receipt = has_verified_landing_push_receipt(&history, gate)?;

    if let Some(settlement) = settled_completion_hold_reconciliation(
        &history,
        &gate.run_id,
        &gate.pr_number,
        &gate.from_head_sha,
        &gate.to_head_sha,
    ) {
        let (provenance, reconciled_by) = match settlement {
            CompletionHoldGateSettlement::Reconciled {
                provenance,
                reconciled_by,
            } => (provenance, reconciled_by),
            CompletionHoldGateSettlement::Held(_) => (
                if has_push_receipt {
                    CompletionHoldReconciliationProvenance::VerifiedPublication
                } else {
                    CompletionHoldReconciliationProvenance::ObservedPublicationOperatorDisposition
                },
                (!has_push_receipt).then(|| {
                    recorded_operator_from_held_settlement(&history, gate)
                        .unwrap_or_else(|| actor.to_string())
                }),
            ),
        };
        let current_hold = current_completion_hold(task.status, &history).cloned();
        return Ok(json!({
            "task_id": task_id,
            "source_run_id": auth.reservation.binding.source_run_id,
            "repair_run_id": gate.run_id,
            "pull_request": gate.pr_number,
            "from_head_sha": gate.from_head_sha,
            "head_sha": gate.to_head_sha,
            "base_branch": auth.expected_base_branch,
            "status": task.status,
            "reconciled": true,
            "already_settled": true,
            "provenance": provenance,
            "reconciled_by": reconciled_by,
            "pr_auto_fix_pushed_recorded": has_push_receipt,
            "completion_hold": current_hold,
        }));
    }

    let observed = observed.ok_or_else(|| {
        refuse(
            "live pull request and remote base observation changed before lock acquisition; \
             retry recover",
        )
    })?;
    verify_checkout_origin_matches_binding(rt, &auth.reservation.binding, &gate.pr_number)?;
    if observed.remote_url != auth.reservation.binding.remote_url
        || observed.pull_request_url != auth.reservation.binding.pull_request_url
        || observed.base_branch != auth.expected_base_branch
        || observed.head_sha != gate.to_head_sha
        || observed.forge_base_sha != observed.remote_base_sha
    {
        return Err(refuse(
            "observed repository, pull request URL, base branch, authoritative base commit, or \
             head changed before lock acquisition; pending gate remains active",
        ));
    }
    let repo_root = &rt.base().paths().repo_root;
    let local_base_sha = resolve_local_base_commit(rt, repo_root, &auth.expected_base_branch)
        .ok_or_else(|| {
            refuse(format!(
                "local base ref '{}' could not be resolved; fetch origin before reconciling",
                auth.expected_base_branch
            ))
        })?;
    if local_base_sha != observed.forge_base_sha || local_base_sha != observed.remote_base_sha {
        return Err(refuse(format!(
            "local base commit {local_base_sha} disagrees with authoritative forge/remote base {} \
             for '{}'; pending gate remains active",
            observed.forge_base_sha, auth.expected_base_branch
        )));
    }
    if !local_commit_exists(rt, repo_root, &observed.forge_base_sha)
        || !local_commit_exists(rt, repo_root, &gate.to_head_sha)
    {
        return Err(refuse(
            "verified base or observed head commit object is missing locally; pending gate remains active",
        ));
    }
    if !local_is_ancestor(rt, repo_root, &gate.from_head_sha, &gate.to_head_sha) {
        return Err(refuse(format!(
            "observed head {} is not a descendant of leased head {}; pending gate remains active",
            gate.to_head_sha, gate.from_head_sha
        )));
    }

    let rules = rt.base().completion_hold_rules();
    if rules.is_empty() {
        return Err(refuse(
            "no completion.hold rules are loaded; refusing to settle pending completion-hold gate",
        ));
    }

    let provenance = if has_push_receipt {
        CompletionHoldReconciliationProvenance::VerifiedPublication
    } else {
        CompletionHoldReconciliationProvenance::ObservedPublicationOperatorDisposition
    };
    let provenance_label = match provenance {
        CompletionHoldReconciliationProvenance::VerifiedPublication => "verified_publication",
        CompletionHoldReconciliationProvenance::ObservedPublicationOperatorDisposition => {
            "observed_publication_operator_disposition"
        }
    };
    let reconciled_by = matches!(
        provenance,
        CompletionHoldReconciliationProvenance::ObservedPublicationOperatorDisposition
    )
    .then(|| actor.to_string());
    let receipt_label = if has_push_receipt {
        "present"
    } else {
        "absent"
    };

    let evaluated = orbit_engine::candidate_commit_completion_hold(
        rt.base().env(),
        rules,
        &task,
        repo_root,
        &observed.forge_base_sha,
        &gate.to_head_sha,
        &gate.run_id,
    )?;

    if let Some(mut hold) = evaluated {
        if hold.matched.starts_with("changed files unreadable") {
            return Err(refuse(format!(
                "changed files unreadable for observed head {}: {}; pending gate remains active",
                gate.to_head_sha, hold.matched
            )));
        }
        if hold.matched_task_id.as_deref() == Some(task_id) {
            hold.matched_task_id = None;
        }
        let note = format!(
            "operator {actor} reconciled pending reviewer publication gate \
             (provenance={provenance_label}, pr_auto_fix_pushed={receipt_label}, \
             PR #{}, {} -> {}, run {}, disposition: {disposition}): {}",
            gate.pr_number,
            gate.from_head_sha,
            gate.to_head_sha,
            gate.run_id,
            hold.summary()
        );
        let entry = TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
            .with_note(Some(note))
            .with_decision(Some(TaskDecision::CompletionHeld(hold)));
        rt.engine_host().apply_task_automation_update(
            task_id,
            TaskAutomationUpdate {
                append_history: vec![entry],
                ..Default::default()
            },
        )?;
    } else {
        let note = format!(
            "operator {actor} reconciled pending reviewer publication gate \
             (provenance={provenance_label}, pr_auto_fix_pushed={receipt_label}, \
             PR #{}, {} -> {}, run {}, disposition: {disposition}): no completion.hold rule matched",
            gate.pr_number, gate.from_head_sha, gate.to_head_sha, gate.run_id
        );
        let entry = TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HOLD_RECONCILED_EVENT)
            .with_note(Some(note))
            .with_decision(Some(TaskDecision::CompletionHoldReconciled {
                run_id: gate.run_id.clone(),
                pr_number: gate.pr_number.clone(),
                head_sha: gate.to_head_sha.clone(),
                provenance,
                reconciled_by: reconciled_by.clone(),
            }));
        rt.engine_host().apply_task_automation_update(
            task_id,
            TaskAutomationUpdate {
                append_history: vec![entry],
                ..Default::default()
            },
        )?;
    }

    let final_history = task::get_task_history(rt.stored(), task_id)?;
    let final_hold = current_completion_hold(task.status, &final_history).cloned();
    Ok(json!({
        "task_id": task_id,
        "source_run_id": auth.reservation.binding.source_run_id,
        "repair_run_id": auth.repair_run.run_id,
        "pull_request": gate.pr_number,
        "from_head_sha": gate.from_head_sha,
        "head_sha": gate.to_head_sha,
        "base_branch": auth.expected_base_branch,
        "base_sha": observed.forge_base_sha,
        "status": task.status,
        "reconciled": true,
        "already_settled": false,
        "provenance": provenance,
        "reconciled_by": reconciled_by,
        "pr_auto_fix_pushed_recorded": has_push_receipt,
        "completion_hold": final_hold,
    }))
}

fn authenticate_pending_gate(
    rt: &Run,
    requested_run_id: &str,
    task: &Task,
    history: &[TaskHistoryEntry],
    observed_head: &str,
) -> Result<AuthenticatedPendingGate, OrbitError> {
    if task.status != TaskStatus::Review {
        return Err(refuse(
            "pending completion-hold gate reconciliation requires the task to be in review",
        ));
    }
    let gate = latest_pending_completion_hold_gate(task.status, history)
        .ok_or_else(|| {
            refuse(
                "no pending reviewer-publication completion-hold gate exists in the current review stay",
            )
        })?
        .clone();
    if gate.to_head_sha != observed_head {
        return Err(refuse(format!(
            "reconcile_observed_head {observed_head} does not match pending gate head {}",
            gate.to_head_sha
        )));
    }
    let reservation =
        latest_readmission_reservation_for_run(history, &gate.run_id).ok_or_else(|| {
            refuse(
                "pending completion-hold gate lacks a matching durable source_repair reservation",
            )
        })?;
    if reservation.binding.task_id != task.id || reservation.binding.pull_request != gate.pr_number
    {
        return Err(refuse(
            "pending completion-hold gate disagrees with source_repair reservation binding",
        ));
    }
    task_pr_association(task, &gate.pr_number, &reservation.binding.pull_request_url)?;
    if requested_run_id != gate.run_id && requested_run_id != reservation.binding.source_run_id {
        return Err(refuse(format!(
            "run id '{requested_run_id}' does not match pending gate repair run '{}' or source run '{}'",
            gate.run_id, reservation.binding.source_run_id
        )));
    }
    let local = rt
        .stored()
        .automation_machine_identity()
        .ok_or_else(|| refuse("local machine identity unavailable"))?;
    let repair_run = get_job_run_backend(rt.stored(), &gate.run_id)?
        .ok_or_else(|| refuse("pending completion-hold gate repair run record is missing"))?;
    if !run_finished_and_owner_stopped(&repair_run) {
        return Err(refuse(
            "repair run owning the pending completion-hold gate is still live or has not finished; \
             wait for it to stop before reconciling",
        ));
    }
    if repair_run.job_id != TASK_PR_PIPELINE_JOB
        || repair_run
            .executed_on
            .as_ref()
            .is_none_or(|origin| origin.machine_id != local)
        || repair_run.retry_source_run_id.as_deref()
            != Some(reservation.binding.source_run_id.as_str())
    {
        return Err(refuse(
            "pending completion-hold gate repair run does not authenticate on this owner host",
        ));
    }
    let input = repair_run
        .input
        .as_ref()
        .ok_or_else(|| refuse("pending completion-hold gate repair run input is missing"))?;
    if is_claimed_run(input) || carried_task_ids(input) != BTreeSet::from([task.id.clone()]) {
        return Err(refuse(
            "pending completion-hold gate repair run must be an unclaimed single-task run",
        ));
    }
    let repair_state = read_run_state(rt.stored(), &gate.run_id)?;
    let expected_base_branch = repair_state
        .as_ref()
        .and_then(|state| state.pipeline.get("sync_base"))
        .and_then(|value| value.get("base"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|base| !base.is_empty())
        .unwrap_or(&reservation.binding.base_branch)
        .to_string();

    Ok(AuthenticatedPendingGate {
        gate,
        reservation,
        expected_base_branch,
        repair_run,
    })
}

fn observe_live_pending_publication(
    rt: &Run,
    auth: &AuthenticatedPendingGate,
) -> Result<ObservedPendingPublication, OrbitError> {
    let gate = &auth.gate;
    let binding = &auth.reservation.binding;
    verify_checkout_origin_matches_binding(rt, binding, &gate.pr_number)?;
    let expected_pr_num = gate
        .pr_number
        .parse::<u64>()
        .map_err(|_| refuse("pending gate pull request number is invalid"))?;
    let status = task::observe_pull_request_status_with_base_tip(
        rt,
        &gate.pr_number,
        Some(&binding.repository),
    )
    .map_err(|error| {
        refuse(format!(
            "live pull request #{} could not be observed before reconciliation ({error}); \
             pending gate remains active",
            gate.pr_number
        ))
    })?;
    if status.url.as_deref() != Some(binding.pull_request_url.as_str())
        || status.number != Some(expected_pr_num)
        || status.state.as_deref() != Some("OPEN")
        || status.head_branch.as_deref() != Some(binding.branch.as_str())
        || status.base_branch.as_deref() != Some(auth.expected_base_branch.as_str())
        || status.head_sha.as_deref() != Some(gate.to_head_sha.as_str())
        || !status.merge_absence_confirmed()
        || status.merge_commit.is_some()
        || status.merged_at.is_some()
    {
        return Err(refuse(format!(
            "live pull request #{} disagrees with pending gate (expected OPEN url={} branch={} \
             base={} head={}, observed state={:?} url={:?} branch={:?} base={:?} head={:?}); \
             pending gate remains active",
            gate.pr_number,
            binding.pull_request_url,
            binding.branch,
            auth.expected_base_branch,
            gate.to_head_sha,
            status.state,
            status.url,
            status.head_branch,
            status.base_branch,
            status.head_sha
        )));
    }
    let forge_base_sha = status
        .base_sha
        .as_deref()
        .filter(|sha| is_sha1_commit_id(sha))
        .ok_or_else(|| {
            refuse(format!(
                "live pull request #{} omitted an authoritative live base commit \
                 (baseRef.target.oid); pending gate remains active",
                gate.pr_number
            ))
        })?
        .to_string();
    let redacted_remote = orbit_types::workspace::redact_git_remote(&binding.remote_url);
    let remote_head_sha = observe_remote_branch_sha(rt, &binding.remote_url, &binding.branch)
        .ok_or_else(|| {
            refuse(format!(
                "remote branch '{}' at authorized origin '{redacted_remote}' could not be read; \
                 pending gate remains active",
                binding.branch
            ))
        })?;
    if remote_head_sha != gate.to_head_sha {
        return Err(refuse(format!(
            "remote branch '{}' is at {remote_head_sha}, not observed head {}; \
             pending gate remains active",
            binding.branch, gate.to_head_sha
        )));
    }
    let remote_base_sha =
        observe_remote_branch_sha(rt, &binding.remote_url, &auth.expected_base_branch).ok_or_else(
            || {
                refuse(format!(
                    "remote base branch '{}' at authorized origin '{redacted_remote}' could not \
                     be read; pending gate remains active",
                    auth.expected_base_branch
                ))
            },
        )?;
    if remote_base_sha != forge_base_sha {
        return Err(refuse(format!(
            "remote base branch '{}' at authorized origin '{redacted_remote}' is at \
             {remote_base_sha}, which disagrees with forge pull request #{} base commit \
             {forge_base_sha}; pending gate remains active",
            auth.expected_base_branch, gate.pr_number
        )));
    }
    let repo_root = &rt.base().paths().repo_root;
    if !local_commit_exists(rt, repo_root, &gate.to_head_sha) {
        let branch = binding
            .branch
            .strip_prefix("origin/")
            .unwrap_or(&binding.branch);
        let full_ref = format!("refs/heads/{branch}");
        let _ = run_git_within(
            rt.base().env(),
            repo_root,
            &["fetch", "--no-tags", "--", &binding.remote_url, &full_ref],
            GIT_REMOTE_TIMEOUT,
        );
    }
    Ok(ObservedPendingPublication {
        remote_url: binding.remote_url.clone(),
        pull_request_url: binding.pull_request_url.clone(),
        base_branch: auth.expected_base_branch.clone(),
        head_sha: gate.to_head_sha.clone(),
        forge_base_sha,
        remote_base_sha,
    })
}

fn verify_checkout_origin_matches_binding(
    rt: &Run,
    binding: &orbit_types::workflow::SourceRepairBinding,
    pr_number: &str,
) -> Result<(), OrbitError> {
    let repo_root = &rt.base().paths().repo_root;
    let remote_url = git2::Repository::open(repo_root)
        .and_then(|repo| repo.config()?.get_string("remote.origin.url"))
        .map_err(|error| refuse(format!("origin configuration unreadable: {error}")))?;
    let remote_url = remote_url.trim();
    if remote_url != binding.remote_url {
        return Err(refuse(format!(
            "checkout remote.origin.url '{}' disagrees with reserved source_repair remote_url \
             '{}'; pending gate remains active",
            orbit_types::workspace::redact_git_remote(remote_url),
            orbit_types::workspace::redact_git_remote(&binding.remote_url)
        )));
    }
    let identity = orbit_types::workspace::git_remote_identity(remote_url)
        .map_err(|error| refuse(error.to_string()))?;
    let repository = identity
        .strip_prefix("github.com/")
        .ok_or_else(|| refuse("source repair requires an exact GitHub origin identity"))?;
    let expected_pr_url = format!("https://github.com/{repository}/pull/{pr_number}");
    if repository != binding.repository || expected_pr_url != binding.pull_request_url {
        return Err(refuse(format!(
            "checkout repository '{repository}' / PR URL '{expected_pr_url}' disagrees with \
             reserved binding '{}' / '{}'; pending gate remains active",
            binding.repository, binding.pull_request_url
        )));
    }
    Ok(())
}

fn recorded_operator_from_held_settlement(
    history: &[TaskHistoryEntry],
    gate: &CompletionHoldPublicationGate,
) -> Option<String> {
    let gate_index = history.iter().rposition(|entry| {
        entry.event == orbit_types::workflow::COMPLETION_HOLD_PENDING_EVENT
            && matches!(
                &entry.decision,
                Some(TaskDecision::CompletionHoldPending(recorded)) if recorded == gate
            )
    })?;
    for entry in history[gate_index + 1..].iter().rev() {
        if entry.event == COMPLETION_HELD_EVENT
            && matches!(
                &entry.decision,
                Some(TaskDecision::CompletionHeld(hold)) if hold.run_id == gate.run_id
            )
            && let Some(note) = entry.note.as_deref()
            && let Some(rest) = note.strip_prefix("operator ")
            && let Some((recorded_actor, _)) =
                rest.split_once(" reconciled pending reviewer publication gate ")
            && !recorded_actor.is_empty()
        {
            return Some(recorded_actor.to_string());
        }
    }
    None
}

fn has_verified_landing_push_receipt(
    history: &[TaskHistoryEntry],
    gate: &CompletionHoldPublicationGate,
) -> Result<bool, OrbitError> {
    let expected = PrAutoFixPush {
        pr_number: gate.pr_number.clone(),
        from_head_sha: gate.from_head_sha.clone(),
        to_head_sha: gate.to_head_sha.clone(),
        blocker: PrAutoFixBlocker::LandingReview,
        run_id: gate.run_id.clone(),
    };
    Ok(pr_auto_fix_pushes(history, &gate.pr_number)?.contains(&expected))
}

fn latest_readmission_reservation_for_run(
    history: &[TaskHistoryEntry],
    repair_run_id: &str,
) -> Option<SourceRepairAdmission> {
    let (readmit_index, _) = history.iter().enumerate().rev().find(|(_, entry)| {
        entry.event == SOURCE_REPAIR_READMITTED && entry.to_status == Some(TaskStatus::InProgress)
    })?;
    let linked_key = history[readmit_index + 1..]
        .iter()
        .rev()
        .find(|entry| entry.event == SOURCE_REPAIR_LINKED && entry.by == "system")
        .and_then(|entry| SourceRepairLink::from_history_entry(entry).ok())
        .filter(|link| link.run_id == repair_run_id)
        .map(|link| link.request_key)?;
    for entry in history[..readmit_index].iter().rev() {
        if entry.to_status.is_some() {
            break;
        }
        match &entry.decision {
            Some(TaskDecision::SourceRepairReconciled(reconciliation))
                if entry.event == SOURCE_REPAIR_RECONCILED
                    && reconciliation.authorization.request_key == linked_key =>
            {
                return Some(reconciliation.authorization.clone());
            }
            Some(TaskDecision::SourceRepairReserved(admission))
                if entry.event == SOURCE_REPAIR_RESERVED && admission.request_key == linked_key =>
            {
                return Some(admission.as_ref().clone());
            }
            _ => {}
        }
    }
    source_repair_authorizations(&history[..readmit_index])
        .ok()?
        .into_iter()
        .rev()
        .find(|record| record.request_key == linked_key)
}

fn observe_remote_branch_sha(rt: &Run, remote_url: &str, branch: &str) -> Option<String> {
    let branch = branch.strip_prefix("origin/").unwrap_or(branch);
    let full_ref = format!("refs/heads/{branch}");
    let output = run_git_within(
        rt.base().env(),
        &rt.base().paths().repo_root,
        &[
            "ls-remote",
            "--exit-code",
            "--heads",
            "--",
            remote_url,
            &full_ref,
        ],
        GIT_REMOTE_TIMEOUT,
    )
    .ok()?;
    if !output.success {
        return None;
    }
    output.stdout.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let sha = fields.next()?;
        (fields.next() == Some(full_ref.as_str()) && is_sha1_commit_id(sha)).then(|| sha.to_owned())
    })
}

fn resolve_local_base_commit(rt: &Run, repo_root: &Path, base_branch: &str) -> Option<String> {
    let branch = base_branch.strip_prefix("origin/").unwrap_or(base_branch);
    for reference in [
        format!("refs/remotes/origin/{branch}"),
        format!("refs/heads/{branch}"),
    ] {
        let spec = format!("{reference}^{{commit}}");
        let Ok(output) = run_git(
            rt.base().env(),
            repo_root,
            &["rev-parse", "--verify", "--quiet", &spec],
        ) else {
            continue;
        };
        if output.success {
            let sha = output.stdout.trim().to_string();
            if is_sha1_commit_id(&sha) {
                return Some(sha);
            }
        }
    }
    None
}

fn local_commit_exists(rt: &Run, repo_root: &Path, sha: &str) -> bool {
    let spec = format!("{sha}^{{commit}}");
    run_git(
        rt.base().env(),
        repo_root,
        &["rev-parse", "--verify", "--quiet", &spec],
    )
    .is_ok_and(|output| output.success)
}

fn local_is_ancestor(rt: &Run, repo_root: &Path, ancestor: &str, descendant: &str) -> bool {
    run_git(
        rt.base().env(),
        repo_root,
        &["merge-base", "--is-ancestor", ancestor, descendant],
    )
    .is_ok_and(|output| output.success)
}
