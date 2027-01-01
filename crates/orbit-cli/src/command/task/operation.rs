//! The task verbs derived from the task operation registry.
//!
//! Task reads, writes, artifacts, locks and the review verbs are declared
//! once in `orbit_common::governance::task`; the clap tree is the
//! noun-agnostic adapter in [`super::super::operation_args`], and every verb
//! runs through the task app's one `exec`. The task subcommands with no
//! registry verb stay hand-wired in [`super::command`].
//!
//! What stays here is CLI-specific: [`prepare`] consumes the CLI-only flags,
//! and [`render`] builds the text output from the app's answer. Both are
//! exhaustive matches on [`TaskVerb`].

use orbit_cmd::registry_runtime::RegisteredRuntimeFactory;
use orbit_common::Env;
use orbit_common::OrbitError;
use orbit_common::governance::task::{TASK_CLI_OPTIONS_PARAM, TaskVerb};
use orbit_core::app::task::{self, Command, Input, Outcome};
use serde_json::{Map, Value, json};
use std::ffi::OsStr;

use crate::command::operation::DispatchContext;
use crate::command::operation_args::Invocation;
use crate::command::{CommandOut, Payload, locks};

/// `orbit task add`'s CLI-only flags, carried to the handler as its CLI
/// options under the names it reads.
const ADD_CLI_OPTIONS: [(&str, &str); 5] = [
    ("parent_id", "parent_id"),
    ("plan", "plan"),
    ("external_refs", "external_refs"),
    ("status", "status"),
    ("source_task", "source_task_id"),
];

/// `orbit task update`'s CLI-only switches, carried as its CLI options.
const UPDATE_CLI_SWITCHES: [&str; 3] = ["approve", "force", "discard_candidate"];

/// Update input that changes nothing on its own.
const UPDATE_MODIFIERS: [&str; 5] = [
    "id",
    "host",
    "model",
    "allow_missing_context",
    "allow_drop_system_tags",
];

/// CLI-only response options: list presentation and the artifact destination.
#[derive(Clone, Default)]
pub(super) struct ListView {
    /// Signal-tier records (`--ops`).
    pub(super) ops: bool,
    /// Every table column (`--full`).
    pub(super) full: bool,
    /// Destination consumed from `artifact get --out`.
    pub(super) artifact_out: Option<String>,
}

/// Explicit owner selection is resolved before opening the CLI runtime.
pub(crate) fn retry_owner_workspace(command: &super::command::TaskSubcommand) -> Option<&str> {
    let super::command::TaskSubcommand::Operation(super::command::TaskInvocation::Registry(
        invocation,
    )) = command
    else {
        return None;
    };
    if invocation.spec.verb != TaskVerb::RetryHandoff {
        return None;
    }
    invocation
        .input
        .get("owner_workspace")
        .and_then(Value::as_str)
}

pub(super) fn execute(
    invocation: Invocation<TaskVerb>,
    context: &DispatchContext<'_>,
) -> CommandOut {
    let Invocation { spec, mut input } = invocation;
    let view = prepare(spec.verb, context, &mut input)?;
    let outcome = task::exec(
        context.core()?,
        Command::Operation(spec.verb, Input::new(input.clone())),
    )?;
    render(spec.verb, &input, outcome, view)
}

/// Refuse the first task ID of a machine that has no identity yet: it would
/// mint under the historical `ORB` prefix, and no identity could then choose
/// another. A store that already minted or registered IDs keeps adding tasks,
/// since its prefix is fixed and `orbit init` cannot give it an identity.
fn refuse_first_id_without_identity(context: &DispatchContext<'_>) -> Result<(), OrbitError> {
    let binding = orbit_core::app::tool::exec(
        context.core()?,
        orbit_core::app::tool::Command::CliWorkspaceBinding,
    )?
    .into_cli_workspace_binding()?;
    if !matches!(
        orbit_registry::inspect_machine_identity(&binding.global_root)?,
        orbit_registry::MachineIdentityState::Absent
    ) || orbit_core::app::workspace::allocated_task_prefix(&binding.global_root)?.is_some()
    {
        return Ok(());
    }
    Err(OrbitError::InvalidInput(
        "cannot add the first task before this machine has an identity: its ID would use the \
         historical 'ORB' prefix, and `orbit init --task-prefix <PREFIX>` could then no longer \
         choose another. Run `orbit init` first."
            .to_string(),
    ))
}

/// Shape a task request for the CLI before it reaches the tool. Each
/// CLI-only parameter is consumed here, so none reaches the tool as a field
/// of its own: the write verbs carry theirs as the handler's CLI options,
/// which also mark the request as the operator command's. The app names
/// this checkout as the workspace of the verbs that act on it.
fn prepare(
    verb: TaskVerb,
    context: &DispatchContext<'_>,
    input: &mut Map<String, Value>,
) -> Result<ListView, OrbitError> {
    let env = context.env();
    match verb {
        TaskVerb::Add => {
            refuse_first_id_without_identity(context)?;
            let mut options = Map::new();
            for (flag, option) in ADD_CLI_OPTIONS {
                if let Some(value) = input.shift_remove(flag) {
                    options.insert(option.to_string(), value);
                }
            }
            super::support::shape_not_before_flags(input)?;
            shape_hold_flags(input)?;
            input.insert(TASK_CLI_OPTIONS_PARAM.to_string(), Value::Object(options));
            insert_declared_model(input, env);
            Ok(ListView::default())
        }
        TaskVerb::Update => {
            // `--host` was resolved by the host preflight before dispatch.
            input.shift_remove("host");
            let mut options = Map::new();
            for switch in UPDATE_CLI_SWITCHES {
                if take_switch(input, switch) {
                    options.insert(switch.to_string(), Value::Bool(true));
                }
            }
            if let Some(artifacts) = input.shift_remove("artifacts") {
                options.insert("artifacts".to_string(), artifact_entries(&artifacts)?);
            }
            prepare_update_write(input, !options.is_empty(), env)?;
            input.insert(TASK_CLI_OPTIONS_PARAM.to_string(), Value::Object(options));
            Ok(ListView::default())
        }
        TaskVerb::List => {
            // `--all` is a deprecated no-op.
            input.shift_remove("all");
            Ok(ListView {
                ops: take_switch(input, "ops"),
                full: take_switch(input, "full"),
                ..Default::default()
            })
        }
        // `--host` was resolved by the host preflight before dispatch.
        TaskVerb::Show => {
            input.shift_remove("host");
            Ok(ListView::default())
        }
        TaskVerb::ArtifactPut => {
            prepare_artifact_put_input(input, env);
            Ok(ListView::default())
        }
        TaskVerb::ArtifactGet => {
            input.shift_remove("host");
            Ok(ListView {
                artifact_out: input
                    .shift_remove("out")
                    .and_then(|value| value.as_str().map(ToOwned::to_owned)),
                ..Default::default()
            })
        }
        TaskVerb::LocksReserve => {
            let raw = input
                .shift_remove("ttl")
                .and_then(|value| value.as_str().map(ToOwned::to_owned))
                .unwrap_or_else(|| "30m".into());
            let seconds = locks::reservation_ttl_seconds(&raw)?;
            input.insert("ttl_seconds".into(), json!(seconds));
            Ok(ListView::default())
        }
        TaskVerb::LocksRelease => {
            crate::command::require_confirmation(
                take_switch(input, "confirm"),
                "task lock release",
            )?;
            Ok(ListView::default())
        }
        // The review verbs act on this checkout's workspace unless `--host`
        // routed them, which the preflight did before dispatch.
        TaskVerb::RetryHandoff => {
            input.shift_remove("host");
            if let Some(Value::String(selector)) = input.shift_remove("owner_workspace") {
                let binding = orbit_core::app::tool::exec(
                    context.core()?,
                    orbit_core::app::tool::Command::CliWorkspaceBinding,
                )?
                .into_cli_workspace_binding()?;
                let owner = binding.workspace_id?;
                let workspace = RegisteredRuntimeFactory::resolve_cli_owner_workspace_at(
                    env,
                    &binding.global_root,
                    &binding.repo_root,
                    &owner,
                    &selector,
                )?;
                input.insert("workspace".into(), json!(workspace));
            }
            Ok(ListView::default())
        }
        TaskVerb::Repilot
        | TaskVerb::ReviewReset
        | TaskVerb::ReconcileReview
        | TaskVerb::Requeue
        | TaskVerb::RecoverClaim
        | TaskVerb::RevokeHandoff => {
            input.shift_remove("host");
            Ok(ListView::default())
        }
        // Block triage, reject and delete have no command line.
        TaskVerb::LocksList
        | TaskVerb::Eligible
        | TaskVerb::Lint
        | TaskVerb::BlockTriage
        | TaskVerb::ResumeDelivery
        | TaskVerb::Reject
        | TaskVerb::Delete => Ok(ListView::default()),
    }
}

fn take_switch(input: &mut Map<String, Value>, name: &str) -> bool {
    input.shift_remove(name) == Some(Value::Bool(true))
}

fn shape_hold_flags(input: &mut Map<String, Value>) -> Result<(), OrbitError> {
    let reason = input.shift_remove("hold_reason");
    let until = input.shift_remove("hold_until");
    let release = take_switch(input, "release_hold");
    let hold = match (reason, until, release) {
        (None, None, false) => return Ok(()),
        (None, None, true) => json!({}),
        (Some(reason), Some(until), false) => json!({"reason": reason, "until": until}),
        (_, _, true) => {
            return Err(OrbitError::InvalidInput(
                "release-hold cannot be combined with hold-reason or hold-until".into(),
            ));
        }
        _ => {
            return Err(OrbitError::InvalidInput(
                "hold-reason and hold-until must be supplied together".into(),
            ));
        }
    };
    input.insert("hold".into(), hold);
    Ok(())
}

/// A non-empty identity value, trimmed.
pub(crate) fn trimmed_identity(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

/// The declared agent identity for a CLI write, in local precedence order:
/// an explicit `model`, then `agent`, then `ORBIT_AGENT_MODEL`, then
/// `ORBIT_AGENT_NAME`.
pub(crate) fn declared_write_model(
    agent: Option<&str>,
    model: Option<&str>,
    env: &Env,
) -> Option<String> {
    trimmed_identity(model)
        .or_else(|| trimmed_identity(agent))
        .or_else(|| trimmed_identity(env.orbit_agent_model().and_then(OsStr::to_str)))
        .or_else(|| trimmed_identity(env.orbit_agent_name().and_then(OsStr::to_str)))
}

/// Attribute a write without a declared `model` to the agent the environment
/// names, as every CLI write does. An input that already declares a non-empty
/// `model` is left unchanged.
pub(crate) fn insert_declared_model(input: &mut Map<String, Value>, env: &Env) {
    if trimmed_identity(input.get("model").and_then(Value::as_str)).is_some() {
        return;
    }
    if let Some(model) = declared_write_model(None, None, env) {
        input.insert("model".to_string(), Value::String(model));
    }
}

/// Refuse an `orbit task update` that carries no field change.
pub(crate) fn require_update_fields(input: &Map<String, Value>) -> Result<(), OrbitError> {
    if input
        .keys()
        .all(|field| UPDATE_MODIFIERS.contains(&field.as_str()))
    {
        return Err(OrbitError::InvalidInput(
            "nothing to update: pass at least one field flag, e.g. `--status` or `--title` (see `orbit task update --help`)"
                .to_string(),
        ));
    }
    Ok(())
}

/// Shape schedule/hold flags, refuse an update that changes nothing, and apply
/// the caller's declared identity. Shared by local and routed `orbit task update`.
fn prepare_update_write(
    input: &mut Map<String, Value>,
    has_cli_options: bool,
    env: &Env,
) -> Result<(), OrbitError> {
    super::support::shape_not_before_flags(input)?;
    shape_hold_flags(input)?;
    if !has_cli_options {
        require_update_fields(input)?;
    }
    insert_declared_model(input, env);
    Ok(())
}

/// Prepare an `orbit task artifact put` write's input: strip CLI-only `--host`
/// and apply the caller's declared identity.
pub(crate) fn prepare_artifact_put_input(input: &mut Map<String, Value>, env: &Env) {
    input.shift_remove("host");
    insert_declared_model(input, env);
}

/// `--artifact path=content` values as the handler's artifact entries.
fn artifact_entries(raw_values: &Value) -> Result<Value, OrbitError> {
    raw_values
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|raw| {
            let Some((path, content)) = raw.split_once('=') else {
                return Err(OrbitError::InvalidInput(format!(
                    "task artifact must use `path=content` form, got `{raw}`"
                )));
            };
            let path = path.trim();
            if path.is_empty() {
                return Err(OrbitError::InvalidInput(
                    "task artifact path must not be empty".to_string(),
                ));
            }
            Ok(json!({ "path": path, "content": content }))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Value::Array)
}

/// The `orbit.task.update` input for a write delivered to the host that
/// holds the task [ORB-14449].
///
/// Flags with no tool field are refused rather than dropped, each with the
/// remedy that fits it: `--artifact` has its own routed command
/// (`orbit task artifact put`), `--approve` is a human lifecycle action for
/// the owning host, and `--force` and `--discard-candidate` run there too.
pub(crate) fn remote_update_input(
    input: &Map<String, Value>,
    host_ssh: &str,
    env: &Env,
) -> Result<Value, OrbitError> {
    let id = input.get("id").and_then(Value::as_str).unwrap_or_default();
    let refusals = unroutable_update_refusals(input, id, host_ssh);
    if !refusals.is_empty() {
        return Err(OrbitError::InvalidInput(refusals.join("; ")));
    }
    let mut remote = input.clone();
    remote.shift_remove("host");
    prepare_update_write(&mut remote, false, env)?;
    Ok(Value::Object(remote))
}

/// One refusal sentence per routed-unsupported flag group, in flag order.
fn unroutable_update_refusals(input: &Map<String, Value>, id: &str, host_ssh: &str) -> Vec<String> {
    let mut refusals = Vec::new();
    let artifacts = input
        .get("artifacts")
        .and_then(Value::as_array)
        .map(|values| values.iter().filter_map(Value::as_str).collect::<Vec<_>>())
        .unwrap_or_default();
    if !artifacts.is_empty() {
        let puts = artifacts
            .iter()
            .map(|raw| {
                let path = raw.split_once('=').map_or(*raw, |(path, _)| path);
                format!(
                    "`orbit task artifact put {id} <source-file> --path {}`",
                    orbit_common::process::shell::quote_posix_arg(path.trim())
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        refusals.push(format!(
            "--artifact cannot be routed to the host that holds task {id}; store the artifact \
             with the command that routes, writing its content to a file first: {puts}"
        ));
    }
    let set = |name: &str| input.get(name) == Some(&Value::Bool(true));
    if set("approve") {
        let mut remote = format!("orbit task update {id} --approve");
        let bare = remote.len();
        for (flag, field) in [("--note", "note"), ("--lands-nothing", "lands_nothing")] {
            if let Some(text) = input.get(field).and_then(Value::as_str) {
                let text = orbit_common::process::shell::quote_posix_arg(text);
                remote.push_str(&format!(" {flag} {text}"));
            }
        }
        // SSH hands the remote shell one string: the texts are quoted for it,
        // then the whole command for the local shell.
        if remote.len() > bare {
            remote = orbit_common::process::shell::quote_posix_arg(&remote);
        }
        refusals.push(format!(
            "--approve cannot be routed to the host that holds task {id}: approval is a human \
             lifecycle action that runs on the owning host: `ssh {host_ssh} {remote}`"
        ));
    }
    let ssh_only = [
        ("--force", set("force")),
        ("--discard-candidate", set("discard_candidate")),
    ]
    .into_iter()
    .filter_map(|(flag, set)| set.then_some(flag))
    .collect::<Vec<_>>();
    if !ssh_only.is_empty() {
        refusals.push(format!(
            "{} cannot be routed to the host that holds task {id}; run it there: `ssh {host_ssh} \
             orbit task update {id} …`",
            ssh_only.join(", ")
        ));
    }
    refusals
}

/// Build a task response's text payload.
fn render(
    verb: TaskVerb,
    input: &Map<String, Value>,
    outcome: Outcome,
    view: ListView,
) -> CommandOut {
    let answer = |outcome: Outcome| outcome.into_answer();
    match verb {
        TaskVerb::Add => {
            let (document, task) = super::output::task_write_json(*outcome.into_written()?);
            // Stdout stays the bare id scripts capture; the schedule echo
            // goes beside the write's other notices.
            if let Some(line) = super::support::not_before_line(&task) {
                eprintln!("{line}");
            }
            Ok(Payload::detail(document, task.id).into())
        }
        TaskVerb::Update => {
            let (document, task) = super::output::task_write_json(*outcome.into_written()?);
            let approved = input
                .get(TASK_CLI_OPTIONS_PARAM)
                .and_then(|options| options.get("approve"))
                == Some(&Value::Bool(true));
            let mut text = if approved {
                format!("Approved task '{}' -> {}", task.id, task.status)
            } else {
                format!("Updated task '{}'", task.id)
            };
            if let Some(line) = super::support::not_before_line(&task) {
                text = format!("{text}\n{line}");
            }
            Ok(Payload::detail(document, text).into())
        }
        TaskVerb::ArtifactPut => {
            let (document, task) = super::output::task_write_json(*outcome.into_written()?);
            let path = input
                .get("path")
                .and_then(Value::as_str)
                .or_else(|| {
                    input
                        .get("source_path")
                        .and_then(Value::as_str)
                        .and_then(|path| std::path::Path::new(path).file_name())
                        .and_then(|name| name.to_str())
                })
                .unwrap_or_default();
            Ok(Payload::detail(
                document,
                format!("Stored artifact '{path}' on task '{}'", task.id),
            )
            .into())
        }
        TaskVerb::ArtifactGet => {
            super::artifact::render_get(answer(outcome)?, view.artifact_out.as_deref())
        }
        TaskVerb::LocksReserve => locks::render(verb, outcome.into_reservation()?),
        TaskVerb::LocksList | TaskVerb::LocksRelease => locks::render(verb, answer(outcome)?),
        TaskVerb::List => super::list::render(input, answer(outcome)?, view),
        TaskVerb::Eligible => super::eligible::render(input, answer(outcome)?),
        TaskVerb::Show => super::show::render(input, outcome),
        TaskVerb::Lint => super::lint::render(input, answer(outcome)?),
        TaskVerb::ReviewReset => {
            Ok(Payload::detail(answer(outcome)?, super::review_reset::REVIEW_RESET_TEXT).into())
        }
        TaskVerb::Requeue => {
            let value = answer(outcome)?;
            let text = requeue_text(&value);
            Ok(Payload::detail(value, text).into())
        }
        TaskVerb::ReconcileReview => {
            let value = answer(outcome)?;
            let text = super::reconcile_review::reconciliation_text(&value);
            Ok(Payload::detail(value, text).into())
        }
        TaskVerb::Repilot
        | TaskVerb::RetryHandoff
        | TaskVerb::RecoverClaim
        | TaskVerb::RevokeHandoff
        | TaskVerb::BlockTriage
        | TaskVerb::ResumeDelivery
        | TaskVerb::Reject
        | TaskVerb::Delete => Ok(Payload::document(answer(outcome)?).into()),
    }
}

/// `orbit task requeue`'s text: the task, what its next run resumes, and any
/// pull request the discard closed or could not close.
pub(crate) fn requeue_text(value: &Value) -> String {
    let id = value.get("id").and_then(Value::as_str).unwrap_or("-");
    let mut lines = vec![format!("Requeued {id} to backlog.")];
    if let Some(resumes) = value.get("resumes").filter(|v| v.is_object()) {
        let field = |key: &str| resumes.get(key).and_then(Value::as_str).unwrap_or("-");
        let verb = if resumes.get("owner_local").and_then(Value::as_bool) == Some(false) {
            "A claimed run resumes"
        } else {
            "Resumes"
        };
        // A claim's kept candidate may not have reached a pull request yet.
        lines.push(match resumes.get("pull_request").and_then(Value::as_str) {
            Some(pull_request) => format!(
                "{verb} pull request #{pull_request} on {} at {}.",
                field("branch"),
                field("head_sha")
            ),
            None => format!(
                "{verb} the candidate on {} at {}.",
                field("branch"),
                field("head_sha")
            ),
        });
    }
    match value.get("discard_closure").and_then(Value::as_str) {
        Some("settled") => lines.push(
            "Closed the task's undelivered Orbit pull requests, if it had any; their branches are \
             kept."
                .into(),
        ),
        Some("disabled") => lines.push(
            "Pull request closure is off, so no pull request was closed; close the discarded one \
             by hand."
                .into(),
        ),
        Some(_) => lines.push(
            "Could not close every undelivered Orbit pull request of the task; close the rest by \
             hand."
                .into(),
        ),
        None => {}
    }
    if let Some(next) = value.get("next_step").and_then(Value::as_str) {
        lines.push(next.to_string());
    }
    lines.join("\n")
}
