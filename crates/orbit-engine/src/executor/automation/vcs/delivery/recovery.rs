//! Fresh required-check evidence for job-level completion recovery.

use orbit_types::workflow::{MAX_DECISION_TEXT_CHARS, PrAutoFixBaseRed};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;

use crate::context::{HostEnvironment, ReviewGate, RunLifecycle};
use crate::executor::automation::input;
use crate::executor::automation::vcs::checks::{
    HeadCheckEvidence, HeadCheckRead, dependency_base, head_check_evidence,
};
use crate::executor::automation::vcs::pr::answer::{
    CheckState, RequiredChecks, read_pr_status, read_required_checks,
    read_required_checks_with_base,
};

/// Whether current checks authorize a complete recovery diagnosis.
pub(crate) enum CompletionRecoveryChecks {
    Ready(Value),
    /// Re-observe in a later run without dispatching a repair agent.
    Wait(String),
    /// A required check failed on the pull request and on the current base tip.
    BaseRed(String),
}

/// Observe every required failure on the current head, independently of the
/// earlier step error. A partial or changing rollup cannot authorize a recovery
/// diagnosis. Completion already spent its bounded watch waiting for settlement;
/// recovery must not start a new watch budget after that deadline.
pub(crate) fn completion_recovery_checks<
    H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized,
>(
    host: &H,
    workspace: &Path,
    input: &Value,
    task_id: &str,
) -> Result<CompletionRecoveryChecks, String> {
    let pr = input::input_string_field(input, "pr_number")
        .or_else(|| {
            host.get_task(task_id)
                .ok()
                .and_then(|task| task.github_pr_number().map(str::to_owned))
        })
        .ok_or("completion recovery has no pull request identity")?;
    let pr = pr.as_str();
    let required =
        read_required_checks_with_base(host, workspace, pr).map_err(|e| e.to_string())?;
    if required.reported_head_sha.as_deref() != Some(required.head_sha.as_str()) {
        return Err("completion recovery required checks do not identify the current head".into());
    }
    let inherited = inherited_failures(host, task_id, &required);
    if !inherited.is_empty() {
        let names = inherited.into_iter().collect::<Vec<_>>().join(", ");
        let reason = format!("Required checks failed on both the candidate and the base: {names}.");
        return Ok(CompletionRecoveryChecks::BaseRed(
            reason.chars().take(MAX_DECISION_TEXT_CHARS).collect(),
        ));
    }
    if required
        .checks
        .iter()
        .any(|check| matches!(check.state, None | Some(CheckState::Pending)))
    {
        return Ok(CompletionRecoveryChecks::Wait(
            "completion recovery required checks have not all concluded; wait for a complete failure diagnosis".into(),
        ));
    }
    let failed_checks: Vec<_> = required
        .checks
        .iter()
        .filter(|check| check.state == Some(CheckState::Failed))
        .collect();
    let mut base_branch = input
        .get("base_branch")
        .or_else(|| input.get("base"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let mut head_branch = None;
    if !failed_checks.is_empty()
        && let Ok(status) = read_pr_status(host, workspace, pr)
        && status.head_sha.as_deref() == Some(required.head_sha.as_str())
    {
        head_branch = status.head_branch;
        if base_branch.is_none() {
            base_branch = status.base_branch;
        }
    }
    let accepted_base =
        dependency_base(host, workspace, &required.head_sha, base_branch.as_deref());
    let dependency_context = head_branch.as_deref().zip(accepted_base.as_deref());
    let mut failures = Vec::new();
    for check in failed_checks {
        let name = check
            .name
            .as_deref()
            .ok_or("required failure has no name")?;
        let failed = (check.workflow_name.clone(), name.to_string());
        let detail = match head_check_evidence(
            host,
            HeadCheckRead {
                workspace,
                tasks: &[task_id.to_string()],
                pr,
                head: &required.head_sha,
                base_branch: base_branch.as_deref(),
                failed: &[failed],
                required: &required,
                allow_suspect_repair: false,
                deadline_ms: None,
                dependency_context,
            },
        ) {
            HeadCheckEvidence::Repair { evidence, .. } => evidence,
            // A runner or network log is still evidence for this recovery
            // input. The auto-fix watcher is what holds it.
            HeadCheckEvidence::Stop(reason)
            | HeadCheckEvidence::Inconclusive(reason)
            | HeadCheckEvidence::Infrastructure(reason) => reason,
            HeadCheckEvidence::WaitForBase(reason) => {
                return Ok(CompletionRecoveryChecks::Wait(reason));
            }
            // A throttled read is no diagnosis: a later run reads it again.
            HeadCheckEvidence::ReadDeferred(deferred) => {
                return Ok(CompletionRecoveryChecks::Wait(deferred.reason));
            }
        };
        failures.push(json!({"name":name,"workflow":check.workflow_name,"evidence":detail}));
    }
    // Jobs/logs can take time to read. Refuse evidence for a replaced head or
    // a rerun that changed the required set while those reads were in flight.
    let after = read_required_checks(host, workspace, pr).map_err(|e| e.to_string())?;
    if after.head_sha != required.head_sha
        || after.reported_head_sha != required.reported_head_sha
        || after.checks != required.checks
    {
        return Err("completion recovery required checks changed while collecting evidence".into());
    }
    Ok(CompletionRecoveryChecks::Ready(
        json!({"head_sha":required.head_sha,"failed_checks":failures}),
    ))
}

/// Prefer the current rollup. If GitHub could not supply the base rollup,
/// retain the auto-fix hold only when its recorded base and candidate are
/// still current and its check is still failing on the candidate.
fn inherited_failures<'a>(
    host: &(impl RunLifecycle + ?Sized),
    task_id: &str,
    required: &'a RequiredChecks,
) -> BTreeSet<&'a str> {
    let failed = required
        .checks
        .iter()
        .filter(|check| check.state == Some(CheckState::Failed));
    if let Some(base_failures) = &required.base_failures {
        return failed
            .filter(|check| {
                base_failures.iter().any(|base| {
                    base.name == check.name && base.workflow_name == check.workflow_name
                })
            })
            .filter_map(|check| check.name.as_deref())
            .collect();
    }
    let Some(base_sha) = &required.base_sha else {
        return BTreeSet::new();
    };
    let Ok(history) = host.get_task_history(task_id) else {
        return BTreeSet::new();
    };
    let record = history
        .iter()
        .rev()
        .filter_map(PrAutoFixBaseRed::from_entry)
        .find(|record| {
            record.failed_head == required.head_sha
                && record.landed_base.as_ref() == Some(base_sha)
                && record.path.as_deref() == Some("known_red_base")
        });
    let Some(record) = record else {
        return BTreeSet::new();
    };
    let checks = record.failing_check_names();
    failed
        .filter_map(|check| check.name.as_deref())
        .filter(|name| {
            checks.contains(name)
                && required
                    .checks
                    .iter()
                    .filter(|check| check.name.as_deref() == Some(*name))
                    .count()
                    == 1
        })
        .collect()
}
