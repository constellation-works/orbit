//! The host route: every call a backend child must not run itself, carried
//! back to the host process that spawned it.
//!
//! A confined plugin backend's nested `orbit` runs no host-run tool itself:
//! a tool the registration split ([`crate::runs_in_caller`]) runs on a host
//! is executed by the host that spawned the backend, which already holds the
//! child's callback session and runs outside the plugin sandbox. That
//! includes the decision channel's digest and submission, which read core's
//! channel store: it holds every channel's token key and is denied to every
//! plugin child (`docs/design/human-decision-channel/2_design.md` §3.2).
//!
//! [`CallbackHolder`] is where that is decided. A backend the host spawned
//! with the `unsandboxed` grant is not confined: it runs its tools itself,
//! as an ordinary caller under its callback session does, and hands the host
//! only the decision-channel callbacks.
//!
//! When a session can call back (its ceiling names a tool, or a bound
//! invocation enabled the recheck), the host creates a datagram socket pair,
//! keeps one end and hands the child the other at [`PLUGIN_HOST_ROUTE_FD`],
//! beside the callback credential. Like the credential it survives a cleared
//! environment, `exec` and `setsid`, and a descendant inherits it. A call is
//! one stream connection: the nested `orbit` creates a stream pair, passes
//! one end over the route as `SCM_RIGHTS` and writes one request frame, so
//! concurrent descendants never share a stream.
//!
//! **The route carries no identity of its own.** The host answers every
//! request under the session it minted for this child, never one a request
//! names, by resolving that session for the duration of the call
//! ([`routed_callback_record`]). The dispatch then derives the caller, checks
//! the callback allowlist and the session ceiling, and audits the call
//! exactly as it would for a call made on the host. Possession of the route
//! proves only that the caller descends from this backend, which is what the
//! credential descriptor already proves.
//!
//! **What runs here is decided on the host.** The bound invocation's
//! pre-commit authorization recheck (`orbit.run_binding.recheck`, requiring
//! no `orbit_tools` grant and accepting no caller-supplied lookup IDs) is
//! answered in place. A confined child's invocation report is stored apart
//! from the host's own audit rows. Any other request is a tool call: it must
//! be inside the session's `effective_tools` ceiling, registered and
//! host-run by the split, no other plugin's tool, and made from the
//! workspace the host's own runtime serves
//! ([`crate::OrbitToolHost::admit_host_routed_callback`]); for an
//! unconfined session it must also be a decision-channel callback.
//! Everything else is refused before dispatch, unanswered, so the caller
//! audits it.
//!
//! **A tool call has two answers.** Once the host has admitted a call it
//! writes a short `accepted` frame, and only then dispatches; the final frame
//! follows when the call ends. A caller that never saw `accepted` because the
//! host closed the stream knows nothing ran. One that saw it and then lost
//! the final frame, or whose wait ran out, reports the outcome as unknown and
//! never runs or replays the call itself. The recheck keeps its documented
//! one-frame exchange, which plugin backends speak directly.
//!
//! **Calls run on a bounded set of workers.** The route's one thread only
//! accepts connections; at most four calls run at once and sixteen more
//! wait, the shape the run broker has. A connection beyond that is refused
//! unanswered as busy, retryable. A route that stops gives the calls it is
//! running a short grace and then leaves them to finish on their own.

#[cfg(unix)]
mod client;
#[cfg(unix)]
mod server;
#[cfg(unix)]
mod transport;
mod wire;

use orbit_common::OrbitError;
use serde_json::Value;
use std::cell::RefCell;
use std::path::Path;

use self::wire::PluginHostRouteReply;
use super::SessionRecord;

#[cfg(all(unix, test))]
pub(in crate::plugin) use self::client::{
    Exchange, Replies, call_outcome, read_exchange, report_outcome, send_call, send_report,
};
#[cfg(unix)]
pub use self::client::{
    forward_host_routed_callback, recheck_run_binding_on_host_route, report_on_host_route,
};
#[cfg(unix)]
pub(super) use self::server::HostRoute;
#[cfg(all(unix, test))]
pub(in crate::plugin) use self::server::with_teardown_grace;
pub use self::wire::is_invocation_key;

/// The descriptor the host maps the route socket onto in a backend child.
///
/// Fixed, like [`super::PLUGIN_CALLBACK_FD`], so a descendant finds it without
/// being told. A backend that closes it loses the host route: its host-run
/// calls are then refused, never run in the child.
pub(crate) const PLUGIN_HOST_ROUTE_FD: i32 = 4;

/// The callbacks an unconfined backend's child hands its host as well: they
/// read core's decision-channel store, whose token keys the host keeps to
/// itself.
const DECISION_CALLBACK_TOOLS: [&str; 2] = ["orbit.decision.digest", "orbit.decision.submit"];

/// The session a host-route call runs under.
#[derive(Clone)]
#[cfg_attr(
    not(unix),
    allow(
        dead_code,
        reason = "non-unix builds have no host route, so no RoutedCallback is ever built"
    )
)]
struct RoutedCallback {
    record: SessionRecord,
}

thread_local! {
    /// The session a host-route call runs under, set only by the route's own
    /// server thread for the length of one call.
    static ROUTED_CALLBACK: RefCell<Option<RoutedCallback>> = const { RefCell::new(None) };
}

/// How a process that holds the callback credential its host wrote stands to
/// that host. This is the one place a backend's descendant is told apart as
/// confined or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallbackHolder {
    /// The host confined the backend to its plugin's sandbox profile. The
    /// host owns the stores: this process opens them write-free, hands every
    /// host-run tool to the host, and reports to it what ran or was refused
    /// here.
    Confined,
    /// The host spawned the backend with the `unsandboxed` grant. It runs
    /// its tools and writes its rows itself, and hands the host only the
    /// decision-channel callbacks.
    Unconfined,
}

impl CallbackHolder {
    /// Whether this process hands a call of `tool` to its host. `caller_side`
    /// is the registration split's answer for the tool
    /// ([`crate::runs_in_caller`]).
    ///
    /// A confined holder forwards every host-run tool and never runs one
    /// here, route or no route. An unconfined holder forwards a
    /// decision-channel callback while it holds the route, and runs
    /// everything else, and that too without the route, itself.
    pub fn forwards(self, tool: &str, caller_side: bool) -> bool {
        match self {
            Self::Confined => !caller_side,
            Self::Unconfined => is_decision_callback_tool(tool) && holds_host_route(),
        }
    }
}

/// Where the nested `orbit` that forwards a call received it. A hint for the
/// host's audit row; it grants nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HostRouteEntryPoint {
    /// `orbit tool run`.
    #[default]
    Cli,
    /// An MCP `tools/call`.
    Mcp,
}

impl HostRouteEntryPoint {
    /// The frame's `entry_point` spelling.
    pub(super) fn wire_name(self) -> &'static str {
        match self {
            Self::Cli => "cli",
            Self::Mcp => "mcp",
        }
    }
}

/// One tool call a backend descendant hands to its host.
#[derive(Debug)]
pub struct HostRouteCall<'a> {
    /// The tool, or the operation a family call reaches.
    pub tool: &'a str,
    /// The call's input.
    pub input: &'a Value,
    /// The logical workspace this process resolved the call in, or `None`
    /// for a call made outside any workspace. The host runs the call only
    /// when that is the workspace its own runtime serves.
    pub workspace: Option<&'a str>,
    /// Where this process received the call.
    pub entry_point: HostRouteEntryPoint,
    /// This process's key for the call: 1 to 128 ASCII letters, digits, `-`
    /// or `_`. The host records it on the call's audit row, and an unknown
    /// outcome names it, so the row can be found afterwards.
    pub key: &'a str,
    /// How long the whole exchange may take: sending, waiting for a worker
    /// and the call itself.
    pub wait: std::time::Duration,
}

/// What a child said about a call it forwarded, as the host that runs the
/// call receives it. Neither member decides anything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostRoutedCall {
    /// Where the child's nested `orbit` received the call.
    pub entry_point: HostRouteEntryPoint,
    /// The child's key for the call, when it sent one.
    pub key: Option<String>,
}

/// What a forwarded call came back with.
#[derive(Debug)]
pub enum HostRouteOutcome {
    /// The host dispatched the call and wrote its audit row.
    Answered(Result<Value, OrbitError>),
    /// The call never reached the host's dispatch: the route was unusable or
    /// the host refused the request first. The caller audits it.
    Unanswered(OrbitError),
    /// The host accepted the call, or may have, and its answer did not come
    /// back: [`OrbitError::OutcomeUnknown`]. The caller audits that and never
    /// runs or sends the call again.
    OutcomeUnknown(OrbitError),
}

impl From<PluginHostRouteReply> for HostRouteOutcome {
    fn from(reply: PluginHostRouteReply) -> Self {
        match reply {
            PluginHostRouteReply::AnsweredOk { output } => Self::Answered(Ok(output)),
            PluginHostRouteReply::AnsweredRefused { error } => Self::Answered(Err(error.into())),
            PluginHostRouteReply::Unanswered { error } => Self::Unanswered(error.into()),
        }
    }
}

/// Whether the current thread is a host answering a call a plugin backend's
/// child forwarded over its route. Such a call is the child's, so nothing
/// this process's own envelope grants may decide it.
pub fn answering_host_routed_callback() -> bool {
    ROUTED_CALLBACK.with(|routed| routed.borrow().is_some())
}

/// The session the current thread is answering a host-route call for.
pub(super) fn routed_callback_record() -> Option<SessionRecord> {
    ROUTED_CALLBACK.with(|routed| routed.borrow().as_ref().map(|routed| routed.record.clone()))
}

/// Run `call` the way the route runs a call it answers for the session
/// `record` describes. Only a test stands in for the route this way.
#[cfg(all(unix, feature = "test-support"))]
pub(super) fn answer_as<T>(record: &SessionRecord, call: impl FnOnce() -> T) -> T {
    server::run_as(
        &RoutedCallback {
            record: record.clone(),
        },
        call,
    )
}

/// What this process is to the host that wrote the callback credential it
/// holds, or `None` when it holds none.
///
/// The host answering a routed call holds none, whatever its descriptors
/// hold: it resolves the session installed on its thread for that call and
/// must run the call, never forward it again. An ordinary caller holds none
/// either: it may have any file on the credential number.
pub fn callback_holder(
    env: &orbit_common::EnvSnapshot,
    global_root: &Path,
) -> Option<CallbackHolder> {
    if routed_callback_record().is_some() {
        return None;
    }
    let record = super::resolution::credential_from_descriptor(
        env,
        &super::resolution::callback_dir(global_root),
    )?;
    Some(if record.unconfined {
        CallbackHolder::Unconfined
    } else {
        CallbackHolder::Confined
    })
}

/// Whether this process is a confined plugin backend's descendant: the host
/// that spawned the backend owns the stores, runs this process's host-run
/// tools and keeps its reports.
pub fn confined_callback_holder(env: &orbit_common::EnvSnapshot, global_root: &Path) -> bool {
    callback_holder(env, global_root) == Some(CallbackHolder::Confined)
}

/// Whether `tool` is a decision-channel callback, which every backend's
/// child hands to its host.
pub fn is_decision_callback_tool(tool: &str) -> bool {
    DECISION_CALLBACK_TOOLS.contains(&tool)
}

/// Whether a session with the ceiling `effective_tools` has any tool call
/// for its host: any tool at all when the backend is confined, a
/// decision-channel callback when it is not.
#[cfg_attr(
    not(unix),
    allow(dead_code, reason = "non-unix builds open no host route")
)]
pub(super) fn ceiling_reaches_host(effective_tools: &[String], unconfined: bool) -> bool {
    if unconfined {
        DECISION_CALLBACK_TOOLS
            .iter()
            .any(|tool| orbit_types::workflow::tool_allowed(tool, effective_tools))
    } else {
        !effective_tools.is_empty()
    }
}

/// Whether this process holds a host route on its inherited descriptor.
#[cfg(unix)]
fn holds_host_route() -> bool {
    transport::descriptor_is_datagram_socket(PLUGIN_HOST_ROUTE_FD)
}

/// No other platform inherits descriptors, so no process holds a route.
#[cfg(not(unix))]
fn holds_host_route() -> bool {
    false
}

/// No other platform inherits descriptors, so there is no route to forward
/// on and the call is refused.
#[cfg(not(unix))]
pub fn forward_host_routed_callback(call: HostRouteCall<'_>) -> HostRouteOutcome {
    HostRouteOutcome::Unanswered(OrbitError::PolicyDenied(format!(
        "'{}' runs only on the host that started this plugin backend, and this platform has no \
         host route",
        call.tool
    )))
}

/// No other platform inherits descriptors, so there is no route to report on.
#[cfg(not(unix))]
pub fn report_on_host_route(_report: &Value, _wait: std::time::Duration) -> Result<(), OrbitError> {
    Err(OrbitError::Execution(
        "this platform has no plugin host route to report an invocation on".to_string(),
    ))
}

/// No other platform inherits descriptors, so the host route is unreachable.
#[cfg(not(unix))]
pub fn recheck_run_binding_on_host_route(
    _invocation_id: &str,
) -> orbit_types::workflow::RunBindingRecheckDecision {
    orbit_types::workflow::RunBindingRecheckDecision::refuse(
        orbit_types::workflow::RunBindingRecheckReason::Unreachable,
    )
}
