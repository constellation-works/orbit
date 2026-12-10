//! Agent-raised decision requests: a bounded multiple-choice question on a
//! human-crew task.
//!
//! An agent that needs a person to choose raises the question here instead of
//! filing a free-text human task. The request lives in the task's history like
//! every other decision request: no store, no table. Answering is the
//! operator's (`answer_decision_request_as_human`), which records the option,
//! completes the task and so unblocks its `blocked_by` dependents.
//!
//! Raising is bounded: an open agent-raised request is counted per workspace
//! and per filer, the same open question on a task is deduplicated to the
//! request that already holds it, and a task holds one open request.

/// A deterministic interleaving at the raise path: a hook runs at the
/// raise lock boundary, so a test can synchronize concurrent raises.
#[cfg(feature = "test-support")]
pub(crate) mod raise_checkpoint {
    use std::cell::RefCell;

    thread_local! {
        static HOOK: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
    }

    /// Take the hook before running it, so a hook that raises again does
    /// not run itself a second time.
    pub(super) fn notify() {
        let hook = HOOK.with(|slot| slot.borrow_mut().take());
        if let Some(hook) = hook {
            hook();
        }
    }

    /// Run `operation` with `hook` called once, on this thread, at the
    /// decision raise lock boundary.
    pub fn with_decision_raise_checkpoint<T>(
        hook: impl FnOnce() + 'static,
        operation: impl FnOnce() -> T,
    ) -> T {
        struct Clear;
        impl Drop for Clear {
            fn drop(&mut self) {
                HOOK.with(|slot| *slot.borrow_mut() = None);
            }
        }
        HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        let _clear = Clear;
        operation()
    }
}

use orbit_common::fs::io::with_exclusive_file_lock;
use orbit_common::process::identity::process_is_alive;
use orbit_common::{DecisionRefusalCode as Refusal, OrbitError};
use orbit_tools::plugin::{
    CallbackResolution, PluginCallbackIdentity, resolve_plugin_callback_session,
};
use orbit_types::plugin::{InstalledPlugin, namespace_collides_with_tool};
use orbit_types::task::{
    AgentDecisionOptionInput, DECISION_SUPERSEDED_EVENT, DECISION_WITHDRAWN_EVENT,
    DecisionApplyState, DecisionBinding, DecisionGate, DecisionRequest, DecisionRequestState,
    PluginApply, Task, TaskComplexity, TaskHistoryEntry, TaskOrigin, TaskPriority, TaskRelation,
    TaskRelationType, TaskStatus, TaskType, agent_decision_answers,
    agent_decision_options_in_answer_order, decision_requests_from_history,
    normalize_agent_decision_topic,
};
use serde_json::{Value, json};

use super::plugin_raise::{
    MAX_INPUT_BYTES, Raise, RequestInput, check_caps, check_opaque, holder_title,
    is_plugin_decision_holder, matching_request, raised_json, refuse, validated_answers,
};
use super::precedent::auto_answer_from_precedent;
use super::query::get_task_decision_requests;
use crate::OrbitRuntime;
use crate::app::task;
use crate::app::task::ApplyToolAllowlist;
use crate::app::task::{TaskAddParams, TaskRecordUpdateParams, TaskRecords};
use crate::runtime::Stored;
use crate::runtime::engine::ConfiguredCrewRegistryProjection;

/// Most open agent-raised decision requests one workspace holds.
const MAX_OPEN_AGENT_DECISIONS_PER_WORKSPACE: usize = 20;

/// Most open agent-raised decision requests one filer holds.
const MAX_OPEN_AGENT_DECISIONS_PER_FILER: usize = 5;

/// Longest question, in characters.
pub(super) const MAX_QUESTION_CHARS: usize = 600;

/// The `raised_by` mechanism name an agent-raised request carries.
const AGENT_REQUEST_MECHANISM: &str = "agent_request";

/// One agent's request to raise a decision on a human-crew task.
#[derive(Debug, Clone)]
pub struct AgentDecisionRaise {
    /// The human-crew task the decision is for.
    pub task_id: String,
    /// The decision needed, in one or two plain-language sentences.
    pub question: String,
    /// Two to four options, exactly one recommended.
    pub options: Vec<AgentDecisionOptionInput>,
    /// Optional structured topic or corpus rule id.
    pub topic: Option<String>,
    /// Writer label of the raising agent; the per-filer cap counts by it.
    pub filer: String,
}

/// The request an agent's raise resolved to.
#[derive(Debug, Clone)]
pub struct AgentDecisionRaised {
    /// The open request, newly raised or the one already holding the question.
    pub request: DecisionRequest,
    /// Whether the request already existed, so nothing was written.
    pub deduplicated: bool,
}

/// The human crew in `registry` a system-raised decision is assigned to: the
/// operator's own, or else the first by name. `None` when no human crew is
/// configured, so no task can hold the request.
pub(crate) fn decision_human_crew(registry: ConfiguredCrewRegistryProjection) -> Option<String> {
    registry.viewer_human_crew.or_else(|| {
        registry
            .human_crews
            .iter()
            .map(|crew| crew.name.clone())
            .min()
    })
}

/// The task that holds a system-raised decision for `crew`: a high-priority
/// automation chore in backlog, tagged `tag` and related to each of `related`.
pub(crate) fn decision_holder_params(
    title: String,
    description: String,
    tag: &str,
    related: &[&str],
    crew: &str,
) -> TaskAddParams {
    TaskAddParams {
        title,
        description,
        relations: related
            .iter()
            .map(|target| TaskRelation {
                relation_type: TaskRelationType::RelatedTo,
                target: (*target).to_string(),
                regression: None,
            })
            .collect(),
        tags: vec![tag.to_string()],
        priority: TaskPriority::High,
        complexity: TaskComplexity::Low,
        task_type: Some(TaskType::Chore),
        status: Some(TaskStatus::Backlog),
        system_created: true,
        crew: Some(crew.to_string()),
        origin: Some(TaskOrigin::Automation),
        ..TaskAddParams::default()
    }
}

/// Whether an agent raised `request` through the decision raise: a plain
/// question or one whose options carry acts. Both count toward the raise caps
/// and the one open request a task holds.
fn is_agent_raised(request: &DecisionRequest) -> bool {
    matches!(
        request.gate,
        DecisionGate::AgentRequest | DecisionGate::ActRequest
    )
}

pub(crate) fn normalize_decision_question(question: &str) -> Result<&str, OrbitError> {
    let question = question.trim();
    if question.is_empty() {
        return Err(OrbitError::InvalidInput(
            "`question` must not be empty".into(),
        ));
    }
    if question.chars().count() > MAX_QUESTION_CHARS {
        return Err(OrbitError::InvalidInput(format!(
            "`question` must be at most {MAX_QUESTION_CHARS} characters: name the decision, not its whole history"
        )));
    }
    Ok(question)
}

/// Raise an agent's multiple-choice decision request on a human-crew
/// task, or return the open request that already holds the same question.
///
/// Refuses, before anything is written, a task that is not assigned to a
/// human crew or is already closed, a task that already holds a different
/// open request, malformed options, and a raise past the per-workspace or
/// per-filer cap of open agent-raised requests.
pub fn raise_agent_decision_request(
    rt: &OrbitRuntime,
    params: AgentDecisionRaise,
) -> Result<AgentDecisionRaised, OrbitError> {
    rt.ensure_coordination_task_write_permitted()?;
    let invalid = |error: &dyn std::fmt::Display| OrbitError::InvalidInput(error.to_string());
    let question = normalize_decision_question(&params.question)?.to_string();
    let (mut answers, recommended) =
        agent_decision_answers(&params.options).map_err(|e| invalid(&e))?;
    // Each option's acts are checked and bound before anything is locked or
    // written: an act that cannot run as written refuses the raise.
    let bound = super::act::bind_option_acts(
        rt.host(),
        &crate::app::port::TaskJob(rt),
        &agent_decision_options_in_answer_order(&params.options),
    )?;
    for (answer, acts) in answers.iter_mut().zip(bound) {
        answer.acts = acts;
    }
    // Core sets the gate from the options: one act makes an act request.
    let gate = if answers.iter().any(|answer| !answer.acts.is_empty()) {
        DecisionGate::ActRequest
    } else {
        DecisionGate::AgentRequest
    };
    let asked_acts = super::act::act_digests(&answers);
    let topic = params
        .topic
        .as_deref()
        .map(normalize_agent_decision_topic)
        .transpose()
        .map_err(|e| invalid(&e))?;
    let filer = params.filer.trim().to_string();
    if filer.is_empty() {
        return Err(OrbitError::InvalidInput(
            "a decision request needs an identified filer: pass `model` with your agent family"
                .into(),
        ));
    }
    let task_id = params.task_id.trim().to_string();
    let key = question_key(&question);

    #[cfg(feature = "test-support")]
    raise_checkpoint::notify();
    // Lock order for the whole raise: the workspace raise lock first,
    // then the target task's write lock. The workspace scan runs under
    // the raise lock but before the task lock, so it never waits on
    // another task's bundle while holding this task's bundle. A raise
    // for another task waits on the raise lock while holding nothing,
    // so the two raises cannot form the bundle-lock cycle the scan
    // under the target lock allowed. Only raises take this lock, and
    // only raises create open agent requests, so the scanned cap
    // snapshot cannot gain a request from a concurrent raise.
    // The shared Orbit root is read-only in managed lanes. Keep this
    // workspace-wide lock inside the already-granted task store so a
    // permitted raise needs no broader filesystem authority.
    let raise_lock_target = rt.paths().orbit_dir.join("tasks/decision-raise");
    let mut outcome: Option<AgentDecisionRaised> = None;
    orbit_common::fs::io::with_exclusive_file_lock(
        &raise_lock_target,
        "decision raise",
        || -> Result<(), OrbitError> {
            let check_target = |task: &orbit_types::task::Task| -> Result<(), OrbitError> {
                if !rt.is_human_crew(task.crew.as_deref()) {
                    return Err(OrbitError::PolicyDenied(format!(
                        "task {task_id} is not assigned to a human crew, so it cannot hold a decision request; assign it to a human crew or file a human-crew task for the decision"
                    )));
                }
                if matches!(
                    task.status,
                    TaskStatus::Done | TaskStatus::Archived | TaskStatus::Rejected
                ) {
                    return Err(OrbitError::InvalidInput(format!(
                        "task {task_id} is {}, so nobody can answer a decision on it",
                        task.status
                    )));
                }
                Ok(())
            };
            check_target(&task::get_task(rt.stored(), &task_id)?)?;
            // The workspace scan reads every task, so both caps are
            // judged on the same snapshot. It runs before the target
            // task lock is taken (see the lock order above).
            let open: Vec<DecisionRequest> =
                super::listing::list_decision_requests(rt, None, None, false)?
                    .into_iter()
                    .filter(|request| {
                        is_agent_raised(request) && request.state == DecisionRequestState::Open
                    })
                    .collect();
            rt.stores()
                .tasks()
                .with_task_write_lock(&task_id, &mut || {
                    let task = task::get_task(rt.stored(), &task_id)?;
                    check_target(&task)?;
                    // Only this task's own requests are re-read under
                    // its lock: dedupe and the one-open-request rule
                    // are judged fresh, without touching another bundle.
                    let fresh: Vec<DecisionRequest> = get_task_decision_requests(rt, &task_id)?
                        .into_iter()
                        .filter(|request| {
                            is_agent_raised(request) && request.state == DecisionRequestState::Open
                        })
                        .collect();
                    // The same question returns the open request; one that
                    // carries acts only for the same acts from the same filer.
                    if let Some(existing) = fresh.iter().find(|request| {
                        request.topic == topic
                            && request.summary.as_deref().map(question_key).as_deref()
                                == Some(&key)
                            && super::act::act_digests(&request.answers) == asked_acts
                            && (request.gate == DecisionGate::AgentRequest
                                || request.filer.as_deref() == Some(filer.as_str()))
                    }) {
                        outcome = Some(AgentDecisionRaised {
                            request: existing.clone(),
                            deduplicated: true,
                        });
                        return Ok(());
                    }
                    if let Some(held) = fresh.first() {
                        return Err(OrbitError::InvalidInput(format!(
                            "task {task_id} already holds open decision request {}; wait for its answer before raising another",
                            held.id
                        )));
                    }
                    // Caps use the scanned snapshot with this task's
                    // slice replaced by the fresh read. Answers can
                    // only close requests in between, never open one,
                    // so the scanned count elsewhere never undercounts.
                    let elsewhere: Vec<&DecisionRequest> = open
                        .iter()
                        .filter(|request| request.task_id != task_id)
                        .collect();
                    let total = elsewhere.len() + fresh.len();
                    if total >= MAX_OPEN_AGENT_DECISIONS_PER_WORKSPACE {
                        return Err(OrbitError::PolicyDenied(format!(
                            "this workspace already holds {} open agent-raised decision requests (cap {MAX_OPEN_AGENT_DECISIONS_PER_WORKSPACE}); nothing was raised. Wait for the operator to answer some, or fold the question into an existing request",
                            total
                        )));
                    }
                    let by_filer = elsewhere
                        .iter()
                        .filter(|request| request.filer.as_deref() == Some(filer.as_str()))
                        .count()
                        + fresh
                            .iter()
                            .filter(|request| {
                                request.filer.as_deref() == Some(filer.as_str())
                            })
                            .count();
                    if by_filer >= MAX_OPEN_AGENT_DECISIONS_PER_FILER {
                        return Err(OrbitError::PolicyDenied(format!(
                            "`{filer}` already holds {by_filer} open agent-raised decision requests (cap {MAX_OPEN_AGENT_DECISIONS_PER_FILER}); nothing was raised. Wait for answers before raising more"
                        )));
                    }
                    let request = DecisionRequest::new(
                        task_id.clone(),
                        gate,
                        answers.clone(),
                        DecisionBinding::for_task(&task, None),
                        AGENT_REQUEST_MECHANISM.to_string(),
                        chrono::Utc::now(),
                    )
                    .with_summary(question.clone(), Some(recommended.clone()))
                    .with_topic_and_filer(topic.clone(), filer.clone())
                    .with_category(&rt.workspace_id()?);
                    rt.stores().task_records().update(
                        &task_id,
                        TaskRecordUpdateParams {
                            actor: filer.clone(),
                            append_history: vec![request.history_entry(&filer)],
                            ..Default::default()
                        },
                    )?;
                    let stored = get_task_decision_requests(rt, &task_id)?
                        .into_iter()
                        .find(|candidate| candidate.id == request.id)
                        .unwrap_or(request);
                    // Only a request this call just wrote can auto-answer. The
                    // dedupe branch above returns the open request untouched.
                    let stored = auto_answer_from_precedent(rt, task.status, &stored)?;
                    outcome = Some(AgentDecisionRaised {
                        request: stored,
                        deduplicated: false,
                    });
                    Ok(())
                })?;
            Ok(())
        },
    )?;
    let raised = outcome.ok_or_else(|| {
        OrbitError::Execution(format!(
            "decision request on task {task_id} was not recorded"
        ))
    })?;
    Ok(raised)
}

pub(crate) fn raise_plugin_decision(
    rt: &OrbitRuntime,
    input: &Value,
    workspace_plugin_enabled: impl FnOnce(&str) -> Result<bool, OrbitError>,
) -> Result<Value, OrbitError> {
    let CallbackResolution::Identified(identity) =
        resolve_plugin_callback_session(rt.env(), &rt.global_root())?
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

    rt.ensure_coordination_task_write_permitted()
        .map_err(|error| refuse(Refusal::HostNotOwner, error.to_string()))?;
    let workspace_id = rt.workspace_id()?;
    if identity.workspace_id.as_deref() != Some(workspace_id.as_str()) {
        return Err(refuse(
            Refusal::CallerNotAllowed,
            "the plugin callback belongs to another workspace",
        ));
    }
    if !rt.plugin_load().is_active(plugin) || !workspace_plugin_enabled(plugin)? {
        return Err(refuse(
            Refusal::PluginUnavailable,
            "the plugin is not enabled in this workspace",
        ));
    }

    let lock = rt.paths().orbit_dir.join("plugin-decision-raise");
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

pub(super) fn refresh_plugin_decision_states(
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
    super::act::mark_abandoned_act_rows(requests, current, &|run_id| {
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
    rt: &OrbitRuntime,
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
    let open =
        super::listing::list_decision_requests(rt, Some(DecisionGate::PluginRequest), None, false)?;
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
        rt.stores().task_records().update(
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

fn create_plugin_decision_holder(rt: &OrbitRuntime, plugin: &str) -> Result<Task, OrbitError> {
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
fn question_key(question: &str) -> String {
    question
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}
