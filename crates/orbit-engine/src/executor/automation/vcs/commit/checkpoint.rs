//! The pinned setup checkpoint the batch commit compares HEAD against, and the
//! structured clean-tree evidence that may stand in for a new commit.

use orbit_common::OrbitError;
use serde_json::Value;
use std::path::Path;

use super::already::landed::{self as already_landed, AlreadyLanded};
use super::already::resolved as already_resolved;
use super::clean_tree::Verifier;
use super::no_diff::{self, NoDiff};
use super::tagged_no_diff;
use crate::context::RuntimeHostRunSettings;
use crate::context::{HostEnvironment, RunLifecycle, VcsEnvironment};
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::vcs::git::git_output;
use crate::executor::automation::vcs::retry_lineage::retry_chain_to;

/// Persisted author of a host system write (`ActorIdentity::System`).
///
/// Ordinary task updates stamp the caller's identity instead, so this label
/// is the provenance of a legacy settlement comment, not a string the
/// subject can choose.
const SYSTEM_STAMPED_AUTHOR: &str = "system";

/// Outcome of comparing `input.base_sha` with the worktree's current HEAD.
pub(in crate::executor::automation::vcs) enum PinnedHead {
    /// No base was pinned by the caller, so this step attributes no history.
    Unpinned,
    Matched(String),
    Changed {
        base_sha: String,
        head_sha: String,
    },
}

/// The `regression_from` culprits this run's implementer supplied, which the
/// owner records as relations on acceptance [ORB-24696]. Read through the
/// same implementation-output channel the commit step uses for its summary.
fn supplied_regression_from_input<H: RunLifecycle + ?Sized>(
    host: &H,
    run_id: &str,
    input: &Value,
) -> Result<Vec<String>, OrbitError> {
    let Some(output) = super::summary::commit_implementation_input(host, run_id, input)? else {
        return Ok(Vec::new());
    };
    let Some(implementation) = output.get("implementation") else {
        return Ok(Vec::new());
    };
    orbit_types::workflow::implementer_regression_from(implementation)
        .map_err(|defect| OrbitError::InvalidInput(format!("invalid implementer output: {defect}")))
}

/// Accept a clean tree at the pinned HEAD only with structured evidence: a
/// run's no-diff claim for this task and HEAD [ORB-13145], or a verified
/// covering delivery. A stale artifact of one kind never shadows valid
/// evidence of the other, including a definite inline-size refusal. Unknown
/// artifact-read outcomes still refuse; when both routes fail, both refusals
/// are reported. Without either report, admitted implementation selectors may
/// settle a claimed task as already resolved at this pinned base; its host
/// replays the selectors before handoff. Owner runs require a report.
pub(in crate::executor::automation::vcs) fn verify_clean_tree<
    H: RunLifecycle + HostEnvironment + ?Sized,
>(
    host: &H,
    task: &orbit_types::task::Task,
    workspace_path: &Path,
    run_id: &str,
    base_sha: &str,
    input: &Value,
) -> Result<Value, OrbitError> {
    let no_diff_error = match host.get_task_artifact(&task.id, no_diff::ARTIFACT) {
        Ok(None) => {
            // Only definitely absent reports permit implementation evidence.
            // An invalid report remains authoritative and an unknown read
            // refuses without retrying it through the fallback.
            match host.get_task_artifact(&task.id, already_landed::ARTIFACT) {
                Ok(None) => {
                    if let Some(output) =
                        super::summary::commit_implementation_input(host, run_id, input)?
                        && super::implementer::admit_implementer_already_resolved(
                            &output["implementation"],
                            host.worker_claim().is_some(),
                        )?
                        && let Some(evidence) =
                            already_resolved::evidence_from_implementation(&output)?
                    {
                        return Ok(already_resolved::checkpoint(
                            &task.id, run_id, base_sha, evidence,
                        ));
                    }
                }
                Ok(Some(_)) | Err(OrbitError::InvalidInput(_)) => {}
                Err(error) => return Err(error),
            }
            let supplied = supplied_regression_from_input(host, run_id, input)?;
            return AlreadyLanded::verify_with_supplied_regression_from(
                host,
                task,
                workspace_path,
                run_id,
                base_sha,
                &supplied,
            );
        }
        Ok(Some(_)) => match NoDiff::verify(host, task, workspace_path, run_id, base_sha) {
            Ok(checkpoint) => return Ok(checkpoint),
            Err(error @ (OrbitError::Execution(_) | OrbitError::InvalidInput(_))) => error,
            Err(error) => return Err(error),
        },
        // Named reads reject oversized persisted reports as invalid input.
        // That is a definite refusal of this route, not a failed transport.
        Err(error @ OrbitError::InvalidInput(_)) => error,
        Err(error) => return Err(error),
    };
    match host.get_task_artifact(&task.id, already_landed::ARTIFACT) {
        Ok(None) => Err(no_diff_error),
        Ok(Some(_)) => {
            let supplied = supplied_regression_from_input(host, run_id, input)?;
            AlreadyLanded::verify_with_supplied_regression_from(
                host,
                task,
                workspace_path,
                run_id,
                base_sha,
                &supplied,
            )
            .map_err(|error| OrbitError::Execution(format!("{no_diff_error}; {error}")))
        }
        Err(error @ OrbitError::InvalidInput(_)) => {
            Err(OrbitError::Execution(format!("{no_diff_error}; {error}")))
        }
        Err(error) => Err(error),
    }
}

/// The commit checkpoint a no-diff promotion or completion must recheck, when
/// the commit step accepted evidence rather than the side-effect-only tag.
pub(in crate::executor::automation::vcs) fn verified_clean_tree_checkpoint(
    input: &Value,
) -> Option<&Value> {
    input.get("already_landed_checkpoint").filter(|checkpoint| {
        matches!(
            checkpoint.get("decision").and_then(Value::as_str),
            Some(already_landed::DECISION | no_diff::DECISION | already_resolved::DECISION)
        )
    })
}

/// Recheck a [`verified_clean_tree_checkpoint`] against live task and Git state.
pub(in crate::executor::automation::vcs) fn verify_clean_tree_handoff<
    H: RunLifecycle + HostEnvironment + ?Sized,
>(
    host: &H,
    tasks: &[orbit_types::task::Task],
    workspace_path: &Path,
    run_id: &str,
    checkpoint: &Value,
) -> Result<(), OrbitError> {
    match checkpoint.get("decision").and_then(Value::as_str) {
        Some(no_diff::DECISION) => {
            NoDiff::verify_handoff(host, tasks, workspace_path, run_id, checkpoint)
        }
        Some(tagged_no_diff::DECISION) => match tasks {
            [task] => tagged_no_diff::verify_handoff(
                &host.run_settings().execution.delivery,
                task,
                workspace_path,
                checkpoint,
            ),
            _ => Err(OrbitError::PolicyDenied(
                "a no-diff-expected checkpoint covers exactly one task".into(),
            )),
        },
        Some(already_resolved::DECISION) => match tasks {
            [task] => already_resolved::verify_handoff(
                &host.run_settings().execution.delivery,
                task,
                workspace_path,
                checkpoint,
            ),
            _ => Err(OrbitError::PolicyDenied(
                "an already-resolved checkpoint covers exactly one task".into(),
            )),
        },
        _ => AlreadyLanded::verify_handoff(host, tasks, workspace_path, run_id, checkpoint),
    }
}

/// The checkpoint a claimed leaf's NoDiff handoff pins: a verified clean tree,
/// or a claimed `no-diff-expected` skip that names its run and base
/// [ORB-14791]. The owner's own skip names neither and never qualifies.
pub(in crate::executor::automation::vcs) fn claimed_clean_base_checkpoint(
    input: &Value,
) -> Option<&Value> {
    verified_clean_tree_checkpoint(input).or_else(|| {
        input.get("already_landed_checkpoint").filter(|checkpoint| {
            checkpoint.get("decision").and_then(Value::as_str) == Some(tagged_no_diff::DECISION)
                && checkpoint.get("job_run_id").is_some_and(Value::is_string)
                && checkpoint.get("base_sha").is_some_and(Value::is_string)
        })
    })
}

/// Owner revalidation on an independently observed base, without modifying
/// the owner's checkout or requiring the executor's branch to exist there.
pub(in crate::executor::automation::vcs) fn verify_clean_tree_handoff_at_revision<
    H: RunLifecycle + HostEnvironment + ?Sized,
>(
    host: &H,
    task: &orbit_types::task::Task,
    workspace: &Path,
    run_id: &str,
    checkpoint: &Value,
    supplied_regression_from: &[String],
) -> Result<(), OrbitError> {
    match checkpoint["decision"].as_str() {
        Some(no_diff::DECISION) => {
            NoDiff::verify_handoff_at_revision(host, task, workspace, run_id, checkpoint)
        }
        Some(already_landed::DECISION) => {
            AlreadyLanded::verify_handoff_at_revision_with_supplied_regression_from(
                host,
                task,
                workspace,
                run_id,
                checkpoint,
                supplied_regression_from,
            )
        }
        Some(tagged_no_diff::DECISION) => {
            tagged_no_diff::verify_handoff_at_revision(task, checkpoint)
        }
        Some(already_resolved::DECISION) => {
            already_resolved::verify_handoff_at_revision(task, checkpoint)
        }
        _ => Err(OrbitError::PolicyDenied(
            "a NoDiff handoff requires a verified clean-tree checkpoint".into(),
        )),
    }
}

/// Compare HEAD with the immutable checkpoint `worktree_setup` pinned for this
/// run without traversing or interpreting provider-created history.
///
/// ORB-10380: the input is a commit id resolved once at worktree creation, not
/// a ref name. `refs/remotes/origin/<base>` is shared by every worktree off the
/// one `.git`, so any sibling run's fetch or any merge moves it mid-run; a
/// commit step that re-resolved the name failed every older in-flight run by
/// construction. Nothing here resolves a ref.
pub(in crate::executor::automation::vcs) fn validate_pinned_head(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    input: &Value,
) -> Result<PinnedHead, OrbitError> {
    let Some(pinned) = input_string_field(input, "base_sha") else {
        return Ok(PinnedHead::Unpinned);
    };
    let pinned = pinned_object_id(&pinned)?;

    let base_sha = git_output(
        process_env,
        workspace_path,
        &["rev-parse", "--verify", &format!("{pinned}^{{commit}}")],
    )
    .map_err(|error| {
        OrbitError::Execution(format!(
            "commit_batch_changes: pinned base commit '{pinned}' is not present in worktree \
             '{}': {error}",
            workspace_path.display()
        ))
    })?;
    let head_sha = git_output(
        process_env,
        workspace_path,
        &["rev-parse", "--verify", "HEAD^{commit}"],
    )?;

    if base_sha == head_sha {
        return Ok(PinnedHead::Matched(base_sha));
    }

    Ok(PinnedHead::Changed { base_sha, head_sha })
}

/// Whether HEAD is a descendant of the pinned setup checkpoint.
///
/// `validate_pinned_head` only compares object ids; it does not walk history.
/// The `no-diff-expected` tag may proceed past a moved HEAD only when that
/// HEAD sits on the pin (the run's own commits — ORB-12683). A non-descendant
/// HEAD, including an orphan/unrelated root, still fails closed (ORB-12690).
pub(in crate::executor::automation::vcs) fn head_descends_from_pin(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
    base_sha: &str,
    head_sha: &str,
) -> Result<bool, OrbitError> {
    crate::executor::automation::vcs::git::is_ancestor(
        process_env,
        workspace_path,
        base_sha,
        head_sha,
    )
}

/// Accept only the exact repair HEAD observed during final recovery, after its
/// resume decision was durably applied. A descendant of that repair or an
/// unrelated worktree gains no permission from the record.
///
/// The receipt is read from the run executing this step (`input.run_id`). A
/// generic resume keeps the worktree's original batch as `checkpoint_owner`,
/// while its own final recovery records the receipt in the resumed run's
/// state. That receipt counts only when the executing run is a bounded
/// same-job retry descendant of the checkpoint owner, the receipt was recorded
/// on that chain, and the task is still bound to the checkpoint owner.
pub(in crate::executor::automation::vcs) fn head_matches_final_recovery<
    H: RunLifecycle + RuntimeHostRunSettings + ?Sized,
>(
    host: &H,
    input: &Value,
    checkpoint_owner: &str,
    task_id: &str,
    workspace_path: &Path,
    base_sha: &str,
    head_sha: &str,
) -> Result<bool, OrbitError> {
    let active_run_id =
        input_string_field(input, "run_id").unwrap_or_else(|| checkpoint_owner.to_string());
    let Some(checkpoint) = host
        .read_run_state(&active_run_id)?
        .and_then(|state| state.final_recovery)
    else {
        return Ok(false);
    };
    if checkpoint.task_id != task_id
        || !matches!(
            checkpoint.outcome,
            Some(orbit_types::workflow::FinalRecoveryCheckpointOutcome::Resume)
        )
        || !matches!(
            checkpoint.decision,
            Some(orbit_types::workflow::FinalRecoveryDecision::Resume { .. })
        )
    {
        return Ok(false);
    }
    let Some(repair) = checkpoint.repair_commit else {
        return Ok(false);
    };
    if repair.head_sha != head_sha
        || repair.head_sha_before == head_sha
        || repair.workspace_path != workspace_path.canonicalize()?
        || !head_descends_from_pin(
            &host.run_settings().execution.delivery,
            workspace_path,
            base_sha,
            &repair.head_sha_before,
        )?
        || !head_descends_from_pin(
            &host.run_settings().execution.delivery,
            workspace_path,
            &repair.head_sha_before,
            head_sha,
        )?
    {
        return Ok(false);
    }
    if active_run_id == checkpoint_owner {
        return Ok(true);
    }
    let Some(chain) = retry_chain_to(host, &active_run_id, checkpoint_owner)? else {
        return Ok(false);
    };
    Ok(chain.contains(&checkpoint.key.run_id)
        && host.get_task(task_id)?.job_run_id.as_deref() == Some(checkpoint_owner))
}

/// Accept HEAD only when a settled before-landing review recorded it as its
/// final commit and it descends from the pinned base.
///
/// A before-landing reviewer may commit its repair in the same worktree and
/// settle with that commit as `final_commit`. When final recovery then
/// resumes implementation, HEAD is still that reviewer commit: it is the
/// candidate, not unexplained drift. An extra commit on top, a HEAD no
/// settlement recorded, a non-descendant HEAD, or a before-PR settlement
/// gains no permission from any settlement: before-PR settlements must not
/// authorize another run's HEAD, or the original owner without a final
/// recovery receipt would also be admitted (ORB-24328 follow-up).
///
/// Trusted evidence is the gate's typed history receipt, or a legacy comment
/// whose stored author is `SYSTEM_STAMPED_AUTHOR`. The public task update
/// accepts the same display prose from an implementer; that prose is not
/// provenance (STD-05 §R1).
pub(in crate::executor::automation::vcs) fn head_matches_settled_review<
    H: RunLifecycle + RuntimeHostRunSettings + ?Sized,
>(
    host: &H,
    task_id: &str,
    workspace_path: &Path,
    base_sha: &str,
    head_sha: &str,
) -> Result<bool, OrbitError> {
    if !head_descends_from_pin(
        &host.run_settings().execution.delivery,
        workspace_path,
        base_sha,
        head_sha,
    )? {
        return Ok(false);
    }
    let history = host.get_task_history(task_id)?;
    let comments = host.get_task_comments(task_id)?;
    let trusted_comments: Vec<_> = comments
        .into_iter()
        .filter(|comment| comment.by == SYSTEM_STAMPED_AUTHOR)
        .collect();
    let settlements = orbit_types::task::recorded_review_settlements(&history, &trusted_comments);
    for (_, settlement) in settlements {
        if settlement.gate != orbit_types::task::ReviewSettlementGate::BeforeLanding {
            continue;
        }
        let Some(final_commit) = settlement.final_commit.as_deref() else {
            continue;
        };
        if final_commit.eq_ignore_ascii_case(head_sha) {
            return Ok(true);
        }
        // Legacy settlements may record a short id; resolve it in this
        // worktree before comparing. Only hexadecimal object-id prefixes are
        // valid here: resolving arbitrary revision expressions such as `HEAD`
        // would let a later, unrecorded commit authorize itself. Unresolvable
        // records prove nothing.
        if !(4..=64).contains(&final_commit.len())
            || !final_commit.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            continue;
        }
        if let Ok(resolved) = git_output(
            &host.run_settings().execution.delivery,
            workspace_path,
            &[
                "rev-parse",
                "--verify",
                &format!("{final_commit}^{{commit}}"),
            ],
        ) && resolved.trim().eq_ignore_ascii_case(head_sha)
            && resolved
                .trim()
                .get(..final_commit.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(final_commit))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Reject anything that is not a full Git object id.
///
/// The commit step's contract is a base pinned at worktree setup; accepting a
/// ref name here would silently restore the moving-base failure (ORB-10380).
pub(super) fn pinned_object_id(value: &str) -> Result<String, OrbitError> {
    let candidate = value.trim();
    let is_object_id =
        matches!(candidate.len(), 40 | 64) && candidate.chars().all(|c| c.is_ascii_hexdigit());
    if !is_object_id {
        return Err(OrbitError::InvalidInput(format!(
            "git_commit: input.base_sha must be the full commit id pinned by worktree_setup, got \
             '{value}'; the commit step never resolves a ref name because the shared base ref \
             moves while a run is in flight"
        )));
    }
    Ok(candidate.to_ascii_lowercase())
}
