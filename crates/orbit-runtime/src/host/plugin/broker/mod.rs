//! The per-run host broker for agent-initiated plugin calls
//! (`docs/design/plugins/specs/agent-call-broker.md`).
//!
//! The `orbit job run-pipeline-worker` process that runs a sandboxed agent
//! step starts one broker before spawning the provider and drops it when the
//! provider exits. The server owns the socket, kernel peer authentication,
//! the wire protocol and its limits, and teardown; each authenticated,
//! well-formed request is handed to the run's [`BrokerDispatch`], which runs
//! it through the host's audited plugin dispatch under the run's own
//! authority.

mod client;
mod protocol;
mod server;
mod socket;

use cw_sandbox::broker::{Anchor, Limits, Server};
use orbit_common::OrbitError;
use orbit_engine::PluginBrokerHandle;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::base::policy;
use crate::base::policy::{
    DECISION_ANSWER_OPERATION_ID, TASK_RECOVER_CLAIM_OPERATION_ID, TASK_REPILOT_OPERATION_ID,
    TASK_REQUEUE_OPERATION_ID, TASK_RESUME_DELIVERY_OPERATION_ID, WORKFLOW_LAND_OPERATION_ID,
    WORKFLOW_REFRESH_OPERATION_ID, WORKFLOW_SHIP_OPERATION_ID,
};
use server::RunHandler;
use socket::broker_error;

pub use client::{
    ForwardCallError, PipelineWaitCheck, call_state, forward_call_with_status, pipeline_wait_check,
    refuse_unbrokered_call, refuse_unbrokered_host_read, report_invocation,
};
pub use orbit_tools::runs_in_caller;
pub use protocol::{
    BrokerRequest, CALL_STATE_TOOL, EntryPoint, INVOCATION_REPORT_TOOL, InvocationReport,
    RequestKind,
};
pub use socket::sweep_orphaned;

/// One set of built-in tools a broker runs besides plugin tools (design §3):
/// the read-only `github.*` discovery surface (CI runs, pull requests and a
/// pull request's delivery evidence, tags and a branch's required checks). The other is a claimed
/// worker's owner calls, `orbit_types::tool::CLAIMED_OWNER_TOOLS`. Each runs `gh` with the host
/// account's credentials, which every agent sandbox masks, so a confined
/// agent can reach them only through the host. The list is closed: nothing
/// that changes GitHub is ever brokered.
const HOST_CREDENTIALED_READS: [&str; 9] = [
    "github.auth.status",
    "github.pr.delivery",
    "github.pr.list",
    "github.pr.state",
    "github.ref.checks",
    "github.run.list",
    "github.run.logs",
    "github.run.view",
    "github.tag.list",
];

/// The built-in a sandboxed resident cycle starts a leaf run through. The
/// broker submits it on the host, so the leaf's worker starts beside the
/// cycle's read-only sandbox instead of inside it, where it could neither write
/// its worktree nor start its own agent sandbox.
pub const BROKERED_RESIDENT_SHIP_TOOL: &str = WORKFLOW_SHIP_OPERATION_ID;

/// The built-in a sandboxed resident cycle escalates through. The broker raises
/// it on the host, because the raise takes a workspace-wide lock in `.orbit`,
/// which the cycle's sandbox mounts read-only.
pub const BROKERED_RESIDENT_RAISE_TOOL: &str = "orbit.decision.raise";

/// The built-in a sandboxed resident cycle lands a delivery through. The broker
/// runs it on the host, because the merge needs the host's `gh` credentials.
pub const BROKERED_RESIDENT_LAND_TOOL: &str = WORKFLOW_LAND_OPERATION_ID;

/// The built-in a sandboxed resident cycle refreshes a delivery pull request
/// through. The broker runs it on the host, because updating the PR branch
/// needs the host's git/forge credentials.
pub const BROKERED_RESIDENT_REFRESH_TOOL: &str = WORKFLOW_REFRESH_OPERATION_ID;

/// The built-in a resident cycle moves a task to `done` through. Only that move
/// is brokered ([`is_brokered_resident_completion`]): the guard asks the forge,
/// with the host's `gh` credentials, whether the task's pull request is open.
pub const BROKERED_RESIDENT_TASK_UPDATE_TOOL: &str = "orbit.task.update";

/// The built-in a sandboxed resident cycle re-pilots a task through. The broker
/// submits it on the host for the same reason as a ship: the pilot's worker
/// must start beside the cycle's read-only sandbox, not inside it.
pub const BROKERED_RESIDENT_REPILOT_TOOL: &str = TASK_REPILOT_OPERATION_ID;

/// The built-in a sandboxed resident cycle requeues a held delivery through.
/// The broker runs it on the host beside the cycle's read-only sandbox, where
/// the held task's preserved candidate and its run state can be written.
pub const BROKERED_RESIDENT_REQUEUE_TOOL: &str = TASK_REQUEUE_OPERATION_ID;

/// The built-in a resident cycle starts a recovery leaf through.
pub const BROKERED_RESIDENT_RESUME_DELIVERY_TOOL: &str = TASK_RESUME_DELIVERY_OPERATION_ID;

/// The built-in a resident cycle holding `recover` recovers an expired claim
/// with no live run through. The broker runs it on the host, where the
/// owner's claim journal and the task it fences are written.
pub const BROKERED_RESIDENT_RECOVER_CLAIM_TOOL: &str = TASK_RECOVER_CLAIM_OPERATION_ID;

/// The built-in a resident cycle answers a qualifying final-recovery triage
/// request through. The broker runs it on the host, where the answer's task
/// lock and its effects are written; the tool stays inactive for every other
/// agent.
pub const BROKERED_RESIDENT_ANSWER_TOOL: &str = DECISION_ANSWER_OPERATION_ID;

/// Executes one authenticated request for the run a broker serves.
///
/// The implementation holds the run's dispatch record, so everything that
/// decides authority — task, job run, activity policy, agent profile — comes
/// from the host, never from `request`. `peer_pid` is the authenticated
/// caller's PID, recorded on the call's audit row.
pub trait BrokerDispatch: Send + Sync {
    /// Run the call. `Ok` carries the backend's `output` only; an error is
    /// rendered as the §4.3 error response.
    fn call(
        &self,
        request: BrokerRequest,
        peer_pid: u32,
        cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<Value, OrbitError>;

    /// Run the call, also reporting the resident ledger key when a
    /// ledgered write was admitted before it failed or was refused.
    /// The default reports no key; only the host dispatch that runs the
    /// resident cycle guard overrides this.
    fn call_with_action_key(
        &self,
        request: BrokerRequest,
        peer_pid: u32,
        cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> (Result<Value, OrbitError>, Option<String>) {
        (self.call(request, peer_pid, cancelled), None)
    }

    /// Answer one status check of a wait whose loop runs in the caller. The
    /// default refuses; only the host dispatch that serves a run answers.
    fn pipeline_wait_check(
        &self,
        request: BrokerRequest,
        peer_pid: u32,
    ) -> Result<Value, OrbitError> {
        let _ = peer_pid;
        Err(OrbitError::PolicyDenied(format!(
            "this broker does not answer status checks of '{}'",
            request.tool
        )))
    }

    /// Answer what is known of the run's keyed calls: the one `request`'s
    /// input names by `key`, or the newest. Only the run's own claims are
    /// read. The default refuses; only the host dispatch that serves a run
    /// answers.
    fn call_state(&self, request: BrokerRequest, peer_pid: u32) -> Result<Value, OrbitError> {
        let _ = (request, peer_pid);
        Err(OrbitError::PolicyDenied(
            "this broker does not answer call state reads".to_string(),
        ))
    }

    /// Store the caller's report of one invocation that ran in the caller,
    /// apart from the audit rows, once per run and key. The default refuses;
    /// only the host dispatch that serves a run stores one.
    fn invocation_report(
        &self,
        request: BrokerRequest,
        peer_pid: u32,
    ) -> Result<Value, OrbitError> {
        let _ = (request, peer_pid);
        Err(OrbitError::PolicyDenied(
            "this broker does not store invocation reports".to_string(),
        ))
    }
}

/// One run's broker. Dropping it stops the listener, cancels and joins the
/// calls it admitted, and removes the socket and its directory.
pub struct PluginBroker {
    /// Taken only by [`Drop`], which reports a directory it had to leave.
    server: Option<Server>,
    socket: PathBuf,
    run_id: String,
}

impl PluginBroker {
    /// Bind this run's socket under `global_root` and start listening,
    /// answering requests through `dispatch`. Every connection is refused
    /// until [`PluginBrokerHandle::bind_sandbox`] names the sandbox.
    pub fn start(
        global_root: &Path,
        run_id: &str,
        dispatch: Arc<dyn BrokerDispatch>,
    ) -> Result<Self, OrbitError> {
        Self::start_within(global_root, run_id, dispatch, server::limits())
    }

    fn start_within(
        global_root: &Path,
        run_id: &str,
        dispatch: Arc<dyn BrokerDispatch>,
        limits: Limits,
    ) -> Result<Self, OrbitError> {
        let handler = Arc::new(RunHandler::new(dispatch, run_id));
        let server =
            Server::bind(socket::create(global_root)?, handler, limits).map_err(broker_error)?;
        let socket = server.socket().to_path_buf();
        Ok(Self {
            server: Some(server),
            socket,
            run_id: run_id.to_string(),
        })
    }

    /// Accept this process and its descendants, as a test that runs the
    /// broker without a sandbox needs. Weaker than a sandbox's anchor.
    #[cfg(any(test, feature = "test-support"))]
    pub fn bind_own_process(&self) -> Result<(), OrbitError> {
        self.anchor(Anchor::for_ancestor(std::process::id()))
    }

    /// Accept only peers inside `anchor`, or nobody when there is none.
    fn anchor(&self, anchor: Result<Anchor, cw_sandbox::Error>) -> Result<(), OrbitError> {
        let Some(server) = &self.server else {
            return Ok(());
        };
        match anchor {
            Ok(anchor) => {
                server.anchor(anchor);
                Ok(())
            }
            Err(error) => {
                server.refuse_all();
                Err(broker_error(error))
            }
        }
    }
}

impl Drop for PluginBroker {
    fn drop(&mut self) {
        if let Some(Err(error)) = self.server.take().map(Server::shutdown) {
            tracing::warn!(
                target: "orbit.plugin_broker",
                run_id = %self.run_id,
                error = %broker_error(error),
                "could not remove the plugin broker socket directory"
            );
        }
    }
}

impl PluginBrokerHandle for PluginBroker {
    fn socket_path(&self) -> &Path {
        &self.socket
    }

    fn bind_sandbox(&self, sandbox_pid: u32) -> Result<(), OrbitError> {
        if self.server.is_none() {
            return Ok(());
        }
        self.anchor(Anchor::for_sandbox(sandbox_pid))
    }
}

impl crate::Host {
    /// Each provider launch owns its socket and peer anchor until teardown.
    pub fn plugin_broker(
        &self,
        run_id: &str,
        dispatch: Arc<dyn BrokerDispatch>,
    ) -> Result<PluginBroker, OrbitError> {
        PluginBroker::start(&self.base().global_root(), run_id, dispatch)
    }
}

/// Whether `tool` is a built-in read the broker runs on the host.
pub fn is_host_credentialed_read(tool: &str) -> bool {
    HOST_CREDENTIALED_READS.contains(&tool)
}

/// Whether `tool` is a built-in the broker runs for a resident cycle's run,
/// whatever its input.
pub fn is_brokered_resident_tool(tool: &str) -> bool {
    tool == BROKERED_RESIDENT_SHIP_TOOL
        || tool == BROKERED_RESIDENT_RAISE_TOOL
        || tool == BROKERED_RESIDENT_LAND_TOOL
        || tool == BROKERED_RESIDENT_REFRESH_TOOL
        || tool == BROKERED_RESIDENT_REPILOT_TOOL
        || tool == BROKERED_RESIDENT_REQUEUE_TOOL
        || policy::resident_workspace_write_right(tool).is_some()
        || policy::is_resident_act_route_operation(tool)
        || tool == BROKERED_RESIDENT_RECOVER_CLAIM_TOOL
        || tool == BROKERED_RESIDENT_ANSWER_TOOL
}

/// Whether this call is a resident cycle's move of a task to `done`.
pub fn is_brokered_resident_completion(tool: &str, input: &serde_json::Value) -> bool {
    tool == BROKERED_RESIDENT_TASK_UPDATE_TOOL
        && input
            .get("status")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|status| status.trim() == "done")
}

#[cfg(test)]
mod tests;
