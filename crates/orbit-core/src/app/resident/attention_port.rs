//! The attention read resident due checks need without naming `app::attention`.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_types::tool::AttentionEnvelope;
use serde_json::Value;
use std::collections::BTreeSet;

/// Read-only attention projection for resident due checks, without
/// invoking external CI providers.
pub(crate) trait ResidentAttentionPort {
    /// Query candidate attention in `covered_workspaces` matching
    /// `input` at `now`, reading `ci_red` and `review_delivery_stalled` only
    /// from results already cached.
    fn resident_due_attention(
        &self,
        input: Value,
        covered_workspaces: &BTreeSet<String>,
        now: DateTime<Utc>,
    ) -> Result<AttentionEnvelope, OrbitError>;
}
