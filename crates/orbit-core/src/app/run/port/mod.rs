//! What the run app hands to other units and asks of them: its ports, the
//! hooks and scope markers that go with them, and the typed records they carry.

pub(in crate::app::run) mod admission_port;
pub(in crate::app::run) mod auto_concurrency_port;
pub(in crate::app::run) mod auto_task_port;
pub(in crate::app::run) mod automation_port;
pub(in crate::app::run) mod claimed_leaf;
pub(in crate::app::run) mod drain_entry;
pub(in crate::app::run) mod drain_leaf_port;
pub(in crate::app::run) mod drain_port;
pub(in crate::app::run) mod experiment_port;
pub(in crate::app::run) mod fleet;
pub(in crate::app::run) mod forecast_delivery;
pub(in crate::app::run) mod gc_port;
pub(in crate::app::run) mod published_delivery;
pub(in crate::app::run) mod pull_run_detail;
pub(in crate::app::run) mod pull_settlement;
pub(in crate::app::run) mod review_hook;
pub(in crate::app::run) mod review_layer;
