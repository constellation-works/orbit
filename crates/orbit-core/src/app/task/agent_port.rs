//! What a task detail needs from the agent app.
//!
//! The detail names the hands that piloted, reviewed and recovered the task
//! and the crews its stored records establish. `agent` owns those readings
//! and sits above `task`, so a direct call from here would climb into it.
//! This port is the way in: `agent` implements it on an adapter holding the
//! runtime, bound in `app::port`.

use orbit_types::task::Task;
use serde_json::{Map, Value};

use super::TaskRow;

/// The agent readings task detail calls, implemented by `agent`.
pub(crate) trait TaskAgentPort {
    /// The hands that piloted, reviewed and recovered `row`'s task, oldest
    /// first, as the detail's `handled_by` entries.
    fn task_handled_by(&self, row: &TaskRow) -> Vec<Value>;

    /// The crews the task's stored records establish, as the detail's
    /// `recorded_crews` object.
    fn task_recorded_crews(&self, task: &Task) -> Map<String, Value>;
}
