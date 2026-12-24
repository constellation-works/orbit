//! Backlog tasks whose done dependency has not reached the delivery base.
//!
//! A dependency reaches `done` before its pull request merges, or by an
//! operator's forced transition. Dispatching its dependent then only fails
//! `worktree_setup`, and the task stays in `backlog`, so the drain would
//! dispatch it again on every pass. The snapshot withholds it until the
//! dependency's commits reach the base, which is the engine's own question.

use orbit_common::{EnvSnapshot, OrbitError};
use orbit_engine::{
    BaseSyncMode, DependencyDeliveryEvidence, fetch_remote_base,
    undelivered_dependency_for_admission,
};
use orbit_types::task::{Task, TaskStatus};
use orbit_types::workflow::ShipMode;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use super::dependency_delivery_cache;
use super::{BacklogTaskExclusion, BacklogTaskExclusionReason};
use crate::app::task::EngineHostPort;

pub(super) struct DependencyDeliveryContext<'a> {
    pub(super) env: &'a EnvSnapshot,
    pub(super) repo_root: &'a Path,
    pub(super) base: &'a str,
    pub(super) statuses: &'a BTreeMap<String, TaskStatus>,
}

/// Withhold each task of `backlog` whose done dependency has commits only on
/// other refs than the base a `mode` delivery cuts from.
///
/// A remote-tracking base is stale until something fetches it, and a dependency
/// that landed since the last fetch would hold its dependents forever when no
/// other run fetches. With `refresh`, the first withheld task triggers one
/// fetch for the pass and the check is asked again; a pass that only observes
/// never touches the network. A failed fetch leaves the task withheld, as
/// `worktree_setup` would hold it too.
pub(super) fn withhold_undelivered_dependencies<R: EngineHostPort>(
    runtime: &R,
    context: DependencyDeliveryContext<'_>,
    mode: ShipMode,
    refresh: bool,
    backlog: &mut Vec<&Task>,
    excluded: &mut Vec<BacklogTaskExclusion>,
) {
    let DependencyDeliveryContext {
        env,
        repo_root,
        base,
        statuses,
    } = context;
    let host = runtime.engine_host();
    let sync_mode = match mode {
        ShipMode::Local => BaseSyncMode::Local,
        ShipMode::Pr => BaseSyncMode::Remote,
    };
    // The pass already resolved lifecycle completion in the registry,
    // including tasks that reached done before being archived. Only the
    // history question is left. Use the same task snapshot that was filtered
    // above instead of rehydrating every dependent and prerequisite.
    let dependencies = backlog
        .iter()
        .filter_map(|task| {
            let mut dependencies = task.dependencies();
            dependencies.retain(|id| {
                id != &task.id
                    && statuses
                        .get(id)
                        .is_some_and(|status| status.satisfies_dependency())
            });
            (!dependencies.is_empty()).then_some((task.id.as_str(), dependencies))
        })
        .collect::<BTreeMap<_, _>>();
    if dependencies.is_empty() {
        return;
    }
    let ids = dependencies.values().flatten().cloned().collect();
    let read = || dependency_delivery_cache::read(env, repo_root, base, sync_mode, &ids);
    let mut fetched = !refresh || sync_mode == BaseSyncMode::Local;
    let mut evidence = read();
    backlog.retain(|task| {
        let Some(dependencies) = dependencies.get(task.id.as_str()) else {
            return true;
        };
        let check =
            |evidence: &Result<Option<Arc<DependencyDeliveryEvidence>>, OrbitError>| match evidence
            {
                Ok(Some(evidence)) => Ok(evidence.hold_detail(&task.id, dependencies)),
                Ok(None) => Ok(None),
                Err(_) => {
                    // A failed batch must not hide findings for other tasks.
                    undelivered_dependency_for_admission(
                        &host, env, repo_root, &task.id, base, sync_mode,
                    )
                    .map(|undelivered| undelivered.map(|evidence| evidence.detail))
                }
            };
        let mut detail = match check(&evidence) {
            Ok(detail) => detail,
            Err(error) => {
                tracing::warn!(task_id = %task.id, "could not read dependency delivery: {error}");
                return true;
            }
        };
        if detail.is_some() && !fetched {
            fetched = true;
            if let Err(error) = fetch_remote_base(env, repo_root, base) {
                tracing::warn!(
                    base,
                    "could not refresh the base for dependency delivery: {error}"
                );
            } else {
                evidence = read();
                if let Ok(rechecked) = check(&evidence) {
                    detail = rechecked;
                }
            }
        }
        let Some(detail) = detail else {
            return true;
        };
        excluded.push(BacklogTaskExclusion {
            id: task.id.clone(),
            reason: BacklogTaskExclusionReason::DependencyNotDelivered,
            conflicts: Vec::new(),
            crew: None,
            detail: Some(detail),
        });
        false
    });
}
