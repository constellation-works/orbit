//! Check and bind a proposed act, and read its targets again before approval.

use orbit_common::OrbitError;
use orbit_common::governance::decision::DecisionVerb;
use orbit_common::governance::operation::OperationVerb;
use orbit_common::governance::task::task_id_alias_str;
use orbit_common::process::identity::process_is_alive;
use orbit_common::protocol::canonical_call_digest;
use orbit_config::{ConfigRoots, load_effective_config};
use orbit_tools::ToolExecutionKind;
use orbit_types::task::{
    AgentDecisionOptionInput, DecisionAct, DecisionActBinding, DecisionActInput, DecisionActState,
    DecisionAnswer, DecisionRequest, FREE_FORM_ACT_KIND, FREE_FORM_COMMAND_MAX_CHARS,
    FREE_FORM_DEFAULT_TIMEOUT_SECONDS, FREE_FORM_MAX_TIMEOUT_SECONDS, FreeFormAct,
    MAX_DECISION_ACTS, ORBIT_ACT_KIND, OrbitAct, SCRIPT_ACT_KIND, ScriptAct, decision_answer_line,
};
use orbit_types::tool::{McpCapability, McpIdRoute, ToolSessionContext};
use serde_json::{Value, json};

use crate::app::task;
use crate::app::task::TaskDispatchPort;
use crate::app::task::decision::backlog_return::backlog_return_refusal;
use crate::runtime::{Base, Host, Run, Stored};

/// The one tool whose write is a setting.
pub(super) const CONFIG_SET_TOOL: &str = "orbit.config.set";

/// The session an approved act is called under, and its dry run previewed
/// under: the operator's, in the workspace that holds the request. A
/// next-step or doctor remediation press on the dashboard runs its call
/// under the same session. A council call starts from this session, so it
/// carries the same selector.
pub(crate) fn operator_session(rt: &Base) -> ToolSessionContext {
    // `workspace_id` is the store partition. A tool that needs a workspace,
    // such as `orbit.task.add`, reads the caller selector `workspace`. An act
    // omits that field from its input, and the approved bytes stay as raised.
    // The logical id is the selector this runtime serves. An empty id leaves
    // the selector unset, so a session with no workspace is still refused.
    let workspace = rt
        .logical_workspace_id()
        .ok()
        .filter(|value| !value.is_empty());
    let mut session = ToolSessionContext {
        workspace_id: rt.workspace_id().ok(),
        workspace,
        ..Default::default()
    };
    session
        .effective_capabilities
        .insert(McpCapability::Operator);
    session
}

/// Check and bind the acts of each proposed option, in the order given.
/// Any act that cannot run as written refuses the whole raise, naming it.
pub(in crate::app::task::decision) fn bind_option_acts(
    rt: &Run,
    jobs: &impl TaskDispatchPort,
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
            // A script's or a line's run outlasts the press, and nothing
            // waits for it to start the acts after it.
            let run_kind = |act: &Value| {
                let kind = act.get("kind").and_then(Value::as_str).map(str::trim);
                [SCRIPT_ACT_KIND, FREE_FORM_ACT_KIND]
                    .into_iter()
                    .find(|run| kind == Some(run))
            };
            if let Some((run, kind)) = option
                .acts
                .iter()
                .enumerate()
                .find_map(|(index, act)| run_kind(act).map(|kind| (index, kind)))
                && run + 1 < option.acts.len()
            {
                return Err(OrbitError::InvalidInput(format!(
                    "act {} of option \"{label}\" is refused: act {} is a `{kind}` act, which runs as its own run after the press, so it must be the option's last act. Nothing was raised",
                    run + 2,
                    run + 1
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
                let act = bind_act(rt, jobs, proposed).map_err(refused)?;
                if let Some(earlier) = bound
                    .iter()
                    .position(|other| other.digest() == act.digest())
                {
                    return Err(refused(format!(
                        "it repeats act {}: the same call of `{}` with the same input",
                        earlier + 1,
                        act.target()
                    )));
                }
                bound.push(act);
            }
            Ok(bound)
        })
        .collect()
}

/// One proposed act, checked and bound, or why it cannot run as written.
fn bind_act(
    rt_run: &Run,
    jobs: &impl TaskDispatchPort,
    proposed: &Value,
) -> Result<DecisionAct, String> {
    let rt = rt_run.host();
    let kinds =
        format!("the kind is `{ORBIT_ACT_KIND}`, `{SCRIPT_ACT_KIND}` or `{FREE_FORM_ACT_KIND}`");
    let kind = match proposed.get("kind").and_then(Value::as_str).map(str::trim) {
        Some(kind @ (ORBIT_ACT_KIND | SCRIPT_ACT_KIND | FREE_FORM_ACT_KIND)) => kind,
        Some(kind) => return Err(format!("unknown kind `{kind}`; {kinds}")),
        None => return Err(format!("it names no `kind`; {kinds}")),
    };
    let proposed: DecisionActInput =
        serde_json::from_value(proposed.clone()).map_err(|error| error.to_string())?;
    if kind == FREE_FORM_ACT_KIND {
        return bind_free_form_act(jobs, proposed).map(DecisionAct::FreeForm);
    }
    if let Some(field) = line_field(&proposed) {
        return Err(format!(
            "`{field}` belongs to a `{FREE_FORM_ACT_KIND}` act, not a `{kind}` act"
        ));
    }
    if kind == SCRIPT_ACT_KIND {
        return bind_script_act(jobs, proposed).map(DecisionAct::Script);
    }
    if proposed.script.is_some() {
        return Err(format!(
            "an `{ORBIT_ACT_KIND}` act names a `tool`, not a `script`"
        ));
    }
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

    // A backlog return the task's held delivery refuses can never apply.
    if let Some(refusal) =
        backlog_return_refusal(rt_run, &operation, &call).map_err(plain_reason)?
    {
        return Err(refusal);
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

/// One proposed `script` act, checked against the script step's own rules
/// and bound to the script's bytes as they are now: the script is in the
/// workspace's catalogue and its input passes the manifest's input schema
/// and renders its arguments. The raise is refused, with the step's own
/// code, when the script's granted interpreter changed or this host has no
/// sandbox to run it. A missing, stale or short grant does not refuse it:
/// the card offers "Grant and run".
fn bind_script_act(
    jobs: &impl TaskDispatchPort,
    proposed: DecisionActInput,
) -> Result<ScriptAct, String> {
    if proposed.tool.is_some() {
        return Err(format!(
            "a `{SCRIPT_ACT_KIND}` act names a `script`, not a `tool`"
        ));
    }
    let script = proposed
        .script
        .as_deref()
        .map(str::trim)
        .filter(|script| !script.is_empty())
        .ok_or("it names no `script`")?
        .to_string();
    let reason = decision_answer_line(proposed.reason.as_deref().unwrap_or_default(), "`reason`")
        .map_err(|error| error.to_string())?;
    let input = match proposed.input {
        Some(input @ Value::Object(_)) => input,
        Some(_) => {
            return Err(format!(
                "`input` must be the JSON object script `{script}` takes"
            ));
        }
        None => {
            return Err(format!(
                "it carries no `input` object for script `{script}`"
            ));
        }
    };
    let (script_digest, grant_and_run) = jobs.check_script_act(&script, &input)?;
    Ok(ScriptAct {
        digest: script_act_digest(&script, &script_digest, &input, grant_and_run),
        grant_and_run,
        script,
        input,
        reason,
        script_digest,
    })
}

/// Keep the original digest for run-only acts, including already admitted
/// runs. Only an explicit grant offer authorizes a grant write.
pub(crate) fn script_act_digest(
    script: &str,
    script_digest: &str,
    input: &Value,
    grant_and_run: bool,
) -> String {
    let mut binding = json!({ "digest": script_digest, "input": input });
    if grant_and_run {
        binding["grant_and_run"] = json!(true);
    }
    canonical_call_digest(&format!("script:{script}"), &binding)
}

/// The first field of `proposed` that only a `free_form` act takes.
fn line_field(proposed: &DecisionActInput) -> Option<&'static str> {
    [
        ("command", proposed.command.is_some()),
        ("cwd", proposed.cwd.is_some()),
        ("timeout_seconds", proposed.timeout_seconds.is_some()),
        ("env", proposed.env.is_some()),
        ("at_head", proposed.at_head.is_some()),
    ]
    .into_iter()
    .find_map(|(field, given)| given.then_some(field))
}

/// One proposed `free_form` act, checked and bound: a command line, the
/// directory it runs in, a timeout, the environment names it asks for and,
/// optionally, the commit the directory must be at. The host's part of the
/// check, that the directory is inside a registered checkout and each name
/// is one the operator lets a line ask for, is the script step's. Orbit
/// reads nothing into the line: it is bound whole, as written.
fn bind_free_form_act(
    jobs: &impl TaskDispatchPort,
    proposed: DecisionActInput,
) -> Result<FreeFormAct, String> {
    for (field, given) in [
        ("tool", proposed.tool.is_some()),
        ("script", proposed.script.is_some()),
        ("input", proposed.input.is_some()),
    ] {
        if given {
            return Err(format!(
                "a `{FREE_FORM_ACT_KIND}` act carries a `command` and a `cwd`, not `{field}`"
            ));
        }
    }
    let command = proposed
        .command
        .as_deref()
        .map(str::trim)
        .filter(|command| !command.is_empty())
        .ok_or("it carries no `command`")?
        .to_string();
    let length = command.chars().count();
    if length > FREE_FORM_COMMAND_MAX_CHARS {
        return Err(format!(
            "`command` is {length} characters; a line is at most {FREE_FORM_COMMAND_MAX_CHARS}. Save a longer one as a script and raise a `{SCRIPT_ACT_KIND}` act"
        ));
    }
    // The card shows the line whole: nothing in it may be invisible there,
    // or move the cursor.
    if command.chars().any(char::is_control) {
        return Err(
            "`command` is one line: it carries no newline, tab or other control character"
                .to_string(),
        );
    }
    if let Some(hidden) = command.chars().find(|c| hides_or_reorders_text(*c)) {
        return Err(format!(
            "`command` carries U+{:04X}, a character that is invisible or reorders the text around it, so the line would not read as it runs",
            u32::from(hidden)
        ));
    }
    let cwd = proposed
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|cwd| !cwd.is_empty())
        .ok_or("it names no `cwd`, the directory the line runs in")?;
    let timeout_seconds = proposed
        .timeout_seconds
        .unwrap_or(FREE_FORM_DEFAULT_TIMEOUT_SECONDS);
    if !(1..=FREE_FORM_MAX_TIMEOUT_SECONDS).contains(&timeout_seconds) {
        return Err(format!(
            "`timeout_seconds` is {timeout_seconds}; it is from 1 to {FREE_FORM_MAX_TIMEOUT_SECONDS}"
        ));
    }
    let mut env: Vec<String> = Vec::new();
    for name in proposed.env.unwrap_or_default() {
        let name = name.trim();
        if !orbit_types::identity::is_env_var_name(name) {
            return Err(format!(
                "`env` lists '{name}', which is not an environment variable name"
            ));
        }
        if name.starts_with("ORBIT_") {
            return Err(format!(
                "`env` lists `{name}`; a line is never given an `ORBIT_*` name"
            ));
        }
        if !env.iter().any(|listed| listed == name) {
            env.push(name.to_string());
        }
    }
    env.sort();
    let at_head = match proposed.at_head.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(head) => {
            if !orbit_types::plugin::is_full_commit_id(head) {
                return Err(format!(
                    "`at_head` is '{head}'; it is a full commit id, as `git rev-parse HEAD` prints it"
                ));
            }
            Some(head.to_ascii_lowercase())
        }
    };
    let reason = decision_answer_line(proposed.reason.as_deref().unwrap_or_default(), "`reason`")
        .map_err(|error| error.to_string())?;
    let cwd = jobs.check_free_form_act(cwd, &env)?;
    Ok(FreeFormAct {
        digest: free_form_act_digest(&command, &cwd, timeout_seconds, &env, at_head.as_deref()),
        command,
        cwd,
        timeout_seconds,
        env,
        at_head,
        reason,
    })
}

/// Whether a character shows nothing on a card or changes the order the
/// characters around it are drawn in: zero-width, invisible filler,
/// variation-selector and bidirectional formatting characters, which
/// `char::is_control` does not cover.
pub(super) fn hides_or_reorders_text(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E007F}'
            | '\u{E0100}'..='\u{E01EF}'
    )
}

/// `sha256:v2:` digest of a `free_form` act: over the line and everything
/// that says where and how it runs.
pub(crate) fn free_form_act_digest(
    command: &str,
    cwd: &str,
    timeout_seconds: u64,
    env: &[String],
    at_head: Option<&str>,
) -> String {
    canonical_call_digest(
        FREE_FORM_ACT_KIND,
        &json!({
            "command": command,
            "cwd": cwd,
            "timeout_seconds": timeout_seconds,
            "env": env,
            "at_head": at_head,
        }),
    )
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

pub(super) fn setting_key(input: &Value) -> Option<&str> {
    input
        .get("key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|key| !key.is_empty())
}

/// The effective value of setting `key`, as JSON text; `None` when unset.
pub(super) fn setting_value(rt: &Base, key: &str) -> Result<Option<String>, OrbitError> {
    let roots = ConfigRoots::new(rt.global_root(), rt.shared_root());
    Ok(load_effective_config(rt.env(), &roots)?
        .value_for(key)
        .filter(|value| !value.is_null())
        .and_then(|value| serde_json::to_string(&value).ok()))
}

/// The digests of each answer's acts, in order: what makes two raises the
/// same ask.
pub(in crate::app::task::decision) fn act_digests(answers: &[DecisionAnswer]) -> Vec<Vec<String>> {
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

/// Whether `existing` and `asked` carry the same acts in the same answer order
/// **and** bind the same target revisions and setting values. Two raises with
/// identical act digests whose target bindings moved do not match, because the
/// earlier request can no longer be approved.
pub(in crate::app::task::decision) fn acts_match_with_bindings(
    existing: &[DecisionAnswer],
    asked: &[DecisionAnswer],
) -> bool {
    existing.len() == asked.len()
        && existing.iter().zip(asked).all(|(left, right)| {
            left.acts.len() == right.acts.len()
                && left
                    .acts
                    .iter()
                    .zip(&right.acts)
                    .all(|(a, b)| a.digest() == b.digest() && a.bindings() == b.bindings())
        })
}

/// Read as `unknown` every act row still `pending` whose writing process is
/// gone: it recorded no outcome and never will, so it cannot say whether its
/// call landed. `current` is this process, whose own rows are still running.
pub(in crate::app::task::decision) fn mark_abandoned_act_rows(
    requests: &mut [DecisionRequest],
    current: u32,
    run_ended: &dyn Fn(&str) -> bool,
) {
    for acts in requests
        .iter_mut()
        .filter_map(|request| request.resolution.as_mut())
        .filter_map(|resolution| resolution.act_apply.as_mut())
        .filter(|acts| acts.is_pending())
    {
        let writer_gone = acts
            .writer_pid
            .is_some_and(|pid| pid != current && !process_is_alive(pid));
        for row in acts
            .rows
            .iter_mut()
            .filter(|row| row.state == DecisionActState::Pending)
        {
            // A started script act is its run's to settle, not the
            // pressing process's: it is lost only once the run ended
            // without recording it.
            let abandoned = match row.run_id.as_deref() {
                Some(run_id) => run_ended(run_id),
                None => writer_gone,
            };
            if abandoned {
                row.state = DecisionActState::Unknown;
            }
        }
    }
}

/// What has changed under `acts` since they were bound, one sentence for
/// each binding that moved. Empty while every binding still holds.
pub(in crate::app::task::decision) fn moved_bindings(
    rt: &Stored,
    acts: &[DecisionAct],
) -> Result<Vec<String>, OrbitError> {
    let mut moved = Vec::new();
    for binding in acts.iter().flat_map(DecisionAct::bindings) {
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
