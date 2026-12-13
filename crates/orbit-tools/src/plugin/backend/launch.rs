//! The one place a plugin backend child is confined and started.
//!
//! The `exec` backend (one process per call) and the `mcp` backend (one
//! long-lived server per caller context) must hand their child exactly the
//! same boundary: environment, callback session, application binding,
//! brokered or standard sandbox profile, host route and pid binding. Keeping
//! the sequence here means a confinement fix cannot reach one backend and
//! miss the other.

use orbit_common::process::OwnedChild;
use orbit_exec::{EnvironmentMode, StdinMode};

use super::*;

/// A backend child that is fully confined and validated but not yet started.
///
/// Holds the live [`PluginCallbackSession`] the child's profile borrows its
/// descriptors from, so it must outlive the spawn and, for `mcp`, the child.
pub(crate) struct PreparedPluginLaunch {
    callback: PluginCallbackSession,
    sandbox: PluginSandboxProfile,
    request: ExecRequest,
}

impl PreparedPluginLaunch {
    /// Start the child and bind its pid to the callback session.
    ///
    /// The child is owned before `bind_pid` runs, so a failed bind kills it
    /// rather than leaking it.
    pub(crate) fn spawn_bound(&mut self) -> Result<OwnedChild, OrbitError> {
        // Landlock and seatbelt bind the inodes present at spawn. Pin first,
        // while this process is still unconfined, so a missing WAL sidecar is
        // created here and stays linked until the session drops with the child.
        if !self.sandbox.unsandboxed {
            self.callback
                .pin_granted_sqlite_stores(&self.sandbox.write_files)?;
        }
        let child = OwnedChild::from_spawned(self.sandbox.spawn(&self.request)?);
        self.callback.bind_pid(child.pid())?;
        Ok(child)
    }

    /// The callback session, for a caller that keeps it for the child's
    /// lifetime.
    pub(crate) fn into_callback(self) -> PluginCallbackSession {
        self.callback
    }
}

impl PluginBackendSpec {
    /// Mint the callback session, compile the sandbox profile and validate
    /// the request for one child started from `cwd`.
    ///
    /// `tool_name` is the exec call's tool and `None` for a shared mcp
    /// server. `timeout_ms` and `stdin_mode` are the only per-backend parts
    /// of the request.
    pub(crate) fn prepare_launch(
        &self,
        ctx: &ToolContext,
        cwd: &str,
        tool_name: Option<&str>,
        timeout_ms: Option<u64>,
        stdin_mode: StdinMode,
    ) -> Result<PreparedPluginLaunch, OrbitError> {
        let mut environment = if self.program_grant_store.0.is_some() {
            // Refresh publishes the links under the namespace lock. Do not
            // republish this snapshot after a newer refresh may have run.
            self.diagnostic_child_environment(ctx, cwd, tool_name)?
        } else {
            self.child_environment(ctx, cwd, tool_name)?
        };
        // Minted before the profile is compiled: the child is granted a read
        // rule on this one record, and a Landlock rule binds the inode that
        // exists when it is compiled.
        //
        // The session carries the intersection the caller's call (exec) or
        // session key (mcp) agrees on, which is what bounds the child's
        // callbacks [ORB-12801].
        let mut callback = PluginCallbackSession::mint(
            &self.global_root,
            &self.provenance,
            &self.allowed_tools(ctx),
        )?;
        callback.stamp_env(&mut environment);
        // A call the broker runs for an agent is held to that agent's
        // profile as well as the plugin's (design
        // `docs/design/plugins/specs/agent-call-broker.md` §5).
        let profile = match &ctx.brokered_caller {
            Some(caller) => self.brokered_sandbox_profile(&ctx.env, caller)?,
            None => self.sandbox_profile(&ctx.env, ctx.workspace_root.as_deref())?,
        };
        callback.bind_spawn_context(ctx, profile.unsandboxed)?;
        if let Some(invocation) = ctx
            .run_binding_invocation
            .as_ref()
            .filter(|invocation| invocation.plugin == self.provenance.name)
        {
            match tool_name {
                Some(operation) if invocation.operation == operation => {
                    callback.enable_bound_host_route(Some(invocation.clone()));
                }
                None => {
                    callback.enable_bound_host_route(None);
                }
                Some(_) => {}
            }
        }
        // Decision-channel callbacks and pre-commit run-binding rechecks run
        // on the spawning host over the authenticated host route.
        callback.open_host_route(ctx.orbit_host.as_ref())?;
        let sandbox = profile.with_callback_session(&callback);
        let request = ExecRequest {
            program: self.command.to_string_lossy().into_owned(),
            args: self.args.clone(),
            current_dir: Some(cwd.to_string()),
            timeout_ms,
            stdin_mode,
            environment_mode: EnvironmentMode::ClearAndSet(environment),
            debug: false,
        };
        sandbox.validate(&request)?;
        Ok(PreparedPluginLaunch {
            callback,
            sandbox,
            request,
        })
    }
}
