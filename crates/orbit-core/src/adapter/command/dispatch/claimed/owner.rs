//! A claimed worker's owner coordination through its run's broker [ORB-14260].
//!
//! A claimed worker on another machine than its owner reaches the owner over
//! SSH, and the agent sandbox masks `~/.ssh`, so the nested `orbit` (CLI or
//! MCP) cannot open that route itself. With `ORBIT_PLUGIN_BROKER` set it hands
//! the closed [`CLAIMED_OWNER_TOOLS`] to the broker in the unconfined step
//! runner, which already holds the claim's owner route. Inside a masked
//! sandbox it refuses every other coordination tool rather than attempting an
//! SSH route that can only fail, and reports a missing or unreachable broker
//! as `owner_route_unavailable`: no repair from the same sandbox can open the
//! route, so the run skips step and final recovery and releases the claim.
//!
//! The broker decides scope from its own records. The worker binding names
//! the task, claim, owner and leaf run; the run's dispatch record names the
//! task and activity. The request contributes only the call's own fields,
//! each checked against that scope before anything reaches the owner:
//!
//! - `orbit.search`, `orbit.task.list`, `orbit.task.show` (plain, a field
//!   projection, bounded pagination or the delivery view) and
//!   `orbit.task.artifact.get` read only the claimed workspace, and may name
//!   any task in it [ORB-19270]. The binding supplies that workspace, so the
//!   owner answers only from it; a task it does not hold there is refused as
//!   `claimed_owner_bridge_refused`, never read from another workspace;
//! - `orbit.task.artifact.put` names the claimed task;
//! - `orbit.task.add` names the claimed task as `spawned_from`, and any other
//!   relation only as `regression_from`: the owner, which holds the claimed
//!   task's tags, allows that only for a review task's findings;
//! - `orbit.friction.add` is recorded during the claimed task.
//! - `orbit.notice.post`, `orbit.notice.show` and `orbit.notice.close` are
//!   stored only on the owner; the binding supplies the poster's task and
//!   run, so a request's `orchestrator` attribution never reaches the owner.
//!
//! The before-PR gate's own artifacts keep the reviewer's attempt scope
//! ([`super::review`]), except the named ones a claimed leaf's final
//! recovery reads and the evidence findings on the kept candidate the leaf
//! resumes ([`super::findings`]), and the claimed task's own delivery
//! view is answered from the leaf's own record ([`super::recovery`]):
//! the owner has none of it. Another task's delivery is the owner's record.
//!
//! A worker on its owner's machine reaches the owner store in process; the
//! nested `orbit` applies the same request checks to its reads and puts
//! there, so both routes widen and refuse alike: another task's `review-*`
//! artifacts and another run's delivery of the claimed task are refused
//! there too. Its `review-*` reads and puts go to the run's broker, the only
//! holder of the run's activity and admitted review attempt. It applies the
//! same reviewer, final-recovery and findings-read scopes as for a remote
//! owner; the shared worker binding cannot authorize review reads. This
//! follows STD-05 R1 (the read scope derives from the claim's binding,
//! which the host holds, never
//! from a workspace, view or task the request names) and R3 (every entry
//! route calls the same checks).
//!
//! The broker never opens a path the agent named:
//! the nested `orbit` reads an artifact source inside the sandbox, no-follow,
//! under the workspace confinement `orbit.task.artifact.put` already applies,
//! and sends the bytes.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use orbit_common::governance::task::{
    TASK_ID_WIRE_ALIAS, artifact_get_write_target_route, normalize_task_id_alias,
    task_id_alias_conflict_error,
};
use orbit_common::{Env, OrbitError, RemoteToolCode};
use orbit_types::task::{MAX_TASK_ARTIFACT_CONTENT_BYTES, media_type_for_artifact_path};
use orbit_types::tool::{
    CLAIMED_OWNER_TOOLS, ToolSessionContext, WorkerInvocation, is_claimed_owner_tool,
    tool_call_name, tool_family, tool_family_operation_call,
};
use orbit_types::workflow::OWNER_ROUTE_UNAVAILABLE_ERROR_CODE;
use serde_json::{Map, Value, json};
use std::path::Path;

use crate::adapter::command::dispatch::execute::ToolEntryPoint;
use crate::app::run::ensure_run_not_terminal;
use crate::runtime::Run;
use crate::runtime::plugin::broker::ForwardCallError::{BrokerAudit, CallerAudit};
use crate::runtime::plugin::broker::forward_call_with_status;
use crate::runtime::plugin::sandbox_mask::plugin_trees_masked;
use crate::runtime::tool_exec::CapabilityEnforcement::McpSessionOnly;

pub(super) const GET: &str = "orbit.task.artifact.get";

pub(super) const PUT: &str = "orbit.task.artifact.put";

pub(super) const TASK_SHOW: &str = "orbit.task.show";

const TASK_ADD: &str = "orbit.task.add";

const FRICTION_ADD: &str = "orbit.friction.add";

const NOTICE_POST: &str = "orbit.notice.post";

const NOTICE_SHOW: &str = "orbit.notice.show";

const NOTICE_CLOSE: &str = "orbit.notice.close";

/// The fields a claimed worker's `orbit.task.show` may carry. The binding
/// supplies the workspace and the broker the view, so neither is accepted.
const TASK_SHOW_FIELDS: [&str; 9] = [
    "id",
    "fields",
    "field",
    "run_id",
    "model",
    "limit",
    "comments_offset",
    "history_offset",
    "artifacts_offset",
];

/// The fields that select the owner's bounded, paginated task view.
const TASK_SHOW_PAGE_FIELDS: [&str; 4] = [
    "limit",
    "comments_offset",
    "history_offset",
    "artifacts_offset",
];

/// The fields a claimed worker's `orbit.task.artifact.get` may carry.
///
/// Write-target names such as `out` stay off this list. Their refusal names
/// the field and the registry's inline-result and CLI export recovery.
const GET_FIELDS: [&str; 3] = ["id", "path", "model"];

/// The fields a claimed worker's `orbit.notice.post` may carry.
const NOTICE_POST_FIELDS: [&str; 13] = [
    "kind",
    "title",
    "body",
    "scope",
    "dedupe_key",
    "linked_task",
    "close_on_linked_done",
    "evidence",
    "hosts",
    "expires_in_hours",
    "expires_at",
    "model",
    "orchestrator",
];

/// The fields a claimed worker's `orbit.notice.show` may carry.
const NOTICE_SHOW_FIELDS: [&str; 3] = ["id", "model", "orchestrator"];

/// The fields a claimed worker's `orbit.notice.close` may carry.
const NOTICE_CLOSE_FIELDS: [&str; 5] = ["id", "dedupe_key", "reason", "model", "orchestrator"];

/// How a claimed worker's coordination call leaves the nested `orbit`.
#[derive(Debug)]
pub enum ClaimedOwnerRoute {
    /// The broker answered. The broker records the call's audit row.
    Forwarded(Result<Value, OrbitError>),
    /// Refused before a valid broker response: a tool the broker does not
    /// carry, no broker inside a masked sandbox, a request the nested process
    /// could not prepare, or an unavailable/invalid transport response.
    /// Nothing else can be relied on to have recorded it, so the caller
    /// audits the refusal.
    Refused(OrbitError),
}

/// A claimed worker's coordination call as the nested `orbit` (CLI or MCP)
/// makes it: who calls, from which machine, and the call itself.
#[derive(Debug, Clone, Copy)]
pub struct ClaimedOwnerCall<'a> {
    /// The worker's claim binding, when the process runs one.
    pub binding: Option<&'a WorkerInvocation>,
    /// This process's machine identity.
    pub process_machine_id: Option<&'a str>,
    /// The tool the worker calls.
    pub name: &'a str,
    /// The call's input.
    pub input: &'a Value,
    /// The caller's working directory.
    pub cwd: &'a Path,
    /// The caller's workspace root.
    pub workspace_root: &'a Path,
    /// The entry point the call arrived through.
    pub entry_point: ToolEntryPoint,
}

/// Whether this process is a claimed worker whose owner is another machine:
/// the only caller whose coordination calls need the bridge. A worker on its
/// owner's machine reaches the owner store in process and keeps that route.
pub(super) fn remote_owner<'a>(
    binding: Option<&'a WorkerInvocation>,
    process_machine_id: Option<&str>,
) -> Option<&'a WorkerInvocation> {
    let binding = binding?;
    let local = process_machine_id?;
    (binding.execution.machine_id == local && binding.owner_machine_id != local).then_some(binding)
}

/// Route a claimed worker's coordination call from the nested `orbit` (CLI
/// or MCP) to its run's broker.
///
/// `None` leaves the call on the caller's existing route: not a coordination
/// tool, a local owner's call other than a `review-*` read or put, no remote
/// owner, or an unsandboxed worker without a broker, which can reach the
/// owner itself.
pub fn bridge_claimed_owner_call(
    env: &orbit_common::Env,
    global_root: &Path,
    call: ClaimedOwnerCall<'_>,
) -> Option<ClaimedOwnerRoute> {
    bridge_claimed_owner_call_with_env(env, global_root, call)
}

pub(in crate::adapter::command::dispatch) fn bridge_claimed_owner_call_with_env(
    env: &Env,
    global_root: &Path,
    call: ClaimedOwnerCall<'_>,
) -> Option<ClaimedOwnerRoute> {
    let socket = env.orbit_plugin_broker().map(Path::new);
    // The bridge and the broker behind it key on the operation a family
    // call reaches; the owner's dispatch receives the family call again.
    let (name, input) = if tool_family(call.name).is_some() {
        let (operation, input) = tool_family_operation_call(call.name, call.input.clone());
        (
            std::borrow::Cow::Owned(operation),
            std::borrow::Cow::Owned(input),
        )
    } else {
        (
            std::borrow::Cow::Borrowed(call.name),
            std::borrow::Cow::Borrowed(call.input),
        )
    };
    bridge_through(
        socket,
        global_root,
        ClaimedOwnerCall {
            name: &name,
            input: &input,
            ..call
        },
    )
}

/// [`bridge_claimed_owner_call`] with the broker socket, if any, given.
pub(super) fn bridge_through(
    socket: Option<&Path>,
    global_root: &Path,
    call: ClaimedOwnerCall<'_>,
) -> Option<ClaimedOwnerRoute> {
    let ClaimedOwnerCall {
        binding,
        process_machine_id,
        name,
        input,
        cwd,
        workspace_root,
        entry_point,
    } = call;
    if !crate::runtime::is_coordination_tool(name) {
        return None;
    }
    let binding = binding?;
    if let Err(error) = crate::runtime::check_worker_host_input(input, false) {
        return Some(ClaimedOwnerRoute::Refused(denied(&error.to_string())));
    }
    let local = process_machine_id?;
    let binding = if local_owner(binding, local) {
        // Review reads and writes need the broker's activity scope; every other
        // call keeps the in-process owner route once its checks pass.
        match local_owner_scope(binding, name, input, cwd, workspace_root) {
            Ok(true) => binding,
            Ok(false) => return None,
            Err(error) => return Some(ClaimedOwnerRoute::Refused(error)),
        }
    } else {
        remote_owner(Some(binding), Some(local))?
    };
    let masked = || plugin_trees_masked(global_root);
    if !is_claimed_owner_tool(name) {
        return masked().then(|| ClaimedOwnerRoute::Refused(outside_allowlist(name)));
    }
    let Some(socket) = socket else {
        return masked().then(|| {
            ClaimedOwnerRoute::Refused(owner_route_unavailable(
                name,
                "ORBIT_PLUGIN_BROKER is not set in this process",
            ))
        });
    };
    let request = match bridged_input(binding, name, input, cwd, workspace_root, entry_point) {
        Ok(request) => request,
        Err(error) => return Some(ClaimedOwnerRoute::Refused(error)),
    };
    let result = forward_call_with_status(
        socket,
        name,
        request,
        cwd,
        None,
        match entry_point {
            ToolEntryPoint::Cli => "cli",
            ToolEntryPoint::Mcp => "mcp",
        },
    );
    Some(match result {
        Ok(value) => ClaimedOwnerRoute::Forwarded(Ok(value)),
        Err(BrokerAudit(error)) => ClaimedOwnerRoute::Forwarded(Err(error)),
        Err(CallerAudit(error)) => ClaimedOwnerRoute::Refused(coordinator_unavailable(name, error)),
    })
}

/// The typed failure a claimed worker reports when its coordinator cannot
/// carry the call. The agent ends its step on it; the run skips recovery and
/// releases the claim, since nothing inside this sandbox can open the route.
pub fn owner_route_unavailable(name: &str, cause: &str) -> OrbitError {
    let name = tool_call_name(name);
    let message = format!(
        "'{name}' for a claimed task reaches the owner only \
         through this run's coordinator, and {cause}. The agent sandbox masks ~/.ssh, so there \
         is no other route: do not read SSH credentials or loosen the sandbox. End the step as \
         failed with error.code `{OWNER_ROUTE_UNAVAILABLE_ERROR_CODE}`; the run then releases \
         the claim for a retry"
    );
    OrbitError::RemoteTool {
        code: OWNER_ROUTE_UNAVAILABLE_ERROR_CODE.into(),
        payload: json!({
            "code": OWNER_ROUTE_UNAVAILABLE_ERROR_CODE,
            "message": message,
            "retryable": false,
        }),
        message,
    }
}

/// An unreachable broker means the run's step runner is gone, so the call
/// cannot be retried from inside the sandbox. Other caller-side refusals —
/// a busy listener, a request over its limit — keep their own code.
/// The refusal keeps the broker's error as its payload's `cause`, so the
/// row recording it knows the broker was unavailable.
fn coordinator_unavailable(name: &str, error: OrbitError) -> OrbitError {
    match error {
        OrbitError::RemoteTool {
            code: RemoteToolCode::PluginBrokerUnavailable,
            message,
            payload: cause,
        } => {
            let mut refusal = owner_route_unavailable(
                name,
                &format!(
                    "the call could not reach this run's coordinator ({message}); the step \
                     runner that carries a claimed worker's owner calls has stopped or is \
                     restarting"
                ),
            );
            if let OrbitError::RemoteTool { payload, .. } = &mut refusal {
                payload["cause"] = cause;
            }
            refusal
        }
        other => other,
    }
}

/// Refuse a coordination tool the broker does not carry, from inside a
/// masked sandbox: the SSH route to the owner could only fail there.
fn outside_allowlist(name: &str) -> OrbitError {
    let name = tool_call_name(name);
    let owner_calls = CLAIMED_OWNER_TOOLS
        .iter()
        .map(|tool| tool_call_name(tool))
        .collect::<Vec<_>>()
        .join(", ");
    OrbitError::CapabilityDenied(format!(
        "claimed_owner_bridge_refused: '{name}' is not among the owner calls a claimed worker's \
         sandbox can make ({}). The sandbox masks ~/.ssh, and this run's coordinator carries \
         only those; return the work through the step's output fields instead",
        owner_calls
    ))
}

/// Whether this process is a claimed worker on its owner's machine.
fn local_owner(binding: &WorkerInvocation, process_machine_id: &str) -> bool {
    binding.execution.machine_id == process_machine_id
        && binding.owner_machine_id == process_machine_id
}

/// The checks a claimed worker on its owner's machine gets for the calls the
/// broker scopes [ORB-19289]: the same request fields, a `review-*` artifact
/// and a put on the claimed task only, an artifact path inside the task's
/// artifacts, and the claimed task's delivery of its leaf run only. The owner
/// route then pins the binding's workspace, as the broker's does.
///
/// Answers whether the call is a `review-*` read or write, which only the run's
/// broker can scope: the reviewer's attempt is in the run's records, not in
/// the worker binding the reviewer shares with every activity of its leaf.
fn local_owner_scope(
    binding: &WorkerInvocation,
    name: &str,
    input: &Value,
    cwd: &Path,
    workspace_root: &Path,
) -> Result<bool, OrbitError> {
    if matches!(name, NOTICE_POST | NOTICE_SHOW | NOTICE_CLOSE) {
        // Notices keep the in-process owner route on the owner's machine;
        // only the workspace the binding confirms may be named.
        without_confirmed_workspace(binding, input, cwd, workspace_root)?;
        return Ok(false);
    }
    if !matches!(name, TASK_SHOW | GET | PUT) {
        return Ok(false);
    }
    let request = without_confirmed_workspace(binding, input, cwd, workspace_root)?;
    let object = request
        .as_object()
        .ok_or_else(|| OrbitError::InvalidInput("request input must be an object".into()))?;
    match name {
        TASK_SHOW => {
            check_task_show(object)?;
            if names_claimed_task(object, binding) && super::recovery::wants_delivery(object) {
                super::recovery::require_leaf_delivery_run(object, binding)?;
            }
            Ok(false)
        }
        GET => {
            accept_artifact_get_fields(object)?;
            let path = canonical_artifact_path(object)?;
            if super::review::is_review_artifact(&path) {
                require_claimed_task(object, binding)?;
                return Ok(true);
            }
            Ok(false)
        }
        _ => {
            require_claimed_task(object, binding)?;
            let path = canonical_artifact_path(object)?;
            Ok(super::review::is_review_artifact(&path))
        }
    }
}

/// The request without the MCP envelope's `_meta`, which describes this
/// process rather than the call, and without a `workspace` that only
/// confirms the binding: the route to the claim's owner supplies it
/// regardless. Any other `workspace` is refused.
fn without_confirmed_workspace(
    binding: &WorkerInvocation,
    input: &Value,
    cwd: &Path,
    workspace_root: &Path,
) -> Result<Value, OrbitError> {
    let mut input = input.clone();
    if let Some(object) = input.as_object_mut() {
        object.remove("_meta");
        if let Some(workspace) = object.remove("workspace") {
            let confirms = workspace.as_str().is_some_and(|selector| {
                selector == binding.owner_destination
                    || selector == binding.owner_workspace_id
                    || std::fs::canonicalize(selector).is_ok_and(|path| {
                        [workspace_root, cwd]
                            .iter()
                            .any(|root| std::fs::canonicalize(root).is_ok_and(|root| root == path))
                    })
            });
            if !confirms {
                return Err(OrbitError::PolicyDenied(
                    "worker workspace binding mismatch".into(),
                ));
            }
        }
    }
    Ok(input)
}

/// The request the broker receives: [`without_confirmed_workspace`]. A put
/// carries the bytes read here, base64-encoded so a full-size artifact fits
/// the broker's frame, never the source path.
fn bridged_input(
    binding: &WorkerInvocation,
    name: &str,
    input: &Value,
    cwd: &Path,
    workspace_root: &Path,
    entry_point: ToolEntryPoint,
) -> Result<Value, OrbitError> {
    let input = without_confirmed_workspace(binding, input, cwd, workspace_root)?;
    if name != PUT {
        return Ok(input);
    }
    // The nested process's trusted entry point selects source-string semantics;
    // the broker payload cannot choose CLI versus local MCP preparation.
    let transport = match entry_point {
        ToolEntryPoint::Cli => None,
        ToolEntryPoint::Mcp => Some(orbit_types::tool::McpTransport::Local),
    };
    let prepared = orbit_tools::prepare_remote_task_artifact_put(
        input,
        Some(cwd),
        Some(workspace_root),
        transport,
    )?;
    let artifact = prepared["artifacts"]
        .get(0)
        .cloned()
        .ok_or_else(|| OrbitError::Execution("artifact put prepared no payload".into()))?;
    let content: Vec<u8> = serde_json::from_value(artifact["content"].clone())
        .map_err(|error| OrbitError::Execution(format!("artifact put payload: {error}")))?;
    let mut request = json!({
        "id": prepared["id"],
        "path": artifact["path"],
        "content_base64": BASE64_STANDARD.encode(content),
    });
    if let Some(model) = prepared.get("model") {
        request["model"] = model.clone();
    }
    Ok(request)
}

/// Refuse a request in the broker's words, before it reaches the owner.
pub(super) fn denied(reason: &str) -> OrbitError {
    OrbitError::PolicyDenied(format!("claimed_owner_bridge_refused: {reason}"))
}

/// The claim a broker serves, from host records alone: the step runner's
/// worker binding and the run's task. A remote owner's calls use this route.
/// A claim whose owner is this machine is served only for a `review-*` read
/// or put, which needs the activity scope the worker cannot derive itself.
fn claim_binding<'a>(
    runtime: &'a Run,
    run: &orbit_engine::PluginBrokerRun,
    review_artifact: bool,
) -> Result<&'a WorkerInvocation, OrbitError> {
    let binding = runtime
        .claim_owner()
        .map(|owner| owner.binding())
        .ok_or_else(|| denied("this run is not bound to a claim"))?;
    let machine = runtime.stored().automation_machine_identity();
    let served = remote_owner(Some(binding), machine).is_some()
        || (review_artifact && machine.is_some_and(|machine| local_owner(binding, machine)));
    if !served {
        return Err(denied(
            "the claim's owner is this machine, which the worker reaches directly",
        ));
    }
    if run.job_run_id.is_none() {
        return Err(denied("the run has no job-run authority"));
    }
    if run.task_id.as_deref() != Some(binding.task_id.as_str()) {
        return Err(denied("the run's task is not the claimed task"));
    }
    Ok(binding)
}

/// Refuse any field outside `allowed`: nothing a request adds can widen the
/// scope the broker derived. The refusal names the accepted fields, so the
/// caller can recover without guessing.
fn accept_fields(object: &Map<String, Value>, allowed: &[&str]) -> Result<(), OrbitError> {
    refuse_unaccepted_field(object, allowed, false)
}

/// [`accept_fields`] for a request whose `id` names a task, which every
/// claimed task read and artifact call does. Accepts the unadvertised
/// `task_id` wire alias when `id` is absent and refuses when both are set.
pub(super) fn accept_task_fields(
    object: &Map<String, Value>,
    allowed: &[&str],
) -> Result<(), OrbitError> {
    if allowed.contains(&"id")
        && object.contains_key("id")
        && object.contains_key(TASK_ID_WIRE_ALIAS)
    {
        return Err(task_id_alias_conflict_error());
    }
    refuse_unaccepted_field(object, allowed, true)
}

fn refuse_unaccepted_field(
    object: &Map<String, Value>,
    allowed: &[&str],
    allow_task_id_alias: bool,
) -> Result<(), OrbitError> {
    match unaccepted_field(object, allowed, allow_task_id_alias) {
        Some(field) => Err(unaccepted_field_error(field, allowed, None)),
        None => Ok(()),
    }
}

/// Accept [`GET_FIELDS`] for a claimed artifact read [ORB-42493].
///
/// A recognized write-target field stays off the allowlist. The refusal names
/// that field and appends the same inline-result and CLI `--out` recovery the
/// ordinary artifact registry returns. Every other extra field keeps the
/// field-list refusal. When a request holds both, the write target takes the
/// refusal wherever it sits in the request, so an unrelated field cannot hide
/// the recovery [ORB-42541].
pub(super) fn accept_artifact_get_fields(object: &Map<String, Value>) -> Result<(), OrbitError> {
    if object.contains_key("id") && object.contains_key(TASK_ID_WIRE_ALIAS) {
        return Err(task_id_alias_conflict_error());
    }
    let unaccepted = unaccepted_fields(object, &GET_FIELDS, true);
    let target = unaccepted
        .iter()
        .copied()
        .find_map(|field| artifact_get_write_target_route(field).map(|route| (field, route)));
    match (target, unaccepted.first().copied()) {
        (Some((field, route)), _) => Err(unaccepted_field_error(field, &GET_FIELDS, Some(route))),
        (None, Some(field)) => Err(unaccepted_field_error(field, &GET_FIELDS, None)),
        (None, None) => Ok(()),
    }
}

/// The first request field that `allowed` does not accept, in request order.
fn unaccepted_field<'a>(
    object: &'a Map<String, Value>,
    allowed: &[&str],
    allow_task_id_alias: bool,
) -> Option<&'a str> {
    unaccepted_fields(object, allowed, allow_task_id_alias)
        .first()
        .copied()
}

/// Every request field that `allowed` does not accept, in request order.
fn unaccepted_fields<'a>(
    object: &'a Map<String, Value>,
    allowed: &[&str],
    allow_task_id_alias: bool,
) -> Vec<&'a str> {
    let accepts_task_id = allow_task_id_alias && allowed.contains(&"id");
    object
        .keys()
        .map(String::as_str)
        .filter(|name| {
            !(allowed.contains(name) || (accepts_task_id && *name == TASK_ID_WIRE_ALIAS))
        })
        .collect()
}

fn unaccepted_field_error(field: &str, allowed: &[&str], recovery: Option<&str>) -> OrbitError {
    let accepted = allowed
        .iter()
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut message = format!(
        "a claimed worker's brokered request does not accept `{field}`; accepted fields are \
         {accepted}"
    );
    if let Some(recovery) = recovery {
        message.push_str("; ");
        message.push_str(recovery);
    }
    OrbitError::InvalidInput(message)
}

/// Check a claimed worker's `orbit.task.show` request, of any task in the
/// claimed workspace, and say whether it asks for a bounded page.
fn check_task_show(object: &Map<String, Value>) -> Result<bool, OrbitError> {
    accept_task_fields(object, &TASK_SHOW_FIELDS)?;
    if super::recovery::wants_delivery(object) {
        accept_task_fields(object, &["id", "fields", "field", "run_id", "model"])?;
        return Ok(false);
    }
    if !TASK_SHOW_PAGE_FIELDS
        .iter()
        .any(|key| object.contains_key(*key))
    {
        return Ok(false);
    }
    for field in ["field", "fields", "run_id"] {
        if object.contains_key(field) {
            return Err(OrbitError::InvalidInput(format!(
                "a paginated task read accepts only id, model, limit, comments_offset, \
                 history_offset and artifacts_offset; cannot combine pagination with \
                 `{field}`"
            )));
        }
    }
    Ok(true)
}

/// Task ID from `id` or its unadvertised `task_id` alias when only one is set.
fn object_task_id(object: &Map<String, Value>) -> Option<&str> {
    if object.contains_key("id") && object.contains_key(TASK_ID_WIRE_ALIAS) {
        return None;
    }
    object
        .get("id")
        .or_else(|| object.get(TASK_ID_WIRE_ALIAS))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
}

/// Whether a request names the claimed task.
fn names_claimed_task(object: &Map<String, Value>, binding: &WorkerInvocation) -> bool {
    object_task_id(object) == Some(binding.task_id.as_str())
}

/// Refuse a request whose `id` (or `task_id` alias) conflicts or is not the
/// claimed task.
pub(super) fn require_claimed_task(
    object: &Map<String, Value>,
    binding: &WorkerInvocation,
) -> Result<(), OrbitError> {
    if object.contains_key("id") && object.contains_key(TASK_ID_WIRE_ALIAS) {
        return Err(task_id_alias_conflict_error());
    }
    if !names_claimed_task(object, binding) {
        return Err(denied(
            "the request names a task other than the claimed task",
        ));
    }
    Ok(())
}

/// The canonical form of an artifact call's path, the key the owner stores it
/// under, or a refusal for a path that would leave the claimed task's
/// artifacts. Every check on the path, and the call the owner receives, uses
/// this form: the raw string can carry whitespace, `./` or duplicate slashes
/// the owner drops, so ` review-gate.json` would otherwise pass a check on its
/// raw name and land as `review-gate.json`.
fn canonical_artifact_path(object: &Map<String, Value>) -> Result<String, OrbitError> {
    let path = object
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default();
    orbit_types::task::canonical_artifact_path(path)
        .map_err(|error| denied(&format!("the artifact path is not the task's own: {error}")))
}

/// The owner's attach input for one artifact on the claimed task.
pub(super) fn artifact_put_input(
    binding: &WorkerInvocation,
    path: &str,
    content: Vec<u8>,
    model: Option<&Value>,
) -> Value {
    let mut input = json!({
        "id": binding.task_id,
        "artifacts": [{
            "path": path,
            "media_type": media_type_for_artifact_path(path),
            "content": content,
        }],
    });
    if let Some(model) = model {
        input["model"] = model.clone();
    }
    input
}

/// Decode a put's bytes, bounded by the artifact limit.
pub(super) fn put_content(object: &Map<String, Value>) -> Result<Vec<u8>, OrbitError> {
    let encoded = object
        .get("content_base64")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let content = BASE64_STANDARD.decode(encoded).map_err(|error| {
        OrbitError::InvalidInput(format!("`content_base64` is not base64: {error}"))
    })?;
    if content.len() as u64 > MAX_TASK_ARTIFACT_CONTENT_BYTES {
        return Err(OrbitError::InvalidInput(format!(
            "the artifact exceeds the {MAX_TASK_ARTIFACT_CONTENT_BYTES} byte content limit"
        )));
    }
    Ok(content)
}

/// Execute one bridged call in the broker, under the run's own authority.
///
/// The caller has already checked the request's `cwd` and the run's tool
/// policy, and records the audit row around this.
pub(in crate::adapter::command::dispatch) fn execute_brokered(
    runtime: &Run,
    run: &orbit_engine::PluginBrokerRun,
    tool: &str,
    input: Value,
    session: ToolSessionContext,
) -> Result<Value, OrbitError> {
    if matches!(tool, TASK_ADD | PUT)
        && let Some(run_id) = run.job_run_id.as_deref()
    {
        ensure_run_not_terminal(runtime.stored().stores().jobs(), run_id)?;
    }
    let object = input
        .as_object()
        .ok_or_else(|| OrbitError::InvalidInput("request input must be an object".into()))?;
    let path = match tool {
        GET | PUT => canonical_artifact_path(object)?,
        _ => String::new(),
    };
    let review = matches!(tool, GET | PUT) && super::review::is_review_artifact(&path);
    let binding = claim_binding(runtime, run, review)?;
    if tool == GET {
        accept_artifact_get_fields(object)?;
    }
    if review {
        // Another task's review artifacts are outside the claim for every
        // activity, before any review scope decides [ORB-19289].
        require_claimed_task(object, binding)?;
        if super::recovery::is_final_recovery(run) {
            return super::recovery::execute_review_read(
                runtime, run, binding, tool, object, &path, session,
            );
        }
        if super::findings::is_findings_read(tool, &path) {
            return super::findings::execute_findings_read(
                runtime, run, binding, object, &path, session,
            );
        }
        return super::review::execute_brokered(
            runtime, run, binding, tool, object, &path, session,
        );
    }
    let owner_input = match tool {
        "orbit.search" | "orbit.task.list" => {
            // The binding supplies the destination; search cannot fan out
            // into any other workspace on the owner.
            if object.keys().any(|key| key.starts_with('_')) {
                return Err(denied(
                    "internal fields are not accepted for workspace reads",
                ));
            }
            if tool == "orbit.search" {
                crate::runtime::check_worker_search_scope(&input)?;
            }
            input.clone()
        }
        TASK_SHOW => {
            let paged = check_task_show(object)?;
            if names_claimed_task(object, binding) && super::recovery::wants_delivery(object) {
                return super::recovery::delivery(runtime, run, binding, object, session);
            }
            let mut input = input.clone();
            if let Some(object) = input.as_object_mut() {
                normalize_task_id_alias(object)?;
            }
            if paged {
                // Ordinary owner reads ignore pagination. Select its existing
                // bounded view, which validates page sizes and offsets. The
                // binding supplies workspace; callers cannot supply the view.
                input["view"] = json!("bounded");
            }
            input
        }
        GET => {
            let mut input = input.clone();
            if let Some(object) = input.as_object_mut() {
                normalize_task_id_alias(object)?;
            }
            input["path"] = Value::String(path);
            input
        }
        PUT => {
            accept_task_fields(object, &["id", "path", "content_base64", "model"])?;
            require_claimed_task(object, binding)?;
            artifact_put_input(binding, &path, put_content(object)?, object.get("model"))
        }
        TASK_ADD => {
            if let Some(field) = object.keys().find(|key| key.starts_with('_')) {
                return Err(OrbitError::InvalidInput(format!(
                    "a claimed worker's brokered request does not accept `{field}`"
                )));
            }
            // The broker has no copy of the claimed task, so it admits a
            // finding's `regression_from` by shape; the owner decides whether
            // the claimed task files findings and whether each culprit exists.
            binding
                .validate_spawned_relations(&input, true)
                .map_err(|reason| denied(&reason.to_string()))?;
            input.clone()
        }
        FRICTION_ADD => {
            if let Some(field) = object.keys().find(|key| key.starts_with('_')) {
                return Err(OrbitError::InvalidInput(format!(
                    "a claimed worker's brokered request does not accept `{field}`"
                )));
            }
            for key in ["during_task", "task_id"] {
                if object
                    .get(key)
                    .is_some_and(|value| value.as_str() != Some(binding.task_id.as_str()))
                {
                    return Err(denied(
                        "a claimed worker's friction is recorded during the claimed task only",
                    ));
                }
            }
            input.clone()
        }
        NOTICE_POST | NOTICE_SHOW | NOTICE_CLOSE => {
            let allowed: &[&str] = match tool {
                NOTICE_POST => &NOTICE_POST_FIELDS,
                NOTICE_SHOW => &NOTICE_SHOW_FIELDS,
                _ => &NOTICE_CLOSE_FIELDS,
            };
            accept_fields(object, allowed)?;
            let mut input = input.clone();
            if let Some(object) = input.as_object_mut() {
                // Poster attribution comes from the claim binding the owner
                // route supplies, never from a caller-named orchestrator.
                object.remove("orchestrator");
            }
            input
        }
        other => {
            return Err(denied(&format!(
                "'{other}' is not among the owner calls the broker carries"
            )));
        }
    };
    runtime
        .host()
        .authorize_tool_operation(tool, &session, McpSessionOnly)?;
    runtime.route_worker_tool(tool, owner_input, session)
}
