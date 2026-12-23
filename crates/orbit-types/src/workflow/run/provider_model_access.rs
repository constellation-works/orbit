use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::workflow::activity_job::Provider;

/// Orbit-owned output written by the provider completion projection.
pub const PROVIDER_MODEL_ACCESS_OUTPUT_KEY: &str = "provider_model_access";

/// The output key of records written while Muse was the only provider whose
/// refusals were recorded. Read, never written: those records name no
/// provider.
pub const LEGACY_MUSE_MODEL_ACCESS_OUTPUT_KEY: &str = "muse_model_access";

/// A provider-owned model refusal fails the invocation. A later admission
/// may use the scoped observation to avoid repeating that failure.
pub const MUSE_MODEL_ACCESS_REFUSED_ERROR_CODE: &str = "muse_model_access_refused";

/// [`MUSE_MODEL_ACCESS_REFUSED_ERROR_CODE`] for a model the Antigravity CLI
/// refused to select.
pub const ANTIGRAVITY_MODEL_ACCESS_REFUSED_ERROR_CODE: &str = "antigravity_model_access_refused";

/// An automatic admission has exhausted the configured routes after model
/// access refusals.
pub const PROVIDER_MODEL_ACCESS_HOLD_CODE: &str = "provider_model_access_hold";

/// Model-specific evidence from an actual provider invocation. A later
/// successful invocation on the same workspace, host and account can clear a
/// refusal.
#[derive(Debug, Serialize, Deserialize)]
pub struct ProviderModelAccess {
    /// Absent only on a record under [`LEGACY_MUSE_MODEL_ACCESS_OUTPUT_KEY`].
    #[serde(default = "legacy_provider")]
    pub provider: Provider,
    pub model: String,
    pub crew_account: Option<String>,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub refused: bool,
}

impl ProviderModelAccess {
    /// The evidence an implementation step's `output` carries, in the
    /// current or the legacy Muse form.
    #[must_use]
    pub fn from_step_output(output: &Value) -> Option<Self> {
        let record = output
            .get(PROVIDER_MODEL_ACCESS_OUTPUT_KEY)
            .or_else(|| output.get(LEGACY_MUSE_MODEL_ACCESS_OUTPUT_KEY))?;
        Self::deserialize(record).ok()
    }

    /// Whether `provider`'s terminal output has a verified model refusal
    /// form, so its invocations record this evidence.
    #[must_use]
    pub const fn is_reported_by(provider: Provider) -> bool {
        matches!(provider, Provider::Muse | Provider::Antigravity)
    }
}

const fn legacy_provider() -> Provider {
    Provider::Muse
}
