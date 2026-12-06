mod argv;
mod auth_probe;
mod envelope;
mod image_input;
mod inspection;
mod launcher;
mod orchestrator;
mod plugin_broker;
mod prompt_file;
mod response_diagnostics;
/// Compatibility re-export shim for `crate::sandbox_spawn`, kept for
/// `cli_runner` internals while callers migrate (retiring the shim is a
/// follow-up).
mod spawn;
mod spawn_diagnostics;
mod stdout_preview;
mod supervisor;

pub(crate) use orchestrator::CliDispatchContext;

#[cfg(feature = "test-support")]
pub use orchestrator::{ComposedActivityToolPolicy, composed_activity_tool_policy};
#[cfg(feature = "test-support")]
pub use spawn::with_bwrap_probe_unavailable;
#[cfg(feature = "test-support")]
pub use supervisor::with_cli_supervision_clock;

#[cfg(test)]
mod tests;

pub use auth_probe::{AuthProbeOutcome, auth_credential_source, run_auth_probe};
pub(super) use envelope::task_id_from_input;
pub use inspection::is_source_inspection_checkout;
pub use launcher::{MissingLauncher, locate_provider_launcher, missing_launcher_in};
pub(crate) use orchestrator::run_cli_backend_for_step;
pub use orchestrator::{
    CLAUDE_WORKER_CREDENTIAL_REMEDY, activity_tool_policy_env, claude_worker_credential_held,
    run_cli_backend,
};
