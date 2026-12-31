use serde::{Deserialize, Serialize};

/// Maximum number of completed invocations retained for one claimed leaf run.
const MAX_LEAF_INVOCATIONS: usize = 256;

/// Maximum byte length of a string field on a reported leaf invocation.
const MAX_LEAF_INVOCATION_FIELD_BYTES: usize = 200;

/// Coordination row kind for immutable follower-reported leaf invocations.
pub(crate) const LEAF_INVOCATIONS_ROW_KIND: &str = "distributed-leaf-invocations-v1";

/// One completed invocation of a claimed leaf run, reported by its follower on
/// settlement or late report so owner cost, token and ranking analytics cover
/// follower-executed deliveries alongside owner-local ones.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeafInvocationReport {
    /// When the invocation completed.
    pub ts: chrono::DateTime<chrono::Utc>,
    /// Pipeline activity/step id (e.g. `implement_one`, `agent_implement`, `review`).
    pub activity_id: String,
    /// Canonical provider name, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Provider-reported or resolved model name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Wall time of the invocation in milliseconds.
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_create_tokens: u64,
    #[serde(default)]
    pub cache_create_1h_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    /// Provider-reported total cost in USD, when finite and non-negative.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_cost_usd: Option<f64>,
    /// Derived cost in USD computed on the executing host (captures prompt-size
    /// tiers from `long_prompt_requests` when the owner lacks per-request rows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derived_cost_usd: Option<f64>,
    /// Dispatch identity (crew and reasoning effort) recorded for this invocation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<orbit_types::telemetry::AgentExecutionIdentity>,
}

impl LeafInvocationReport {
    fn canonical_cost_bits(cost: Option<f64>) -> Option<u64> {
        cost.filter(|cost| cost.is_finite())
            .map(|cost| if cost == 0.0 { 0.0_f64 } else { cost }.to_bits())
    }

    /// Fixed wire field path when the whole invocation must be dropped.
    #[must_use]
    pub fn invalid_invocation_field(&self) -> Option<&'static str> {
        let activity_id = self.activity_id.trim();
        if activity_id.is_empty() || activity_id.len() > MAX_LEAF_INVOCATION_FIELD_BYTES {
            return Some("activity_id");
        }
        self.has_overlong_crew().then_some("execution.crew")
    }

    fn has_overlong_crew(&self) -> bool {
        self.execution
            .as_ref()
            .and_then(|execution| execution.crew.as_ref())
            .is_some_and(|crew| crew.len() > MAX_LEAF_INVOCATION_FIELD_BYTES)
    }

    /// Sanitize untrusted wire fields: trim bounded strings, drop invalid
    /// entries, and strip non-finite or negative costs.
    #[must_use]
    pub fn sanitize(self) -> Option<Self> {
        if self.invalid_invocation_field().is_some() {
            return None;
        }
        let bounded = |value: Option<String>| {
            value.map(|raw| raw.trim().to_string()).filter(|trimmed| {
                !trimmed.is_empty() && trimmed.len() <= MAX_LEAF_INVOCATION_FIELD_BYTES
            })
        };
        let clean_cost = |cost: Option<f64>| {
            cost.filter(|cost| cost.is_finite() && *cost >= 0.0)
                .map(|cost| if cost == 0.0 { 0.0 } else { cost })
        };
        Some(Self {
            ts: self.ts,
            activity_id: self.activity_id.trim().to_string(),
            provider: bounded(self.provider),
            model: bounded(self.model),
            duration_ms: self.duration_ms,
            input_tokens: self.input_tokens,
            cache_read_tokens: self.cache_read_tokens,
            cache_create_tokens: self.cache_create_tokens,
            cache_create_1h_tokens: self.cache_create_1h_tokens,
            output_tokens: self.output_tokens,
            provider_cost_usd: clean_cost(self.provider_cost_usd),
            derived_cost_usd: clean_cost(self.derived_cost_usd),
            execution: self.execution,
        })
    }
}

impl PartialEq for LeafInvocationReport {
    fn eq(&self, other: &Self) -> bool {
        self.ts == other.ts
            && self.activity_id == other.activity_id
            && self.provider == other.provider
            && self.model == other.model
            && self.duration_ms == other.duration_ms
            && self.input_tokens == other.input_tokens
            && self.cache_read_tokens == other.cache_read_tokens
            && self.cache_create_tokens == other.cache_create_tokens
            && self.cache_create_1h_tokens == other.cache_create_1h_tokens
            && self.output_tokens == other.output_tokens
            && Self::canonical_cost_bits(self.provider_cost_usd)
                == Self::canonical_cost_bits(other.provider_cost_usd)
            && Self::canonical_cost_bits(self.derived_cost_usd)
                == Self::canonical_cost_bits(other.derived_cost_usd)
            && self.execution == other.execution
    }
}

impl Eq for LeafInvocationReport {}

/// Immutable sidecar row holding the completed invocations a follower reported
/// for one settled claimed leaf run, keyed by `claim_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeafInvocations {
    /// The executing machine, from the trusted session, never from the payload.
    pub machine_id: String,
    /// The leaf run bound to the claim.
    pub run_id: String,
    /// The owner task this claim executed.
    pub task_id: String,
    /// Completed invocations of that leaf run, in chronological order.
    pub invocations: Vec<LeafInvocationReport>,
    pub recorded_at: String,
}

impl LeafInvocations {
    /// Whether `other` reports the same invocations for the same leaf.
    ///
    /// Legacy rows saved before crew names were bounded at 200 bytes may
    /// retain overlong-crew entries alongside valid ones. A replay sanitized
    /// under the current rules drops those entries, so compare the stored row's
    /// non-empty bounded-crew subset against `other` without altering the
    /// immutable stored row.
    #[must_use]
    pub fn same_fact(&self, other: &Self) -> bool {
        if self.machine_id != other.machine_id
            || self.run_id != other.run_id
            || self.task_id != other.task_id
        {
            return false;
        }
        if self.invocations == other.invocations {
            return true;
        }
        if !self
            .invocations
            .iter()
            .any(LeafInvocationReport::has_overlong_crew)
            || other
                .invocations
                .iter()
                .any(LeafInvocationReport::has_overlong_crew)
        {
            return false;
        }
        let mut retained = self
            .invocations
            .iter()
            .filter(|report| !report.has_overlong_crew())
            .peekable();
        retained.peek().is_some() && retained.eq(other.invocations.iter())
    }
}

/// Sanitize and bound a follower's reported invocation list.
#[must_use]
pub fn sanitize_leaf_invocations(
    reports: impl IntoIterator<Item = LeafInvocationReport>,
) -> Vec<LeafInvocationReport> {
    reports
        .into_iter()
        .filter_map(LeafInvocationReport::sanitize)
        .take(MAX_LEAF_INVOCATIONS)
        .collect()
}
