//! What the dashboard's task reads need from the riskiness model.
//!
//! `codebase` builds the model and the dashboard caches it and lends it to
//! each task read. A read only asks it for one task's estimate, so it holds
//! the model as [`TaskRiskinessEstimator`]: `codebase` implements it, bound in
//! `app::port`, and the task app names no `codebase` type.

use orbit_types::task::Task;
use serde_json::Value;

/// Revision of the riskiness estimator. Bump it whenever a change alters an
/// estimate for the same facts. 2: size-based fit in place of the per-file
/// maximum and the crew × complexity adjustment. 3: nearby sizes keep their
/// finite fit: scoring centers the log-size covariate and separation is a
/// size threshold, not a parameter magnitude [ORB-19376]. It lives here
/// because an unavailable estimate carries it too.
pub(crate) const TASK_RISKINESS_ESTIMATOR_VERSION: u32 = 3;

/// A riskiness model a caller built and lends a task read.
pub trait TaskRiskinessEstimator: Send + Sync {
    /// The estimate of `task` as the `riskiness` object a row and a detail
    /// carry.
    fn estimate_json(&self, task: &Task) -> Result<Value, serde_json::Error>;
}
