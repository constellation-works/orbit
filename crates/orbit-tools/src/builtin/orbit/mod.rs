mod auto_task;
pub mod command;
pub mod config;
mod decision;
mod domain_control;
mod notice;
pub mod operation;
pub mod pipeline;
mod resident;
pub mod search;
pub mod task;
mod workflow;

mod dispatch;
mod identity;
mod register;
mod workspace;

mod attention;

use self::dispatch::{
    execute_host_action, reject_agent_field, reject_unknown_tool_arguments, report_unknown_fields,
};
use self::workspace::{apply_session_orchestrator_default, resolve_workspace_argument};

pub use self::register::register;
