//! Plugin-raised decision requests, their holders and their lifecycle events.

use orbit_common::fs::io::with_exclusive_file_lock;
use orbit_common::process::identity::process_is_alive;
use orbit_common::{DecisionRefusalCode as Refusal, OrbitError};
use orbit_tools::plugin::{
    CallbackResolution, PluginCallbackIdentity, resolve_plugin_callback_session,
};
use orbit_types::plugin::{InstalledPlugin, namespace_collides_with_tool};
use orbit_types::task::{
    DECISION_SUPERSEDED_EVENT, DECISION_WITHDRAWN_EVENT, DecisionApplyState, DecisionBinding,
    DecisionGate, DecisionRequest, DecisionRequestState, PluginApply, Task, TaskHistoryEntry,
    TaskStatus, decision_requests_from_history,
};
use serde_json::{Value, json};

use super::agent::MAX_QUESTION_CHARS;
use crate::app::task;
use crate::app::task::ApplyToolAllowlist;
use crate::app::task::decision::plugin_raise::{
    MAX_INPUT_BYTES, Raise, RequestInput, check_caps, check_opaque, holder_title,
    is_plugin_decision_holder, matching_request, raised_json, refuse, validated_answers,
};
use crate::app::task::decision::query::get_task_decision_requests;
use crate::app::task::{TaskAddParams, TaskRecordUpdateParams, TaskRecords};
use crate::runtime::Run;
use crate::runtime::Stored;

pub(crate) fn raise_plugin_decision(
    rt: &Run,
    input: &Value,
    workspace_plugin_enabled: impl FnOnce(&str) -> Result<bool, OrbitError>,
) -> Result<Value, OrbitError> {
    let CallbackResolution::Identified(identity) =
        resolve_plugin_callback_session(rt.base().env(), &rt.base().global_root())?
    else {
        return Err(refuse(
            Refusal::CallerNotAllowed,
            "raising a plugin decision requires an authenticated plugin callback",
        ));
    };
    let plugin = identity.provenance.name.as_str();
    let input: RequestInput = serde_json::from_value(input.clone()).map_err(|error| {
        OrbitError::InvalidInput(format!("invalid plugin decision request: {error}"))
    })?;
    let raise = if input.withdraw {
        if input.apply.is_some()
            || input.summary.is_some()
            || input.answers.is_some()
            || input.recommended.is_some()
        {
            return Err(OrbitError::InvalidInput(
                "withdraw takes only subject and an optional task_id".into(),
            ));
        }
        enabled_callback_plugin(rt.stored(), &identity)?;
        None
    } else {
        Some(validate_plugin_raise(rt.stored(), &input, &identity)?)
    };
    check_opaque("subject", &input.subject)?;

    rt.stored()
        .ensure_coordination_task_write_permitted()
        .map_err(|error| refuse(Refusal::HostNotOwner, error.to_string()))?;
    let workspace_id = rt.base().workspace_id()?;
    if identity.workspace_id.as_deref() != Some(workspace_id.as_str()) {
        return Err(refuse(
            Refusal::CallerNotAllowed,
            "the plugin callback belongs to another workspace",
        ));
    }
    if !rt.host().plugin_load().is_active(plugin) || !workspace_plugin_enabled(plugin)? {
        return Err(refuse(
            Refusal::PluginUnavailable,
            "the plugin is not enabled in this workspace",
        ));
    }

    let lock = rt.base().paths().orbit_dir.join("plugin-decision-raise");
    with_exclusive_file_lock(&lock, "plugin decision raise", || {
        let task = match input.task_id.as_deref() {
            Some(id) => Some(task::get_task(rt.stored(), id)?),
            None => plugin_decision_holder(rt.stored(), plugin)?,
        };
        let actor = format!("plugin:{plugin}");
        match raise {
            Some(raise) => record_plugin_raise(rt, task, raise, &workspace_id, &actor),
            None => withdraw_plugin_decision(rt.stored(), task, plugin, &input.subject, &actor),
        }
    })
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
    crate::app::task::decision::act::mark_abandoned_act_rows(requests, current, &|run_id| {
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

fn record_plugin_raise(
    rt: &Run,
    task: Option<Task>,
    raise: Raise,
    workspace_id: &str,
    actor: &str,
) -> Result<Value, OrbitError> {
    if task.as_ref().is_some_and(|task| task.status.is_terminal()) {
        return Err(refuse(Refusal::RequestSuperseded, "the task is closed"));
    }
    // All raises on this workspace share the lock. Other task writes
    // can close existing requests while we scan; re-read this task
    // under its write lock before deciding deduplication or replacing.
    let open = crate::app::task::decision::listing::list_decision_requests(
        rt,
        Some(DecisionGate::PluginRequest),
        None,
        false,
    )?;
    let task = match task {
        Some(task) => task,
        None => {
            check_caps(&open, &raise.apply.plugin, None)?;
            create_plugin_decision_holder(rt, &raise.apply.plugin)?
        }
    };
    task::with_task_write_locked(rt.stored(), &task.id, || {
        let current = current_plugin_decisions(rt.stored(), &task.id)?;
        let existing = matching_request(&current, &raise.apply.plugin, &raise.apply.subject);
        if let Some(request) = existing
            && let DecisionBinding::PluginObject { revision, .. } = &request.binding
            && *revision == raise.apply.revision
        {
            return Ok(raised_json(request, true));
        }
        check_caps(
            &open,
            &raise.apply.plugin,
            existing.map(|request| request.id.as_str()),
        )?;

        let binding = DecisionBinding::PluginObject {
            plugin: raise.apply.plugin.clone(),
            subject: raise.apply.subject.clone(),
            revision: raise.apply.revision.clone(),
            manifest_digest: raise.apply.manifest_digest.clone(),
        };
        let request = DecisionRequest::new(
            task.id.clone(),
            DecisionGate::PluginRequest,
            raise.answers,
            binding,
            actor.to_owned(),
            chrono::Utc::now(),
        )
        .with_summary(raise.summary, raise.recommended)
        .with_category(workspace_id)
        .with_plugin_apply(raise.apply);
        let approvals = get_task_decision_requests(rt, &task.id)?;
        let mut append_history = approvals
            .iter()
            .filter(|approval| {
                approval.state == DecisionRequestState::Open
                    && matches!(
                        approval.gate,
                        DecisionGate::ProposedApproval | DecisionGate::ReviewApproval
                    )
            })
            .map(|approval| {
                TaskHistoryEntry::new(request.raised_at, actor, DECISION_SUPERSEDED_EVENT)
                    .with_note(Some(approval.id.clone()))
            })
            .collect::<Vec<_>>();
        append_history.push(request.history_entry(actor));
        rt.stored().stores().task_records().update(
            &task.id,
            TaskRecordUpdateParams {
                actor: actor.to_owned(),
                append_history,
                ..Default::default()
            },
        )?;
        Ok(raised_json(&request, false))
    })
}

fn withdraw_plugin_decision(
    rt: &Stored,
    task: Option<Task>,
    plugin: &str,
    subject: &str,
    actor: &str,
) -> Result<Value, OrbitError> {
    let Some(task) = task else {
        return Ok(json!({"withdrawn": false}));
    };
    task::with_task_write_locked(rt, &task.id, || {
        let current = current_plugin_decisions(rt, &task.id)?;
        let Some(request) = matching_request(&current, plugin, subject) else {
            return Ok(json!({"withdrawn": false, "task_id": task.id}));
        };
        write_plugin_decision_event(
            rt,
            &task.id,
            actor,
            TaskHistoryEntry::new(chrono::Utc::now(), actor, DECISION_WITHDRAWN_EVENT)
                .with_note(Some(request.id.clone())),
        )?;
        Ok(json!({"withdrawn": true, "task_id": task.id, "id": request.id}))
    })
}

fn validate_plugin_raise(
    rt: &Stored,
    input: &RequestInput,
    identity: &PluginCallbackIdentity,
) -> Result<Raise, OrbitError> {
    let apply = input.apply.as_ref().ok_or_else(|| {
        OrbitError::InvalidInput("apply is required when raising a plugin decision".into())
    })?;
    let manifest_digest = validate_plugin_apply_tool(rt, &apply.tool, identity)?;
    let answers = validated_answers(
        input.answers.as_deref().unwrap_or_default(),
        input.recommended.as_deref(),
    )?;
    let summary = input
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|summary| !summary.is_empty() && summary.chars().count() <= MAX_QUESTION_CHARS)
        .ok_or_else(|| OrbitError::InvalidInput("summary must be 1–600 characters".into()))?;
    if !apply.input.is_object()
        || apply.input.get("decision").is_some()
        || apply.input.to_string().len() > MAX_INPUT_BYTES
    {
        return Err(OrbitError::InvalidInput(
            concat!(
                "apply.input must be a JSON object of at most 8 KiB ",
                "without a top-level decision key"
            )
            .into(),
        ));
    }
    check_opaque("apply.revision", &apply.revision)?;
    Ok(Raise {
        summary: summary.to_owned(),
        recommended: input.recommended.clone(),
        answers,
        apply: PluginApply {
            plugin: identity.provenance.name.clone(),
            subject: input.subject.clone(),
            tool: apply.tool.clone(),
            manifest_digest,
            input: apply.input.clone(),
            revision: apply.revision.clone(),
            requested_by: identity.requested_by.clone(),
        },
    })
}

fn validate_plugin_apply_tool(
    rt: &Stored,
    tool_name: &str,
    identity: &PluginCallbackIdentity,
) -> Result<String, OrbitError> {
    let plugin = &identity.provenance.name;
    if !namespace_collides_with_tool(plugin, false, tool_name)
        && !namespace_collides_with_tool(plugin, true, tool_name)
    {
        return Err(refuse(
            Refusal::CallerNotAllowed,
            "the apply tool belongs to another plugin",
        ));
    }
    let installed = enabled_callback_plugin(rt, identity)?;
    if !namespace_collides_with_tool(plugin, installed.first_party, tool_name) {
        return Err(refuse(
            Refusal::CallerNotAllowed,
            "the apply tool belongs to another plugin",
        ));
    }
    let allowlist = ApplyToolAllowlist::new(&rt.base().global_root(), rt.stores().host_store());
    allowlist.verify_installed(&installed, tool_name)?;
    // Operator consent (§12.5): only an allowlisted tool, allowed under
    // this manifest digest, may be raised for.
    allowlist.require_allowed(tool_name, &installed.manifest_digest)?;
    Ok(installed.manifest_digest)
}

fn enabled_callback_plugin(
    rt: &Stored,
    identity: &PluginCallbackIdentity,
) -> Result<InstalledPlugin, OrbitError> {
    let caller = &identity.provenance;
    installed_decision_plugin(rt, &caller.name)?
        .filter(|plugin| plugin.enabled && plugin.manifest_digest == caller.manifest_digest)
        .ok_or_else(|| {
            refuse(
                Refusal::PluginUnavailable,
                "the callback's plugin is disabled or its installed manifest has changed",
            )
        })
}

fn installed_decision_plugin(
    rt: &Stored,
    plugin: &str,
) -> Result<Option<InstalledPlugin>, OrbitError> {
    rt.stores().host_store().read()?.plugin().get(plugin)
}

fn current_plugin_decisions(rt: &Stored, id: &str) -> Result<Vec<DecisionRequest>, OrbitError> {
    let task = task::get_task(rt, id)?;
    if task.status.is_terminal() {
        return Err(refuse(Refusal::RequestSuperseded, "the task is closed"));
    }
    open_plugin_decisions_in(rt, &task, &task::get_task_history(rt, id)?)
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

fn plugin_decision_holder(rt: &Stored, plugin: &str) -> Result<Option<Task>, OrbitError> {
    Ok(task::list_task_metadata(rt)?
        .into_iter()
        .find(|task| !task.status.is_terminal() && is_plugin_decision_holder(task, plugin)))
}

fn create_plugin_decision_holder(rt: &Run, plugin: &str) -> Result<Task, OrbitError> {
    crate::app::task::add_task(
        rt,
        TaskAddParams {
            title: holder_title(plugin),
            description: format!("Holds human decision requests raised by plugin {plugin}."),
            tags: vec![format!("plugin-request:{plugin}")],
            status: Some(TaskStatus::Someday),
            system_created: true,
            ..TaskAddParams::default()
        },
    )
}

fn write_plugin_decision_event(
    rt: &Stored,
    task_id: &str,
    actor: &str,
    entry: TaskHistoryEntry,
) -> Result<(), OrbitError> {
    rt.stores().task_records().update(
        task_id,
        TaskRecordUpdateParams {
            actor: actor.to_owned(),
            append_history: vec![entry],
            ..Default::default()
        },
    )?;
    Ok(())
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
