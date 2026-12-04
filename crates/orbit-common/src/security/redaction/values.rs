//! Explicit secret-value redaction at external data boundaries.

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
    // Find matches in the original text, including overlapping occurrences of
    // the same variant, before any replacement can hide another match.
    let mut spans = Vec::new();
    for secret in variants {
        let mut offset = 0;
        while let Some(index) = text[offset..].find(secret) {
            let start = offset + index;
            spans.push((start, start + secret.len()));
            // A non-empty match starts at a UTF-8 character boundary.
            offset = start + text[start..].chars().next().map_or(0, char::len_utf8);
        }
    }
    spans.sort_unstable();

    let mut result = String::with_capacity(text.len());
    let mut end = 0;
    for (start, match_end) in spans {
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
