//! How the `orbit` binary renders: `--help` and list goldens, `--json` and
//! `--format` contracts, table layout and error reporting.
//!
//! One integration-test binary per area keeps link cost down; add a module
//! here rather than a new top-level `tests/*.rs` file
//! (`docs/design-patterns/test_strategy.md`).

// Integration fixtures unwrap setup invariants.
#![allow(clippy::expect_used, clippy::unwrap_used)]

orbit_common::isolate_test_process!();

mod browser_kit;
mod completion;
mod config_show_width;
#[cfg(unix)]
mod detail_recovery;
#[cfg(unix)]
mod diagnostic_prose;
mod doctor;
mod error_output;
mod experiment_readout;
#[path = "../support/git_repo.rs"]
mod git_repo;
mod global_json;
mod help_examples;
mod help_goldens;
mod help_skips_log_io;
#[path = "../support/isolated_test.rs"]
mod isolated_test;
mod json_output_stability;
mod log_path;
#[cfg(unix)]
mod log_tail;
mod machine_readable_confirmations;
#[path = "../support/output.rs"]
mod output;
mod output_goldens;
mod table_rendering;
#[path = "../support/task_workspace.rs"]
mod task_workspace;
