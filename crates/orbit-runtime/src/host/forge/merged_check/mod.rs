//! Verified merged-PR required-check reads and pre-merge check-evidence
//! recovery across authenticated close-only PR-close workflows.
//!
//! GitHub's `statusCheckRollup` reports only the latest check run per context
//! name on a commit. When a workflow triggered by pull-request closure runs
//! after merge and skips jobs sharing the required CI lane names, the rollup
//! shifts those required checks to `SKIPPED`, which the rollup classifier
//! rightly treats as inconclusive (`ORB-35527`).
//!
//! This module recovers pre-merge passing proof only when complete,
//! independently authenticated forge history proves all of:
//! - exact merged PR identity (state, URL, head branch, head SHA, base branch,
//!   merge commit, and exact merge timestamp);
//! - complete required-check policy from classic branch protection and active
//!   branch rulesets, including app identity;
//! - an unambiguous latest pre-merge `SUCCESS` completing at or before
//!   `merged_at` for every required gate with matching context and app;
//! - zero substantive post-merge failures, cancellations, neutral results,
//!   pending checks, or post-merge reruns anywhere on the head commit; and
//! - every post-merge observation of a required check comes from a distinct,
//!   first-attempt (`run_attempt == 1`), `pull_request`-triggered workflow run
//!   created at or shortly after `merged_at` whose suite and every job
//!   concluded `SKIPPED` under the same app and workflow identity.

pub(super) mod history;

use chrono::{DateTime, Datelike, Utc};
use orbit_common::OrbitError;
use orbit_engine::CheckState;
use orbit_types::workflow::RequiredGate;
use serde_json::Value;
use std::path::Path;

use super::parse::{apply_configured_gates, has_state, pull_request_blockers_from_json};
use super::{
    MergedChecksProofGap, MergedPullRequest, PullRequestBlockers, rollup, task_forge_gh_request,
};

#[derive(Debug, Clone)]
pub(super) struct RollupEntry {
    pub(super) name: Option<String>,
    pub(super) required: Option<bool>,
    pub(super) is_check_run: bool,
    pub(super) check_run_id: Option<u64>,
    pub(super) suite_id: Option<u64>,
    pub(super) app_id: Option<u64>,
    pub(super) conclusion: Option<String>,
    pub(super) state: Option<CheckState>,
    pub(super) owed_state: Option<CheckState>,
    pub(super) created_at: Option<DateTime<Utc>>,
}

enum PolicyRead {
    Complete(Vec<RequiredGate>),
    Unreadable,
    RulesReadFailed(String),
}

pub(super) fn read_merged_pull_request_checks(
    env: &orbit_common::EnvSnapshot,
    repo_root: &Path,
    merge: &MergedPullRequest,
) -> Result<Option<PullRequestBlockers>, OrbitError> {
    let number = merge.pull.number;
    let pull = merged_pull_request_document(env, repo_root, number)?;
    if !matches_merged_identity(&pull, merge) {
        return Ok(None);
    }
    let Some(mut blockers) = pull_request_blockers_from_json(number, &pull) else {
        return Ok(None);
    };
    if blockers.head_sha != merge.head_sha || blockers.pull.head_branch != merge.pull.head_branch {
        return Ok(None);
    }
    let Some(coverage_entries) = parse_rollup_entries(&pull) else {
        return Ok(None);
    };
    let Some(required_rollup) = required_rollup_entries(&coverage_entries) else {
        return Ok(None);
    };
    if required_rollup.iter().any(|entry| entry.name.is_none()) {
        blockers.requires_status_checks = None;
        return Ok(Some(blockers));
    }

    let configured = match read_required_policy(env, repo_root, &pull, &merge.base_branch) {
        PolicyRead::Complete(gates) => gates,
        PolicyRead::Unreadable => {
            blockers.requires_status_checks = None;
            return Ok(Some(blockers));
        }
        PolicyRead::RulesReadFailed(error) => {
            blockers.requires_status_checks = None;
            blockers.policy_read_failure = Some(error);
            return Ok(Some(blockers));
        }
    };

    // A base that requires no check, and whose forge flags none required,
    // holds every check the head reports, as landing judges it: an unflagged
    // failed or pending run is not green. A reported check without a usable
    // name cannot be held, so the requirement stays unknown.
    let configured = if configured.is_empty() && required_rollup.is_empty() {
        let Some(gates) = every_reported_gate(&coverage_entries) else {
            blockers.requires_status_checks = None;
            return Ok(Some(blockers));
        };
        gates
    } else {
        configured
    };
    if configured.is_empty() && required_rollup.is_empty() {
        blockers.requires_status_checks = Some(false);
        blockers.unreported_required_checks.clear();
        return Ok(Some(blockers));
    }
    blockers.requires_status_checks = Some(true);
    let names = configured_names(&configured);
    apply_configured_gates(&mut blockers, &pull, &configured);
    let mut rollup_entries = required_rollup.clone();
    for entry in &coverage_entries {
        let configured_name = entry
            .name
            .as_deref()
            .is_some_and(|name| names.iter().any(|configured| configured == name));
        let already = rollup_entries.iter().any(|existing| {
            existing.name == entry.name && existing.check_run_id == entry.check_run_id
        });
        if configured_name && !already {
            rollup_entries.push(entry.clone());
        }
    }

    let (unreported, app_mismatches) = check_policy_coverage(&configured, &coverage_entries);
    for name in unreported {
        if !blockers.unreported_required_checks.contains(&name) {
            blockers.unreported_required_checks.push(name);
        }
    }
    if !app_mismatches.is_empty() || !blockers.unreported_required_checks.is_empty() {
        let mut missing = blockers.unreported_required_checks.clone();
        missing.sort();
        missing.dedup();
        let detail = if !app_mismatches.is_empty() {
            app_mismatches.join("; ")
        } else {
            format!(
                "required check(s) [{}] were not reported on merged head {}",
                missing.join(", "),
                merge.head_sha
            )
        };
        blockers.merged_proof_gap = Some(MergedChecksProofGap::AbsentPreMergeProof {
            missing_or_inconclusive: missing,
            detail,
        });
        return Ok(Some(blockers));
    }

    if !blockers.failed_required_checks.is_empty()
        || !blockers.pending_required_checks.is_empty()
        || blockers.inconclusive_required_checks.is_empty()
    {
        return Ok(Some(blockers));
    }

    let request = history::RecoveryInput {
        env,
        repo_root,
        merge,
        pull: &pull,
        configured: &configured,
        rollup_entries: &rollup_entries,
    };
    history::recover_pre_merge_evidence(&request, &mut blockers)?;
    Ok(Some(blockers))
}

fn merged_pull_request_document(
    env: &orbit_common::EnvSnapshot,
    repo_root: &Path,
    number: u64,
) -> Result<Value, OrbitError> {
    let stdout = task_forge_gh_request(
        env,
        orbit_tools::github_cli::merged_pull_request_checks_request(number),
        repo_root,
        "gh api graphql",
    )?;
    let answer = orbit_tools::github_cli::parse_gh_json(&stdout, "gh api graphql")?;
    let Some(pull) = answer
        .pointer("/data/repository/pullRequest")
        .filter(|pull| !pull.is_null())
        .cloned()
    else {
        return Err(OrbitError::Execution(format!(
            "gh api graphql found no pull request #{number}"
        )));
    };
    Ok(pull)
}

fn matches_merged_identity(pull: &Value, merge: &MergedPullRequest) -> bool {
    if !has_state(pull, "merged") {
        return false;
    }
    let url = trimmed_str(pull.get("url"));
    let base = trimmed_str(pull.get("baseRefName"));
    let branch = trimmed_str(pull.get("headRefName"));
    let head = trimmed_str(pull.get("headRefOid"));
    let commit = trimmed_str(pull.pointer("/mergeCommit/oid"));
    let merged_at = parse_timestamp(pull.get("mergedAt"));
    url == Some(merge.url.as_str())
        && base == Some(merge.base_branch.as_str())
        && branch == Some(merge.pull.head_branch.as_str())
        && head == Some(merge.head_sha.as_str())
        && commit == Some(merge.merge_commit.as_str())
        && merged_at == Some(merge.merged_at)
}

fn read_required_policy(
    env: &orbit_common::EnvSnapshot,
    repo_root: &Path,
    pull: &Value,
    base_branch: &str,
) -> PolicyRead {
    let Some(mut gates) = parse_classic_gates(pull) else {
        return PolicyRead::Unreadable;
    };
    let rest = match super::branch_policy::rest_classic_gates(env, repo_root, base_branch) {
        Ok(gates) => gates,
        Err(error) => return PolicyRead::RulesReadFailed(error),
    };
    for gate in rest {
        if !gates.contains(&gate) {
            gates.push(gate);
        }
    }
    let rules = task_forge_gh_request(
        env,
        orbit_tools::github_cli::branch_protection_rules_request(base_branch),
        repo_root,
        "gh api rules/branches",
    )
    .and_then(|stdout| orbit_tools::github_cli::parse_gh_json(&stdout, "gh api rules/branches"));
    let rules = match rules {
        Ok(rules) => rules,
        Err(error) => return PolicyRead::RulesReadFailed(error.to_string()),
    };
    let Some(ruleset_gates) = parse_ruleset_gates(&rules) else {
        return PolicyRead::Unreadable;
    };
    for gate in ruleset_gates {
        if !gates.contains(&gate) {
            gates.push(gate);
        }
    }
    PolicyRead::Complete(gates)
}

fn parse_classic_gates(pull: &Value) -> Option<Vec<RequiredGate>> {
    let base_ref = pull.get("baseRef").filter(|value| value.is_object())?;
    let rule = base_ref.get("branchProtectionRule")?;
    if rule.is_null() {
        return Some(Vec::new());
    }
    let checks = rule.get("requiredStatusChecks")?.as_array()?;
    let mut gates = Vec::new();
    for check in checks {
        let context = trimmed_str(check.get("context"))?.to_string();
        let app = check.get("app")?;
        let app_id = if app.is_null() {
            None
        } else {
            Some(app.get("databaseId")?.as_u64().filter(|id| *id > 0)?)
        };
        let gate = RequiredGate { context, app_id };
        if !gates.contains(&gate) {
            gates.push(gate);
        }
    }
    Some(gates)
}

fn parse_ruleset_gates(rules: &Value) -> Option<Vec<RequiredGate>> {
    let rules = rules.as_array().filter(|rules| rules.len() < 100)?;
    let mut gates = Vec::new();
    for rule in rules {
        if rule.get("type")?.as_str()? != "required_status_checks" {
            continue;
        }
        let checks = rule
            .pointer("/parameters/required_status_checks")?
            .as_array()?;
        for check in checks {
            let context = trimmed_str(check.get("context"))?.to_string();
            let app_id = match check.get("integration_id") {
                None => None,
                Some(value) if value.is_null() || value.as_i64() == Some(-1) => None,
                Some(value) => Some(value.as_u64().filter(|id| *id > 0)?),
            };
            let gate = RequiredGate { context, app_id };
            if !gates.contains(&gate) {
                gates.push(gate);
            }
        }
    }
    Some(gates)
}

/// Every check the head reports, by name and from any source: the requirement
/// of a base whose rulesets and classic protection configure none. `None` when
/// any reported check has a missing or blank name, since it cannot be held as
/// a gate.
fn every_reported_gate(entries: &[RollupEntry]) -> Option<Vec<RequiredGate>> {
    let mut gates = Vec::new();
    for entry in entries {
        let context = entry.name.clone()?;
        let gate = RequiredGate {
            context,
            app_id: None,
        };
        if !gates.contains(&gate) {
            gates.push(gate);
        }
    }
    Some(gates)
}

fn configured_names(gates: &[RequiredGate]) -> Vec<String> {
    let mut names = Vec::new();
    for gate in gates {
        if !names.iter().any(|name| name == &gate.context) {
            names.push(gate.context.clone());
        }
    }
    names
}

/// The required subset of parsed rollup entries. `None` when any entry's
/// `isRequired` flag is unreadable: an unreadable flag cannot prove a
/// failed or unfinished check optional, so the read fails closed.
fn required_rollup_entries(entries: &[RollupEntry]) -> Option<Vec<RollupEntry>> {
    let mut required = Vec::new();
    for entry in entries {
        match entry.required {
            None => return None,
            Some(true) => required.push(entry.clone()),
            Some(false) => {}
        }
    }
    Some(required)
}

fn parse_rollup_entries(pull: &Value) -> Option<Vec<RollupEntry>> {
    let head = rollup::head_rollup(pull)?;
    let mut entries = Vec::new();
    for context in head.contexts {
        let name = rollup::check_name(context)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string);
        let is_check_run = context.get("__typename").and_then(Value::as_str)
            != Some("StatusContext")
            && context.get("state").is_none();
        entries.push(RollupEntry {
            name,
            required: context.get("isRequired").and_then(Value::as_bool),
            is_check_run,
            check_run_id: context.get("databaseId").and_then(Value::as_u64),
            suite_id: context
                .pointer("/checkSuite/databaseId")
                .and_then(Value::as_u64),
            app_id: context
                .pointer("/checkSuite/app/databaseId")
                .and_then(Value::as_u64),
            conclusion: upper_str(context.get("conclusion")),
            state: orbit_engine::classify_rollup_context(context),
            owed_state: orbit_engine::classify_owed_rollup_context(context),
            created_at: parse_timestamp(context.get("createdAt")),
        });
    }
    Some(entries)
}

fn check_policy_coverage(
    configured: &[RequiredGate],
    rollup_entries: &[RollupEntry],
) -> (Vec<String>, Vec<String>) {
    let mut unreported = Vec::new();
    let mut app_mismatches = Vec::new();
    for gate in configured {
        let matching_name: Vec<&RollupEntry> = rollup_entries
            .iter()
            .filter(|entry| entry.name.as_deref() == Some(gate.context.as_str()))
            .collect();
        let matches_gate = matching_name.iter().any(|entry| {
            gate.app_id
                .is_none_or(|expected| entry.is_check_run && entry.app_id == Some(expected))
        });
        if !matches_gate {
            if !unreported.contains(&gate.context) {
                unreported.push(gate.context.clone());
            }
            if let Some(expected) = gate.app_id
                && !matching_name.is_empty()
            {
                let observed: Vec<String> = matching_name
                    .iter()
                    .map(|entry| match (entry.is_check_run, entry.app_id) {
                        (true, Some(app)) => format!("app {app}"),
                        (true, None) => "unknown app".to_string(),
                        (false, _) => "legacy commit status (no app)".to_string(),
                    })
                    .collect();
                app_mismatches.push(format!(
                    "required check '{}' expects app {}, but observed {}",
                    gate.context,
                    expected,
                    observed.join(", ")
                ));
            }
        }
    }
    (unreported, app_mismatches)
}

pub(super) fn trimmed_str(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

pub(super) fn upper_str(value: Option<&Value>) -> Option<String> {
    trimmed_str(value).map(str::to_ascii_uppercase)
}

pub(super) fn lower_str(value: Option<&Value>) -> Option<String> {
    trimmed_str(value).map(str::to_ascii_lowercase)
}

pub(super) fn parse_timestamp(value: Option<&Value>) -> Option<DateTime<Utc>> {
    trimmed_str(value)?
        .parse::<DateTime<Utc>>()
        .ok()
        .filter(|ts| ts.year() > 1970)
}
