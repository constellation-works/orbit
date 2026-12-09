//! The host-OS wait a task meets on this host, judged over the same crew
//! candidates as the draw. `task` reads it through
//! `TaskCrewPoolPort::host_os_wait_for_task`; the executor `host_os` limits it
//! takes are task-owned (`task/executor_host_os_limit.rs`).

use orbit_common::OrbitError;
use orbit_types::task::{ExecutorOsLimit, Task, TaskOsRequirement};
use std::collections::BTreeMap;

use super::candidate::unheld_task_crew_candidates;
use super::pool::{CapturedCrewPools, PoolHost};
use crate::OrbitRuntime;

/// The OS wait for an assigned task, or for the default its automatic
/// route actually reaches. Inspect the same candidates as the draw so a
/// supported purpose/complexity pool can still run under an unsupported
/// default. Non-OS resolution failures retain their existing handling.
pub(crate) fn task_host_os_wait(
    rt: &OrbitRuntime,
    task: &Task,
    pools: &CapturedCrewPools,
    limits: &BTreeMap<String, ExecutorOsLimit>,
) -> Option<String> {
    task_host_os_wait_with_admitted_crew(rt, task, pools, limits, None)
}

/// A frozen run selection replaces the automatic fallback, while the
/// task's stored crew and OS tags remain constraints on discovery.
pub(crate) fn task_host_os_wait_with_admitted_crew(
    rt: &OrbitRuntime,
    task: &Task,
    pools: &CapturedCrewPools,
    limits: &BTreeMap<String, ExecutorOsLimit>,
    admitted_crew: Option<&str>,
) -> Option<String> {
    match TaskOsRequirement::for_crew(&task.tags, task.crew.as_deref(), limits) {
        Ok(requirement) => {
            if let Some(wait) = requirement.unsatisfied_reason(crate::runtime::host_os(rt.base())) {
                return Some(wait);
            }
        }
        Err(reason) => return Some(reason),
    }
    if let Some(crew) = admitted_crew {
        return match TaskOsRequirement::for_crew(&task.tags, Some(crew), limits) {
            Ok(requirement) => requirement.unsatisfied_reason(crate::runtime::host_os(rt.base())),
            Err(reason) => Some(reason),
        };
    }
    if limits.is_empty() {
        return None;
    }
    // Candidate resolution's only policy refusal is the default executor
    // OS check. Disabled/missing crews use InvalidInput instead, and are
    // still diagnosed by the dispatch/allowlist gates that own them.
    match unheld_task_crew_candidates(rt, task, pools, PoolHost::Executing) {
        Err(OrbitError::PolicyDenied(wait)) => Some(wait),
        _ => None,
    }
}
