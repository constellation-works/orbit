//! The `git_rebase` step: judge the branch against its prepared checkpoint,
//! then skip, reuse, chase or perform the rewrite.

use orbit_common::OrbitError;
use serde_json::{Value, json};

use super::{OntoBase, chase, discard_rewrite, perform_rebase_onto_base};
use crate::context::RuntimeHostRunSettings;
use crate::context::{HostEnvironment, Recovery, ReviewGate, RunLifecycle};
use crate::executor::automation::input::{input_string_field, required_input_string};
use crate::executor::automation::vcs::candidate::absorbed::{
    AbsorbedReason, AbsorbedRefusal, verify_absorbed_candidate,
};
use crate::executor::automation::vcs::candidate::candidate_validate;
use crate::executor::automation::vcs::candidate::freshness::branch_freshness_against_ref;
use crate::executor::automation::vcs::candidate::freshness::checkpoint::recovery_run_id;
use crate::executor::automation::vcs::candidate::freshness::preparation;
use crate::executor::automation::vcs::candidate::freshness::rebase_recovery::{
    RecoveredRewrite, certify_empty_rebase, rebase_conflict_error, recovered_rewrite,
    refuse_or_recover_existing_rebase, unmerged_paths,
};
use crate::executor::automation::vcs::commit::handoff::{
    FailedHandoffPhase, HandoffContext, executing_git_run, load_handoff_context,
    record_failed_handoff,
};
use crate::executor::automation::vcs::git::{
    self, GitTimeoutBudget, GitTimeoutBudgetGuard, commit_sha, git_command_success, git_output,
    orbit_committer_identity, rebase_in_progress,
};

pub(in crate::executor::automation) fn rebase_pr_branch<H>(
    host: &H,
    input: &Value,
) -> Result<Value, OrbitError>
where
    H: RunLifecycle + ReviewGate + HostEnvironment + Recovery + ?Sized,
{
    let context = load_handoff_context(host, input, "git_rebase")?;
    let executing = executing_git_run(host, input)?;
    let writer = host.git_rewriter(executing.as_deref())?;
    let result = {
        let _timeout_budget = GitTimeoutBudgetGuard::install(GitTimeoutBudget::from_input(input)?);
        preparation::synchronize(host, input, &context, |prepared, stale| {
            rebase_pr_branch_inner(host, writer, prepared, &context, stale)
        })
    };
    // Absorption bypasses the later validate step. Run its captured commands
    // on the final continued/chased head before no-diff settlement. The Git
    // rewrite budget is over: long validation must not exhaust that budget.
    let result = match result {
        Err(OrbitError::CandidateAbsorbed(candidate))
            if input.get("final_validation").and_then(Value::as_bool) == Some(true)
                && host
                    .validation_gates()
                    .captured_required_commands()
                    .is_some()
                && !context
                    .tasks
                    .iter()
                    .any(|task| task.tags.iter().any(|tag| tag == "no-diff-expected")) =>
        {
            match candidate_validate(
                host,
                &json!({
                    "job_run_id": recovery_run_id(input, &context),
                    "completed_task_ids": context.tasks.iter().map(|task| &task.id)
                        .collect::<Vec<_>>(),
                    "workspace_path": context.workspace_path,
                    "base_sha": candidate.base_sha,
                    "base_ref": candidate.base_ref,
                }),
            ) {
                Ok(_) => Err(OrbitError::CandidateAbsorbed(candidate)),
                Err(error) => Err(error),
            }
        }
        result => result,
    };
    match result {
        Ok(output) => Ok(output),
        Err(error) => {
            record_failed_handoff(host, &context, input, FailedHandoffPhase::Rebase, &error)?;
            Err(error)
        }
    }
}

fn rebase_pr_branch_inner<H: RunLifecycle + Recovery + RuntimeHostRunSettings + ?Sized>(
    host: &H,
    writer: Option<&dyn git::Rewriter>,
    input: &Value,
    context: &HandoffContext,
    stale: &mut bool,
) -> Result<Value, OrbitError> {
    let head = required_input_string(input, "head")?;
    let head_sha_before = required_input_string(input, "head_sha")?;
    let base = required_input_string(input, "base")?;
    let base_ref = required_input_string(input, "base_ref")?;
    let base_sha = required_input_string(input, "base_sha")?;
    let sync_required = input
        .get("sync_required")
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            OrbitError::InvalidInput("missing required input.sync_required".to_string())
        })?;
    let prepared_behind = input
        .get("commits_behind")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            OrbitError::InvalidInput("missing required input.commits_behind".to_string())
        })?;
    if sync_required != (prepared_behind > 0) {
        return Err(OrbitError::InvalidInput(
            "git_rebase: sync_required disagrees with the prepared divergence checkpoint"
                .to_string(),
        ));
    }
    let (committer_name, committer_email) =
        orbit_committer_identity(&host.run_settings().pr_config.conventions.commit_emails)?;
    let committer = (committer_name.as_str(), committer_email.as_str());
    let current_branch = git_output(
        &host.run_settings().execution.delivery,
        &context.workspace_path,
        &["rev-parse", "--abbrev-ref", "HEAD"],
    )?;
    if rebase_in_progress(
        &host.run_settings().execution.delivery,
        &context.workspace_path,
    )? {
        return refuse_or_recover_existing_rebase(
            writer,
            &host.run_settings().execution.delivery,
            &context.workspace_path,
            head,
            head_sha_before,
            base_sha,
        );
    }
    if current_branch.trim() != head {
        return Err(OrbitError::Execution(format!(
            "git_rebase: prepared branch '{head}' is not checked out (found '{}')",
            current_branch.trim()
        )));
    }
    if !git_command_success(
        &host.run_settings().execution.delivery,
        &context.workspace_path,
        &["diff", "--quiet", "--diff-filter=U"],
    )? {
        return Err(rebase_conflict_error(
            &host.run_settings().execution.delivery,
            &context.workspace_path,
            head_sha_before,
            base_sha,
            unmerged_paths(
                &host.run_settings().execution.delivery,
                &context.workspace_path,
            )?,
            "unresolved merge conflicts remain",
        )?);
    }

    let current_sha = commit_sha(
        &host.run_settings().execution.delivery,
        &context.workspace_path,
        head,
    )?;
    // A rewritten HEAD is judged by its host-certified recovery checkpoint,
    // looked up once here. That checkpoint also names the base the host
    // actually landed the candidate on: conflict recovery continues the
    // stopped rebase at the prepared pin and then follows a base that
    // advanced past it, so the retry must judge freshness against that
    // landed base rather than the stale pin.
    let recovery = if sync_required && current_sha != head_sha_before {
        recovered_rewrite(host, input, context, &current_sha)?
    } else {
        RecoveredRewrite::Absent
    };
    // [ORB-14668] A certified absorbed continuation left nothing to deliver,
    // whatever the base did since: re-observe it and hand the step to
    // verified no-diff settlement, or name why it is refused.
    if let RecoveredRewrite::Current(checkpoint) = &recovery
        && checkpoint.get("absorbed").is_some()
    {
        return Err(absorbed_outcome(host, input, context, head, checkpoint));
    }
    let base_sha = match &recovery {
        RecoveredRewrite::Current(checkpoint) => required_input_string(checkpoint, "base_sha")?,
        RecoveredRewrite::Overtaken(_)
        | RecoveredRewrite::Uncertified
        | RecoveredRewrite::Absent => base_sha,
    };

    let observed_base_sha = commit_sha(
        &host.run_settings().execution.delivery,
        &context.workspace_path,
        base_ref,
    )?;
    if observed_base_sha != base_sha {
        *stale = true;
        return Err(OrbitError::Execution(format!(
            "git_rebase: prepared base ref '{base_ref}' moved from checkpoint '{base_sha}' to '{observed_base_sha}'; refusing to lose concurrent base changes — prepare a fresh handoff checkpoint"
        )));
    }
    if let RecoveredRewrite::Overtaken(checkpoint) = &recovery {
        return chase::chase_advanced_base(
            host,
            writer,
            input,
            context,
            checkpoint,
            &current_sha,
            committer,
        );
    }

    let current = branch_freshness_against_ref(
        &host.run_settings().execution.delivery,
        &context.workspace_path,
        head,
        base_ref,
        base_sha,
    )?;
    if current.commits_ahead == 0 {
        return Err(OrbitError::Execution(format!(
            "git_rebase: recovered branch '{head}' no longer contains a candidate ahead of target base '{base_sha}'"
        )));
    }
    let (decision, rewritten, head_sha) = if current.commits_behind == 0 {
        if current_sha == head_sha_before {
            if sync_required {
                return Err(OrbitError::Execution(
                    "git_rebase: branch is unexpectedly fresh without changing the recorded pre-rewrite HEAD"
                        .to_string(),
                ));
            }
            ("skipped_current", false, current_sha)
        } else if sync_required {
            match recovery {
                RecoveredRewrite::Current(_) => ("reused_recovery", true, current_sha),
                RecoveredRewrite::Uncertified => {
                    // No host-certified evidence justifies inheriting this
                    // changed HEAD (a pre-authority-boundary checkpoint and a
                    // forged one look identical, and neither is trusted).
                    // Discard it and redo the rebase from the durable
                    // pre-rewrite checkpoint instead: a clean redo produces a
                    // freshly self-verified HEAD, and a redo that hits
                    // conflicts falls into the ordinary supported
                    // conflict-recovery path, which certifies fresh evidence
                    // on completion.
                    discard_rewrite(
                        writer,
                        &host.run_settings().execution.delivery,
                        &context.workspace_path,
                        head_sha_before,
                        "an unauthenticated rewritten HEAD",
                    )?;
                    perform_rebase_onto_base(
                        writer,
                        &host.run_settings().execution.delivery,
                        &context.workspace_path,
                        OntoBase {
                            head,
                            head_sha_before,
                            base_ref,
                            base_sha,
                            committer,
                        },
                    )?
                }
                // Dispatched to the chase above, after the base check.
                RecoveredRewrite::Overtaken(_) | RecoveredRewrite::Absent => {
                    return Err(OrbitError::Execution(
                        "git_rebase: changed HEAD has no exact host-validated recovery checkpoint"
                            .to_string(),
                    ));
                }
            }
        } else {
            return Err(OrbitError::Execution(format!(
                "git_rebase: branch HEAD changed from prepared checkpoint '{head_sha_before}' to '{current_sha}' without a recorded rewrite decision"
            )));
        }
    } else {
        if !sync_required || current_sha != head_sha_before {
            return Err(OrbitError::Execution(
                "git_rebase: branch state no longer matches the durable pre-rewrite checkpoint"
                    .to_string(),
            ));
        }
        perform_rebase_onto_base(
            writer,
            &host.run_settings().execution.delivery,
            &context.workspace_path,
            OntoBase {
                head,
                head_sha_before,
                base_ref,
                base_sha,
                committer,
            },
        )?
    };

    if rewritten && head_sha == base_sha {
        let checkpoint = certify_empty_rebase(host, input, context, base_sha)?;
        return Err(absorbed_outcome(host, input, context, head, &checkpoint));
    }

    Ok(json!({
        "phase": "rebase",
        "decision": decision,
        "head": head,
        "head_sha": head_sha,
        "head_sha_before": head_sha_before,
        "base": base,
        "base_ref": base_ref,
        "base_sha": base_sha,
        "remote_sha_before": input_string_field(input, "remote_sha"),
        "rewritten": rewritten,
    }))
}

/// The step failure for a recovered HEAD whose certified checkpoint says the
/// pinned base absorbed the candidate: a typed settlement failure once
/// [`verify_absorbed_candidate`] re-observes it, otherwise today's empty-branch
/// refusal with the typed reason.
fn absorbed_outcome<H: RunLifecycle + Recovery + RuntimeHostRunSettings + ?Sized>(
    host: &H,
    input: &Value,
    context: &HandoffContext,
    head: &str,
    checkpoint: &Value,
) -> OrbitError {
    let step_id = checkpoint
        .get("step_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let verified = match context.tasks.as_slice() {
        [task] => verify_absorbed_candidate(
            host,
            recovery_run_id(input, context),
            step_id,
            &task.id,
            &context.workspace_path,
        ),
        _ => Err(AbsorbedRefusal::new(
            AbsorbedReason::StaleCheckpoint,
            "an absorbed candidate settles exactly one task",
        )),
    };
    match verified {
        Ok(candidate) => OrbitError::CandidateAbsorbed(Box::new(orbit_common::CandidateAbsorbed {
            head: head.to_string(),
            base_sha: candidate.base_sha,
            base_ref: candidate.base_ref,
            covering_commit: candidate.covering_commit,
        })),
        Err(refusal) => OrbitError::Execution(format!(
            "git_rebase: recovered branch '{head}' no longer contains a candidate ahead of target base '{}'; {refusal}",
            checkpoint
                .get("base_sha")
                .and_then(Value::as_str)
                .unwrap_or_default()
        )),
    }
}
