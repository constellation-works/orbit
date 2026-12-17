//! The public tool surface: builtin definitions and MCP schemas, GitHub log
//! goldens, plugin loading, and proc-spawn and external-tool lockdown.
//!
//! One integration-test binary per area keeps link cost down; add a module
//! here rather than a new top-level `tests/*.rs` file
//! (`docs/design-patterns/test_strategy.md`).

// Integration fixtures unwrap setup invariants.
#![allow(clippy::expect_used, clippy::unwrap_used)]

mod artifact_admission;
mod domain_admission;
mod external_tool_lockdown;
#[cfg(unix)]
mod github_auth_environment;
#[cfg(unix)]
mod github_forge_read;
#[cfg(unix)]
mod github_log_cache;
#[cfg(unix)]
mod github_quota;
#[cfg(unix)]
mod github_quota_attribution;
#[cfg(unix)]
mod github_quota_delivery_reserve;
mod mcp_definitions;
mod plugin_admission;
mod plugin_build;
#[cfg(unix)]
mod plugin_environment;
mod plugin_loader;
#[cfg(unix)]
mod plugin_mcp_backend;
mod plugin_page;
#[cfg(unix)]
mod plugin_source_admission;
mod proc_spawn_lockdown;
mod proc_spawn_timeout;
mod program_admission;
mod public_tool_surface;
mod tool_families;
mod working_directory;
