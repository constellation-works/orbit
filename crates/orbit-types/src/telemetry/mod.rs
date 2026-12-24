//! Audit event, actor attribution, invocation trace, pricing, and provider-limit telemetry contracts; imports `identity`, `plugin`, `record`, and `tool` within `orbit-types` only (I/O-free).

mod audit_actor;
mod audit_event;
mod coverage;
pub mod incident;
mod invocation;
mod pricing;
mod provider_limit;
mod self_reported_actor;

pub use audit_actor::{
    ACTOR_ALIAS_MAP_VERSION, ActorKind, CanonicalActor, canonical_actor_for_role_label,
};
pub use audit_event::{
    AuditEvent, AuditEventStatus, AuditOwnerFinding, AuditOwnerResolution, AuditStats,
    audit_event_base_json,
};
pub use coverage::FigureCoverage;
pub use invocation::{
    AgentEffortUsage, AgentExecutionIdentity, InvocationTrace, LONG_PROMPT_CAPTURE_FLOOR_TOKENS,
    TokenUsage, ToolCallTrace,
};
pub use pricing::{
    InputTokenBasis, PriceRow, PromptTierRow, cost_from_rows, normalize_token_usage_from_rows,
};
pub use provider_limit::{
    PROVIDER_LIMIT_DETAIL_MAX_BYTES, ProviderLimitObservation, ProviderLimitSource,
    USAGE_REPORTING_PROVIDERS,
};
pub use self_reported_actor::{
    ANONYMOUS_ACTOR_LABEL, AuditAttribution, SELF_REPORTED_ACTOR_MAX_LEN,
    normalize_self_reported_actor,
};
