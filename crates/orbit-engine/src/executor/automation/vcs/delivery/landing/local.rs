//! Landing a local candidate, an already-landed candidate and a no-diff handoff.

use orbit_common::OrbitError;
use orbit_types::workflow::EngineDeterministicAction;
use orbit_types::workflow::automation::DirectLandingRequest;
use serde_json::{Value, json};

use super::intent::LandingView;
use super::observe::{ensure_no_earlier_merged_pr, observe_or_stop, resolve_landing_ref};
use super::record::{
    complete, complete_or_hold_stale_evidence, completion_hold_enabled, completion_hold_stop,
    completion_hold_stop_with_rules, delivered_elsewhere_hold, hold_pr, record, standing_hold_stop,
    stop, stop_for_repair,
};
use super::run::LandingPass;
use crate::context::{HandoffLandingStep, HostEnvironment, ReviewGate, RunLifecycle};
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::merge_clearance::clear_merge;
use crate::executor::automation::vcs::commit::handoff::executing_git_run;
use crate::executor::automation::vcs::delivery::completion_hold::{
    ChangedPaths, candidate_commit_changed_paths,
};
use crate::executor::automation::vcs::delivery::local::withdraw_unsent_landing;
use crate::executor::automation::vcs::worktree::Checkout;
use crate::executor::automation::vcs::worktree::{LocalBase, integration_grant, is_contained_in};

/// Owner-local delivery: no origin, no pull request, and a fast-forward of the
/// landing branch is the entire external effect.
pub(super) fn land_local_candidate<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    context: &LandingPass,
    input: &Value,
    view: &LandingView,
    run_id: &str,
) -> Result<Value, OrbitError> {
    let candidate = &context.candidate;
    let workspace = context.workspace_path.clone();
    let observed = observe_or_stop(host, context, None, view)?;
    let landing = resolve_landing_ref(
        &host.run_settings().execution.delivery,
        &workspace,
        &candidate.landing_branch,
        &candidate.delivery,
    )?;

    if is_contained_in(
        &host.run_settings().execution.delivery,
        &workspace,
        &candidate.candidate.commit,
        &landing,
    )? {
        let evidence = json!({
            "delivery": "local_candidate",
            "landing_ref": landing,
            "candidate": candidate.candidate.commit,
            "verified": "landing_ref_contains_candidate",
        });
        // An unresolved intent here is this owner's own fast-forward.
        if let Some(held) = delivered_elsewhere_hold(host, context, run_id)? {
            return Err(held);
        }
        return complete(host, context, observed, &evidence);
    }

    // An earlier recorded delivery PR that already merged into the landing
    // branch stops a local fast-forward too.
    ensure_no_earlier_merged_pr(host, context, &json!({}), None)?;

    // [ORB-23365] A candidate the landing ref does not already contain is
    // still unlanded, so a completion hold stops it here, before the
    // fast-forward below moves the branch.
    let settings = host.run_settings();
    let env = &settings.execution.delivery;
    if completion_hold_enabled(context) {
        let rules = host.current_completion_hold_rules()?;
        if !rules.is_empty() {
            let changed = candidate_commit_changed_paths(
                &Checkout::local(env, &workspace),
                &candidate.base.commit,
                &candidate.candidate.commit,
            );
            if let Some(held) = completion_hold_stop_with_rules(
                host,
                context,
                &rules,
                &changed,
                run_id,
                "before merging",
            )? {
                return Err(held);
            }
        }
    }

    let target = match LocalBase::inspect(
        env,
        &workspace,
        &candidate.landing_branch,
        &candidate.candidate.commit,
    )? {
        LocalBase::WrongBranch(reason) => return Err(stop(host, context, &reason)?),
        LocalBase::Ready(target) => target,
    };
    if let Some(held) = standing_hold_stop(host, context, "before merging")? {
        return Err(held);
    }

    // A fast-forward is a direct landing with no provider identity, so the
    // owner's delivery consumers learn which task it delivered only from an
    // intent retained before the branch moves [ORB-13894]. A candidate that
    // cannot fast-forward lands nothing and stops below.
    let before = target.before().to_owned();
    let run_id = input_string_field(input, "run_id");
    let executing = executing_git_run(host, input)?;
    let integration = integration_grant(
        host,
        env,
        EngineDeterministicAction::HandoffLand,
        executing.as_deref(),
    )?;
    let landing_intent = if target.possible(env)? {
        let run_id = run_id.clone().ok_or_else(|| {
            OrbitError::InvalidInput("handoff_land: run_id is required".to_string())
        })?;
        let request = DirectLandingRequest {
            run_id,
            branch: candidate.landing_branch.clone(),
            before_commit: before.clone(),
            after_commit: candidate.candidate.commit.clone(),
            task_ids: vec![context.task_id.clone()],
            handoff_id: Some(context.handoff_id.clone()),
        };
        host.record_direct_landing_intent(&request)?;
        Some(request)
    } else {
        None
    };

    let intent_id = format!("{}:local", context.handoff_id);
    record(
        host,
        context,
        HandoffLandingStep::PublishIntent {
            intent_id: intent_id.clone(),
        },
        Some(observed.clone()),
        &json!({
            "sending": "local_fast_forward",
            "landing_branch": candidate.landing_branch,
            "candidate": candidate.candidate.commit,
        }),
    )?;
    // The last read before the branch moves: everything else is ready.
    let clearance = match clear_merge(host, std::slice::from_ref(&context.task_id)) {
        Ok(clearance) => clearance,
        Err(error) => {
            if let Some(request) = &landing_intent {
                withdraw_unsent_landing(host, request);
            }
            record(
                host,
                context,
                HandoffLandingStep::ResolveIntent {
                    intent_id,
                    merged: false,
                },
                Some(observed),
                &json!({"delivery": "local_candidate", "reconciled": "merge_unsent"}),
            )?;
            return Err(match error {
                OrbitError::DeliveryRefused {
                    refusal, message, ..
                } => hold_pr(host, context, &json!({}), false, refusal, &message)?,
                error => stop(host, context, &error.to_string())?,
            });
        }
    };
    let fast_forwarded = target.apply(&integration, clearance)?;
    // The ref itself is the evidence either way: a failed fast-forward left it
    // where it was, which is a resolved intent rather than an uncertain one.
    let merged = is_contained_in(
        &host.run_settings().execution.delivery,
        &workspace,
        &candidate.candidate.commit,
        &landing,
    )?;
    let evidence = json!({
        "delivery": "local_candidate",
        "landing_ref": landing,
        "candidate": candidate.candidate.commit,
        "fast_forwarded": fast_forwarded,
        "verified": if merged { "landing_ref_contains_candidate" } else { "landing_ref_unchanged" },
    });
    record(
        host,
        context,
        HandoffLandingStep::ResolveIntent { intent_id, merged },
        Some(observed.clone()),
        &evidence,
    )?;
    if !merged {
        return Err(stop_for_repair(
            host,
            context,
            &format!(
                "landing branch '{}' cannot fast-forward to candidate {}; the owner does not \
                 rebase unvalidated code, so a repair needs fresh validation and a new handoff",
                candidate.landing_branch, candidate.candidate.commit
            ),
        )?);
    }
    // The branch has moved: a failure to record the landing's diff stats is
    // logged and never stops the completion.
    if let Some(run_id) = run_id
        && before != candidate.candidate.commit
        && let Err(error) = host.record_direct_landing(&DirectLandingRequest {
            run_id,
            branch: candidate.landing_branch.clone(),
            before_commit: before,
            after_commit: candidate.candidate.commit.clone(),
            task_ids: vec![context.task_id.clone()],
            handoff_id: Some(context.handoff_id.clone()),
        })
    {
        tracing::warn!(%error, task_id = %context.task_id, "recording the landing's diff stats failed");
    }
    complete(host, context, observed, &evidence)
}

/// No-diff delivery: the work is already on the landing branch, so there is
/// nothing to merge. The typed evidence and completion authority are still
/// required — the owner store rechecks both — and the covering commit is
/// verified here against the real landing ref.
pub(super) fn land_already_landed<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    context: &LandingPass,
    covering_commit: &str,
    view: &LandingView,
    run_id: &str,
) -> Result<Value, OrbitError> {
    let workspace = context.workspace_path.clone();
    let observed = observe_or_stop(host, context, None, view)?;
    let landing = resolve_landing_ref(
        &host.run_settings().execution.delivery,
        &workspace,
        &context.candidate.landing_branch,
        &context.candidate.delivery,
    )?;
    if !is_contained_in(
        &host.run_settings().execution.delivery,
        &workspace,
        covering_commit,
        &landing,
    )? {
        return Err(stop(
            host,
            context,
            &format!(
                "covering commit {covering_commit} is not contained in landing ref \
                 '{landing}'{}, so this delivery is not already landed",
                view.clause()
            ),
        )?);
    }
    // [ORB-23365] No diff of its own reaches the base here, so only the
    // task's complexity, type and tags can hold this completion.
    const ALREADY: &str = "before completing an already-landed delivery";
    if let Some(held) = standing_hold_stop(host, context, ALREADY)? {
        return Err(held);
    }
    if let Some(held) = completion_hold_stop(host, context, &ChangedPaths::NoDiff, run_id, ALREADY)?
    {
        return Err(held);
    }
    let evidence = json!({
        "delivery": "already_landed",
        "landing_ref": landing,
        "landing_ref_refreshed": view.refreshed,
        "covering_commit": covering_commit,
        "verified": "landing_ref_contains_covering_commit",
        "external_merge": false,
    });
    complete_or_hold_stale_evidence(host, context, observed, &evidence)
}

/// A verified clean base completes without an external merge. The Core host
/// rechecks the pinned verifier report, and that the live base still contains
/// the synchronized base, at the completion write. The landing branch may
/// have advanced past that base since the run synchronized [ORB-15074];
/// `observe_or_stop` already stops when it no longer contains it.
pub(super) fn land_no_diff<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    context: &LandingPass,
    view: &LandingView,
    run_id: &str,
) -> Result<Value, OrbitError> {
    let observed = observe_or_stop(host, context, None, view)?;
    let landing = resolve_landing_ref(
        &host.run_settings().execution.delivery,
        &context.workspace_path,
        &observed.landing_branch,
        &observed.delivery,
    )?;
    if observed.candidate != observed.base {
        return Err(stop(
            host,
            context,
            "NoDiff candidate is not its synchronized base; revalidate the current base",
        )?);
    }
    // [ORB-23365] As in `pr_complete`, a no-diff completion is held by the
    // task's complexity, type and tags alone.
    const EMPTY: &str = "before completing a delivery with no diff";
    if let Some(held) = standing_hold_stop(host, context, EMPTY)? {
        return Err(held);
    }
    if let Some(held) = completion_hold_stop(host, context, &ChangedPaths::NoDiff, run_id, EMPTY)? {
        return Err(held);
    }
    complete_or_hold_stale_evidence(
        host,
        context,
        observed,
        &json!({
            "delivery": "no_diff", "landing_ref": landing,
            "verified": "clean_base_checkpoint", "external_merge": false,
        }),
    )
}
