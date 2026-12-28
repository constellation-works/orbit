//! Following a base that advanced after conflict recovery [ORB-14393].
//!
//! Completion re-pins its rebase to the base it fetches, so under concurrent
//! landings the base routinely moves between a certified conflict recovery
//! and the retry that delivers it. The retry's provenance guard still judges
//! exactly the checkpoint the current attempt prepared; when that checkpoint
//! is only behind (its base an ancestor of the prepared one), this module
//! carries the recovered HEAD onto the new base and certifies the result, or
//! hands a conflicting advance to another bounded conflict recovery.

use orbit_common::OrbitError;
use orbit_types::workflow::DeliveryRefusal;
use serde_json::{Value, json};

use super::{OntoBase, discard_rewrite, perform_rebase_onto_base};
use crate::context::RuntimeHostRunSettings;
use crate::context::dispatch_contract::DispatchError;
use crate::context::{RebaseRecoveryAttemptScope, Recovery, RunLifecycle};
use crate::executor::automation::input::{input_string_field, required_input_string};
use crate::executor::automation::vcs::candidate::freshness::checkpoint::recovery_run_id;
use crate::executor::automation::vcs::candidate::freshness::divergence::{
    branch_freshness_against_ref, original_base_sha,
};
use crate::executor::automation::vcs::candidate::freshness::rebase_recovery::{
    abort_owned_rebase, ensure_clean_for_rewrite, unmerged_paths,
};
use crate::executor::automation::vcs::commit::handoff::HandoffContext;
use crate::executor::automation::vcs::git::{
    self, commit_sha, git_failure_error, git_timeout_error, rebase_in_progress,
    timeout_recovery_error,
};

/// How many times one step may carry its certified recovery onto a base that
/// advanced past it. Every chase either rebases cleanly, which costs seconds,
/// or spends one more bounded conflict recovery; a base that keeps moving
/// past this holds as `base_chase_exhausted` for the owner drain to resume
/// in a new run, instead of looping or failing the delivery.
const MAX_BASE_CHASES: usize = 2;

/// Carry a certified recovered HEAD onto a base that advanced after the
/// recovery certified it [ORB-14393].
///
/// `recovered` landed the prepared rewrite on the checkpoint's base, which
/// the prepared base now strictly descends from. The recovered HEAD is
/// rebased onto the prepared base; a clean result is certified as this step's
/// newest recovery attempt for that base, so a retry reuses it and the
/// provenance guard keeps judging exactly the checkpoint the current attempt
/// prepared. A conflicting advance is aborted and the rebase is redone from
/// the prepared pre-rewrite HEAD, so the ordinary bounded conflict recovery
/// can be admitted on its stopped rebase. Each chase onto a new base counts
/// against [`MAX_BASE_CHASES`] in the host's own attempt record.
pub(super) fn chase_advanced_base<H: RunLifecycle + Recovery + RuntimeHostRunSettings + ?Sized>(
    host: &H,
    writer: Option<&dyn git::Rewriter>,
    input: &Value,
    context: &HandoffContext,
    checkpoint: &Value,
    recovered: &str,
    committer: (&str, &str),
) -> Result<Value, OrbitError> {
    let workspace = context.workspace_path.as_path();
    let head = required_input_string(input, "head")?;
    let head_sha_before = required_input_string(input, "head_sha")?;
    let base_ref = required_input_string(input, "base_ref")?;
    let base_sha = required_input_string(input, "base_sha")?;
    let run_id = recovery_run_id(input, context);
    let step_id = required_input_string(checkpoint, "step_id")?;
    let recovered_base = required_input_string(checkpoint, "base_sha")?;

    let mut bases = host
        .rebase_recovery_attempts(run_id, step_id)?
        .into_iter()
        .map(|attempt| attempt.target_base_sha)
        .collect::<std::collections::BTreeSet<_>>();
    // A resumed run starts from its source's certified base, which its own
    // attempt ledger does not contain. Keep that starting base in the count
    // after this run certifies its first chase, too; otherwise a retry could
    // follow one more base than the per-run limit permits.
    if let Some(source) = host
        .get_job_run(run_id)?
        .and_then(|run| run.retry_source_run_id)
        && let Some(state) = host.read_run_state(&source)?
        && let Some(start) = state.rebase_recovery_checkpoints.get(step_id)
        && let Some(base) = start.get("base_sha").and_then(Value::as_str)
    {
        bases.insert(base.to_string());
    }
    bases.insert(recovered_base.to_string());
    bases.insert(base_sha.to_string());
    if bases.len() - 1 > MAX_BASE_CHASES {
        return Err(OrbitError::DeliveryRefused {
            cause: None,
            refusal: DeliveryRefusal::BaseChaseExhausted,
            message: format!(
                "base_chase_exhausted: '{base_ref}' advanced to '{base_sha}' after step \
             `{step_id}` certified recovered HEAD '{recovered}' on '{recovered_base}', and the \
             step has already followed its base {MAX_BASE_CHASES} time(s); refusing to chase \
             it again in this run. The certified recovery and PR are kept for the next \
             authorized owner drain pass"
            ),
        });
    }

    let what = "a recovered HEAD the base advanced past";
    ensure_clean_for_rewrite(
        &host.run_settings().execution.delivery,
        workspace,
        head_sha_before,
        what,
    )?;
    let chased = git::rewrite(
        writer,
        &host.run_settings().execution.delivery,
        workspace,
        git::Rewrite::Onto(base_sha),
        Some(committer),
    )?;
    if chased.success {
        let after = branch_freshness_against_ref(
            &host.run_settings().execution.delivery,
            workspace,
            head,
            base_ref,
            base_sha,
        )?;
        if after.commits_behind != 0 || after.commits_ahead == 0 {
            return Err(OrbitError::Execution(format!(
                "git_rebase: rebasing recovered HEAD '{recovered}' onto '{base_sha}' did not \
                 leave a candidate on that base"
            )));
        }
        let head_sha = commit_sha(&host.run_settings().execution.delivery, workspace, head)?;
        certify_chase(host, input, context, checkpoint, recovered, &head_sha)?;
        return Ok(json!({
            "phase": "rebase",
            "decision": "chased_recovery",
            "head": head,
            "head_sha": head_sha,
            "head_sha_before": head_sha_before,
            "base": required_input_string(input, "base")?,
            "base_ref": base_ref,
            "base_sha": base_sha,
            "remote_sha_before": input_string_field(input, "remote_sha"),
            "rewritten": true,
        }));
    }

    let conflicting_paths = if chased.timed_out {
        Vec::new()
    } else {
        unmerged_paths(&host.run_settings().execution.delivery, workspace)?
    };
    if rebase_in_progress(&host.run_settings().execution.delivery, workspace)? {
        abort_owned_rebase(writer, &host.run_settings().execution.delivery, workspace)?;
    }
    if commit_sha(&host.run_settings().execution.delivery, workspace, head)? != recovered {
        return Err(OrbitError::Execution(format!(
            "git_rebase: aborting the rebase of recovered HEAD '{recovered}' onto '{base_sha}' \
             did not restore it"
        )));
    }
    if chased.timed_out {
        let timeout = git_timeout_error(
            workspace,
            &["rebase", base_sha],
            chased.timeout_ms,
            &chased.stderr,
        );
        return Err(timeout_recovery_error(
            chased.timeout_ms,
            format!(
                "{timeout}; the rebase of recovered HEAD '{recovered}' onto '{base_sha}' was aborted \
             and the recovered HEAD kept. This is timeout recovery, not a merge conflict."
            ),
        ));
    }
    if conflicting_paths.is_empty() {
        return Err(git_failure_error(
            workspace,
            &["rebase", base_sha],
            chased.exit_code,
            &chased.stderr,
        ));
    }

    // The resolution the recovery certified does not carry onto the advanced
    // base. Recovery is only admitted on a rebase of the prepared HEAD, so
    // redo it from there; the earlier resolution stays reachable by its SHA.
    discard_rewrite(
        writer,
        &host.run_settings().execution.delivery,
        workspace,
        head_sha_before,
        what,
    )?;
    let (decision, rewritten, head_sha) = perform_rebase_onto_base(
        writer,
        &host.run_settings().execution.delivery,
        workspace,
        OntoBase {
            head,
            head_sha_before,
            base_ref,
            base_sha,
            committer,
        },
    )
    .map_err(|error| match error {
        OrbitError::RecoverableVcsConflict(mut conflict) => {
            conflict.diagnostic = format!(
                "{}; base '{base_ref}' advanced past the certified resolution \
                         '{recovered}' onto '{recovered_base}', which conflicts with it",
                conflict.diagnostic
            );
            OrbitError::RecoverableVcsConflict(conflict)
        }
        other => other,
    })?;
    Ok(json!({
        "phase": "rebase",
        "decision": decision,
        "head": head,
        "head_sha": head_sha,
        "head_sha_before": head_sha_before,
        "base": required_input_string(input, "base")?,
        "base_ref": base_ref,
        "base_sha": base_sha,
        "remote_sha_before": input_string_field(input, "remote_sha"),
        "rewritten": rewritten,
    }))
}

/// Certify a clean chase as `checkpoint`'s step's newest recovery: the
/// prepared rewrite, landed on the prepared base, with the host's own attempt.
fn certify_chase<H: Recovery + RuntimeHostRunSettings + ?Sized>(
    host: &H,
    input: &Value,
    context: &HandoffContext,
    checkpoint: &Value,
    recovered: &str,
    head_sha: &str,
) -> Result<(), OrbitError> {
    let workspace = context.workspace_path.as_path();
    let run_id = recovery_run_id(input, context);
    let step_id = required_input_string(checkpoint, "step_id")?;
    let head_sha_before = required_input_string(input, "head_sha")?;
    let base_sha = required_input_string(input, "base_sha")?;
    let workspace_path = workspace.to_string_lossy().into_owned();
    let dispatch = |error: DispatchError| OrbitError::Execution(error.to_string());
    let attempt = host
        .begin_rebase_recovery_attempt(
            run_id,
            step_id,
            &RebaseRecoveryAttemptScope {
                workspace_path: workspace_path.clone(),
                head_sha_before: head_sha_before.to_string(),
                target_base_sha: base_sha.to_string(),
            },
        )
        .map_err(dispatch)?;
    let original_base = original_base_sha(
        &host.run_settings().execution.delivery,
        workspace,
        head_sha_before,
        base_sha,
    )?;
    host.checkpoint_rebase_recovery(
        run_id,
        step_id,
        &json!({
            "run_id": run_id,
            "step_id": step_id,
            "task_ids": checkpoint["task_ids"],
            "workspace_path": workspace_path,
            "head": input["head"],
            "head_sha_before": head_sha_before,
            "original_base_sha": original_base,
            "base_ref": input["base_ref"],
            "target_base_sha": base_sha,
            "base_sha": base_sha,
            "remote_sha_before": input.get("remote_sha").cloned().unwrap_or(Value::Null),
            "head_sha": head_sha,
            "chased_from": recovered,
            "companion_paths": [],
            "rewritten": true,
            "recovery_attempt": attempt,
        }),
    )
    .map_err(dispatch)
}
