//! The apps: one module per subject a user can name, each with a `Command`,
//! an `Outcome`, an `Error` and one `exec`.
//!
//! A surface builds a `Command`, passes it with its [`Core`](crate::Core) to
//! that app's `exec`, and renders the `Outcome`. Every `exec` runs through
//! the one chokepoint in `exec.rs`, which authorizes and audits the command.
//! A command line also scopes each invocation with `invocation.rs`, which
//! settles that row once output rendering finishes and writes the row of an
//! invocation that never reached an `exec`.
//! `agent`, `attention`, `audit`, `auto_task`, `automation`, `codebase`,
//! `config`, `consensus_policy`, `doctor`, `drain`,
//! `experiment`, `friction`, `gc`, `host`, `inventory`, `lease`, `notice`, `plugin`,
//! `remote_command`, `resident`, `review`, `routine`, `run`, `search`, `skill`,
//! `task`, `tool`, `update` and `workspace` are apps; `host`, `inventory` and
//! `update` open no workspace, so they have no `exec` and their surfaces call
//! them directly. `drain` builds run commands, which surfaces pass to `run::exec`.
//! Every other subject is a unit under `unit/`, shared subsystems that apps
//! call through the exports of their `mod.rs`. Operations take
//! `rt: &OrbitRuntime` as a parameter; `OrbitRuntime` has no inherent methods.

pub mod agent;

pub mod attention;

pub mod audit;

pub mod auto_task;

pub mod automation;

pub mod codebase;

pub mod config;

pub mod consensus_policy;

pub mod doctor;

pub mod drain;

pub(crate) mod exec;

pub mod experiment;

pub mod friction;

pub mod gc;

pub mod host;

mod invocation;

pub mod inventory;

pub mod lease;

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

pub use exec::{DashboardOrigin, Session, dashboard_authorize};
pub use invocation::{AuditWriteFailure, CommandMeta, InvocationAuditScope};
