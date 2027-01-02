//! What the task app asks of the units above it, and the values those traits
//! carry. One file per unit on the other side.

pub(in crate::app::task) mod agent_port;
pub(in crate::app::task) mod auto_task_port;
pub(in crate::app::task) mod automation_port;
pub(in crate::app::task) mod ci_sweep_filing;
pub(in crate::app::task) mod council_routine_port;
pub(in crate::app::task) mod crew_draw;
pub(in crate::app::task) mod distributed_port;
pub(in crate::app::task) mod engine_host_port;
pub(in crate::app::task) mod executor_host_os_limit;
pub(in crate::app::task) mod experiment_port;
pub(in crate::app::task) mod job_port;
pub(in crate::app::task) mod notice_port;
pub(in crate::app::task) mod plugin_apply_port;
pub(in crate::app::task) mod resident_port;
pub(in crate::app::task) mod retry_key;
pub(in crate::app::task) mod review_port;
pub(in crate::app::task) mod riskiness_port;
pub(in crate::app::task) mod sweep_filing_port;
pub(in crate::app::task) mod workspace_auto_port;
