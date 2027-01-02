//! Long-lived `orbit` processes: detached job workers, run observation,
//! signal handling, `web serve` and self-update.
//!
//! One integration-test binary per area keeps link cost down; add a module
//! here rather than a new top-level `tests/*.rs` file
//! (`docs/design-patterns/test_strategy.md`).

// Integration fixtures unwrap setup invariants.
#![allow(clippy::expect_used, clippy::unwrap_used)]

orbit_common::isolate_test_process!();

#[path = "../support/bound_server.rs"]
mod bound_server;
#[path = "../support/child_guard.rs"]
mod child_guard;
#[cfg(target_os = "linux")]
mod clock_launch_env;
mod env_pass_warning;
#[path = "../support/fixture_crew.rs"]
mod fixture_crew;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "../support/generation_fixture.rs"]
mod generation_fixture;
mod generation_participation;
mod generation_pin;
#[path = "../support/git_repo.rs"]
mod git_repo;
#[cfg(unix)]
#[path = "../support/isolated_test.rs"]
mod isolated_test;
mod job_resume_detached;
#[cfg(unix)]
mod old_command_name;
mod run_observation;
mod server_readiness;
/// The CLI's short UTC time form, so expected human text follows the clock.
#[expect(
    dead_code,
    reason = "this binary uses only some of the shared timestamp helpers"
)]
#[path = "../../src/output/common/timestamp.rs"]
mod short_time;
mod supervised_parent_signal;
mod update;
#[cfg(unix)]
mod web_fixture_io;
mod web_serve_handover;
mod web_serve_root;
mod web_serve_shutdown;
#[cfg(unix)]
#[path = "../support/workflow_gate.rs"]
mod workflow_gate;
mod worktree_resolution;
