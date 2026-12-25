use chrono::{DateTime, Utc};
use orbit_types::telemetry::{
    InputTokenBasis, LONG_PROMPT_CAPTURE_FLOOR_TOKENS, PriceRow, PromptTierRow, TokenUsage,
    cost_from_rows, normalize_token_usage_from_rows,
};
use serde::Deserialize;
use std::sync::OnceLock;

const MODEL_PRICES_YAML: &str = include_str!("../../assets/model_prices.yaml");

#[derive(Debug, Deserialize)]
struct PriceTableFile {
    prices: Vec<PriceRow>,
    #[serde(default)]
    prompt_tiers: Vec<PromptTierRow>,
}

// The table is embedded at build time, so a parse failure is a build defect
// rather than a runtime data condition. So is a tier below the capture floor:
// invocation traces keep no request under it, so such a tier could never
// price the requests it names.
#[allow(clippy::expect_used)]
fn price_table() -> &'static PriceTableFile {
    static TABLE: OnceLock<PriceTableFile> = OnceLock::new();
    TABLE.get_or_init(|| {
        let file: PriceTableFile = serde_yaml::from_str(MODEL_PRICES_YAML)
            .expect("crates/orbit-common/assets/model_prices.yaml must parse");
        if let Some(tier) = file
            .prompt_tiers
            .iter()
            .find(|tier| tier.min_prompt_tokens < LONG_PROMPT_CAPTURE_FLOOR_TOKENS)
        {
            panic!(
                "model_prices.yaml prompt tier for {} starts below the {LONG_PROMPT_CAPTURE_FLOOR_TOKENS}-token capture floor",
                tier.model
            );
        }
        file
    })
}

/// Derive the cost of an invocation from its token totals and, for a model
/// with a prompt-size tier, the per-request usage its trace captured
/// (`InvocationTrace::long_prompt_requests`). `None` when no price row covers
/// the model and date, or when a tier applies and the totals cannot show
/// which requests reached it.
pub fn derive_cost_usd(
    model: &str,
    at: DateTime<Utc>,
    usage: &TokenUsage,
    long_prompt_requests: Option<&[TokenUsage]>,
) -> Option<f64> {
    let table = price_table();
    cost_from_rows(
        &table.prices,
        &table.prompt_tiers,
        model,
        at,
        usage,
        long_prompt_requests,
    )
}

/// Whether the recorded provider reports cache-exclusive input for every
/// model, so its counting rule does not depend on a price row.
fn provider_reports_exclusive_input(provider: Option<&str>) -> bool {
    matches!(provider, Some("antigravity" | "claude"))
}

/// Derive cost using the provider's input reporting convention when known.
/// Antigravity and Claude report cache-exclusive input independently of the
/// model's API-equivalent price row; other providers retain the row's
/// convention.
pub fn derive_provider_cost_usd(
    provider: Option<&str>,
    model: &str,
    at: DateTime<Utc>,
    usage: &TokenUsage,
    long_prompt_requests: Option<&[TokenUsage]>,
) -> Option<f64> {
    if !provider_reports_exclusive_input(provider) {
        return derive_cost_usd(model, at, usage, long_prompt_requests);
    }
    static EXCLUSIVE_PRICES: OnceLock<Vec<PriceRow>> = OnceLock::new();
    let table = price_table();
    let prices = EXCLUSIVE_PRICES.get_or_init(|| {
        table
            .prices
            .iter()
            .cloned()
            .map(|mut row| {
                row.input_token_basis = InputTokenBasis::Exclusive;
                row
            })
            .collect()
    });
    cost_from_rows(
        prices,
        &table.prompt_tiers,
        model,
        at,
        usage,
        long_prompt_requests,
    )
}

/// Convert reported input to cache-exclusive tokens using the price row active at `at`. Return
/// `None` when no row matches or the reported counts cannot be reconciled.
pub fn normalize_token_usage(
    model: &str,
    at: DateTime<Utc>,
    usage: &TokenUsage,
) -> Option<TokenUsage> {
    normalize_token_usage_from_rows(&price_table().prices, model, at, usage)
}

/// Normalize using the provider's reporting convention when known, independently
/// of whether a model has a published price. Other providers use the price table.
pub fn normalize_provider_token_usage(
    provider: Option<&str>,
    model: &str,
    at: DateTime<Utc>,
    usage: &TokenUsage,
) -> Option<TokenUsage> {
    if provider_reports_exclusive_input(provider) {
        Some(usage.clone())
    } else {
        normalize_token_usage(model, at, usage)
    }
}
