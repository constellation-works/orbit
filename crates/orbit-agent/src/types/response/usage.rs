use orbit_types::telemetry::TokenUsage;
use serde_json::Value;

use super::JsonMap;
use super::protocol_schema::{RESPONSE_ENVELOPE_SCHEMA_VERSION, RESPONSE_ENVELOPE_STATUSES};

const USAGE_CHILD_KEYS: &[&str] = &[
    "usage",
    "token_usage",
    "tokenUsage",
    "tokens",
    "usageMetadata",
    "usage_metadata",
];

const STANDARD_INPUT_KEYS: &[&str] = &[
    "input_tokens",
    "inputTokens",
    "prompt_tokens",
    "promptTokens",
    "promptTokenCount",
    "prompt_token_count",
];

const TOKEN_BLOCK_INPUT_KEYS: &[&str] = &[
    "input_tokens",
    "inputTokens",
    "prompt_tokens",
    "promptTokens",
    "promptTokenCount",
    "prompt_token_count",
    "input",
    "prompt",
];

const STANDARD_CACHE_READ_KEYS: &[&str] = &[
    "cache_read_input_tokens",
    "cacheReadInputTokens",
    "cache_read_tokens",
    "cacheReadTokens",
    "cached_input_tokens",
    "cachedInputTokens",
    "cachedContentTokenCount",
    "cached_content_token_count",
];

const TOKEN_BLOCK_CACHE_READ_KEYS: &[&str] = &[
    "cache_read_input_tokens",
    "cacheReadInputTokens",
    "cache_read_tokens",
    "cacheReadTokens",
    "cached_input_tokens",
    "cachedInputTokens",
    "cachedContentTokenCount",
    "cached_content_token_count",
    "cached",
];

const STANDARD_CACHE_CREATE_KEYS: &[&str] = &[
    "cache_creation_input_tokens",
    "cacheCreationInputTokens",
    "cache_create_tokens",
    "cacheCreateTokens",
    "cache_write_input_tokens",
    "cacheWriteInputTokens",
    "cache_write_tokens",
    "cacheWriteTokens",
    "cache_creation_tokens",
    "cacheCreationTokens",
];

const CACHE_CREATION_KEY: &str = "cache_creation";

const EPHEMERAL_5M_INPUT_TOKENS_KEY: &str = "ephemeral_5m_input_tokens";

const EPHEMERAL_1H_INPUT_TOKENS_KEY: &str = "ephemeral_1h_input_tokens";

const MODEL_USAGE_EPHEMERAL_5M_INPUT_TOKENS_KEY: &str = "cacheCreationEphemeral5mInputTokens";

const MODEL_USAGE_EPHEMERAL_1H_INPUT_TOKENS_KEY: &str = "cacheCreationEphemeral1hInputTokens";

const MODEL_USAGE_SINCE_LAST_RESULT_KEY: &str = "model_usage_since_last_result";

const STANDARD_OUTPUT_KEYS: &[&str] = &[
    "output_tokens",
    "outputTokens",
    "completion_tokens",
    "completionTokens",
    "candidatesTokenCount",
    "candidates_token_count",
];

const TOKEN_BLOCK_OUTPUT_KEYS: &[&str] = &[
    "output_tokens",
    "outputTokens",
    "completion_tokens",
    "completionTokens",
    "candidatesTokenCount",
    "candidates_token_count",
    "candidates",
    "output",
];

const THOUGHT_KEYS: &[&str] = &[
    "thoughts",
    "thoughtsTokenCount",
    "thoughts_token_count",
    "thinking_tokens",
    "thinkingTokens",
];

const TOKEN_BLOCK_TOOL_KEYS: &[&str] = &["tool", "toolTokenCount", "tool_token_count"];

#[derive(Clone, Copy)]
enum UsageKeyMode {
    Standard,
    TokenBlock,
    ModelUsage,
}

struct ModelUsageRollup {
    usage: TokenUsage,
    any_split: bool,
    has_unsplit_cache_create: bool,
}

// Visible through the `response` module to sibling-layout tests.
pub(in crate::types) fn sum_usage(documents: &[Value]) -> TokenUsage {
    // Claude's `model_usage_since_last_result` reports only the calls this
    // process counted since its previous `result` (excluding spend restored by
    // `--resume`). When any document carries it, sum only those delta maps
    // across results so resumed calls never double-count earlier processes and
    // a trailing error result without the field cannot fall back to cumulative
    // `modelUsage`. An empty `{}` explicitly means zero tokens counted.
    let mut since_last_usage = TokenUsage::default();
    let mut saw_since_last = false;
    for document in documents {
        if let Some(since_last) = top_level_model_usage_since_last_result(document)
            && let Some(result) = document.as_object()
        {
            saw_since_last = true;
            add_usage(
                &mut since_last_usage,
                since_last_result_usage(result, since_last),
            );
        }
    }
    if saw_since_last {
        return since_last_usage;
    }

    // Within one Claude process without `model_usage_since_last_result`,
    // `modelUsage` is cumulative across `result` lines; keep only the last
    // `result` document so earlier results are not summed on top of it.
    let last_claude_result = documents
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, document)| is_claude_result_document(document).then_some(index));
    let mut usage = TokenUsage::default();
    let mut declared = TokenUsage::default();
    let mut has_provider_usage = false;
    for (index, document) in documents.iter().enumerate() {
        if is_claude_result_document(document) && Some(index) != last_claude_result {
            continue;
        }
        has_provider_usage |= collect_usage(document, &mut usage, &mut declared);
    }
    if has_provider_usage { usage } else { declared }
}

pub(super) fn is_non_telemetry_document(map: &JsonMap) -> bool {
    is_payload(map) || is_response_envelope(map)
}

pub(super) fn top_level_model_usage_since_last_result(document: &Value) -> Option<&JsonMap> {
    let map = document.as_object()?;
    if is_non_telemetry_document(map) {
        return None;
    }
    map.get(MODEL_USAGE_SINCE_LAST_RESULT_KEY)?.as_object()
}

fn is_claude_result_document(document: &Value) -> bool {
    document.as_object().is_some_and(|map| {
        !is_non_telemetry_document(map) && map.get("type").and_then(Value::as_str) == Some("result")
    })
}

// Provider metadata and assistant-declared usage have separate boundaries.
// Never search arbitrary payloads or decode strings as provider events: tools
// and quoted transcripts can contain exactly the same counter names.
fn collect_usage(value: &Value, usage: &mut TokenUsage, declared: &mut TokenUsage) -> bool {
    match value {
        Value::Object(map) => {
            if is_payload(map) {
                return false;
            }
            if is_response_envelope(map) {
                collect_declared_usage(value, declared);
                return false;
            }
            if collect_local_usage(map, usage) {
                return true;
            }
            let mut has_provider_usage = false;

            // These are provider frame containers, not conversation histories.
            for key in ["data", "message", "item", "stats"] {
                if let Some(child) = map.get(key).filter(|child| child.is_object()) {
                    has_provider_usage |= collect_usage(child, usage, declared);
                }
            }
            for key in ["models", "roles"] {
                if let Some(entries) = map.get(key).and_then(Value::as_object) {
                    for entry in entries.values() {
                        has_provider_usage |= collect_usage(entry, usage, declared);
                    }
                }
            }

            // Parse only complete declared-answer contracts, never arbitrary
            // JSON strings. Prefer structured_output over its result echo.
            for key in [
                "structured_output",
                "text",
                "result",
                "response",
                "final",
                "final_message",
                "output",
                "content",
            ] {
                if let Some(answer) = map.get(key)
                    && collect_declared_usage(answer, declared)
                {
                    break;
                }
            }
            has_provider_usage
        }
        Value::Array(items) => {
            let mut has_provider_usage = false;
            for item in items {
                has_provider_usage |= collect_usage(item, usage, declared);
            }
            has_provider_usage
        }
        Value::String(_) => {
            collect_declared_usage(value, declared);
            false
        }
        _ => false,
    }
}

fn is_payload(map: &JsonMap) -> bool {
    matches!(
        map.get("type").and_then(Value::as_str),
        Some(
            "tool_use"
                | "tool_call"
                | "tool_result"
                | "function_call"
                | "function_call_output"
                | "custom_tool_call"
                | "custom_tool_call_output"
                | "command_execution"
                | "mcp_tool_call"
                | "reasoning"
                | "thinking"
                | "user"
        )
    ) || matches!(
        map.get("role").and_then(Value::as_str),
        Some("tool" | "user" | "system")
    )
}

// Direct counters, named blocks and modelUsage are all provider rollups.
// Their presence (even explicit zeroes) stops descent into duplicate details
// and declared-answer compatibility counters.
fn collect_local_usage(map: &JsonMap, usage: &mut TokenUsage) -> bool {
    if let Some(found) = usage_from_map(map, UsageKeyMode::Standard) {
        add_usage(usage, found);
        return true;
    }

    // Claude's `model_usage_since_last_result` is per-result and excludes
    // restored spend from earlier `--resume`d processes. Prefer it over both
    // cumulative `modelUsage` and sibling `usage` (which omits subagents); `{}`
    // explicitly means nothing was counted in this result.
    if let Some(since_last) = map
        .get(MODEL_USAGE_SINCE_LAST_RESULT_KEY)
        .and_then(Value::as_object)
    {
        add_usage(usage, since_last_result_usage(map, since_last));
        return true;
    }

    let mut sibling_usage = TokenUsage::default();
    let mut found_sibling = false;
    let mut sibling_has_split = false;
    let mut sibling_has_nonzero_split = false;
    for &key in USAGE_CHILD_KEYS {
        if let Some(mode) = usage_key_mode(key)
            && let Some(child) = map.get(key).and_then(Value::as_object)
            && let Some((found, has_split)) = usage_from_map_with_split(child, mode)
        {
            sibling_has_split |= has_split;
            sibling_has_nonzero_split |=
                has_split && (found.cache_create > 0 || found.cache_create_1h > 0);
            add_usage(&mut sibling_usage, found);
            found_sibling = true;
        }
    }

    // Claude's terminal `result` carries both `usage` and `modelUsage`. `usage`
    // can cover only part of the run (for example when subagents run), whereas
    // `modelUsage` sums every model billed under `total_cost_usd` and carries
    // `cacheCreationEphemeral5mInputTokens` / `cacheCreationEphemeral1hInputTokens`.
    // Prefer `modelUsage` (summing all model entries) whenever it is present and
    // does not lose a 5m/1h cache-creation split that `usage` provides; fall
    // back to `usage` when `modelUsage` is absent or omits the split on an older
    // CLI. Never add the two sources together (ORB-10906 / F2026-08-031).
    if let Some(models) = map
        .get("modelUsage")
        .and_then(Value::as_object)
        .and_then(collect_model_usage)
    {
        let loses_sibling_split = found_sibling
            && sibling_has_split
            && (models.has_unsplit_cache_create
                || (sibling_has_nonzero_split && !models.any_split));
        if !loses_sibling_split {
            add_usage(usage, models.usage);
            return true;
        }
    }

    if found_sibling {
        add_usage(usage, sibling_usage);
        return true;
    }
    false
}

// Claude CLI 2.1.310 writes `model_usage_since_last_result` without the 5m/1h
// split that the sibling `usage` carries. The map stays the source of every
// total: `usage` omits subagents, so its 1-hour count is only the part of the
// map's cache writes known to be 1-hour. The rest stays at the 5-minute rate.
fn since_last_result_usage(result: &JsonMap, since_last: &JsonMap) -> TokenUsage {
    let Some(models) = collect_model_usage(since_last) else {
        return TokenUsage::default();
    };
    let mut usage = models.usage;
    if !models.any_split {
        let one_hour = result
            .get("usage")
            .and_then(Value::as_object)
            .and_then(request_usage)
            .map_or(0, |sibling| sibling.cache_create_1h)
            .min(usage.cache_create);
        usage.cache_create -= one_hour;
        usage.cache_create_1h = one_hour;
    }
    usage
}

fn collect_model_usage(models: &JsonMap) -> Option<ModelUsageRollup> {
    let mut rollup = ModelUsageRollup {
        usage: TokenUsage::default(),
        any_split: false,
        has_unsplit_cache_create: false,
    };
    let mut found_any = false;
    for model in models.values().filter_map(Value::as_object) {
        if let Some((found, has_split)) = usage_from_map_with_split(model, UsageKeyMode::ModelUsage)
        {
            if !has_split && found.cache_create > 0 {
                rollup.has_unsplit_cache_create = true;
            }
            rollup.any_split |= has_split;
            add_usage(&mut rollup.usage, found);
            found_any = true;
        }
    }
    found_any.then_some(rollup)
}

fn is_response_envelope(map: &JsonMap) -> bool {
    map.get("schemaVersion").and_then(Value::as_u64)
        == Some(u64::from(RESPONSE_ENVELOPE_SCHEMA_VERSION))
        && map
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|status| RESPONSE_ENVELOPE_STATUSES.contains(&status))
        && map.contains_key("result")
}

fn collect_result_usage(map: &JsonMap, usage: &mut TokenUsage) {
    // The result may declare its own usage, but its application data (including
    // quoted provider streams) is not invocation telemetry.
    if let Some(result) = map.get("result").and_then(Value::as_object)
        && !is_payload(result)
    {
        collect_local_usage(result, usage);
    }
}

fn collect_declared_usage(value: &Value, usage: &mut TokenUsage) -> bool {
    match value {
        Value::Object(map) if !is_payload(map) && is_response_envelope(map) => {
            if !collect_local_usage(map, usage) {
                collect_result_usage(map, usage);
            }
            true
        }
        Value::Object(map) if map.get("type").and_then(Value::as_str) == Some("text") => map
            .get("text")
            .is_some_and(|text| collect_declared_usage(text, usage)),
        Value::String(raw) => match serde_json::from_str::<Value>(raw) {
            // Do not recursively decode quoted strings or provider transcripts.
            Ok(Value::Object(map)) => collect_declared_usage(&Value::Object(map), usage),
            _ => false,
        },
        Value::Array(items) => items.iter().any(|item| collect_declared_usage(item, usage)),
        _ => false,
    }
}

fn add_usage(usage: &mut TokenUsage, found: TokenUsage) {
    usage.input = usage.input.saturating_add(found.input);
    usage.cache_read = usage.cache_read.saturating_add(found.cache_read);
    usage.cache_create = usage.cache_create.saturating_add(found.cache_create);
    usage.cache_create_1h = usage.cache_create_1h.saturating_add(found.cache_create_1h);
    usage.output = usage.output.saturating_add(found.output);
}

fn usage_key_mode(key: &str) -> Option<UsageKeyMode> {
    match key {
        "tokens" => Some(UsageKeyMode::TokenBlock),
        "usage" | "token_usage" | "tokenUsage" | "usageMetadata" | "usage_metadata" => {
            Some(UsageKeyMode::Standard)
        }
        _ => None,
    }
}

/// One provider request's own usage object (a Claude message's `usage`, a
/// Codex `last_token_usage`), read with the keys of the invocation totals so
/// both land in the same buckets.
pub(crate) fn request_usage(map: &JsonMap) -> Option<TokenUsage> {
    usage_from_map(map, UsageKeyMode::Standard)
}

fn usage_from_map(map: &JsonMap, key_mode: UsageKeyMode) -> Option<TokenUsage> {
    usage_from_map_with_split(map, key_mode).map(|(usage, _)| usage)
}

fn usage_from_map_with_split(map: &JsonMap, key_mode: UsageKeyMode) -> Option<(TokenUsage, bool)> {
    let input = match key_mode {
        UsageKeyMode::Standard | UsageKeyMode::ModelUsage => first_u64(map, STANDARD_INPUT_KEYS),
        UsageKeyMode::TokenBlock => first_u64(map, TOKEN_BLOCK_INPUT_KEYS),
    };
    let cache_read = match key_mode {
        UsageKeyMode::Standard | UsageKeyMode::ModelUsage => {
            first_u64(map, STANDARD_CACHE_READ_KEYS)
        }
        UsageKeyMode::TokenBlock => first_u64(map, TOKEN_BLOCK_CACHE_READ_KEYS),
    };
    let cache_create = first_u64(map, STANDARD_CACHE_CREATE_KEYS);
    // Gemini reports visible output and reasoning ("thoughts") as separate
    // counters, in the CLI token block and in `usageMetadata` alike
    // (`totalTokenCount` is prompt + thoughts + candidates); both consume the
    // output budget, so sum them rather than first-wins. `tool` is the small
    // tool-call channel of the token block and is also part of the output side.
    // Claude's `modelUsage` entries report `thinkingTokens` as a subset already
    // included in `outputTokens` (like `usage.output_tokens_details.thinking_tokens`),
    // so `ModelUsage` reads `outputTokens` without adding `THOUGHT_KEYS`.
    let output = match key_mode {
        UsageKeyMode::Standard => sum_present(&[
            first_u64(map, STANDARD_OUTPUT_KEYS),
            first_u64(map, THOUGHT_KEYS),
        ]),
        UsageKeyMode::TokenBlock => sum_present(&[
            first_u64(map, TOKEN_BLOCK_OUTPUT_KEYS),
            first_u64(map, THOUGHT_KEYS),
            first_u64(map, TOKEN_BLOCK_TOOL_KEYS),
        ]),
        UsageKeyMode::ModelUsage => first_u64(map, STANDARD_OUTPUT_KEYS),
    };

    let cache_creation_split = match key_mode {
        UsageKeyMode::Standard => cache_creation_split(map),
        UsageKeyMode::ModelUsage => {
            model_usage_cache_creation_split(map).or_else(|| cache_creation_split(map))
        }
        UsageKeyMode::TokenBlock => None,
    };

    if input.is_none()
        && cache_read.is_none()
        && cache_create.is_none()
        && cache_creation_split.is_none()
        && output.is_none()
    {
        return None;
    }

    let (cache_create, cache_create_1h) = match cache_creation_split {
        // Claude's `ModelUsage` contract defines `cacheCreationInputTokens` as
        // including the 5m and 1h counts and allows it to exceed their sum
        // (for example when a response reports no lifetime or a session partly
        // ran on an older CLI). Keep any unattributed remainder at the
        // 5-minute rate so no cache-write tokens are dropped.
        Some((five_minutes, one_hour)) if matches!(key_mode, UsageKeyMode::ModelUsage) => {
            let unattributed = cache_create
                .unwrap_or(0)
                .saturating_sub(five_minutes.saturating_add(one_hour));
            (five_minutes.saturating_add(unattributed), one_hour)
        }
        // Claude CLI reports the aggregate cache-creation count as well as a
        // TTL split. Prefer the split whenever it is present so 1h writes can
        // be priced at their premium rate rather than being folded into 5m.
        Some((five_minutes, one_hour)) => (five_minutes, one_hour),
        // Older Claude CLI output and providers without a TTL split retain the
        // historical aggregate-as-5m interpretation.
        None => (cache_create.unwrap_or(0), 0),
    };

    Some((
        TokenUsage {
            input: input.unwrap_or(0),
            cache_read: cache_read.unwrap_or(0),
            cache_create,
            cache_create_1h,
            output: output.unwrap_or(0),
        },
        cache_creation_split.is_some(),
    ))
}

/// `None` when no counter was present; otherwise the saturating sum of the
/// ones that were.
fn sum_present(parts: &[Option<u64>]) -> Option<u64> {
    parts.iter().any(Option::is_some).then(|| {
        parts
            .iter()
            .flatten()
            .fold(0_u64, |total, value| total.saturating_add(*value))
    })
}

/// Returns Claude CLI's cache-creation TTL split when either split field is
/// present. A missing counterpart is zero: the provider has explicitly chosen
/// the split format, so the aggregate is not a reliable 5m-only fallback.
fn cache_creation_split(map: &JsonMap) -> Option<(u64, u64)> {
    let cache_creation = map.get(CACHE_CREATION_KEY)?.as_object()?;
    let five_minutes = cache_creation
        .get(EPHEMERAL_5M_INPUT_TOKENS_KEY)
        .and_then(value_as_u64);
    let one_hour = cache_creation
        .get(EPHEMERAL_1H_INPUT_TOKENS_KEY)
        .and_then(value_as_u64);

    five_minutes
        .or(one_hour)
        .map(|_| (five_minutes.unwrap_or(0), one_hour.unwrap_or(0)))
}

/// Returns Claude CLI's per-model cache-creation TTL split from a `modelUsage`
/// entry when either camelCase split field is present.
fn model_usage_cache_creation_split(map: &JsonMap) -> Option<(u64, u64)> {
    let five_minutes = map
        .get(MODEL_USAGE_EPHEMERAL_5M_INPUT_TOKENS_KEY)
        .and_then(value_as_u64);
    let one_hour = map
        .get(MODEL_USAGE_EPHEMERAL_1H_INPUT_TOKENS_KEY)
        .and_then(value_as_u64);

    five_minutes
        .or(one_hour)
        .map(|_| (five_minutes.unwrap_or(0), one_hour.unwrap_or(0)))
}

fn first_u64(map: &JsonMap, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|key| value_as_u64(map.get(*key)?))
}

pub(super) fn value_as_u64(value: &Value) -> Option<u64> {
    match value {
        Value::Number(number) => number.as_u64(),
        Value::String(raw) => raw.parse::<u64>().ok(),
        _ => None,
    }
}
