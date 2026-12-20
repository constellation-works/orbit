//! PR observation contract shared by the run host and completion.
//! The answer stays opaque here. The PR read model owns its interpretation.

use orbit_common::OrbitError;
use serde_json::Value;
use std::path::Path;

/// One full status lookup. A missing deadline means the run does not wait.
#[derive(Clone, Copy, Debug)]
pub struct StatusQuery<'a> {
    pub workspace: &'a Path,
    pub number: &'a str,
    pub deadline_ms: Option<u64>,
    /// Only Core-resource reads can use the delivery reserve. GraphQL cannot.
    pub final_pass: bool,
}

/// The only forge capability needed to observe the current PR.
pub trait Reader: Send + Sync {
    fn observe(&self, query: StatusQuery<'_>) -> Result<StatusAnswer, OrbitError>;
}

/// The response to one private PR status operation.
pub struct StatusAnswer(pub(crate) Value);

impl StatusAnswer {
    pub fn from_response(response: Value) -> Self {
        Self(response)
    }
}
