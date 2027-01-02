//! The observation a reconciliation binds to, read fresh from the owner's
//! claim journal, the provider and the owner checkout every time it matters:
//! at submission, before validation, before recording, and at completion.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_common::fs::git::run_git;
use orbit_common::security::release::sha256_hex;
use orbit_engine::review_gate;
use orbit_types::task::{Task, TaskStatus};
use orbit_types::workflow::handoff::AcceptedHandoff;
use orbit_types::workflow::{
    ReconciledExecution, ReconciledPullRequest, ReconciliationBinding, ReconciliationCommandSource,
    ReconciliationContract, ReviewReconciliation,
};
use std::collections::BTreeSet;

use crate::app::review::crew::draw_review_crew;
use crate::app::review::crew::review_crew_candidates;
use crate::app::review::crew::{configured_pool_members, pool_source};
use crate::app::task;
use crate::app::task::HandoffPullRequest;
use crate::app::task::desktop_foreign_execution;
use crate::app::task::observe_handoff_pull_request;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::unit::crew_pool::seeded_crew_ticket;

/// A merged foreign delivery whose head differs from its handed-off candidate.
pub(super) struct Observation {
    pub(super) accepted: AcceptedHandoff,
    pub(super) binding: ReconciliationBinding,
    pub(super) binding_digest: String,
}

fn refused(message: impl Into<String>) -> OrbitError {
    OrbitError::InvalidInput(message.into())
}

pub(super) fn task_digest(task: &Task) -> Result<String, OrbitError> {
    orbit_automation::review::task_meaning_digest(task)
        .map_err(|error| OrbitError::Execution(format!("digest task meaning: {error}")))
}

pub(super) fn binding_digest(binding: &ReconciliationBinding) -> Result<String, OrbitError> {
    let encoded = serde_json::to_vec(binding)
        .map_err(|error| OrbitError::Execution(format!("encode binding: {error}")))?;
    Ok(sha256_hex(&encoded))
}

/// Whether `record` reconciles exactly this execution, pull request, merged
/// head, landed commit and task meaning, with an intact binding. A record
/// that predates binding the landed commit is matched without it; it can
/// still never authorize a baseline disposition.
pub(super) fn binds(
    record: &ReviewReconciliation,
    task_digest: &str,
    accepted: &AcceptedHandoff,
    pull_request: &HandoffPullRequest,
) -> bool {
    let binding = &record.binding;
    let handoff = &accepted.handoff;
    binding_digest(binding).is_ok_and(|digest| digest == record.binding_digest)
        && binding.task_meaning_digest == task_digest
        && binding.execution
            == ReconciledExecution {
                run_id: handoff.run_id.clone(),
                machine_id: handoff.machine_id.clone(),
                claim_id: handoff.claim_id.clone(),
                handoff_id: accepted.handoff_id.clone(),
                candidate_commit: handoff.candidate.candidate.commit.clone(),
            }
        && binding.pull_request.number == pull_request.number
        && binding.pull_request.url == pull_request.url
        && binding.pull_request.landing_branch == handoff.candidate.landing_branch
        && binding.pull_request.merged_head.commit == pull_request.head
        && binding.pull_request.landed.as_ref().is_none_or(|landed| {
            pull_request.merge_commit.as_deref() == Some(landed.commit.as_str())
        })
}

/// Observe `task_id`'s merged foreign delivery, refusing with the next step
/// whenever it is not one a reconciliation can bind.
pub(super) fn observe(runtime: &Run, task_id: &str) -> Result<Observation, OrbitError> {
    let task = task::get_task(runtime.stored(), task_id)?;
    if task.status != TaskStatus::Review {
        return Err(refused(format!(
            "task {task_id} is {}; only a task in review can reconcile its merged delivery",
            task.status
        )));
    }
    let foreign = desktop_foreign_execution(runtime.stored(), &task)?.ok_or_else(|| {
        refused(
            "the task's linked run was not executed on another machine; reconciliation applies \
             only to a recovered follower delivery; a local delivery uses its own run or an \
             explicit operator completion transition",
        )
    })?;
    foreign.ensure_stopped()?;
    let (number, accepted) = foreign.pull_request_handoff().ok_or_else(|| {
        refused(
            "this owner holds no accepted pull-request handoff from the linked run, so there is \
             no merged delivery to reconcile",
        )
    })?;
    let accepted = accepted.clone();
    let pull_request = observe_handoff_pull_request(runtime, number, &accepted)?;
    let handoff = &accepted.handoff;
    if !pull_request.merged() {
        return Err(refused(format!(
            "pull request #{number} has not merged (state {}); reconcile its head only after it \
             merges",
            pull_request.state
        )));
    }
    if pull_request.head == handoff.candidate.candidate.commit {
        return Err(refused(format!(
            "pull request #{number} merged the handed-off candidate itself; it needs no \
             reconciliation, so complete the task from review"
        )));
    }
    let repo = &runtime.base().paths().repo_root;
    let readable = |commit: &str| {
        review_gate::fetch_landed_commit(runtime.base().env(), repo, commit).map_err(|error| {
            refused(format!(
                "commit {commit} of pull request #{number} is not readable in the owner checkout \
                 ({error}); fetch origin there and retry"
            ))
        })
    };
    readable(&pull_request.head)?;
    let merged_head = review_gate::revision(runtime.base().env(), repo, &pull_request.head)?;
    let merge_commit = pull_request.merge_commit.as_deref().ok_or_else(|| {
        refused(format!(
            "the provider reported pull request #{number} as merged without its merge commit; \
             the exact base for historical validation cannot be established, so refresh the \
             provider evidence and retry"
        ))
    })?;
    readable(merge_commit)?;
    let landed = review_gate::revision(runtime.base().env(), repo, merge_commit)?;
    let landed_on = format!("{}^1", landed.commit);
    let base_commit = merge_base(runtime.base().env(), repo, &merged_head.commit, &landed_on)?;
    let base = review_gate::revision(runtime.base().env(), repo, &base_commit)?;
    let binding = ReconciliationBinding {
        workspace_id: runtime.base().workspace_id()?,
        task_id: task.id.to_string(),
        task_meaning_digest: task_digest(&task)?,
        execution: ReconciledExecution {
            run_id: handoff.run_id.clone(),
            machine_id: handoff.machine_id.clone(),
            claim_id: handoff.claim_id.clone(),
            handoff_id: accepted.handoff_id.clone(),
            candidate_commit: handoff.candidate.candidate.commit.clone(),
        },
        pull_request: ReconciledPullRequest {
            number,
            url: pull_request.url.clone(),
            repository: handoff.candidate.repository.clone(),
            landing_branch: handoff.candidate.landing_branch.clone(),
            merged_head,
            base,
            landed: Some(landed),
        },
    };
    let binding_digest = binding_digest(&binding)?;
    Ok(Observation {
        accepted,
        binding,
        binding_digest,
    })
}

fn merge_base(
    env: &orbit_common::Env,
    repo: &std::path::Path,
    head: &str,
    landed_on: &str,
) -> Result<String, OrbitError> {
    let output = run_git(
        env,
        repo,
        &["merge-base", "--end-of-options", head, landed_on],
    )?;
    let commit = output.stdout.trim();
    if !output.success || commit.is_empty() {
        return Err(refused(format!(
            "the merged head {head} has no merge base with {landed_on} in the owner checkout; \
             fetch the landing branch there and retry"
        )));
    }
    Ok(commit.to_string())
}

/// The validation and reviewer contract a reconciliation submitted now
/// would freeze, or why the owner cannot run one at all.
///
/// The accepted handoff's captured commands are the delivery's own
/// obligations and are kept whenever it captured any. An accepted handoff
/// always carries an explicit list; when that list is empty the acceptance
/// required no check, so the operator's reconciliation adopts the owner's
/// current configuration as its own contract and labels it so, rather than
/// claiming the delivery was ever held to it.
pub(super) fn contract(
    runtime: &Host,
    accepted: &AcceptedHandoff,
) -> Result<ReconciliationContract, String> {
    let trimmed = |commands: &[String]| -> Vec<String> {
        commands
            .iter()
            .map(|command| command.trim().to_string())
            .filter(|command| !command.is_empty())
            .collect()
    };
    let historical = trimmed(&accepted.required_commands);
    let (required_commands, commands_source) = if historical.is_empty() {
        (
            trimmed(runtime.base().workflow_required_validation_commands()),
            ReconciliationCommandSource::OwnerConfigurationAtSubmission,
        )
    } else {
        (historical, ReconciliationCommandSource::AcceptedHandoff)
    };
    if required_commands.is_empty() {
        return Err(
            "the accepted handoff required no validation command and the owner has none \
             configured, so the merged head cannot be validated; set `[workflow] \
             required_validation_commands` in the owner's configuration and retry"
                .into(),
        );
    }
    let crew = &runtime.base().operation_policy().review_crew;
    let pool = configured_pool_members(runtime.base(), &crew.value, orbit_config::REVIEW_CREW_KEY)
        .map_err(|error| error.to_string())?;
    let (review_crew, review_crew_source) = match pool.as_slice() {
        [] => {
            return Err(format!(
                "no independent review crew is configured; set `{}` in the owner's \
                 configuration and retry",
                orbit_config::REVIEW_CREW_KEY
            ));
        }
        [only] => {
            let review_crew = only.name.clone();
            runtime
                .resolve_crew_for_task(Some(&review_crew), None)
                .map_err(|error| {
                    format!(
                        "the configured review crew '{review_crew}' cannot be resolved on this \
                         host ({error}); define it or set another `{}` and \
                         retry",
                        orbit_config::REVIEW_CREW_KEY
                    )
                })?;
            (review_crew, crew.source.label().to_string())
        }
        // A pool draws one reviewer, preferring one that did not implement the
        // task, seeded by the handoff so inspection shows what a submission
        // freezes [ORB-15195].
        members => {
            let names = members
                .iter()
                .map(|member| member.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let unavailable = |error: OrbitError| {
                format!(
                    "no crew of the configured review pool [{names}] can be resolved on this \
                     host ({error}); define one or set another `{}` and \
                     retry",
                    orbit_config::REVIEW_CREW_KEY
                )
            };
            let candidates = review_crew_candidates(runtime, members).map_err(unavailable)?;
            let implementers = task::get_task(runtime.stored(), &accepted.handoff.task_id)
                .ok()
                .and_then(|task| task.crew)
                .into_iter()
                .collect::<BTreeSet<_>>();
            let chosen = draw_review_crew(
                runtime,
                candidates,
                &implementers,
                &mut seeded_crew_ticket(format!(
                    "reconcile:{}:{}",
                    accepted.handoff.task_id, accepted.handoff_id
                )),
            )
            .map_err(unavailable)?;
            (chosen.crew.name, pool_source(crew.source.label()))
        }
    };
    Ok(ReconciliationContract {
        accepted_commands: accepted.required_commands.clone(),
        required_commands,
        commands_source,
        review_crew,
        review_crew_source,
        frozen_at: Utc::now(),
    })
}
