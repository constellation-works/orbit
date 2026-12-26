//! Tools, plugins and skills through the built `orbit` binary: listing,
//! lifecycle, `tool run` audit, plugin command groups, secrets and the broker
//! sandbox.
//!
//! One integration-test binary per area keeps link cost down; add a module
//! here rather than a new top-level `tests/*.rs` file
//! (`docs/design-patterns/test_strategy.md`).

// Integration fixtures unwrap setup invariants.
#![allow(clippy::expect_used, clippy::unwrap_used)]

orbit_common::isolate_test_process!();

mod artifact_source_cwd;
#[cfg(unix)]
#[path = "../support/bound_server.rs"]
mod bound_server;
#[cfg(unix)]
#[path = "../support/child_guard.rs"]
mod child_guard;
mod claimed_recovery_launch_sandbox;
mod claimed_review_bridge_sandbox;
#[cfg(target_os = "linux")]
#[path = "../support/confined_answer.rs"]
mod confined_answer;
mod decision_channel_sandbox;
#[path = "../support/fixture_crew.rs"]
mod fixture_crew;
#[path = "../support/git_repo.rs"]
mod git_repo;
mod github_broker_sandbox;
mod github_capability_preflight;
mod github_run_list_workflow;
#[path = "../support/isolated_cli_fixture.rs"]
mod isolated_cli_fixture;
#[path = "../support/isolated_test.rs"]
mod isolated_test;
mod plugin_broker_sandbox;
mod plugin_child_cli_surface;
mod plugin_cli_fixture;
mod plugin_cli_group;
mod plugin_friction_sandbox;
mod plugin_hook_workspace_probe;
mod plugin_host_route;
mod plugin_secrets;
mod proc_spawn_managed;
mod resident_error_key;
mod run_broker_cli_surface;
/// The CLI's short UTC time form, so expected human text follows the clock.
#[expect(
    dead_code,
    reason = "this binary uses only some of the shared timestamp helpers"
)]
#[path = "../../src/output/common/timestamp.rs"]
mod short_time;
mod skill_lifecycle_cli;
#[path = "../support/tool_input_hints.rs"]
mod tool_input_hint_cases;
mod tool_input_hints;
mod tool_lifecycle_cli;
mod tool_list;
mod tool_run_audit;
mod tool_run_audit_warning;
