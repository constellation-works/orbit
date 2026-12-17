//! Captured-check verification for an already-landed claim.

use orbit_common::OrbitError;
use orbit_types::task::Task;
use orbit_types::workflow::handoff::AlreadyLandedEvidence as Evidence;
use orbit_types::workflow::{ValidationOutcome, ValidationRole};
use serde_json::Value;
use std::collections::BTreeSet;

use super::verifier::AlreadyLanded;
use crate::context::{HostEnvironment, RunLifecycle};
use crate::executor::automation::vcs::commit::clean_tree::Verifier;

/// Check captured validation against the workspace's required commands.
///
/// `evidence.required_commands` is not the requirement. The requirement is
/// `HostEnvironment::required_validation_commands`: the list final validation
/// runs (`workflow.required_validation_commands`, or the owner's captured
/// gates on a claimed leaf). An empty report list is accepted only when that
/// set is empty. Passing, exit-0 evidence covers a command whichever accepted
/// role labelled it. A missing command is refused by name.
pub(super) fn verify_checks<H: RunLifecycle + HostEnvironment + ?Sized>(
    host: &H,
    evidence: &Evidence,
    task: &Task,
) -> Result<Vec<Value>, OrbitError> {
    if task.acceptance_criteria.is_empty()
        || evidence.criteria_evidence.len() != task.acceptance_criteria.len()
        || evidence
            .criteria_evidence
            .iter()
            .any(|item| item.trim().is_empty())
    {
        return Err(AlreadyLanded::refused(
            "list every required workspace/task check and concrete evidence for every acceptance criterion",
        ));
    }
    let declared: BTreeSet<_> = evidence.required_commands.iter().collect();
    if declared.len() != evidence.required_commands.len()
        || declared.iter().any(|command| command.trim().is_empty())
    {
        return Err(AlreadyLanded::refused(
            "required_commands must list each command once, without blanks",
        ));
    }
    let required = workspace_required_commands(host);
    let mut covered = BTreeSet::new();
    let mut required_labels = BTreeSet::new();
    let mut logs = Vec::new();
    for check in &evidence.validation {
        let validation = &check.validation;
        match validation.role {
            ValidationRole::Required => {
                if validation.outcome != ValidationOutcome::Passed
                    || validation.command.trim().is_empty()
                    || !required_labels.insert(validation.command.as_str())
                {
                    return Err(AlreadyLanded::refused(
                        "required validation is missing, duplicated, failed, denied or not run",
                    ));
                }
            }
            ValidationRole::ExpectedFailure | ValidationRole::Diagnostic => {}
            ValidationRole::Excluded | ValidationRole::Superseded => {
                return Err(AlreadyLanded::refused(
                    "already-landed validation accepts only required, expected_failure or diagnostic checks",
                ));
            }
        }
        let log = AlreadyLanded::artifact(host, &task.id, &check.log_artifact)?;
        let provenance: Value = serde_json::from_slice(&log.content).map_err(|error| {
            AlreadyLanded::refused(format!(
                "invalid validation log {}: {error}",
                check.log_artifact
            ))
        })?;
        let exit_code = provenance["exit_code"].as_i64();
        let exit_matches = match validation.role {
            ValidationRole::Required => exit_code == Some(0),
            ValidationRole::ExpectedFailure => exit_code.is_some_and(|code| code != 0),
            ValidationRole::Diagnostic => exit_code.is_some(),
            ValidationRole::Excluded | ValidationRole::Superseded => false,
        };
        if validation.command.trim().is_empty()
            || !exit_matches
            || !log_has_provenance(
                &provenance,
                &evidence.run_id,
                &evidence.tested_head,
                &validation.command,
            )
        {
            return Err(AlreadyLanded::refused(
                "validation log must capture the exact run, tested HEAD, command, integer exit code and output; required checks must exit zero and expected_failure checks must exit nonzero",
            ));
        }
        if validation.outcome == ValidationOutcome::Passed
            && exit_code == Some(0)
            && required
                .iter()
                .any(|command| command == &validation.command)
        {
            covered.insert(validation.command.as_str());
        }
        logs.push(provenance);
    }
    let missing = required
        .iter()
        .filter(|command| !covered.contains(command.as_str()))
        .map(String::as_str)
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        return Err(AlreadyLanded::refused(missing_required_commands(&missing)));
    }
    Ok(logs)
}

/// `host.required_validation_commands`, trimmed, with blanks and repeats dropped.
fn workspace_required_commands<H: HostEnvironment + ?Sized>(host: &H) -> Vec<String> {
    let mut commands = Vec::new();
    for command in host.required_validation_commands() {
        let command = command.trim();
        if command.is_empty() || commands.iter().any(|seen| seen == command) {
            continue;
        }
        commands.push(command.to_string());
    }
    commands
}

fn missing_required_commands(missing: &[&str]) -> String {
    let listed = missing
        .iter()
        .map(|command| format!("`{command}`"))
        .collect::<Vec<_>>()
        .join(", ");
    if missing.len() == 1 {
        format!("missing required command {listed}")
    } else {
        format!("missing required commands {listed}")
    }
}

/// A captured validation log names the exact run, tested HEAD and command,
/// with a zero exit code and captured (possibly empty) output.
pub(in crate::executor::automation::vcs::commit) fn log_matches(
    provenance: &Value,
    run_id: &str,
    tested_head: &str,
    command: &str,
) -> bool {
    log_has_provenance(provenance, run_id, tested_head, command) && provenance["exit_code"] == 0
}

fn log_has_provenance(provenance: &Value, run_id: &str, tested_head: &str, command: &str) -> bool {
    provenance["run_id"] == run_id
        && provenance["tested_head"] == tested_head
        && provenance["command"] == command
        && provenance["output"].as_str().is_some()
}
