//! What dashboard task rows need from the codebase risk model.
//!
//! A task row and a task detail carry a `riskiness` object estimated from
//! the codebase's windowed regression facts. `codebase` owns that model and
//! sits above `task`, so a direct call from here would climb into it. The
//! dashboard builds and caches the model and hands it in as this port;
//! `app::codebase` implements it on the model and on the stand-in for a model
//! that could not be built.

use orbit_types::task::Task;
use serde_json::Value;

/// The riskiness estimate the dashboard lends a read.
pub trait TaskRiskinessPort: Send + Sync {
    /// `task`'s `riskiness` object: its estimate, or the `unavailable` object
    /// with a null probability when none can be made.
    fn riskiness_json(&self, task: &Task) -> Value;
}
