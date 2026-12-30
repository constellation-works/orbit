//! Completing a pull request delivery: input pins, completion and task updates.

use orbit_common::OrbitError;
use orbit_types::task::{SECURITY_STATE_REVIEW_TAG, requires_security_state_review};
use orbit_types::workflow::{
    CompletionHold, DeliveryRefusal, EngineDeterministicAction, RunCompletion,
    is_pr_auto_fix_check_repair, run_completion,
};
use serde_json::{Value, json};

use super::drive::{CompletionDrive, Delivery, drive_pr_to_merged};
use super::merge_quota::check_merge_quota_resume;
use super::mutation::{
    ensure_all_tasks_no_diff_expected, repaired_quota_failure, resolve_pr_number,
};
use super::observation::Observation;
use super::reviewed::reviewed_head_sha;
use crate::context::{HostEnvironment, Recovery, ReviewGate, ReviewLandingRequest, RunLifecycle};
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::task_update::{authorization_note, complete_tasks};
use crate::executor::automation::vcs::commit;
use crate::executor::automation::vcs::commit::handoff::{HandoffContext, load_handoff_context};
use crate::executor::automation::vcs::delivery::auto_fix::AutoFix;
use crate::executor::automation::vcs::delivery::completion_hold::{
    ChangedPaths, CompletionHoldCheck, evaluate_completion_hold, pull_request_changed_paths,
    record_completion_hold,
};
use crate::executor::automation::vcs::delivery::merge;
use crate::executor::automation::vcs::delivery::unmet_criteria::{
    completion_preflight_bubblewrap, landed_pull_request_evidence,
};

pub(in crate::executor::automation) fn pr_complete<H>(
    host: &H,
    input: &Value,
) -> Result<Value, OrbitError>
where
    H: RunLifecycle + ReviewGate + HostEnvironment + Recovery + ?Sized,
{
    let pinned = landing_review_pins(input);
    let input = pinned.as_ref().unwrap_or(input);
    // Resolve the bundle exactly as `pr_promote` does: the shared handoff
    // context validates that every named task still belongs to this run and has
    // not been diverted, which is the same precondition completion needs.
    let context = load_handoff_context(host, input, "pr_complete")?;

    // A `no-diff-expected` bundle delivered nothing to merge, so there is no PR
    // to verify. Its validation *is* the delivery, and completion authority
    // covers it. Untagged already-landed or verified no-diff work must instead
    // recheck the exact accepted evidence, mirroring the guard `pr_promote`
    // applies.
    let no_diff_expected = input
        .get("no_diff_expected")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let task_ids = context
        .tasks
        .iter()
        .map(|task| task.id.clone())
        .collect::<Vec<_>>();
    // [ORB-23322] `completion.hold` only ever lowers a granted `done`; a
    // watch-only auto-fix run has no completion to hold.
    let hold_rules = if run_completion(input) == Some(RunCompletion::Done) {
        host.run_settings().completion_hold_rules.clone()
    } else {
        Vec::new()
    };
    let mut delivery_fragment = None;
    let mut delivery_decision = None;
    // Post-handoff evidence this completion observed on the landed head.
    let mut observed = Vec::new();
    let merge_outcome = if no_diff_expected {
        if let Some(checkpoint) = commit::verified_clean_tree_checkpoint(input) {
            commit::verify_clean_tree_handoff(
                host,
                &context.tasks,
                &context.workspace_path,
                input_string_field(input, "run_id")
                    .as_deref()
                    .unwrap_or(&context.batch_id),
                checkpoint,
            )?;
            // Name the covering commit in the done transition, so the landing
            // is readable from task history (and from the comment that closes
            // the task's stale PRs).
            delivery_fragment = checkpoint
                .pointer("/already_landed/covering_commit")
                .and_then(Value::as_str)
                .map(|commit| format!("already landed as {commit}"));
            json!({ "merged": false, "reason": checkpoint["decision"], "evidence": checkpoint })
        } else {
            ensure_all_tasks_no_diff_expected(&context.tasks)?;
            json!({ "merged": false, "reason": "no_diff_expected" })
        }
    } else {
        let security_tasks = context
            .tasks
            .iter()
            .filter(|task| requires_security_state_review(&task.tags));
        let exact_review_required = security_tasks.clone().next().is_some();
        // A resumed delivery may already have an authenticated approval for
        // its published head, even if its checkpoint carries no review pin.
        let from_publication = (exact_review_required && reviewed_head_sha(input).is_none())
            .then(|| input_string_field(input, "published_head_sha"))
            .flatten()
            .map(|head| {
                let mut pinned = input.clone();
                pinned["reviewed_head_sha"] = json!(head);
                pinned
            });
        let input = from_publication.as_ref().unwrap_or(input);
        let reviewed = reviewed_head_sha(input);
        for task in security_tasks {
            let ready = match &reviewed {
                Some(head) => host.security_state_review_ready(task, head)?,
                None => false,
            };
            if !ready {
                return Err(OrbitError::DeliveryRefused {
                    cause: None,
                    refusal: DeliveryRefusal::RequirementsUnsatisfied,
                    message: format!(
                        "`{SECURITY_STATE_REVIEW_TAG}` requires a passing review of this exact candidate before landing"
                    ),
                });
            }
        }
        let workspace_path = context.workspace_path.to_string_lossy().into_owned();
        let pr_number = resolve_pr_number(input, &context.tasks)?;
        merge::check_standing_holds(host, &context.tasks)?;
        check_held_pr(
            host,
            input,
            &context,
            &pr_number,
            input["published_head_sha"].as_str(),
        )?;
        let process_env = host.run_settings().execution.delivery.clone();
        let observation = Observation::for_run(host, &process_env, &context.workspace_path);
        // [ORB-23322] Decide a hold on the files the pull request changes
        // before anything merges, so a held change waits for a person.
        if !hold_rules.is_empty() {
            let changed = pull_request_changed_paths(
                &observation.checkout,
                input_string_field(input, "base").as_deref(),
                input_string_field(input, "base_sync").as_deref() == Some("local"),
                input_string_field(input, "published_head_sha").as_deref(),
            );
            if let Some(hold) =
                evaluate_completion_hold(&hold_rules, &context.tasks, &changed, &context.batch_id)?
            {
                record_completion_hold(host, &task_ids, &hold)?;
                return held_without_merge(
                    host,
                    &observation,
                    input,
                    &context,
                    &task_ids,
                    &pr_number,
                    &hold,
                );
            }
        }
        let auto_fix = AutoFix::from_input(host, input, &task_ids, &context.batch_id)?;
        let resuming_unsent_merge = !auto_fix.as_ref().is_some_and(AutoFix::watch_only)
            && check_merge_quota_resume(host, &process_env, &context, &pr_number)?;
        // [ORB-23445] The driver may adopt or publish a repaired head, or
        // refresh the candidate, after the check above evaluated the
        // originally published head. Carry the policy in so every actual
        // candidate is re-evaluated before a merge/auto-merge request.
        let hold_check = (!hold_rules.is_empty()).then(|| CompletionHoldCheck {
            rules: hold_rules.clone(),
            tasks: context.tasks.clone(),
            run_id: context.batch_id.clone(),
        });
        let delivered = match drive_pr_to_merged(
            host,
            CompletionDrive {
                observation: &observation,
                input,
                workspace_path: &workspace_path,
                pr_number: &pr_number,
                task_ids: &task_ids,
                auto_fix: auto_fix.as_ref(),
                hold_check: hold_check.as_ref(),
                exact_review_required: exact_review_required || resuming_unsent_merge,
            },
        )
        .map_err(|error| repaired_quota_failure(host, input, error))?
        {
            Delivery::Held(hold) => {
                record_completion_hold(host, &task_ids, &hold)?;
                return held_without_merge(
                    host,
                    &observation,
                    input,
                    &context,
                    &task_ids,
                    &pr_number,
                    &hold,
                );
            }
            Delivery::Merged(delivered) => delivered,
            Delivery::RebasedForReview { rebased, reason } => {
                return Ok(json!({
                    "phase": "complete",
                    "no_diff_expected": false,
                    "re_review_required": true,
                    "rebased": rebased,
                    "merge": {
                        "merged": false,
                        "reason": reason,
                        "pr_number": pr_number,
                        "reviewed_head_sha": reviewed_head_sha(input),
                    },
                    "completed_task_ids": [],
                    "skipped_task_ids": [],
                }));
            }
            // Repair authority alone: the watch ends here and the task
            // stays in review.
            Delivery::Watched(outcome) => {
                return Ok(json!({
                    "phase": "complete",
                    "no_diff_expected": false,
                    "re_review_required": false,
                    "merge": outcome,
                    "completed_task_ids": [],
                    "skipped_task_ids": [],
                }));
            }
        };
        // [ORB-11333] The certificate only carries into coverage when the
        // landing that actually happened is verified against it.
        if let Some(reviewed_head_sha) = reviewed_head_sha(input) {
            host.record_review_landing(&ReviewLandingRequest {
                run_id: context.batch_id.clone(),
                task_ids: task_ids.clone(),
                workspace_path: context.workspace_path.clone(),
                pr_number: pr_number.clone(),
                base: input_string_field(input, "base").unwrap_or_default(),
                reviewed_head_sha,
                managed_merge: delivered.outcome["managed_merge"]
                    .as_bool()
                    .unwrap_or(false),
                landed_commit: delivered
                    .outcome
                    .get("landed_commit")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
            })?;
        }
        delivery_fragment = Some(delivered.evidence.authorization_fragment());
        delivery_decision = delivered
            .evidence
            .pr_number()
            .parse::<u64>()
            .ok()
            .filter(|&number| number > 0)
            .map(|pr_number| {
                orbit_types::task::TaskDecision::PullRequestDelivered(
                    orbit_types::task::PullRequestDeliveryEvidence {
                        pr_number,
                        merge_commit: delivered.evidence.merge_commit().to_string(),
                    },
                )
            });
        let preflight_bubblewrap = delivered.preflight_bubblewrap.or_else(|| {
            completion_preflight_bubblewrap(
                host,
                &task_ids,
                delivered.evidence.pr_number(),
                delivered.evidence.head_sha(),
            )
        });
        observed = landed_pull_request_evidence(
            host,
            &observation.pull_requests,
            &context.workspace_path,
            &delivered.evidence,
            &task_ids,
            preflight_bubblewrap.as_ref(),
        );
        delivered.outcome
    };

    // [ORB-23322] A no-diff completion has no pull request diff; its task's
    // complexity, type and tags can still hold it.
    if no_diff_expected
        && let Some(hold) = evaluate_completion_hold(
            &hold_rules,
            &context.tasks,
            &ChangedPaths::NoDiff,
            &context.batch_id,
        )?
    {
        record_completion_hold(host, &task_ids, &hold)?;
        return Ok(held_output(
            true,
            merge_outcome,
            &task_ids,
            &hold,
            false,
            None,
        ));
    }

    // [ORB-11982] Name the evidence that permitted `done` in durable task
    // history, so a later reader can tell this transition apart from one an
    // unattributed writer applied.
    let authorization = match delivery_fragment {
        Some(fragment) => format!(
            "{}; {fragment}",
            authorization_note(input, &context.batch_id)
        ),
        None => authorization_note(input, &context.batch_id),
    };
    let completion = complete_tasks(
        host,
        &context.batch_id,
        &task_ids,
        &authorization,
        delivery_decision,
        &observed,
    )?;

    Ok(json!({
        "phase": "complete",
        "no_diff_expected": no_diff_expected,
        "re_review_required": false,
        "merge": merge_outcome,
        "completed_task_ids": completion["completed_task_ids"],
        "skipped_task_ids": completion["skipped_task_ids"],
        "unmet_criteria_task_ids": completion["unmet_criteria_task_ids"],
        "criteria_met_by_pipeline_task_ids": completion["criteria_met_by_pipeline_task_ids"],
        "authorization": completion["authorization"],
    }))
}

/// A held pull request completion: the PR stays ready and unmerged, and the
/// tasks stay in review, exactly as a run without completion authority leaves
/// them. An auto-fix run still watches and repairs the PR, as it does without
/// `--complete`. The hold stands when that watch fails; see
/// [`held_watch_failure`].
fn held_without_merge<H>(
    host: &H,
    observation: &Observation<'_>,
    input: &Value,
    context: &HandoffContext,
    task_ids: &[String],
    pr_number: &str,
    hold: &CompletionHold,
) -> Result<Value, OrbitError>
where
    H: RunLifecycle + ReviewGate + HostEnvironment + Recovery + ?Sized,
{
    let unmerged = json!({
        "merged": false,
        "reason": "completion_held",
        "pr_number": pr_number,
        "reviewed_head_sha": reviewed_head_sha(input),
    });
    let mut watch_input = input.clone();
    watch_input["completion"] = json!("review");
    let Some(auto_fix) = AutoFix::from_input(host, &watch_input, task_ids, &context.batch_id)?
    else {
        return Ok(held_output(false, unmerged, task_ids, hold, false, None));
    };
    let workspace_path = context.workspace_path.to_string_lossy();
    let delivery = match drive_pr_to_merged(
        host,
        CompletionDrive {
            observation,
            input: &watch_input,
            workspace_path: &workspace_path,
            pr_number,
            task_ids,
            auto_fix: Some(&auto_fix),
            hold_check: None,
            exact_review_required: false,
        },
    ) {
        Ok(delivery) => delivery,
        Err(error) => return held_watch_failure(error, unmerged, task_ids, hold),
    };
    Ok(match delivery {
        Delivery::Watched(outcome) => held_output(false, outcome, task_ids, hold, false, None),
        // A watch carries no hold check, so this arm is unreachable;
        // keep the tasks in review either way.
        Delivery::Held(_) => held_output(false, unmerged, task_ids, hold, false, None),
        Delivery::RebasedForReview { rebased, reason } => {
            let mut merge = unmerged;
            merge["reason"] = json!(reason);
            held_output(false, merge, task_ids, hold, true, Some(rebased))
        }
        // A watch never merges; a merge someone else made is reported
        // as watched, so this arm is unreachable in practice. Keep the
        // tasks in review either way.
        Delivery::Merged(delivered) => {
            held_output(false, delivered.outcome, task_ids, hold, false, None)
        }
    })
}

/// Report a failed watch of a held pull request: the hold is the outcome and
/// the watch error is secondary to it. Only a typed delivery refusal and a
/// timeout count as a failed watch. Every other error still fails this step,
/// a plain execution failure included: that text also carries refused
/// publications and failures that the engine routes to a repair or a retry.
/// The step evaluates the hold again when it reruns.
fn held_watch_failure(
    error: OrbitError,
    unmerged: Value,
    task_ids: &[String],
    hold: &CompletionHold,
) -> Result<Value, OrbitError> {
    let advice = format!(
        "{}. A person must decide this hold before the change can be completed.",
        hold.summary()
    );
    match error {
        OrbitError::Execution(message) if is_pr_auto_fix_check_repair(&message) => {
            Err(OrbitError::Execution(format!("{advice} {message}")))
        }
        OrbitError::DeliveryRefused { .. }
        | OrbitError::ExecutionTimeout { .. }
        | OrbitError::ProcessTimeout { .. }
        | OrbitError::GitDeadlineExhausted => {
            let mut output = held_output(false, unmerged, task_ids, hold, false, None);
            output["advice"] = json!(format!(
                "{advice} The pull request watch also failed: {error}"
            ));
            output["watch_error"] = json!({
                "code": error.wire_code(),
                "message": error.to_string(),
            });
            Ok(output)
        }
        error => Err(error),
    }
}

/// The `pr_complete` output of a held completion: nothing completed, every
/// task named as held with the rule and match.
fn held_output(
    no_diff_expected: bool,
    merge: Value,
    task_ids: &[String],
    hold: &CompletionHold,
    re_review_required: bool,
    rebased: Option<Value>,
) -> Value {
    let mut output = json!({
        "phase": "complete",
        "no_diff_expected": no_diff_expected,
        "re_review_required": re_review_required,
        "merge": merge,
        "completed_task_ids": [],
        "skipped_task_ids": [],
        "held_task_ids": task_ids,
        "completion_hold": hold,
    });
    if let Some(rebased) = rebased {
        output["rebased"] = rebased;
    }
    output
}

/// The completion pins after a before-landing review settled
/// `landing_reviewed_head_sha` [ORB-14849], or `None` when no such review
/// ran. That head is the one to merge. A reviewer fix was pushed onto the
/// published head under a lease, so a different settled head is now the
/// published one and the head it replaced the previous one.
fn landing_review_pins(input: &Value) -> Option<Value> {
    let landing = input_string_field(input, "landing_reviewed_head_sha")?;
    let mut pinned = input.clone();
    if input_string_field(input, "published_head_sha").as_deref() != Some(landing.as_str()) {
        pinned["previous_published_head_sha"] = input
            .get("published_head_sha")
            .cloned()
            .unwrap_or(Value::Null);
        pinned["published_head_sha"] = json!(landing);
    }
    pinned["reviewed_head_sha"] = json!(landing);
    Some(pinned)
}

/// A resumed task must still be delivering the original publication, even
/// after a long check wait or a repair attempted by the completion driver.
pub(super) fn check_held_pr<H: RunLifecycle + ReviewGate + ?Sized>(
    host: &H,
    input: &Value,
    context: &HandoffContext,
    pr_number: &str,
    head: Option<&str>,
) -> Result<(), OrbitError> {
    let Some(state) = merge::held_delivery_state(host, input, &context.batch_id, &context.tasks)?
    else {
        return Ok(());
    };
    let pinned = ["re_push_2", "re_push", "landing_push", "push"]
        .into_iter()
        .find_map(|step| state.pipeline[step]["local_sha"].as_str());
    let Some(head) = head.filter(|sha| {
        Some(*sha) == pinned
            && pinned == input["published_head_sha"].as_str()
            && state.pipeline["pr_open"]["base"].as_str() == input["base"].as_str()
            && state.pipeline["pr_open"]["pr_number"].as_str() == Some(pr_number)
            && context
                .tasks
                .iter()
                .all(|task| task.github_pr_number() == Some(pr_number))
    }) else {
        return Err(OrbitError::DeliveryRefused {
            cause: None,
            refusal: DeliveryRefusal::EvidenceStale,
            message: "the held delivery no longer matches its published pull request".into(),
        });
    };
    merge::recheck_held_delivery(
        host,
        &context.batch_id,
        &context.tasks,
        head,
        EngineDeterministicAction::PrComplete,
    )
}
