//! Plugin decision state refresh, open-request checks and holder matching.

use orbit_common::OrbitError;
use orbit_common::process::identity::process_is_alive;
use orbit_types::plugin::InstalledPlugin;
use orbit_types::task::{
    DecisionApplyState, DecisionBinding, DecisionGate, DecisionRequest, DecisionRequestState, Task,
    TaskHistoryEntry, decision_requests_from_history,
};

use crate::app::task;
use crate::app::task::SYSTEM_ACTOR_LABEL;
use crate::app::task::decision::act::mark_abandoned_act_rows;
use crate::runtime::Stored;

pub(crate) fn is_plugin_decision_holder(task: &Task, plugin: &str) -> bool {
    task.created_by.as_deref() == Some(SYSTEM_ACTOR_LABEL)
        && task.title == format!("Decisions raised by plugin {plugin}")
        && task.tags.contains(&format!("plugin-request:{plugin}"))
}

pub(in crate::app::task::decision) fn refresh_plugin_decision_states(
    rt: &Stored,
    requests: &mut [DecisionRequest],
) -> Result<(), OrbitError> {
    let mut installed_digests = std::collections::BTreeMap::new();
    for request in requests.iter_mut().filter(|request| {
        matches!(
            request.state,
            DecisionRequestState::Open | DecisionRequestState::Expired
        )
    }) {
        let DecisionBinding::PluginObject {
            plugin,
            manifest_digest,
            ..
        } = &request.binding
        else {
            continue;
        };
        let digest = match installed_digests.entry(plugin.clone()) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(installed_decision_plugin(rt, plugin)?.map(|row| row.manifest_digest))
            }
        };
        if digest
            .as_ref()
            .is_some_and(|digest| digest != manifest_digest)
        {
            request.state = DecisionRequestState::Superseded;
        }
    }
    // A pending apply whose process is gone never recorded an outcome
    // and never will; it cannot say whether its effect happened (§12.4).
    // Only a process holding the task store locally can have written the
    // apply, so only such a reader can probe the recorded PID. A claimed
    // worker or a replica reads another host's history, where the PID
    // means nothing; the recorded deadline still ends the apply there.
    if rt.task().held_by_owner() || rt.base().role().is_replica() {
        return Ok(());
    }
    let current = std::process::id();
    for apply in requests
        .iter_mut()
        .filter_map(|request| request.resolution.as_mut())
        .filter_map(|resolution| resolution.apply.as_mut())
        .filter(|apply| apply.state == DecisionApplyState::Pending)
    {
        if apply
            .writer_pid
            .is_some_and(|pid| pid != current && !process_is_alive(pid))
        {
            apply.state = DecisionApplyState::Unknown;
        }
    }
    let jobs = rt.stores().jobs();
    mark_abandoned_act_rows(requests, current, &|run_id| {
        // An unreadable run is not proof of loss.
        jobs.get_job_run_state(run_id)
            .is_ok_and(|state| state.is_none_or(|state| state.is_terminal()))
    });
    Ok(())
}

pub(crate) fn has_open_plugin_decision(rt: &Stored, task: &Task) -> Result<bool, OrbitError> {
    let history = task::get_task_history(rt, &task.id)?;
    Ok(!open_plugin_decisions_in(rt, task, &history)?.is_empty())
}

fn installed_decision_plugin(
    rt: &Stored,
    plugin: &str,
) -> Result<Option<InstalledPlugin>, OrbitError> {
    rt.stores().host_store().read()?.plugin().get(plugin)
}

fn open_plugin_decisions_in(
    rt: &Stored,
    task: &Task,
    history: &[TaskHistoryEntry],
) -> Result<Vec<DecisionRequest>, OrbitError> {
    let mut requests = decision_requests_from_history(task, history, None, chrono::Utc::now());
    refresh_plugin_decision_states(rt, &mut requests)?;
    requests.retain(|request| {
        request.gate == DecisionGate::PluginRequest && request.state == DecisionRequestState::Open
    });
    Ok(requests)
}

/// A question in its comparison form: case and spacing never make two
/// otherwise identical open questions distinct.
pub(super) fn question_key(question: &str) -> String {
    question
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}
