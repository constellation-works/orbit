//! The identity and timing recorded in an agent session's delivery link.

use orbit_types::identity::RecordActor;
use serde::{Deserialize, Serialize};

use super::manual_link::ManualDeliveryLink;

/// What only an agent session's link records. The agent and model are what
/// the session reported about itself; Orbit verifies neither.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SessionLink {
    /// The agent the session writes as.
    pub(super) reported_agent: String,
    /// The model the session reported.
    pub(super) reported_model: String,
    /// The machine a remote session called from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) caller_machine_id: Option<String>,
    /// Whether the forge answered, as the link was written, that the pull
    /// request was open at the linked head.
    pub(super) open_at_link: bool,
}

impl SessionLink {
    /// The record of the session writing as agent `by` and recorded as
    /// `actor`, or `None` when it reports no model; such a writer is refused
    /// before the link is kept.
    pub(super) fn reported(
        by: &str,
        actor: Option<&RecordActor>,
        caller_machine_id: Option<String>,
        open_at_link: bool,
    ) -> Option<Self> {
        Some(Self {
            reported_agent: by.trim().to_string(),
            reported_model: actor?.model.clone()?,
            caller_machine_id,
            open_at_link,
        })
    }
}

/// Whether `new`, written after the merge, names what the session link
/// `standing` already named while the pull request was open.
pub(super) fn repeats_after_merge(standing: &ManualDeliveryLink, new: &ManualDeliveryLink) -> bool {
    let open = |link: &ManualDeliveryLink| link.session.as_ref().map(|by| by.open_at_link);
    open(standing) == Some(true)
        && open(new) == Some(false)
        && standing.pull_request == new.pull_request
        && standing.head_sha == new.head_sha
}
