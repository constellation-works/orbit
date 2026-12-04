//! Explicit secret-value redaction at external data boundaries.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use super::PatternRedactor;
use super::env::sensitive_value_forms;

/// Scrub supplied secret values from captured text: every secret value, and its
/// JSON-string and Debug encodings, becomes `[REDACTED]`, then credential shapes
/// are scrubbed. For captured process output (a log, a stdout document) that may
/// echo values the caller handed the process.
pub fn redact_secret_values_text(text: &str, secrets: &[String]) -> String {
    redact_values_text(
        text,
        &secret_variants(secrets),
        &PatternRedactor::http_default(),
    )
}

/// Each non-empty secret with its JSON-string and Debug encodings.
fn secret_variants(secrets: &[String]) -> Vec<String> {
    let mut variants: Vec<String> = secrets
        .iter()
        .filter(|secret| !secret.is_empty())
        .flat_map(|secret| sensitive_value_forms(secret.clone()))
        .collect();
    variants.sort_unstable();
    variants.dedup();
    variants
}

fn redact_values_text(text: &str, variants: &[String], redactor: &PatternRedactor) -> String {
    // Visit occurrences of every variant in start order, holding one pending
    // occurrence per variant. The merge state is O(variants), not O(matches).
    let mut pending = BinaryHeap::with_capacity(variants.len());
    for (index, secret) in variants.iter().enumerate() {
        // An empty value would match at every offset; `secret_variants` never yields one.
        if secret.is_empty() {
            continue;
        }
        if let Some((start, match_end)) = find_occurrence(text, secret, 0) {
            pending.push(Reverse((start, match_end, index)));
        }
    }

    let mut result = String::with_capacity(text.len());
    let mut end = 0;
    while let Some(Reverse((start, match_end, index))) = pending.pop() {
        // The next occurrence of this variant may begin inside the current one,
        // so search from the next character boundary, not from `match_end`.
        let next = start + text[start..].chars().next().map_or(0, char::len_utf8);
        if let Some((next_start, next_end)) = find_occurrence(text, &variants[index], next) {
            pending.push(Reverse((next_start, next_end, index)));
        }
        if start < end {
            end = end.max(match_end);
        } else {
            result.push_str(&text[end..start]);
            result.push_str("[REDACTED]");
            end = match_end;
        }
    }
    result.push_str(&text[end..]);
    redactor.apply_str(&result)
}

/// The first occurrence of `secret` at or after byte offset `from`, as `(start, end)`.
fn find_occurrence(text: &str, secret: &str, from: usize) -> Option<(usize, usize)> {
    let start = from + text.get(from..)?.find(secret)?;
    Some((start, start + secret.len()))
}
