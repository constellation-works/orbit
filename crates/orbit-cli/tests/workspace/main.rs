//! Workspace and machine setup through the built `orbit` binary: init,
//! registration and selection, sync, routines, sweeps and worktree GC routing.
//! `agent_rules`, `doctor_runtime` and `layout_version` call the exported
//! `orbit_cmd` guide injector, doctor and migration entry points directly.
//!
//! One integration-test binary per area keeps link cost down; add a module
//! here rather than a new top-level `tests/*.rs` file
//! (`docs/design-patterns/test_strategy.md`).

// Integration fixtures unwrap setup invariants.
#![allow(clippy::expect_used, clippy::unwrap_used)]

orbit_common::isolate_test_process!();

mod agent_rules;
mod ambient_authority_isolation;
#[path = "../support/bound_server.rs"]
mod bound_server;
mod build_identity;
// ChildGuard has a portable kill/wait fallback; its Unix signals and process
// groups are guarded inside the shared module, as in the process binary.
#[path = "../support/child_guard.rs"]
mod child_guard;
mod config_set_root;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod deployment_gc;
mod doctor_artifact_blob;
#[cfg(unix)]
mod doctor_confirm;
mod doctor_providers_tool_telemetry;
#[cfg(unix)]
mod doctor_quota_notice;
mod doctor_runtime;
mod doctor_tracked_file;
#[path = "../support/fixture_crew.rs"]
mod fixture_crew;
mod generation_root;
mod git_fixture_isolation;
#[path = "../support/git_repo.rs"]
mod git_repo;
#[cfg(unix)]
mod host_dashboard;
#[cfg(unix)]
mod host_fleet;
#[cfg(unix)]
mod host_registry;
#[cfg(unix)]
mod host_routing;
mod init_force_identity;
mod init_human_crew;
mod init_interactive_stdin;
#[cfg(all(target_os = "linux", target_endian = "little"))]
mod init_linux_sandbox;
mod init_minted_prefix;
mod init_non_git_refusal;
mod init_task_id_start;
mod init_workspace_seed;
#[path = "../support/isolated_cli_fixture.rs"]
mod isolated_cli_fixture;
mod isolated_home;
#[path = "../support/isolated_test.rs"]
mod isolated_test;
mod layout_version;
mod migrate_observation_log;
mod readiness_report;
mod replica_routines;
mod routine_root;
#[path = "../support/routine_runs.rs"]
mod routine_runs;
mod routine_state_seed;
mod run_profiles;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod scratch_gc;
/// The CLI's short UTC time form, so expected human text follows the clock.
#[expect(
    dead_code,
    reason = "short_utc_str is unused now that host_routing brackets clocks with short_utc_str_at"
)]
#[path = "../../src/output/common/timestamp.rs"]
mod short_time;
#[cfg(unix)]
mod store_gc;
mod sweep_root;
mod sweep_workspace;
#[cfg(unix)]
mod teardown_retry;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod tmp_gc;
#[cfg(unix)]
#[path = "../support/workflow_gate.rs"]
mod workflow_gate;
mod workspace_preset;
mod workspace_rebind;
#[cfg(unix)]
mod workspace_register_dashboard;
#[cfg(unix)]
mod workspace_rename;
mod workspace_selector;
mod workspace_ship_mode;
mod workspace_source_remote;
mod workspace_sync;
mod workspace_sync_all;
mod worktree_gc_routing;
