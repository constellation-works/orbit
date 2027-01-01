//! Observation failures, mutation records, merge requests, capabilities and PR number resolution.

use orbit_common::{OrbitError, PrivateVcsFailure, PrivateVcsFailureClass};
use orbit_types::task::{NO_DIFF_EXPECTED_TAG, Task};
use orbit_types::workflow::{
    DeliveryRefusal, HeldStepCause, POST_HANDOFF_EVIDENCE_FIELD,
    PR_COMPLETION_MUTATION_STARTED_EVENT, RunCompletion, is_claimed_run,
    pr_completion_has_merge_provenance, pr_completion_has_mutation_provenance, run_completion,
};
use serde_json::{Value, json};

use super::merge_quota::{record_refused_merge, record_unsent_merge};
use super::poll::state::DriveScope;
use crate::context::{HostEnvironment, RunLifecycle};
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::merge_clearance::clear_merge;
use crate::executor::automation::vcs::commit::handoff::load_handoff_context;
use crate::executor::automation::vcs::commit::squash_merge_fields;
use crate::executor::automation::vcs::delivery::gate::LostBaseRead;
use crate::executor::automation::vcs::delivery::merge::{MergeStrategy, PermittedMerge};
use crate::executor::automation::vcs::delivery::unmet_criteria::{
    PreflightBubblewrap, require_bubblewrap_before_merge,
};
use crate::executor::automation::vcs::operations::completion_deadline::now_ms;
use crate::executor::automation::vcs::operations::{
    self, PR_MERGE_ATTRIBUTION_FIELD, pr_merge_attribution,
};
use crate::executor::automation::vcs::pr::answer::ReviewedMergeOutcome;
use crate::executor::automation::vcs::pr::{self, ReadView};

const FORGE_OBSERVATION_HOLD_SUFFIX: &str = concat!(
    "; no merge or auto-merge request was sent; the task stays in review and resuming the held ",
    "run reads the forge again",
);

/// The provider response from a merge request plus any preflight Bubblewrap
/// coverage verified for that exact head.
pub(super) struct RequestedMerge {
    pub(super) outcome: ReviewedMergeOutcome,
    pub(super) preflight_bubblewrap: Option<PreflightBubblewrap>,
}

/// What completion's durable task history allows a failed read to become.
enum CompletionHistory {
    /// No repair or completion mutation provenance: the host may authenticate
    /// the unchanged publication and retry.
    ReadOnly,
    /// Repair, reservation, completion rebase, base-refresh merge or
    /// source-repair provenance, but no merge or auto-merge mutation: no
    /// authenticated retry, though no merge was requested on the forge.
    Repaired,
    /// A merge or auto-merge mutation whose outcome must be reconciled.
    Mutated,
}

/// [ORB-16307] A failed authenticated read made before any completion mutation:
/// the PR status, required-check and merge-policy reads, and the base-refresh
/// and infrastructure prerequisite reads. Only a transport failure within the
/// cumulative budget, with neither a mutation in this invocation nor durable
/// repair or mutation provenance, becomes `completion_observation_unavailable`,
/// which the host may resume only after authenticating the unchanged prefix.
/// The transport class is the one the provider boundary decided; the result
/// carries [`PrivateVcsFailureClass::CompletionObservationUnavailable`] beside
/// its unchanged message.
///
/// [ORB-19430] The same transport failure past the budget, or after repair or
/// completion-rebase or local base-refresh-merge provenance that rules out the
/// authenticated retry, holds the run as
/// [`DeliveryRefusal::ForgeObservationUnavailable`]: no merge was
/// requested on the forge, so the held run can read again once the forge
/// answers. An exhausted local `graphql` refusal of a read-only `gh pr view`
/// with a nonzero reset holds immediately under the same no-merge-provenance
/// rule, since quota exhaustion outlasts the short retry. A merge or auto-merge
/// mutation in this invocation or recorded write-ahead merge-mutation
/// provenance keeps the failure, as does every other failure class.
pub(super) fn observation_failure<H: RunLifecycle + ?Sized>(
    host: &H,
    input: &Value,
    mutated: bool,
    deadline_ms: Option<u64>,
    error: OrbitError,
) -> OrbitError {
    let within_budget = deadline_ms.is_none_or(|deadline| now_ms().is_ok_and(|now| now < deadline));
    let Some(failure) = error.private_vcs_failure() else {
        return error;
    };
    if mutated {
        return error;
    }
    if failure.class == PrivateVcsFailureClass::LocalGraphqlPrViewQuotaRefused
        && failure
            .read_throttle
            .as_ref()
            .and_then(|throttle| throttle.reset_epoch_seconds)
            .is_some_and(|reset| reset > 0)
    {
        return match completion_history(host, input) {
            Ok(CompletionHistory::ReadOnly | CompletionHistory::Repaired) => {
                OrbitError::DeliveryRefused {
                    cause: Some(HeldStepCause::CompletionQuotaObservation),
                    refusal: DeliveryRefusal::ForgeObservationUnavailable,
                    message: forge_observation_hold_message(&error.to_string()),
                }
            }
            Ok(CompletionHistory::Mutated) | Err(_) => error,
        };
    }
    if failure.class != PrivateVcsFailureClass::TransientObservation {
        return error;
    }
    match completion_history(host, input) {
        Ok(CompletionHistory::ReadOnly) if within_budget => {
            OrbitError::PrivateVcs(Box::new(PrivateVcsFailure {
                operation: failure.operation.clone(),
                class: PrivateVcsFailureClass::CompletionObservationUnavailable,
                message: format!("completion_observation_unavailable: {error}"),
                read_throttle: failure.read_throttle.clone(),
            }))
        }
        Ok(CompletionHistory::ReadOnly | CompletionHistory::Repaired) => {
            OrbitError::DeliveryRefused {
                cause: None,
                refusal: DeliveryRefusal::ForgeObservationUnavailable,
                message: forge_observation_hold_message(&error.to_string()),
            }
        }
        Ok(CompletionHistory::Mutated) | Err(_) => error,
    }
}

/// Keep an exhausted local core read after a repair as a forge observation
/// hold. Merge provenance and unreadable history remain failures.
pub(super) fn repaired_quota_failure<H: RunLifecycle + ?Sized>(
    host: &H,
    input: &Value,
    error: OrbitError,
) -> OrbitError {
    if run_completion(input) != Some(RunCompletion::Done) || is_claimed_run(input) {
        return error;
    }
    let Some(throttle) = error
        .private_vcs_failure()
        .and_then(|failure| failure.read_throttle.as_ref())
    else {
        return error;
    };
    if !throttle
        .local_core_hold
        .as_ref()
        .is_some_and(|hold| hold.fallback.is_none())
        || !matches!(
            completion_history(host, input),
            Ok(CompletionHistory::Repaired)
        )
    {
        return error;
    }
    operations::process::carry_read_hold(
        Some(throttle),
        OrbitError::Execution(forge_observation_hold_message(&error.to_string())),
        DeliveryRefusal::ForgeObservationUnavailable,
    )
}

/// [ORB-21766] A transient required-checks read failure routed through
/// [`observation_failure`] that it deliberately kept — because this invocation
/// requested a merge or auto-merge, or recorded mutation history stays
/// fail-closed — still holds auto-fix as inconclusive check evidence. The required-checks
/// read is read-only: this hold does not claim that no merge or auto-merge request was sent
/// (unlike [`DeliveryRefusal::ForgeObservationUnavailable`]), and the next
/// auto-fix pass re-reads the PR status, reconciling any earlier mutation
/// from the forge. Every outcome `observation_failure` already decided
/// (a resumable read-only observation, a forge hold, a typed refusal, or a
/// non-transient failure) is returned unchanged.
pub(super) fn checked_required_check_observation_failure<H: RunLifecycle + ?Sized>(
    host: &H,
    input: &Value,
    mutated: bool,
    deadline_ms: Option<u64>,
    error: OrbitError,
) -> OrbitError {
    let error = observation_failure(host, input, mutated, deadline_ms, error);
    let is_transient = error
        .private_vcs_failure()
        .is_some_and(|failure| failure.class == PrivateVcsFailureClass::TransientObservation);
    if !is_transient {
        return error;
    }
    OrbitError::DeliveryRefused {
        cause: None,
        refusal: DeliveryRefusal::CheckEvidenceInconclusive,
        message: error.to_string(),
    }
}

/// The failure of the last base read before a merge, lost to transport or
/// quota: the base may be unchanged, so it is never `delivery_evidence_stale`.
///
/// A transport failure ends as every other lost required-check read of
/// completion does. Exhausted quota outlasts completion's one short retry,
/// whose own reads would then fail the run, so it holds at once as
/// [`DeliveryRefusal::ForgeObservationUnavailable`], keeping a local quota
/// refusal's typed reset. Merge provenance keeps the typed quota failure, as
/// in [`observation_failure`]: that hold says no merge was requested.
pub(super) fn base_read_failure<H: RunLifecycle + ?Sized>(
    host: &H,
    input: &Value,
    auto_fix: bool,
    mutated: bool,
    deadline_ms: Option<u64>,
    lost: LostBaseRead,
) -> OrbitError {
    let error = operations::carry_class(&lost.error, OrbitError::Execution(lost.detail));
    let throttle = error
        .private_vcs_failure()
        .and_then(|failure| failure.read_throttle.as_ref());
    if throttle.is_none() {
        return if auto_fix {
            checked_required_check_observation_failure(host, input, mutated, deadline_ms, error)
        } else {
            observation_failure(host, input, mutated, deadline_ms, error)
        };
    }
    if mutated {
        return error;
    }
    match completion_history(host, input) {
        Ok(CompletionHistory::ReadOnly | CompletionHistory::Repaired) => {
            let has_reset = throttle
                .and_then(|throttle| throttle.reset_epoch_seconds)
                .is_some_and(|reset| reset > 0);
            let error = operations::process::carry_read_hold(
                throttle,
                OrbitError::Execution(forge_observation_hold_message(&format!(
                    "completion_observation_unavailable: {error}"
                ))),
                DeliveryRefusal::ForgeObservationUnavailable,
            );
            match error {
                OrbitError::DeliveryRefused {
                    cause: None,
                    refusal,
                    message,
                } if has_reset => OrbitError::DeliveryRefused {
                    cause: Some(HeldStepCause::CompletionQuotaObservation),
                    refusal,
                    message,
                },
                other => other,
            }
        }
        Ok(CompletionHistory::Mutated) | Err(_) => error,
    }
}

fn source_repair_hold_suffix(run_id: &str, after_reset: bool) -> String {
    let recovery = if after_reset {
        "after the reset, inspect and submit a new explicit source-repair request"
    } else {
        "inspect and submit a new explicit source-repair request"
    };
    format!(
        "; no merge or auto-merge request was sent; the task stays in review; generic \
         `orbit job resume {run_id}` is refused because operator source-repair authority covers \
         one attempt only; {recovery} (if this attempt published a new head), review and merge \
         the pull request and run `orbit task settle-merged <task-id>`, or discard it back to \
         backlog"
    )
}

/// [ORB-19430] The diagnostic of a run held because completion's read-only
/// forge observation kept failing with a transport error; `cause` is the
/// failure's original text.
pub(crate) fn forge_observation_hold_message(cause: &str) -> String {
    format!(
        "{}: completion could not read the forge before sending a merge or auto-merge request ({cause}){FORGE_OBSERVATION_HOLD_SUFFIX}",
        DeliveryRefusal::ForgeObservationUnavailable.error_code()
    )
}

/// The diagnostic of an explicit source-repair run held because completion
/// could not read the forge before sending a merge or auto-merge request;
/// `cause` is the failure's original text. Generic resume rejects
/// `SOURCE_REPAIR_KEY` before examining the hold, so this names one-attempt
/// recovery guidance instead of promising resume. Set `after_reset` only when
/// a quota guard with a reset caused the hold.
pub(crate) fn source_repair_forge_observation_hold_message(
    run_id: &str,
    cause: &str,
    after_reset: bool,
) -> String {
    format!(
        "{}: completion could not read the forge before sending a merge or auto-merge request ({cause}){}",
        DeliveryRefusal::ForgeObservationUnavailable.error_code(),
        source_repair_hold_suffix(run_id, after_reset),
    )
}

/// Replace [`forge_observation_hold_message`]'s generic-resume guidance with
/// one-attempt source-repair guidance when the step input did not carry
/// `SOURCE_REPAIR_KEY`. Set `after_reset` only when a quota guard with a reset
/// caused the hold.
pub(crate) fn adapt_forge_observation_hold_for_source_repair(
    run_id: &str,
    message: String,
    after_reset: bool,
) -> String {
    match message.strip_suffix(FORGE_OBSERVATION_HOLD_SUFFIX) {
        Some(prefix) => format!("{prefix}{}", source_repair_hold_suffix(run_id, after_reset)),
        None => message,
    }
}

/// Read reservations after pre-observation repair adoption/publication as well
/// as after polling. `ReadOnly` is only eligibility: the host still
/// authenticates the exact original publication, native receipts and current
/// policy.
fn completion_history<H: RunLifecycle + ?Sized>(
    host: &H,
    input: &Value,
) -> Result<CompletionHistory, OrbitError> {
    let context = load_handoff_context(host, input, "pr_complete")?;
    let mut answer = CompletionHistory::ReadOnly;
    for task in context.tasks {
        let history = host.get_task_history(&task.id)?;
        if pr_completion_has_merge_provenance(&history) {
            return Ok(CompletionHistory::Mutated);
        }
        if pr_completion_has_mutation_provenance(&history) {
            answer = CompletionHistory::Repaired;
        }
    }
    Ok(answer)
}

/// Persist before entering a mutation boundary. In particular an unknown merge
/// reply must remain disqualified when a later invocation's local flags reset.
pub(super) fn record_completion_mutation<H: RunLifecycle + ?Sized>(
    host: &H,
    input: &Value,
    operation: &str,
) -> Result<(), OrbitError> {
    let context = load_handoff_context(host, input, "pr_complete")?;
    append_completion_history(
        host,
        &context.tasks,
        PR_COMPLETION_MUTATION_STARTED_EVENT,
        json!({"run_id":context.batch_id,"operation":operation,
            "pr_number":input["pr_number"],"head_sha":input["published_head_sha"]})
        .to_string(),
    )
}

pub(super) fn append_completion_history<H: RunLifecycle + ?Sized>(
    host: &H,
    tasks: &[Task],
    event: &str,
    note: String,
) -> Result<(), OrbitError> {
    let at = chrono::Utc::now();
    for task in tasks {
        host.apply_task_automation_update(
            &task.id,
            crate::context::TaskAutomationUpdate {
                append_history: vec![
                    orbit_types::task::TaskHistoryEntry::new(at, "system", event)
                        .with_note(Some(note.clone())),
                ],
                ..Default::default()
            },
        )?;
    }
    Ok(())
}

pub(super) fn request_merge<H: RunLifecycle + HostEnvironment + ?Sized>(
    scope: &DriveScope<'_, H>,
    strategy: MergeStrategy,
    auto: bool,
    reviewed_head_sha: Option<&str>,
) -> Result<RequestedMerge, OrbitError> {
    let (host, input, pr_number) = (scope.host, scope.input, scope.pr_number);
    let context = load_handoff_context(host, input, "pr_complete")?;
    let task_ids = context
        .tasks
        .iter()
        .map(|task| task.id.clone())
        .collect::<Vec<_>>();
    let head = reviewed_head_sha.or_else(|| input["published_head_sha"].as_str());
    let bubblewrap = require_bubblewrap_before_merge(
        host,
        &scope.observation.pull_requests,
        &context.workspace_path,
        pr_number,
        head,
        &task_ids,
    )?;
    let auto = auto && bubblewrap.is_none();
    let reviewed_head_sha = if bubblewrap.is_some() {
        head
    } else {
        reviewed_head_sha
    };
    let preflight_bubblewrap = bubblewrap.and_then(|coverage| {
        head.map(|head_sha| PreflightBubblewrap::new(pr_number, head_sha, coverage))
    });
    let attempt_id = orbit_common::security::token::random_hex(16)?;
    let mut mutation_note = json!({
        "run_id": context.batch_id,
        "attempt_id": attempt_id,
        "operation": if auto { "auto_merge" } else { "merge" },
        "pr_number": pr_number,
        "head_sha": reviewed_head_sha.or_else(|| input["published_head_sha"].as_str()),
    });
    if let Some(preflight) = &preflight_bubblewrap {
        mutation_note[POST_HANDOFF_EVIDENCE_FIELD] = json!([&preflight.evidence]);
    }
    let mut request = json!({
        "pr": pr_number,
        "strategy": strategy.as_str(),
        "auto": auto,
        "reviewed_head_sha": reviewed_head_sha,
        "report_base_modified": reviewed_head_sha.is_some(),
        "report_merge_throttled": reviewed_head_sha.is_some(),
        "report_ambiguous": reviewed_head_sha.is_some(),
        "report_conflict": reviewed_head_sha.is_some(),
        "workspace_path": scope.workspace_path,
        (PR_MERGE_ATTRIBUTION_FIELD): pr_merge_attribution(input),
    });
    if let Value::Object(request) = &mut request {
        request.extend(squash_merge_fields(
            host,
            &context.workspace_path,
            &context.tasks,
            input_string_field(input, "base").as_deref(),
            reviewed_head_sha.unwrap_or("HEAD"),
            pr_number,
        )?);
    }
    let send_merge = pr::merger(host)?;
    append_completion_history(
        host,
        &context.tasks,
        PR_COMPLETION_MUTATION_STARTED_EVENT,
        mutation_note.to_string(),
    )?;
    // The last read before the send: everything the request needs is ready.
    let clearance = match clear_merge(host, &task_ids) {
        Ok(clearance) => clearance,
        Err(error) => {
            return Err(record_refused_merge(
                host, &context, attempt_id, pr_number, error,
            ));
        }
    };
    let response = match send_merge(request, clearance) {
        Ok(response) => response,
        Err(error) => {
            return Err(record_unsent_merge(
                host, &context, attempt_id, pr_number, error,
            ));
        }
    };
    let outcome = match ReviewedMergeOutcome::from_response(&response) {
        ReviewedMergeOutcome::NotSent { diagnostic } => {
            return Err(OrbitError::Execution(diagnostic));
        }
        outcome => outcome,
    };
    Ok(RequestedMerge {
        outcome,
        preflight_bubblewrap,
    })
}

pub(super) fn resolved_capabilities(
    view: &ReadView<'_>,
    workspace_path: &str,
    pr_number: &str,
    selected: &mut Option<PermittedMerge>,
) -> Result<PermittedMerge, OrbitError> {
    if let Some(capabilities) = selected {
        return Ok(capabilities.clone());
    }
    let capabilities =
        PermittedMerge::resolve(view, workspace_path, pr_number).map_err(|error| {
            let wrapper = OrbitError::Execution(format!(
                "pr_complete: could not resolve a permitted merge method for pull request \
             #{pr_number}: {error}; the task stays in review"
            ));
            operations::carry_class(&error, wrapper)
        })?;
    *selected = Some(capabilities.clone());
    Ok(capabilities)
}

pub(super) fn resolve_pr_number(input: &Value, tasks: &[Task]) -> Result<String, OrbitError> {
    if let Some(pr_number) = input_string_field(input, "pr_number") {
        return Ok(pr_number);
    }
    tasks
        .iter()
        .find_map(Task::github_pr_number)
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            OrbitError::InvalidInput(
                "pr_complete: no pr_number supplied and no task in the batch carries a github-pr \
                 external ref"
                    .to_string(),
            )
        })
}

pub(super) fn ensure_all_tasks_no_diff_expected(tasks: &[Task]) -> Result<(), OrbitError> {
    if tasks
        .iter()
        .any(|task| !task.tags.iter().any(|tag| tag == NO_DIFF_EXPECTED_TAG))
    {
        return Err(OrbitError::Execution(
            "pr_complete: no_diff_expected requires every task to carry the no-diff-expected tag"
                .to_string(),
        ));
    }
    Ok(())
}
