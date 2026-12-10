//! Acts on a decision option: what the raise checks and binds, what an
//! approval reads again, and what the approver's card says about each call.
//!
//! An act is one registered tool call the operator approves with the option
//! that carries it. The raise refuses an act that cannot run as written, and
//! stores a digest of the call and what its targets looked like. The approval
//! (`answering::act`) reads the targets again and makes the calls.

use orbit_common::OrbitError;
use orbit_common::governance::authorization::governed_tool;
use orbit_common::governance::decision::DecisionVerb;
use orbit_common::governance::operation::OperationVerb;
use orbit_common::governance::task::task_id_alias_str;
use orbit_common::process::identity::process_is_alive;
use orbit_common::protocol::canonical_call_digest;
use orbit_config::{ConfigRoots, load_effective_config};
use orbit_tools::ToolExecutionKind;
use orbit_types::task::{
    AgentDecisionOptionInput, DecisionAct, DecisionActBinding, DecisionActInput, DecisionActState,
    DecisionAnswer, DecisionRequest, DecisionRequestState, MAX_DECISION_ACTS, ORBIT_ACT_KIND,
    OrbitAct, decision_answer_line,
};
use orbit_types::tool::{McpCapability, McpIdRoute, ToolSessionContext};
use serde_json::{Value, json};

use crate::app::task;
use crate::app::tool_call::ToolAdmission;
use crate::runtime::{Base, Host, Stored};

/// The one tool whose write is a setting.
const CONFIG_SET_TOOL: &str = "orbit.config.set";

/// What a card says of a tool with no preview.
const NO_PREVIEW: &str = "No preview. Orbit shows the call, not its effect.";

/// The session an approved act is called under, and its dry run previewed
/// under: the operator's, in the workspace that holds the request. A
/// next-step or doctor remediation press on the dashboard runs its call
/// under the same session.
pub(crate) fn operator_session(rt: &Base) -> ToolSessionContext {
    let mut session = ToolSessionContext {
        workspace_id: rt.workspace_id().ok(),
        ..Default::default()
    };
    session
        .effective_capabilities
        .insert(McpCapability::Operator);
    session
}

/// Check and bind the acts of each proposed option, in the order given.
/// Any act that cannot run as written refuses the whole raise, naming it.
pub(super) fn bind_option_acts(
    rt: &Host,
    options: &[&AgentDecisionOptionInput],
) -> Result<Vec<Vec<DecisionAct>>, OrbitError> {
    options
        .iter()
        .map(|option| {
            let label = option.label.trim();
            if option.acts.len() > MAX_DECISION_ACTS {
                return Err(OrbitError::InvalidInput(format!(
                    "option \"{label}\" carries {} acts; an option carries at most {MAX_DECISION_ACTS}. Nothing was raised",
                    option.acts.len()
                )));
            }
            let mut bound: Vec<DecisionAct> = Vec::with_capacity(option.acts.len());
            for (index, proposed) in option.acts.iter().enumerate() {
                let refused = |reason: String| {
                    OrbitError::InvalidInput(format!(
                        "act {} of option \"{label}\" is refused: {reason}. Nothing was raised",
                        index + 1
                    ))
                };
                let act = bind_act(rt, proposed).map_err(refused)?;
                if let Some(earlier) = bound
                    .iter()
                    .position(|other| other.digest() == act.digest())
                {
                    return Err(refused(format!(
                        "it repeats act {}: the same call of `{}` with the same input",
                        earlier + 1,
                        act.tool()
                    )));
                }
                bound.push(act);
            }
            Ok(bound)
        })
        .collect()
}

/// One proposed act, checked and bound, or why it cannot run as written.
fn bind_act(rt: &Host, proposed: &Value) -> Result<DecisionAct, String> {
    match proposed.get("kind").and_then(Value::as_str).map(str::trim) {
        Some(ORBIT_ACT_KIND) => {}
        Some(kind @ ("script" | "free_form")) => {
            return Err(format!(
                "kind `{kind}` cannot be raised yet; only `{ORBIT_ACT_KIND}` acts can"
            ));
        }
        Some(kind) => {
            return Err(format!(
                "unknown kind `{kind}`; the kind is `{ORBIT_ACT_KIND}`"
            ));
        }
        None => {
            return Err(format!(
                "it names no `kind`; the kind is `{ORBIT_ACT_KIND}`"
            ));
        }
    }
    let proposed: DecisionActInput =
        serde_json::from_value(proposed.clone()).map_err(|error| error.to_string())?;
    let tool = proposed
        .tool
        .as_deref()
        .map(str::trim)
        .filter(|tool| !tool.is_empty())
        .ok_or("it names no `tool`")?
        .to_string();
    let reason = decision_answer_line(proposed.reason.as_deref().unwrap_or_default(), "`reason`")
        .map_err(|error| error.to_string())?;
    let input = match proposed.input {
        Some(input @ Value::Object(_)) => input,
        Some(_) => return Err(format!("`input` must be the JSON object `{tool}` takes")),
        None => return Err(format!("it carries no `input` object for `{tool}`")),
    };

    let registry = rt.tool_registry();
    let answer_tool = DecisionVerb::Answer.tool_name();
    let never_an_act =
        || format!("`{answer_tool}` cannot be an act: an approval never answers another request");
    if tool == answer_tool {
        return Err(never_an_act());
    }
    let (operation, call) = checked_write_call(rt, &tool, &input)?;
    if operation == answer_tool {
        return Err(never_an_act());
    }
    if let Some(workspace) = call
        .get("workspace")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|workspace| !workspace.is_empty())
        && !names_this_workspace(rt.base(), workspace)
    {
        return Err(format!(
            "its target workspace `{workspace}` is not the one that holds this request; an act runs where it is raised, so omit `workspace`"
        ));
    }

    let mut bindings = Vec::new();
    if registry.id_route(&operation) == McpIdRoute::Task
        && let Some(id) = task_id_alias_str(&call)
    {
        let target = task::get_task(rt.stored(), id)
            .map_err(|_| format!("its target task `{id}` is not on this host"))?;
        bindings.push(DecisionActBinding::TaskRevision {
            task_id: target.id.to_string(),
            revision: target.spec_digest(),
            status: target.status,
        });
    }
    if operation == CONFIG_SET_TOOL
        && let Some(key) = setting_key(&call)
    {
        bindings.push(DecisionActBinding::Setting {
            key: key.to_string(),
            old_value: setting_value(rt.base(), key).map_err(plain_reason)?,
        });
    }
    Ok(DecisionAct::Orbit(OrbitAct {
        digest: canonical_call_digest(&tool, &input),
        tool,
        input,
        reason,
        bindings,
    }))
}

/// The operation and resolved input of a call of `tool` with `input`, when
/// it is one this host can make as written: an active registered write whose
/// input passes the operation's own validation, unknown fields included. An
/// act's raise and a doctor remediation's press both check a call with it.
pub(crate) fn checked_write_call(
    rt: &Host,
    tool: &str,
    input: &Value,
) -> Result<(String, Value), String> {
    let registry = rt.tool_registry();
    let (operation, call) = registry
        .resolve_tool_call(tool, input.clone())
        .map_err(plain_reason)?;
    if !registry.is_active(&operation) {
        return Err(format!("tool `{tool}` is not registered on this host"));
    }
    if registry.execution_kind(&operation) == Some(ToolExecutionKind::ReadOnly) {
        return Err(format!(
            "`{tool}` is a read; an act is a write, and a read stays a link or a command"
        ));
    }
    let unknown = registry.check_input(&operation, &call).map_err(|error| {
        format!(
            "its input fails `{tool}`'s own validation: {}",
            plain_reason(error)
        )
    })?;
    if !unknown.is_empty() {
        return Err(format!(
            "its input carries {} `{tool}` does not take: {}",
            if unknown.len() == 1 {
                "a field"
            } else {
                "fields"
            },
            unknown
                .iter()
                .map(|field| format!("`{field}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    Ok((operation, call))
}

/// Why a check refused, without the error kind's own prefix: the raise's
/// refusal already says the input is invalid.
fn plain_reason(error: OrbitError) -> String {
    match error {
        OrbitError::InvalidInput(reason) => reason,
        other => other.to_string(),
    }
}

/// Whether `selector` names the workspace `rt` is open on.
fn names_this_workspace(rt: &Base, selector: &str) -> bool {
    rt.workspace_id().is_ok_and(|id| id == selector)
        || std::path::Path::new(selector) == rt.paths().repo_root.as_path()
}

fn setting_key(input: &Value) -> Option<&str> {
    input
        .get("key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|key| !key.is_empty())
}

/// The effective value of setting `key`, as JSON text; `None` when unset.
fn setting_value(rt: &Base, key: &str) -> Result<Option<String>, OrbitError> {
    let roots = ConfigRoots::new(rt.global_root(), rt.shared_root());
    Ok(load_effective_config(rt.env(), &roots)?
        .value_for(key)
        .filter(|value| !value.is_null())
        .and_then(|value| serde_json::to_string(&value).ok()))
}

/// The digests of each answer's acts, in order: what makes two raises the
/// same ask.
pub(super) fn act_digests(answers: &[DecisionAnswer]) -> Vec<Vec<String>> {
    answers
        .iter()
        .map(|answer| {
            answer
                .acts
                .iter()
                .map(|act| act.digest().to_string())
                .collect()
        })
        .collect()
}

/// Read as `unknown` every act row still `pending` whose writing process is
/// gone: it recorded no outcome and never will, so it cannot say whether its
/// call landed. `current` is this process, whose own rows are still running.
pub(super) fn mark_abandoned_act_rows(requests: &mut [DecisionRequest], current: u32) {
    for acts in requests
        .iter_mut()
        .filter_map(|request| request.resolution.as_mut())
        .filter_map(|resolution| resolution.act_apply.as_mut())
        .filter(|acts| acts.is_pending())
    {
        if acts
            .writer_pid
            .is_some_and(|pid| pid != current && !process_is_alive(pid))
        {
            for row in acts
                .rows
                .iter_mut()
                .filter(|row| row.state == DecisionActState::Pending)
            {
                row.state = DecisionActState::Unknown;
            }
        }
    }
}

/// What has changed under `acts` since they were bound, one sentence for
/// each binding that moved. Empty while every binding still holds.
pub(super) fn moved_bindings(rt: &Stored, acts: &[DecisionAct]) -> Result<Vec<String>, OrbitError> {
    let mut moved = Vec::new();
    for binding in acts.iter().flat_map(|act| match act {
        DecisionAct::Orbit(act) => act.bindings.iter(),
    }) {
        match binding {
            DecisionActBinding::TaskRevision {
                task_id,
                revision,
                status,
            } => match task::get_task(rt, task_id) {
                Ok(target) => {
                    if target.status != *status {
                        moved.push(format!(
                            "task {task_id} moved from {status} to {}",
                            target.status
                        ));
                    }
                    if !target.spec_digest_matches(revision) {
                        moved.push(format!(
                            "task {task_id}'s description or acceptance criteria were edited"
                        ));
                    }
                }
                Err(_) => moved.push(format!("task {task_id} can no longer be read")),
            },
            DecisionActBinding::Setting { key, old_value } => {
                let current = setting_value(rt.base(), key)?;
                if current != *old_value {
                    moved.push(format!(
                        "setting `{key}` changed from {} to {}",
                        old_value.as_deref().unwrap_or("unset"),
                        current.as_deref().unwrap_or("unset")
                    ));
                }
            }
        }
    }
    moved.dedup();
    Ok(moved)
}

/// Add the approver's card to each act of the open `request` in its shown
/// form `value`: the call, what the registry declares about its tool, its
/// targets as they read now, a preview where the tool has one, and whether
/// the call would be admitted. The raiser's words stay on the act and the
/// answer; the card is Orbit's own account, and a surface renders it first.
/// A request that is no longer open gets none: its rows say what happened.
/// `dry_run` asks the tool dispatch whether one act's call would be admitted,
/// without running it.
pub(super) fn attach_act_cards(
    rt: &Host,
    request: &DecisionRequest,
    value: &mut Value,
    dry_run: &dyn Fn(&OrbitAct) -> Result<ToolAdmission, OrbitError>,
) {
    if request.state != DecisionRequestState::Open {
        return;
    }
    for (index, answer) in request.answers.iter().enumerate() {
        for (position, act) in answer.acts.iter().enumerate() {
            let DecisionAct::Orbit(act) = act;
            if let Some(shown) = value
                .pointer_mut(&format!("/answers/{index}/acts/{position}"))
                .and_then(Value::as_object_mut)
            {
                shown.insert(
                    "card".to_string(),
                    call_card(rt, &act.tool, &act.input, dry_run(act)),
                );
            }
        }
    }
}

/// Orbit's own account of one call of `tool` with `input`, given what a dry
/// run of it found (operator acts §3.1). An act request's card, a
/// next-step press's card and a doctor remediation press's card are all
/// this.
pub(crate) fn call_card(
    rt: &Host,
    tool: &str,
    input: &Value,
    dry_run: Result<ToolAdmission, OrbitError>,
) -> Value {
    let registry = rt.tool_registry();
    let (operation, call) = registry
        .resolve_tool_call(tool, input.clone())
        .unwrap_or_else(|_| (tool.to_string(), input.clone()));
    let hints = registry.annotations(&operation).unwrap_or_default();
    let governed = governed_tool(&operation);
    let operator_only = governed.is_some_and(|row| {
        !row.allowed.is_empty()
            && row
                .allowed
                .iter()
                .all(|capability| *capability == McpCapability::Operator)
    });
    let mut targets: Vec<String> = Vec::new();
    if registry.id_route(&operation) == McpIdRoute::Task
        && let Some(id) = task_id_alias_str(&call)
    {
        targets.push(match task::get_task(rt.stored(), id) {
            Ok(target) => format!("{} ({}): {}", target.id, target.status, target.title),
            Err(_) => format!("{id}: cannot be read now"),
        });
    }
    if operation == CONFIG_SET_TOOL
        && let Some(key) = setting_key(&call)
    {
        targets.push(match setting_value(rt.base(), key) {
            Ok(Some(current)) => format!("{key} = {current}"),
            Ok(None) => format!("{key} is unset"),
            Err(_) => format!("{key}: cannot be read now"),
        });
    }
    let admission = match dry_run {
        Ok(found) => json!({
            "allowed": found.allowed && found.missing.is_empty(),
            "denial": found.denial,
            "missing": found.missing,
        }),
        Err(error) => json!({
            "allowed": false,
            "denial": error.to_string(),
            "missing": [],
        }),
    };
    let preview = registry.preview(&operation, &call);
    json!({
        "tool": tool,
        "command": registry.cli_spelling(&operation),
        "input": input,
        "registry": {
            "writes": registry.execution_kind(&operation) != Some(ToolExecutionKind::ReadOnly),
            "destructive": hints.destructive,
            "idempotent": hints.idempotent,
            "open_world": hints.open_world,
            "operator_only": operator_only,
            "rationale": governed.filter(|_| operator_only).map(|row| row.rationale),
            "plugin": registry
                .plugin_binding(&operation)
                .map(|binding| binding.provenance.name.clone()),
        },
        "targets": targets,
        "preview": preview.as_deref().unwrap_or(NO_PREVIEW),
        "previewed": preview.is_some(),
        "admission": admission,
    })
}
