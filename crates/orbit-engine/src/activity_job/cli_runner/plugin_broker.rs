//! The per-run plugin broker around one sandboxed provider launch.
//!
//! The host binds the broker before the provider is spawned, anchors its peer
//! authentication to the spawned sandbox, and tears it down when the provider
//! exits (`docs/design/plugins/specs/agent-call-broker.md` §3). The agent
//! sandbox grants no Orbit store, so the broker is the only way the provider's
//! Orbit calls can change one: a launch whose broker cannot be bound is
//! refused instead of started without it.

use orbit_types::workflow::ExecutorSandboxKind;

use crate::activity_job::dispatcher::{DispatchError, ResolvedSandbox};
use crate::context::{PLUGIN_BROKER_ENV, PluginBrokerHandle, PluginBrokerRun, RunLifecycle};

/// This launch's broker, if one bound. Dropping it stops the listener and
/// cancels admitted calls, reclaims backend sessions and removes the socket,
/// so every return path out of the step tears it down.
pub(super) struct RunPluginBroker {
    handle: Option<Box<dyn PluginBrokerHandle>>,
    run_id: String,
}

impl RunPluginBroker {
    /// Start the host's broker when the provider runs under an agent sandbox,
    /// serving the run `run` describes. An unsandboxed launch gets none
    /// (design §7).
    ///
    /// # Errors
    ///
    /// A sandboxed launch is refused when the host cannot bind its broker, or
    /// when the run has no worktree to confine a brokered backend to: the
    /// provider could change no Orbit record without one.
    pub(super) fn start(
        host: &(impl RunLifecycle + ?Sized),
        run_id: &str,
        run: Option<&PluginBrokerRun>,
        sandbox: Option<&ResolvedSandbox>,
    ) -> Result<Self, DispatchError> {
        let sandboxed = sandbox.is_some_and(|sandbox| {
            matches!(
                sandbox.kind,
                ExecutorSandboxKind::LinuxBwrap | ExecutorSandboxKind::MacosSandboxExec
            )
        });
        let handle = match run {
            _ if !sandboxed => None,
            Some(run) => host.start_plugin_broker(run).map_err(|error| {
                DispatchError::CliInvocationFailed(format!(
                    "start the run's broker for the sandboxed provider: {error}"
                ))
            })?,
            None => {
                return Err(DispatchError::CliInvocationPermanent(
                    "the run has no worktree to confine its broker's plugin backends to, so the \
                     sandboxed provider is not started"
                        .to_string(),
                ));
            }
        };
        Ok(Self {
            handle,
            run_id: run_id.to_string(),
        })
    }

    /// The `ORBIT_PLUGIN_BROKER` entry for the agent, present only when the
    /// socket bound.
    pub(super) fn env(&self) -> Option<(String, String)> {
        self.handle.as_ref().map(|handle| {
            (
                PLUGIN_BROKER_ENV.to_string(),
                handle.socket_path().display().to_string(),
            )
        })
    }

    /// Anchor peer authentication to the spawned sandbox. A failure leaves the
    /// broker refusing every connection, so the agent's plugin calls fail
    /// closed while the step itself continues.
    pub(super) fn bind_sandbox(&self, sandbox_pid: u32) {
        let Some(handle) = self.handle.as_ref() else {
            return;
        };
        if let Err(error) = handle.bind_sandbox(sandbox_pid) {
            tracing::warn!(
                target: "orbit.plugin_broker",
                run_id = %self.run_id,
                sandbox_pid,
                cause = %error,
                "plugin broker could not identify this run's sandbox; it refuses every connection"
            );
        }
    }
}
