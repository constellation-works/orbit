//! Agent's side of the task-owned attribution port.

use orbit_types::task::Task;
use serde_json::{Map, Value};

use super::hand::{task_handled_by, task_recorded_crews};
use crate::app::task::{TaskAgentPort, TaskRow};
use crate::runtime::Host;

/// Binds the task detail's attribution reads to the current workspace
/// runtime.
pub(crate) struct TaskPort<'a>(pub(crate) &'a Host);

impl TaskAgentPort for TaskPort<'_> {
    fn task_handled_by(&self, row: &TaskRow) -> Vec<Value> {
        task_handled_by(self.0, row)
    }

    fn task_recorded_crews(&self, task: &Task) -> Map<String, Value> {
        task_recorded_crews(self.0.base(), task)
    }
}
