//! What the dashboard's task detail needs from agent attribution.
//!
//! The detail lists the hands that piloted, reviewed and recovered a task and
//! the crew each stored attribution field names. `agent` owns both reads and
//! names `task`, so a direct call from here would point up the app order.
//! This port is the way in: `agent` implements it on an adapter holding the
//! runtime, bound in `app::port`.

use orbit_types::task::Task;
use serde_json::{Map, Value};

use crate::app::task::TaskRow;

/// The attribution reads the task detail calls, implemented by `agent`.
pub(crate) trait TaskAgentPort {
    /// The task's piloted, reviewed and recovered hands, oldest first, as
    /// the detail's `handled_by` list.
    fn task_handled_by(&self, row: &TaskRow) -> Vec<Value>;

    /// The crew each stored attribution field of `task` names, as the
    /// detail's `recorded_crews`.
    fn task_recorded_crews(&self, task: &Task) -> Map<String, Value>;
}
