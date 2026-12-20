//! Readers that fetch a private PR operation's answer and the field and token
//! parsers they share with the typed answers.

use orbit_common::OrbitError;
use orbit_types::workflow::RequiredGate;
use serde_json::{Value, json};
use std::path::Path;

use super::model::{
    CheckIdentity, CheckState, PullRequestStatus, RequiredChecks, RequiredChecksQuota, StatusCheck,
};
use crate::context::HostEnvironment;
use crate::context::pr_observation::{StatusAnswer, StatusQuery};
use crate::executor::automation::vcs::operations;

/// Read pull request `pr_number`'s merge-relevant state.
pub(in crate::executor::automation::vcs) fn read_pr_status<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace_path: &Path,
    pr_number: &str,
) -> Result<PullRequestStatus, OrbitError> {
    read_pr_status_with_deadline(host, workspace_path, pr_number, None, false)
}

/// The same status observation within an existing completion/landing budget.
pub(in crate::executor::automation::vcs) fn read_pr_status_before<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace_path: &Path,
    pr_number: &str,
    deadline_ms: u64,
) -> Result<PullRequestStatus, OrbitError> {
    read_pr_status_with_deadline(host, workspace_path, pr_number, Some(deadline_ms), false)
}

/// The check-wait fast path needs current PR identity and state even while
/// commit check runs stay pending. It already has check-run evidence, so
/// this read skips the separate full rollup request.
pub(in crate::executor::automation::vcs) fn read_pr_wait_identity<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace_path: &Path,
    pr_number: &str,
    deadline_ms: u64,
) -> Result<PullRequestStatus, OrbitError> {
    let response = host.run_private_vcs_operation(
        operations::PR_STATUS,
        json!({
            "pr": pr_number,
            "workspace_path": workspace_path.to_string_lossy(),
            "deadline_ms": deadline_ms,
            "identity_only": true,
        }),
    )?;
    Ok(PullRequestStatus::from_status_response(&response))
}

/// [`read_pr_status`] for the read that confirms an accepted merge with no
/// wait budget. This is marked as the final pass; `gh pr view` uses GraphQL,
/// which has no delivery reserve to spend, and the caller class applies only
/// to any Core-resource reads in the operation
/// ([`operations::FINAL_PASS_FIELD`]).
pub(in crate::executor::automation::vcs) fn read_pr_status_final<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace_path: &Path,
    pr_number: &str,
) -> Result<PullRequestStatus, OrbitError> {
    read_pr_status_with_deadline(host, workspace_path, pr_number, None, true)
}

/// [`read_pr_status_before`] for completion's final pass. `gh pr view` uses
/// GraphQL, which has no delivery reserve to spend; the caller class applies
/// only to any Core-resource reads in the operation
/// ([`operations::FINAL_PASS_FIELD`]).
pub(in crate::executor::automation::vcs) fn read_pr_status_final_before<
    H: HostEnvironment + ?Sized,
>(
    host: &H,
    workspace_path: &Path,
    pr_number: &str,
    deadline_ms: u64,
) -> Result<PullRequestStatus, OrbitError> {
    read_pr_status_with_deadline(host, workspace_path, pr_number, Some(deadline_ms), true)
}

fn read_pr_status_with_deadline<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace_path: &Path,
    pr_number: &str,
    deadline_ms: Option<u64>,
    final_pass: bool,
) -> Result<PullRequestStatus, OrbitError> {
    let answer = read_pr_status_response(
        host,
        StatusQuery {
            workspace: workspace_path,
            number: pr_number,
            deadline_ms,
            final_pass,
        },
    )?;
    Ok(PullRequestStatus::from_status_response(&answer.0))
}

/// All full status reads share one wire representation, including omitted keys.
pub(in crate::executor::automation::vcs) fn read_pr_status_response<H: HostEnvironment + ?Sized>(
    host: &H,
    query: StatusQuery<'_>,
) -> Result<StatusAnswer, OrbitError> {
    let mut input = json!({"pr":query.number,"workspace_path":query.workspace.to_string_lossy()});
    if let Some(deadline) = query.deadline_ms {
        input["deadline_ms"] = json!(deadline);
    }
    if query.final_pass {
        input[operations::FINAL_PASS_FIELD] = json!(true);
    }
    host.run_private_vcs_operation(operations::PR_STATUS, input)
        .map(StatusAnswer::from_response)
}

/// Read which checks branch protection requires on pull request
/// `pr_number`'s head.
pub(in crate::executor::automation::vcs) fn read_required_checks<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace_path: &Path,
    pr_number: &str,
) -> Result<RequiredChecks, OrbitError> {
    read_required_checks_observed(host, workspace_path, pr_number, &mut Value::Null)
}

pub(in crate::executor::automation::vcs) fn read_required_checks_observed<
    H: HostEnvironment + ?Sized,
>(
    host: &H,
    workspace_path: &Path,
    pr_number: &str,
    observation: &mut Value,
) -> Result<RequiredChecks, OrbitError> {
    let response = host.run_private_vcs_operation(
        operations::PR_REQUIRED_CHECKS,
        json!({
            "pr": pr_number,
            "workspace_path": workspace_path.to_string_lossy(),
        }),
    );
    RequiredChecks::observe_response(response, observation)
}

/// Read which checks branch protection requires on pull request
/// `pr_number`'s head alongside the base branch's configured required-check
/// policy (classic branch protection and active rulesets), spending the quota
/// class `quota` names.
pub(in crate::executor::automation::vcs) fn read_required_checks_with_policy<
    H: HostEnvironment + ?Sized,
>(
    host: &H,
    workspace_path: &Path,
    pr_number: &str,
    quota: RequiredChecksQuota,
    deadline_ms: Option<u64>,
) -> Result<RequiredChecks, OrbitError> {
    let mut input = json!({
        "pr": pr_number,
        "workspace_path": workspace_path.to_string_lossy(),
        "include_policy": true,
    });
    if let Some(deadline) = deadline_ms {
        input["deadline_ms"] = json!(deadline);
    }
    match quota {
        RequiredChecksQuota::Ordinary => {}
        RequiredChecksQuota::FinalPass => {
            input[operations::FINAL_PASS_FIELD] = json!(true);
        }
    }
    let response = host.run_private_vcs_operation(operations::PR_REQUIRED_CHECKS, input)?;
    RequiredChecks::from_response(&response)
}

/// Read candidate and current base in one provider observation so the two
/// cannot describe different pull requests or a cached previous base.
pub(in crate::executor::automation::vcs) fn read_required_checks_with_base<
    H: HostEnvironment + ?Sized,
>(
    host: &H,
    workspace_path: &Path,
    pr: &str,
) -> Result<RequiredChecks, OrbitError> {
    let response = host.run_private_vcs_operation(
        operations::PR_REQUIRED_CHECKS,
        json!({"pr": pr, "workspace_path": workspace_path, "include_base": true}),
    )?;
    RequiredChecks::from_response(&response)
}

pub(super) fn configured_required_checks(
    response: &Value,
    pull_request: &Value,
) -> Option<Vec<RequiredGate>> {
    let base_ref = pull_request
        .get("baseRef")
        .filter(|value| value.is_object())?;
    let classic_rule = base_ref.get("branchProtectionRule")?;
    let mut configured = Vec::new();
    let mut push = |gate: RequiredGate| {
        if !configured.contains(&gate) {
            configured.push(gate);
        }
    };
    if !classic_rule.is_null() {
        let checks = classic_rule
            .get("requiredStatusChecks")
            .and_then(Value::as_array)?;
        for check in checks {
            let context = reported(check.get("context"))?;
            let app = check.get("app")?;
            let app_id = if app.is_null() {
                None
            } else {
                Some(app.get("databaseId").and_then(Value::as_u64)?)
            };
            push(RequiredGate { context, app_id });
        }
    }
    // REST classic protection is the same source landing reads; a policy
    // answer that omits it, or a document that does not read as protection,
    // establishes no policy. Only the operation's 404 marker is empty.
    let protection = response.get("classic_protection")?;
    if protection != &json!({"absent": true}) {
        let base = reported(pull_request.get("baseRefName"))?;
        for gate in orbit_tools::github_cli::classic_protection_checks(&base, protection).ok()? {
            push(gate);
        }
    }
    let rules = response
        .get("effective_rules")
        .and_then(Value::as_array)
        .filter(|rules| rules.len() < 100)?;
    for rule in rules {
        let kind = rule.get("type").and_then(Value::as_str)?;
        if kind != "required_status_checks" {
            continue;
        }
        let checks = rule
            .pointer("/parameters/required_status_checks")
            .and_then(Value::as_array)?;
        for check in checks {
            let context = reported(check.get("context"))?;
            let app_id = match check.get("integration_id") {
                None => None,
                Some(integration) if integration.is_null() || integration.as_i64() == Some(-1) => {
                    None
                }
                Some(integration) => Some(integration.as_u64().filter(|id| *id > 0)?),
            };
            push(RequiredGate { context, app_id });
        }
    }
    Some(configured)
}

pub(super) fn base_failures(pull: &Value) -> Option<Vec<StatusCheck>> {
    let rollup = pull.pointer("/baseRef/target/statusCheckRollup")?;
    if rollup.is_null() {
        return Some(Vec::new());
    }
    let contexts = rollup.get("contexts")?;
    if contexts.pointer("/pageInfo/hasNextPage") != Some(&Value::Bool(false)) {
        return None;
    }
    let mut failures = Vec::new();
    for node in contexts.get("nodes")?.as_array()? {
        let mut check = StatusCheck::parse(node);
        check.name.as_ref()?;
        if check.state? == CheckState::Failed {
            check.workflow_name = reported(node.pointer("/checkSuite/workflowRun/workflow/name"));
            failures.push(check);
        }
    }
    Some(failures)
}

/// Every failed check run and its suite identity on the head commit, including
/// superseded runs. Missing or truncated pages and unnamed entries leave the
/// history unknown; an unresolved identity cannot rule out a matching failure.
pub(super) fn failed_check_history(commit: &Value) -> Option<Vec<(String, Option<CheckIdentity>)>> {
    let complete =
        |page: &Value| page.pointer("/pageInfo/hasNextPage") == Some(&Value::Bool(false));
    let suites = commit
        .get("checkSuites")
        .filter(|suites| complete(suites))?;
    let mut failed = Vec::new();
    for suite in suites.get("nodes")?.as_array()? {
        let runs = suite.get("checkRuns").filter(|runs| complete(runs))?;
        for run in runs.get("nodes")?.as_array()? {
            failed.push((reported(run.get("name"))?, CheckIdentity::parse(suite)));
        }
    }
    Some(failed)
}

/// The rollup's checks. GitHub reports `null` for a head with no check run or
/// status yet, a new pull request's normal state, so `null` reads as no
/// reported checks, the same as an empty list [ORB-30362]. An absent or
/// non-list value is unreadable.
pub(super) fn status_check_rollup(rollup: Option<&Value>) -> Option<Vec<StatusCheck>> {
    match rollup? {
        Value::Null => Some(Vec::new()),
        Value::Array(checks) => Some(checks.iter().map(StatusCheck::parse).collect()),
        _ => None,
    }
}

/// Trimmed, lowercased provider token. Empty when the field is absent or blank.
pub(in crate::executor::automation::vcs::pr_answers) fn poll_token(value: Option<&str>) -> String {
    value
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(|token| token.to_ascii_lowercase())
        .unwrap_or_default()
}

/// A CheckRun reports `status`. A StatusContext reports `state` and no status.
pub(super) fn check_status_token(check: &Value) -> String {
    let status = poll_token(check.get("status").and_then(Value::as_str));
    if status.is_empty() {
        poll_token(check.get("state").and_then(Value::as_str))
    } else {
        status
    }
}

pub(super) fn reported(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

/// Preserve the engine's accepted PR selector representations without changing
/// the desktop's stricter unsigned-number identity check.
pub(super) fn number_selector(value: &Value) -> Option<String> {
    value
        .as_i64()
        .map(|number| number.to_string())
        .or_else(|| value.as_u64().map(|number| number.to_string()))
        .or_else(|| value.as_str().map(ToOwned::to_owned))
}
