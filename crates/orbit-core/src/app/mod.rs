//! The apps: one module per subject a user can name, each with a `Command`,
//! an `Outcome`, an `Error` and one `exec`.
//!
//! A surface builds a `Command`, passes it with its [`Core`](crate::Core) to
//! that app's `exec`, and renders the `Outcome`. Every `exec` runs through
//! the one chokepoint in `exec/`, which authorizes and audits the command.
//! A command line scopes each invocation with the types exported by
//! `invocation.rs`; `exec/audit/scope.rs` settles that row after rendering
//! and writes the row of an invocation that never reached an `exec`.
//! `agent`, `attention`, `audit`, `auto_task`, `automation`, `codebase`,
//! `config`, `doctor`, `drain`,
//! `experiment`, `friction`, `gc`, `host`, `inventory`, `notice`, `plugin`,
//! `remote_command`, `resident`, `review`, `routine`, `run`, `search`, `skill`,
//! `task`, `tool`, `update` and `workspace` are apps; `host`, `inventory` and
//! `update` open no workspace, so they have no `exec` and their surfaces call
//! them directly. `drain` builds run commands, which surfaces pass to `run::exec`.
//! Every other subject is a unit under `unit/`, shared subsystems that apps
//! call through the exports of their `mod.rs`. Operations take the lowest
//! runtime layer they reach as `rt`.

pub mod agent;
pub mod attention;
pub mod audit;
pub mod auto_task;
pub mod automation;
pub mod codebase;
pub mod config;
pub mod doctor;
pub mod drain;
pub(crate) mod exec;
pub mod experiment;
pub mod friction;
pub mod gc;
pub mod host;
pub mod inventory;
mod invocation;
pub mod notice;
pub mod plugin;
pub(crate) mod port;
pub mod remote_command;
pub mod resident;
pub mod review;
pub mod routine;
pub mod run;
pub mod search;
pub mod skill;
pub mod task;
pub mod tool;
pub(crate) mod tool_call;
pub(crate) mod tool_fields;
pub mod update;
pub mod workspace;

pub use exec::{DashboardOrigin, Session, dashboard_access};
pub use invocation::{
    AuditWriteFailure, CommandMeta, InvocationAuditScope, record_bootstrap_failure_audit,
    record_runtime_free_audit, report_refused_invocation, take_owed_audit_warning,
};

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use exec::dashboard_access as dashboard_authorize;
