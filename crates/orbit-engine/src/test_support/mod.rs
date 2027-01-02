//! Scoped hooks and capability fixtures for engine tests.

#[doc(hidden)]
pub mod host;

pub use crate::activity_job::cli_runner::{
    ComposedActivityToolPolicy, composed_activity_tool_policy, with_cli_continuation_clock,
    with_cli_supervision_clock, with_source_inspection_fetch_deadline,
};
pub use crate::activity_job::job_executor::loop_clock::with_loop_clock;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use crate::executor::automation::vcs::with_host_target_removal_hook;
#[cfg(unix)]
pub use crate::executor::automation::vcs::{StateReadBoundary, with_state_read_hook};
pub use crate::executor::automation::vcs::{
    with_prerequisite_clock, with_remote_probe_backoff, with_vcs_retry_wait,
    with_worktree_setup_fetch_limits,
};
pub use crate::executor::automation::{
    collect_ci_evidence, git_commit, handoff_land, local_shell,
    prepare_landing_push_completion_hold_for_head, push_batch_changes,
    push_batch_changes_with_prepare, task_complete,
};
pub use crate::impl_test_host;
pub use crate::sandbox_spawn::with_bwrap_probe_unavailable;
#[cfg(target_os = "linux")]
pub use crate::sandbox_spawn::with_post_run_guard_without_user_namespace;

/// The identity envelope a managed agent run carries, as a fixture's
/// `PluginBrokerRun::envelope`: the managed marker, `run_id` as its run and
/// `task_id`, when bound, as its task. A broker serves an ordinary call only
/// for a run whose envelope says it is managed.
pub fn managed_run_envelope(run_id: &str, task_id: Option<&str>) -> Vec<(String, String)> {
    use orbit_common::env_vars::{ORBIT_MANAGED_RUN_CONTEXT, ORBIT_RUN_ID, ORBIT_TASK_ID};
    [
        (ORBIT_MANAGED_RUN_CONTEXT, Some("1")),
        (ORBIT_RUN_ID, Some(run_id)),
        (ORBIT_TASK_ID, task_id),
    ]
    .into_iter()
    .filter_map(|(name, value)| value.map(|value| (name.to_string(), value.to_string())))
    .collect()
}
