//! Orchestration for `backend: cli` agent subprocess dispatch.

mod antigravity_usage;
mod completion;
mod continuation;
mod dispatch;
mod entry;
mod environment;
mod evidence;
mod limit;
mod policy;
mod prepare;
mod response_correction;
mod skills;

pub(crate) use continuation::run_cli_backend_for_step;
pub(crate) use dispatch::CliDispatchContext;
pub use entry::run_cli_backend;
pub(crate) use environment::provider_child_environment;
pub use environment::{CLAUDE_WORKER_CREDENTIAL_REMEDY, claude_worker_credential_held};
pub use limit::record_direct_provider_usage;
pub use policy::activity_tool_policy_env;

#[cfg(feature = "test-support")]
pub use continuation::with_cli_continuation_clock;
#[cfg(feature = "test-support")]
pub use policy::{ComposedActivityToolPolicy, composed_activity_tool_policy};
