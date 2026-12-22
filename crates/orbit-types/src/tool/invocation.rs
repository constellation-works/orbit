//! Attempt binding supplied by a managed runtime, independently of tool arguments.

use serde::{Deserialize, Serialize};

use super::WorkerBindingError;
use crate::task::ExecutionLocation;

/// Owner task tools an agent in a claimed leaf is never granted
/// (distributed-drain design §3, "Claimed-mode implementation").
///
/// A claimed leaf's task belongs to another machine. Its injected envelope is
/// the task and the claim is the authority; `orbit.task.show` may re-read that
/// task through the claim-scoped owner broker. The agent returns its execution
/// summary in its output for `claim_handoff` to carry instead of writing owner
/// task state. Denying task updates makes that the only write path, rather
/// than relying on the prompt alone.
pub const CLAIMED_MODE_DENIED_TOOLS: &[&str] = &["orbit.task.update"];

/// The tools an agent activity's handoff contract works through: reading its
/// task, recording its execution summary and attaching its artifacts. An
/// experiment arm may add tools or remove optional ones, never these.
pub const AGENT_CONTRACT_TOOLS: &[&str] = &[
    "orbit.task.show",
    "orbit.task.update",
    "orbit.task.artifact:put",
];

/// The coordination tools a claimed worker on another machine than its owner
/// reaches that owner with through its run's coordinator, the step runner's
/// broker [ORB-14260]. The agent sandbox masks the SSH credentials the owner
/// route needs, so these calls cross the broker instead, each scoped by the
/// broker's own records to the claimed task or its workspace for search/list.
/// The list is closed; any other coordination tool from such a worker's sandbox
/// is refused. Entries are operation names: a family tool is an owner tool
/// for exactly the actions whose operations are listed.
pub const CLAIMED_OWNER_TOOLS: [&str; 10] = [
    "orbit.task.show",
    "orbit.search",
    "orbit.task.list",
    "orbit.task.add",
    "orbit.friction.add",
    "orbit.task.artifact.get",
    "orbit.task.artifact.put",
    "orbit.notice.post",
    "orbit.notice.show",
    "orbit.notice.close",
];

/// Transportable attempt identity. Receiving adapters must accept this only from
/// their runtime/session channel, never deserialize it from tool arguments or
/// infer it from editable job inputs. SSH establishes access; the owner still
/// validates this binding in the claim transaction on every mutation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerInvocation {
    pub owner_machine_id: String,
    pub owner_workspace_id: String,
    pub owner_destination: String,
    pub task_id: String,
    pub claim_id: String,
    pub execution: ExecutionLocation,
    /// The original leaf run, unchanged for detached children and step retries.
    pub bound_run_id: String,
}

impl WorkerInvocation {
    pub fn validate(&self) -> Result<(), WorkerBindingError> {
        if [
            &self.owner_machine_id,
            &self.owner_workspace_id,
            &self.owner_destination,
            &self.task_id,
            &self.claim_id,
            &self.execution.machine_id,
            &self.bound_run_id,
        ]
        .iter()
        .any(|value| value.trim().is_empty() || value.trim() != value.as_str())
        {
            return Err(WorkerBindingError::IncompleteBinding);
        }
        Ok(())
    }

    /// Explicit arguments may confirm a binding, but cannot replace it.
    pub fn validate_arguments(
        &self,
        arguments: &serde_json::Value,
    ) -> Result<(), WorkerBindingError> {
        self.validate()?;
        for (key, expected) in [
            ("task_id", &self.task_id),
            ("during_task", &self.task_id),
            ("claim_id", &self.claim_id),
            ("bound_run_id", &self.bound_run_id),
        ] {
            if let Some(value) = arguments.get(key)
                && value.as_str() != Some(expected.as_str())
            {
                return Err(WorkerBindingError::ArgumentConflict { key });
            }
        }
        Ok(())
    }

    /// A claimed worker files only follow-up work spawned from its claimed
    /// task [ORB-14260]: a new task's `relations` must name the claimed task
    /// as `spawned_from`, so the worker cannot attach work to, or make work
    /// depend on, any other task. A worker whose claimed task files review
    /// findings (`findings`) may also name each culprit task as
    /// `regression_from` [ORB-14792]; only the holder of the claimed task can
    /// decide that, and must check the targets. Returns those targets.
    pub fn validate_spawned_relations(
        &self,
        arguments: &serde_json::Value,
        findings: bool,
    ) -> Result<Vec<String>, WorkerBindingError> {
        let relations = arguments
            .get("relations")
            .and_then(serde_json::Value::as_array)
            .filter(|relations| !relations.is_empty())
            .ok_or(WorkerBindingError::NotSpawnedFromClaim)?;
        let mut spawned = false;
        let mut culprits = Vec::new();
        for relation in relations {
            let target = relation.get("target").and_then(serde_json::Value::as_str);
            match relation.get("type").and_then(serde_json::Value::as_str) {
                Some("spawned_from") if target == Some(self.task_id.as_str()) => spawned = true,
                Some("regression_from") if findings && target.is_some() => {
                    culprits.extend(target.map(str::to_owned));
                }
                _ if findings => return Err(WorkerBindingError::ForeignFindingRelation),
                _ => return Err(WorkerBindingError::ForeignRelation),
            }
        }
        if !spawned {
            return Err(WorkerBindingError::NotSpawnedFromClaim);
        }
        Ok(culprits)
    }
}

/// Whether `key` is a well-formed call key: 16 to 64 ASCII letters,
/// digits, `-` or `_`. A run's broker and a claimed worker's owner accept
/// only such a key.
#[must_use]
pub fn is_call_key(key: &str) -> bool {
    (16..=64).contains(&key.len())
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// Whether `tool` reaches only [`CLAIMED_OWNER_TOOLS`]: an operation or a
/// `family:action` policy name on the list, or a family whose every action
/// is.
#[must_use]
pub fn is_claimed_owner_tool(tool: &str) -> bool {
    super::tool_policy_operations(tool)
        .iter()
        .all(|operation| CLAIMED_OWNER_TOOLS.contains(operation))
}

/// Whether a claimed leaf on another machine than its owner can reach
/// `tool`. A local tool (`proc.spawn`, `github.*`, a plugin tool) runs in
/// the leaf or through its run's broker, so a leaf reaches it. An Orbit
/// workspace tool is served from the owner's state, so a remote leaf
/// reaches it only when it crosses the coordinator, which is exactly
/// [`CLAIMED_OWNER_TOOLS`] — the same list the leaf-side refusal in the
/// claimed-owner bridge and the sandboxed owner route is built from, so
/// admission and that refusal cannot drift.
#[must_use]
pub fn is_claimed_leaf_reachable_tool(tool: &str) -> bool {
    !tool.starts_with("orbit.") || is_claimed_owner_tool(tool)
}
