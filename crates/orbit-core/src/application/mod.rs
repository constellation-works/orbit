//! Domain operations the runtime exposes over one workspace and its host.
//!
//! Each submodule owns one operation group. [`crate::OrbitRuntime`] opens
//! them; CLI, web, and command adapters call that surface. Process entry
//! and root bootstrap live outside this module.
//!
//! - Tasks and delivery: `task_bundle`, `workflow`, `operator_input` (task
//!   operations live in `crate::app::task`).
//! - Automation: `seeding_policy`.
//! - Agents and runs: `executor`, `vision_probe`, `statistics`.
//! - Tool names: `tool_name_migration`.
//! - Workspace, host, and stores: `host_labels`, `change_watch`,
//!   `store_opener`.
//! - Policy: `application_authority`, `contracts`,
//!   `pilot_note`, `tag_instructions`.
//! - `test_support` and `tests` are compiled only for tests.

mod application_authority;
pub mod change_watch;
pub mod contracts;
pub(crate) mod executor;
pub(crate) mod host_labels;
pub mod operator_input;

pub(crate) mod pilot_note;

pub mod seeding_policy;
pub(crate) mod statistics;
pub mod store_opener;
pub(crate) mod tag_instructions;
pub mod task_bundle;

pub(crate) mod tool_name_migration;
pub mod vision_probe;
pub(crate) mod workflow;

// The env variant's only caller is the Linux-only process-cleanup test, so
// its re-export carries the same target gate.
#[cfg(all(test, target_os = "linux"))]
pub(crate) use tests::application::run_isolated_test_with_env;
// Mutable adapter fixtures share the application fixtures' isolation launcher.
#[cfg(test)]
pub(crate) use tests::application::run_isolated_test;

/// Audit identity used for system-initiated (non-agent) mutations.
/// `pub` because the direct v2 activity runner moved to `orbit-cmd`
/// [ORB-10016] and stamps the same identity.
pub const SYSTEM_AUDIT_IDENTITY: &str = "system";

#[cfg(test)]
pub(crate) mod test_support;

#[cfg(test)]
mod tests;
