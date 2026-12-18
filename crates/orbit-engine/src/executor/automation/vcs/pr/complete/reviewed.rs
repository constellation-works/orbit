//! Merge wait timeouts and reviewed-head checks.

use orbit_common::OrbitError;
use orbit_types::workflow::DeliveryRefusal;
use serde_json::Value;

use crate::executor::automation::input::input_string_field;
use crate::executor::automation::vcs::pr::delivery::UnreportedChecks;
use crate::executor::automation::vcs::pr_answers::DeliveryPin;
use crate::executor::automation::vcs::pr_answers::answer::PullRequestStatus;

pub(super) fn merge_wait_timeout(
    pr_number: &str,
    waited_seconds: u64,
    max_wait_seconds: u64,
    base_race: Option<&str>,
    unreported: &UnreportedChecks,
) -> OrbitError {
    let base_race = base_race
        .map(|race| format!(" after {race}"))
        .unwrap_or_default();
    let unreported = unreported.timeout_note();
    OrbitError::DeliveryRefused {
        cause: None,
        refusal: DeliveryRefusal::CompletionBudgetExpired,
        message: format!(
            "pr_complete: timed out after {waited_seconds}s waiting for pull request \
             #{pr_number} to merge (budget {max_wait_seconds}s){base_race}{unreported}; the task \
             stays in review"
        ),
    }
}

/// SHA the synchronous provider mutation must match.
///
/// A before-PR review wins when this run has one. Otherwise the published
/// candidate, including a head rewritten by the bounded conflict repair, is
/// the condition. With neither pin the merge stays ungated.
pub(super) fn merge_condition_sha<'a>(
    reviewed_head_sha: Option<&'a str>,
    pin: &'a DeliveryPin,
) -> Option<&'a str> {
    reviewed_head_sha.or(pin.candidate_sha())
}

/// The head a before-PR gate settled, when this run carried one.
pub(super) fn reviewed_head_sha(input: &Value) -> Option<String> {
    input_string_field(input, "reviewed_head_sha")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// The hosted jobs a before-landing review owed the pull request's own
/// checks, as `landing_owed_hosted_checks` names them [ORB-34907].
pub(super) fn landing_owed_hosted_checks(input: &Value) -> Vec<String> {
    input
        .get("landing_owed_hosted_checks")
        .and_then(Value::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Early diagnostic for an already moved head. The provider mutation must
/// also enforce the reviewed SHA atomically; this read cannot prevent a race.
pub(super) fn ensure_pr_head_is_reviewed(
    status: &PullRequestStatus,
    pr_number: &str,
    reviewed_head_sha: Option<&str>,
) -> Result<(), OrbitError> {
    let Some(reviewed) = reviewed_head_sha else {
        return Ok(());
    };
    let reported = status.head_sha.as_deref().ok_or_else(|| {
        OrbitError::Execution(format!(
            "review_gate_stale: pull request #{pr_number} did not report its head commit, so \
                 the reviewed candidate {reviewed} cannot be pinned before merging; the task stays \
                 in review"
        ))
    })?;
    if reported != reviewed {
        return Err(OrbitError::Execution(format!(
            "review_gate_stale: pull request #{pr_number} head {reported} is not the reviewed \
             candidate {reviewed}; later revisions need a fresh review before managed \
             completion, so the task stays in review"
        )));
    }
    Ok(())
}
