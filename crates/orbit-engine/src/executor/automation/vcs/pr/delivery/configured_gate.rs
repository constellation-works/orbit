//! Required checks for a head the forge already reports mergeable.
//!
//! Repository rulesets and classic branch protection are one union. When that
//! union is empty and the forge marks no check required, every check on the
//! head is required for this landing. A head with no checks still lands.
//! A policy answer that omits either source, or carries a document this reader
//! cannot read completely, refuses landing.

use orbit_common::OrbitError;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

use super::state::{CheckWaitRefusal, UnreportedChecks};
use crate::context::HostEnvironment;
use crate::executor::automation::vcs::operations;
use crate::executor::automation::vcs::pr_answers::PrMergeState;
use crate::executor::automation::vcs::pr_answers::answer::{
    CheckState, PullRequestStatus, RequiredChecks, StatusCheck,
};

/// Sentence naming that `base` requires no status checks.
pub(super) fn base_requires_none(base: &str) -> String {
    match base.trim() {
        "" => "the base branch requires no status checks".to_string(),
        base => format!("the base branch '{base}' requires no status checks"),
    }
}

/// Hold a mergeable head to the union of rulesets and classic protection.
pub(super) fn enforce<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace: &Path,
    pr: &str,
    status: &PullRequestStatus,
    observed: &RequiredChecks,
    unreported: &mut UnreportedChecks,
    deadline_ms: Option<u64>,
) -> Result<PrMergeState, CheckWaitRefusal> {
    let Some(base) = status
        .base_branch
        .as_deref()
        .map(str::trim)
        .filter(|base| !base.is_empty())
    else {
        unreported.refuse_configured_policy();
        return Ok(PrMergeState::Blocked(
            "required-check policy could not be read (the base branch was not reported); refusing to land"
                .into(),
        ));
    };
    let mut input = json!({
        "pr": pr,
        "workspace_path": workspace.to_string_lossy(),
        "policy_rest_only": true,
        "base_branch": base,
        // The read that authorizes a merge spends the delivery reserve, the
        // same class as the final-pass policy read and the merge itself.
        // An ordinary read would stop at that reserve and refuse a landing
        // the quota policy still allows.
        (operations::FINAL_PASS_FIELD): true,
    });
    if let Some(deadline_ms) = deadline_ms {
        input["deadline_ms"] = json!(deadline_ms);
    }
    let response = host.run_private_vcs_operation(operations::PR_REQUIRED_CHECKS, input);
    let document = match response {
        Err(error) if matches!(error, OrbitError::DeliveryRefused { .. }) => {
            return Err(CheckWaitRefusal::from_cause(error));
        }
        Err(error) => {
            unreported.refuse_configured_policy();
            return Ok(PrMergeState::Blocked(
                format!(
                    "required-check policy for '{base}' could not be read ({error}); refusing to land"
                )
                .into(),
            ));
        }
        Ok(document) => document,
    };
    let configured = match configured_names(&document) {
        Ok(names) => names,
        Err(why) => {
            unreported.refuse_configured_policy();
            return Ok(PrMergeState::Blocked(
                format!(
                    "required-check policy for '{base}' could not be read ({why}); refusing to land"
                )
                .into(),
            ));
        }
    };
    if configured.is_empty() && !observed.checks.is_empty() {
        // Checks the forge already marks required keep today's behaviour,
        // including optional failures beside them.
        return Ok(PrMergeState::Mergeable);
    }
    // An absent rollup is unreadable evidence, not an empty head that may land.
    let Some(rollup) = status.status_checks.as_deref() else {
        return Err("required-check evidence is unreadable".into());
    };
    // The head-bound observation is the newer, complete one: it is the only
    // evidence judged. A check the earlier status read reported that this
    // observation omits means the two reads disagree, so the poll reads again.
    let vanished = vanished_checks(rollup, &observed.contexts);
    if !vanished.is_empty() {
        unreported.note_inconsistent_evidence(vanished);
        return Ok(PrMergeState::Pending);
    }
    if configured.is_empty() {
        return judge_every_reported(&observed.contexts, base, unreported);
    }
    judge_configured(&configured, &observed.contexts, unreported)
}

/// Names the status read reported that the head-bound observation omits.
fn vanished_checks(rollup: &[StatusCheck], contexts: &[StatusCheck]) -> Vec<String> {
    let mut vanished: Vec<String> = rollup
        .iter()
        .filter(|check| {
            !contexts
                .iter()
                .any(|context| context.name.is_some() && context.name == check.name)
        })
        .map(StatusCheck::display_name)
        .collect();
    vanished.sort();
    vanished.dedup();
    vanished
}

fn configured_names(document: &Value) -> Result<Vec<String>, String> {
    let rules = document
        .get("effective_rules")
        .ok_or_else(|| "effective rules were omitted".to_string())?;
    let mut gates = orbit_tools::github_cli::ruleset_required_checks(rules)?;
    let protection = document
        .get("classic_protection")
        .ok_or_else(|| "classic branch protection was omitted".to_string())?;
    // Only the operation's own marker for GitHub's 404 answer is an empty
    // classic source; any other document must read as protection.
    if protection != &json!({"absent": true}) {
        for gate in orbit_tools::github_cli::classic_protection_checks(protection)? {
            if !gates.contains(&gate) {
                gates.push(gate);
            }
        }
    }
    let mut names = Vec::new();
    for gate in &gates {
        push_name(&mut names, &gate.context);
    }
    Ok(names)
}

fn push_name(names: &mut Vec<String>, name: &str) {
    if !names.iter().any(|existing| existing == name) {
        names.push(name.to_string());
    }
}

fn judge_configured(
    names: &[String],
    rollup: &[StatusCheck],
    unreported: &mut UnreportedChecks,
) -> Result<PrMergeState, CheckWaitRefusal> {
    let mut failed: BTreeMap<String, bool> = BTreeMap::new();
    let mut pending = Vec::new();
    for name in names {
        let matched: Vec<&StatusCheck> = rollup
            .iter()
            .filter(|check| check.matches_name(name))
            .collect();
        if matched.is_empty() {
            pending.push(name.clone());
            continue;
        }
        if matched.iter().any(|check| check.state.is_none()) {
            return Err("required-check evidence is unreadable".into());
        }
        let failures: Vec<&&StatusCheck> = matched
            .iter()
            .filter(|check| check.state == Some(CheckState::Failed))
            .collect();
        if !failures.is_empty() {
            let cancelled = failures.iter().all(|check| check.ended_cancelled());
            failed
                .entry(name.clone())
                .and_modify(|all_cancelled| *all_cancelled &= cancelled)
                .or_insert(cancelled);
            continue;
        }
        if matched
            .iter()
            .any(|check| check.state == Some(CheckState::Pending))
        {
            pending.push(name.clone());
        }
    }
    if !failed.is_empty() {
        unreported.refuse_configured_policy();
        let reason = failed
            .into_iter()
            .map(|(name, cancelled)| {
                format!(
                    "required check '{name}' {}",
                    if cancelled { "was cancelled" } else { "failed" }
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        return Ok(PrMergeState::Blocked(reason.into()));
    }
    if !pending.is_empty() {
        pending.sort();
        pending.dedup();
        unreported.note_configured_pending(pending);
        return Ok(PrMergeState::Pending);
    }
    Ok(PrMergeState::Mergeable)
}

fn judge_every_reported(
    rollup: &[StatusCheck],
    base: &str,
    unreported: &mut UnreportedChecks,
) -> Result<PrMergeState, CheckWaitRefusal> {
    if rollup.is_empty() {
        return Ok(PrMergeState::Mergeable);
    }
    let mut failed: BTreeMap<String, bool> = BTreeMap::new();
    let mut pending = Vec::new();
    for check in rollup {
        if check
            .name
            .as_deref()
            .is_none_or(|name| name.trim().is_empty())
        {
            unreported.refuse_configured_policy();
            return Ok(PrMergeState::Blocked(
                "a check on the head omitted its name; refusing to land".into(),
            ));
        }
        let name = check.display_name();
        let name = name.as_str();
        match check.state {
            None => return Err("required-check evidence is unreadable".into()),
            Some(CheckState::Failed) => {
                let cancelled = check.ended_cancelled();
                failed
                    .entry(name.to_string())
                    .and_modify(|all_cancelled| *all_cancelled &= cancelled)
                    .or_insert(cancelled);
            }
            Some(CheckState::Pending) => pending.push(name.to_string()),
            Some(CheckState::Passed) => {}
        }
    }
    if !failed.is_empty() {
        unreported.refuse_configured_policy();
        let clauses = failed
            .into_iter()
            .map(|(name, cancelled)| {
                format!(
                    "'{name}' {}",
                    if cancelled { "was cancelled" } else { "failed" }
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        return Ok(PrMergeState::Blocked(
            format!("{clauses}; {}", base_requires_none(base)).into(),
        ));
    }
    if !pending.is_empty() {
        pending.sort();
        pending.dedup();
        unreported.note_unrequired_base_pending(pending, base);
        return Ok(PrMergeState::Pending);
    }
    Ok(PrMergeState::Mergeable)
}
