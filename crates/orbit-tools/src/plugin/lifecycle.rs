//! Backend ownership for one host-dispatched agent invocation.

use std::sync::Arc;

use super::McpBackend;
use crate::context::BrokerSessions;

/// The broker's own copy of `original`, separate even from another
/// invocation with identical workspace and tool policy; made on first use
/// and reused for the rest of the broker's lifetime.
pub(super) fn broker_backend(
    sessions: &BrokerSessions,
    original: &Arc<McpBackend>,
) -> Arc<McpBackend> {
    sessions.scoped(original, McpBackend::for_broker)
}
