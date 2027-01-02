//! Compiler-enforced meaning for every top-level CLI command.
//!
//! ADR-0209: command behavior is declared as operation data. The exhaustive
//! [`Commands::operation`](crate::command::Commands::operation) match is the
//! only top-level declaration site for dispatch, runtime bootstrap, audit
//! metadata, JSON error output, and hook error suppression. Adding a
//! [`Commands`](crate::command::Commands) variant therefore requires one new
//! operation arm and the compiler rejects an incomplete registry.

mod declare;
mod dispatch;
mod handler;
mod model;

pub(super) use declare::{
    admin_meta, browser_kit_operation, observation_runtime_need, plugin_group_operation,
    registry_operation, task_operation, tool_operation,
};
pub(super) use dispatch::{boxed_context_dispatch, core_dispatch, core_env_dispatch};
pub(super) use handler::{
    dispatch_clock, dispatch_config, dispatch_decision, dispatch_host, dispatch_init, dispatch_mcp,
    dispatch_migrate, dispatch_ps, dispatch_routine, dispatch_run, dispatch_sweep, dispatch_update,
    dispatch_web, dispatch_workspace,
};
pub(super) use model::dispatch_mismatch;
pub use model::{
    BesideRunBroker, CommandDispatch, CommandOperation, DegradedReport, DispatchContext,
    RuntimeNeed,
};
pub use orbit_core::app::CommandMeta;
