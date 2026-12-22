//! Native sandbox replays for owner and claimed validation. Re-check each
//! recorded obligation against this host's gates before running a command.

use orbit_common::OrbitError;
use orbit_types::workflow::{
    DEFERRED_SANDBOX_ARTIFACT, DeferredSandboxArtifact, DeferredSandboxValidation,
    HostValidationGates,
};
use serde_json::Value;

use crate::context::{HostEnvironment, RunLifecycle};

/// `commands`, then each of `replays` it does not already hold.
pub(super) fn with_replays(mut commands: Vec<String>, replays: &[String]) -> Vec<String> {
    for replay in replays {
        if !commands
            .iter()
            .any(|command| command.trim() == replay.trim())
        {
            commands.push(replay.trim().to_string());
        }
    }
    commands
}

/// The task's kept record artifact, if it has one.
pub(in crate::executor::automation::vcs) fn kept<H: RunLifecycle + ?Sized>(
    host: &H,
    task_id: &str,
) -> Result<Option<DeferredSandboxArtifact>, OrbitError> {
    let Some(artifact) = host.get_task_artifact(task_id, DEFERRED_SANDBOX_ARTIFACT)? else {
        return Ok(None);
    };
    serde_json::from_slice::<DeferredSandboxArtifact>(&artifact.content)
        .ok()
        .filter(|kept| kept.schema_version == 1)
        .map(Some)
        .ok_or_else(|| {
            OrbitError::PolicyDenied(format!(
                "{task_id}'s {DEFERRED_SANDBOX_ARTIFACT} is not a schema 1 record, so its \
                 deferred sandbox coverage cannot be replayed"
            ))
        })
}

/// The commands an owner's validation replays for `task_ids`: each task's
/// kept deferral.
pub(super) fn deferred_replays<H: RunLifecycle + HostEnvironment + ?Sized>(
    host: &H,
    task_ids: &[String],
) -> Result<Vec<String>, OrbitError> {
    let gates = host.validation_gates();
    let mut replays = Vec::new();
    for task_id in task_ids {
        if let Some(record) = kept(host, task_id)?.and_then(|kept| kept.deferred) {
            replays = with_replays(replays, &[replayable(&record, &gates)?]);
        }
    }
    Ok(replays)
}

/// The command a claimed leaf's validation replays: this attempt's
/// implementer output, handed in as `implementation`.
pub(super) fn claimed_deferred_replays<H: HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
) -> Result<Vec<String>, OrbitError> {
    let Some(value) = input
        .get("implementation")
        .and_then(|output| output.get("deferred_sandbox_validation"))
        .filter(|value| !value.is_null())
    else {
        return Ok(Vec::new());
    };
    let record: DeferredSandboxValidation =
        serde_json::from_value(value.clone()).map_err(|error| {
            OrbitError::PolicyDenied(format!(
                "the implementer's deferred sandbox validation cannot be replayed: {error}"
            ))
        })?;
    Ok(vec![replayable(&record, &host.validation_gates())?])
}

/// The record's command, while it is still one of this host's gates.
fn replayable(
    record: &DeferredSandboxValidation,
    gates: &HostValidationGates,
) -> Result<String, OrbitError> {
    if record.names_gate(&gates.gates.deferrable()) {
        return Ok(record.command.trim().to_string());
    }
    Err(OrbitError::PolicyDenied(format!(
        "deferred sandbox validation names `{}`, which is not one of this host's validation \
         gates, so its deferred coverage cannot be replayed; the gates checked are {}",
        record.command.trim(),
        gates.describe_deferrable()
    )))
}
