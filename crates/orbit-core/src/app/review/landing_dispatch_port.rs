//! Review's port for dispatching landing after recording handoff authority.
//!
//! Landing consumes the durable outbox above review in the application order.
//! The binding in `app::port` keeps review independent of the consumer while
//! dispatching at the point authority is recorded.

use orbit_common::OrbitError;
use orbit_types::workflow::handoff::LandingRetryRequest;
use serde_json::Value;

/// Dispatch after a durable handoff acceptance or approval, and retry a
/// landing under operator authority.
pub(crate) trait ReviewLandingDispatchPort {
    /// Dispatch pending authorized handoffs. Failures are logged and leave
    /// their durable requests pending for recovery; the decision still succeeds.
    fn dispatch_recorded_landing_authority(&self);

    /// Retry a stopped, terminal-job dispatched, or uncertain landing under
    /// trusted operator authority, returning `(response, task_id)`.
    fn retry_handoff_as_operator(
        &self,
        owner_workspace_id: &str,
        request: &LandingRetryRequest,
        actor: &str,
    ) -> Result<(Value, String), OrbitError>;
}
