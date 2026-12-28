//! Pilot prerequisites resolved only within the assessed workspace.

use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskStatus, is_valid_orb_task_id, validate_task_dependencies_with};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

use crate::app::task::pilot::get_task_pilot_comments;
use crate::runtime::Stored;

/// The part of the dependency graph the pilot's cycle check reads: every task
/// reachable from the assessed task's dependencies and named local blockers.
///
/// Pilot persistence locks these tasks in one sorted order before it validates,
/// so two applications whose graphs overlap queue on their first common task
/// instead of each holding a task the other's walk needs.
pub(crate) struct PilotDependencyGraph {
    tasks: BTreeMap<String, Task>,
    /// Reached IDs that named no task in this workspace when walked.
    absent: BTreeSet<String>,
}

impl PilotDependencyGraph {
    /// The existing tasks to lock.
    pub(crate) fn task_ids(&self) -> impl Iterator<Item = &String> {
        self.tasks.keys()
    }

    /// Whether a prerequisite was done in this graph snapshot. At publication
    /// the caller holds every existing task in the snapshot locked.
    pub(crate) fn is_done(&self, id: &str) -> bool {
        self.tasks
            .get(id)
            .is_some_and(|task| task.status == TaskStatus::Done)
    }

    /// Direct edges and existing reachable dependencies, excluding unrelated named findings.
    pub(crate) fn dependencies(&self, task: &Task) -> Vec<String> {
        let mut pending = task.dependencies();
        let mut reached = BTreeSet::new();
        while let Some(id) = pending.pop() {
            if id == task.id || reached.contains(&id) {
                continue;
            }
            if let Some(target) = self.tasks.get(&id) {
                reached.insert(id);
                pending.extend(target.dependencies());
            }
        }
        reached.extend(task.dependencies());
        reached.into_iter().collect()
    }

    /// Existing dependencies remain intact; only unfinished local tasks add
    /// edges, and the resulting graph must pass the ordinary cycle check.
    /// Reads nothing beyond this snapshot.
    pub(crate) fn blocker_dependencies(
        &self,
        task: &Task,
        named: &BTreeSet<String>,
    ) -> Result<Vec<String>, OrbitError> {
        let mut dependencies = task.dependencies();
        let mut additions = Vec::new();
        for id in named {
            let Some(target) = self.tasks.get(id) else {
                continue;
            };
            if matches!(
                target.status,
                TaskStatus::Proposed
                    | TaskStatus::Backlog
                    | TaskStatus::InProgress
                    | TaskStatus::Blocked
                    | TaskStatus::Review
            ) && !dependencies.contains(id)
            {
                dependencies.push(id.clone());
                additions.push(id.clone());
            }
        }
        if !additions.is_empty() {
            validate_task_dependencies_with(Some(&task.id), &dependencies, |id| {
                Ok::<_, OrbitError>(self.tasks.get(id).map(Task::dependencies))
            })?;
        }
        Ok(additions)
    }
}

/// Discover the graph by reading every reached task. Hold no task lock.
pub(crate) fn discover_pilot_dependency_graph(
    rt: &Stored,
    task: &Task,
    named: &BTreeSet<String>,
) -> Result<PilotDependencyGraph, OrbitError> {
    let graph =
        walk_pilot_dependency_graph(task, named, None, |id| rt.stores().tasks().get_task(id))?;
    graph.ok_or_else(|| OrbitError::Execution("pilot graph discovery stopped".to_string()))
}

/// Direct dependency edges and every existing local dependency reachable
/// from them.
pub(crate) fn pilot_dependency_closure(
    rt: &Stored,
    task: &Task,
) -> Result<Vec<String>, OrbitError> {
    Ok(discover_pilot_dependency_graph(rt, task, &BTreeSet::new())?.dependencies(task))
}

/// The same local dependency closure for an advisory read. No traversal
/// step may enter the task commit boundary or settle a pending commit.
pub(super) fn observe_pilot_dependency_closure(
    rt: &Stored,
    task: &Task,
) -> Result<Vec<String>, OrbitError> {
    let graph = walk_pilot_dependency_graph(task, &BTreeSet::new(), None, |id| {
        rt.stores().tasks().observe_task(id)
    })?;
    graph
        .map(|graph| graph.dependencies(task))
        .ok_or_else(|| OrbitError::Execution("pilot graph discovery stopped".to_string()))
}

/// Read the graph again while holding the locks of `locked`, reading only
/// its tasks. Reaching an ID outside it returns `None`: reading that task
/// now would take its lock out of order, so the caller releases its locks
/// and discovers again.
pub(crate) fn reread_pilot_dependency_graph(
    rt: &Stored,
    task: &Task,
    named: &BTreeSet<String>,
    locked: &PilotDependencyGraph,
) -> Result<Option<PilotDependencyGraph>, OrbitError> {
    walk_pilot_dependency_graph(task, named, Some(locked), |id| {
        rt.stores().tasks().get_task(id)
    })
}

/// [`task_pilot_blocker_warnings`] as every approval returns them.
pub(crate) fn approval_blocker_warnings(rt: &Stored, id: &str) -> Result<Vec<String>, OrbitError> {
    Ok(task_pilot_blocker_warnings(rt, id)?
        .into_iter()
        .map(|text| format!("Task-pilot blocker: {text}"))
        .collect())
}

/// Blocker prose in the latest applied pilot receipt, for operator
/// approval output. A newer assessment replaces these warnings, including
/// a clean assessment; ordinary comments do not supersede the receipt.
pub fn task_pilot_blocker_warnings(rt: &Stored, id: &str) -> Result<Vec<String>, OrbitError> {
    let comments = get_task_pilot_comments(rt, id)?;
    for (_, receipt) in super::pilot_receipts(&comments) {
        // A malformed id is not an applied receipt. An unreadable body is
        // skipped so an older readable receipt can still supply warnings.
        if !orbit_types::identity::is_sha256_hex(receipt.operation_id) {
            continue;
        }
        let Ok(audit) = serde_json::from_str::<Value>(receipt.body) else {
            continue;
        };
        let Some(assessment) = audit.get("assessment").filter(|value| value.is_object()) else {
            continue;
        };
        return Ok(assessment["blocked_by"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .map(str::to_string)
            .collect());
    }
    Ok(Vec::new())
}

fn walk_pilot_dependency_graph(
    task: &Task,
    named: &BTreeSet<String>,
    locked: Option<&PilotDependencyGraph>,
    read: impl Fn(&str) -> Result<Option<Task>, OrbitError>,
) -> Result<Option<PilotDependencyGraph>, OrbitError> {
    let mut graph = PilotDependencyGraph {
        tasks: BTreeMap::new(),
        absent: BTreeSet::new(),
    };
    let mut pending = task.dependencies();
    pending.extend(named.iter().cloned());
    while let Some(id) = pending.pop() {
        if !is_valid_orb_task_id(&id) || graph.tasks.contains_key(&id) || graph.absent.contains(&id)
        {
            continue;
        }
        if let Some(locked) = locked {
            if locked.absent.contains(&id) {
                graph.absent.insert(id);
                continue;
            }
            if !locked.tasks.contains_key(&id) {
                return Ok(None);
            }
        }
        match read(&id)? {
            Some(found) => {
                pending.extend(found.dependencies());
                graph.tasks.insert(id, found);
            }
            None => {
                graph.absent.insert(id);
            }
        }
    }
    Ok(Some(graph))
}

fn task_id_character(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '-' | '_')
}

/// Drop self-only prerequisites and remove whole self-ID tokens from mixed
/// findings, keeping the other prerequisite IDs and their evidence. Malformed
/// findings remain for the pilot contract validator to reject.
pub(crate) fn normalize_pilot_self_blockers(assessment: &mut Value, task_id: &str) -> bool {
    let Some(findings) = assessment
        .get_mut("blocked_by")
        .and_then(Value::as_array_mut)
    else {
        return false;
    };
    let mut dropped = false;
    findings.retain_mut(|finding| {
        let Some(text) = finding.as_str() else {
            return true;
        };
        let ids = text.split(|character| !task_id_character(character));
        if !ids.clone().any(|id| id == task_id) {
            return true;
        }
        dropped = true;
        if !ids
            .clone()
            .any(|id| id != task_id && is_valid_orb_task_id(id))
        {
            return false;
        }
        let mut retained = String::new();
        for part in text.split_inclusive(|character| !task_id_character(character)) {
            let token = part.trim_end_matches(|character| !task_id_character(character));
            if token == task_id {
                retained.push_str(&part[token.len()..]);
            } else {
                retained.push_str(part);
            }
        }
        *finding = Value::String(retained);
        true
    });
    dropped
}

/// Collect whole task IDs from prerequisite prose, including multiple IDs
/// in one finding. A name alone never establishes workspace ownership.
pub(crate) fn pilot_blocker_task_ids(assessment: &Value) -> BTreeSet<String> {
    assessment["blocked_by"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .flat_map(|text| text.split(|character| !task_id_character(character)))
        .filter(|id| is_valid_orb_task_id(id))
        .map(str::to_string)
        .collect()
}
