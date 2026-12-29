//! Required checks for a head the forge already reports mergeable.
//!
//! Repository rulesets and classic branch protection are one union. When that
//! union is empty and the forge marks no check required, every check on the
//! head is required for this landing. A head with no checks still lands.
//! A policy answer that omits either source, or carries a document this reader
//! cannot read completely, refuses landing. Each required check keeps its
//! source app, and a skipped or neutral result passes only on a head whose
//! complete history shows that check never failed.

use orbit_common::{OrbitError, PrivateVcsFailureClass};
use orbit_types::workflow::RequiredGate;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

use super::base_guard::MergeBaseEvidence;
use super::state::{CheckWaitRefusal, UnreportedChecks};
use crate::executor::automation::vcs::operations;
use crate::executor::automation::vcs::pr::PrMergeState;
use crate::executor::automation::vcs::pr::ReadView;
use crate::executor::automation::vcs::pr::answer::{
    CheckState, PullRequestStatus, RequiredChecks, SeparatePass, StatusCheck,
};

/// Why a check that failed on this head blocks it.
struct Failure {
    /// Whether every failed run ended cancelled.
    cancelled: bool,
    separate_pass: Option<SeparatePass>,
}

impl Failure {
    fn describe(&self) -> String {
        let ended = if self.cancelled {
            "was cancelled"
        } else {
            "failed"
        };
        describe_failure(ended, self.separate_pass)
    }
}

/// Sentence naming that `base` requires no status checks.
pub(super) fn base_requires_none(base: &str) -> String {
    match base.trim() {
        "" => "the base branch requires no status checks".to_string(),
        base => format!("the base branch '{base}' requires no status checks"),
    }
}

/// How a check `ended` on this head. A separate pass is named, since GitHub
/// may then show the check green, but it clears nothing: GitHub does not
/// report which pull request and base a past run tested.
pub(super) fn describe_failure(ended: &str, separate_pass: Option<SeparatePass>) -> String {
    match separate_pass {
        None => ended.to_string(),
        Some(SeparatePass { failed, passed }) => format!(
            "{ended} in workflow run {failed} (workflow run {passed} passed it on the same \
             head, but Orbit cannot tell which pull request and base that run tested, so the \
             failure stands; push a new commit to run the check again)"
        ),
    }
}

/// Hold a mergeable head to the union of rulesets and classic protection.
pub(super) fn enforce(
    view: &ReadView<'_>,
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
    let response = view.required_checks(input);
    let document = match response {
        Err(error) if matches!(error, OrbitError::DeliveryRefused { .. }) => {
            return Err(CheckWaitRefusal::from_cause(error));
        }
        Err(error) => {
            let reason = format!(
                "required-check policy for '{base}' could not be read ({error}); refusing to land"
            );
            // A read lost to the network or to quota says nothing about the
            // candidate: keep its class so the consumer can hold and retry.
            if error.private_vcs_failure().is_some_and(|failure| {
                failure.class == PrivateVcsFailureClass::TransientObservation
                    || failure.read_throttle.is_some()
            }) {
                return Err(CheckWaitRefusal::unread(reason, error));
            }
            unreported.refuse_configured_policy();
            return Ok(PrMergeState::Blocked(reason.into()));
        }
        Ok(document) => document,
    };
    unreported.note_merge_base(MergeBaseEvidence::new(
        base,
        observed.base_sha.as_deref(),
        &document,
    ));
    let configured = match configured_gates(base, &document) {
        Ok(gates) => gates,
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
        unreported.note_branch_rule_policy(observed.clone(), Vec::new());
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
        unreported.note_unrequired_base_policy(observed.clone());
        return judge_every_reported(observed, base, unreported);
    }
    unreported.note_branch_rule_policy(observed.clone(), configured.clone());
    judge_configured(&configured, observed, unreported)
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

fn configured_gates(base: &str, document: &Value) -> Result<Vec<RequiredGate>, String> {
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
        for gate in orbit_tools::github_cli::classic_protection_checks(base, protection)? {
            if !gates.contains(&gate) {
                gates.push(gate);
            }
        }
    }
    Ok(gates)
}

/// How a required check is named to the operator: with its app when pinned.
fn label(gate: &RequiredGate) -> String {
    match gate.app_id {
        None => gate.context.clone(),
        Some(app) => format!("{} from app {app}", gate.context),
    }
}

/// Whether `check` passed on this head. Branch protection accepts a skipped
/// or neutral result; that stands only when the head's complete history shows
/// no failed run of the check, since such a rerun is not a pass of the failure.
fn passed(check: &StatusCheck, observed: &RequiredChecks) -> bool {
    check.owed_state == Some(CheckState::Passed) || observed.never_failed(check)
}

fn judge_configured(
    gates: &[RequiredGate],
    observed: &RequiredChecks,
    unreported: &mut UnreportedChecks,
) -> Result<PrMergeState, CheckWaitRefusal> {
    let mut failed: BTreeMap<String, Failure> = BTreeMap::new();
    let mut unproven = Vec::new();
    let mut pending = Vec::new();
    for gate in gates {
        let name = label(gate);
        let matched: Vec<&StatusCheck> = observed
            .contexts
            .iter()
            .filter(|check| check.proves(gate))
            .collect();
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
                .entry(name)
                .and_modify(|failure| failure.cancelled &= cancelled)
                .or_insert_with(|| Failure {
                    cancelled,
                    separate_pass: observed.separate_pass(
                        observed
                            .failed_contexts()
                            .filter(|failure| failure.check.proves(gate)),
                    ),
                });
        } else if matched.is_empty()
            || matched
                .iter()
                .any(|check| check.state == Some(CheckState::Pending))
        {
            pending.push(name);
        } else if !matched.iter().all(|check| passed(check, observed)) {
            unproven.push(name);
        }
    }
    if !failed.is_empty() || !unproven.is_empty() {
        unreported.refuse_configured_policy();
        let reason = failed
            .into_iter()
            .map(|(name, failure)| format!("required check '{name}' {}", failure.describe()))
            .chain(unproven.into_iter().map(|name| {
                format!("required check '{name}' has no successful run on the current head")
            }))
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
    observed: &RequiredChecks,
    base: &str,
    unreported: &mut UnreportedChecks,
) -> Result<PrMergeState, CheckWaitRefusal> {
    let mut failed: BTreeMap<String, Failure> = BTreeMap::new();
    let mut unproven = Vec::new();
    let mut pending = Vec::new();
    for check in &observed.contexts {
        let name = check.display_name();
        match check.state {
            None => return Err("required-check evidence is unreadable".into()),
            Some(CheckState::Failed) => {
                let cancelled = check.ended_cancelled();
                let separate_pass = observed.separate_pass(
                    observed
                        .failed_contexts()
                        .filter(|failure| failure.check.display_name() == name),
                );
                failed
                    .entry(name)
                    .and_modify(|failure| failure.cancelled &= cancelled)
                    .or_insert(Failure {
                        cancelled,
                        separate_pass,
                    });
            }
            Some(CheckState::Pending) => pending.push(name),
            Some(CheckState::Passed) if !passed(check, observed) => unproven.push(name),
            Some(CheckState::Passed) => {}
        }
    }
    if !failed.is_empty() || !unproven.is_empty() {
        unreported.refuse_configured_policy();
        let clauses = failed
            .into_iter()
            .map(|(name, failure)| format!("'{name}' {}", failure.describe()))
            .chain(
                unproven
                    .into_iter()
                    .map(|name| format!("'{name}' has no successful run on the current head")),
            )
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
