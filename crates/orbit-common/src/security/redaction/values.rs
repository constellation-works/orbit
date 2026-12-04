//! Explicit secret-value redaction at external data boundaries.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashSet};

use super::PatternRedactor;
use super::env::sensitive_value_forms;
use super::pattern::RedactionSegment;

const LITERAL_MARKER: &str = "[REDACTED]";

#[derive(Clone, Copy)]
struct MaskedSpan {
    start: usize,
    end: usize,
    marker: &'static str,
    is_literal: bool,
}

/// Scrub supplied secret values from captured text: every secret value, and its
/// JSON-string and Debug encodings, becomes `[REDACTED]`. Literal and
/// credential-pattern spans are found on the original text, and credential
/// patterns also run on literal-masked text to catch exposed boundaries. All
/// spans are merged before rendering so overlapping matches are not split. For
/// captured process output (a log, a stdout document) that may echo values the
/// caller handed the process.
pub fn redact_secret_values_text(text: &str, secrets: &[String]) -> String {
    redact_secret_values_with_redactor(text, secrets, &PatternRedactor::http_default())
}

/// Like [`redact_secret_values_text`], using `redactor` for credential-shape
/// matching alongside the explicit `secrets` literals.
pub fn redact_secret_values_with_redactor(
    text: &str,
    secrets: &[String],
    redactor: &PatternRedactor,
) -> String {
    redact_values_text(text, &secret_variants(secrets), redactor)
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
    let literal_spans = merged_literal_spans(text, variants);
    if literal_spans.is_empty() {
        return redactor.apply_str(text);
    }
    let segments = redactor.apply_with_segments(text);
    let exposed = redactor.apply_with_literal_spans(text, &literal_spans);
    let mut all_segments = segments.clone();
    all_segments.extend(exposed);
    let masked = merge_masked_spans(&literal_spans, &all_segments);
    render_merged(text, &segments, &masked)
}

fn merged_literal_spans(text: &str, variants: &[String]) -> Vec<(usize, usize)> {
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

    let mut spans: Vec<(usize, usize)> = Vec::new();
    while let Some(Reverse((start, match_end, index))) = pending.pop() {
        // The next occurrence of this variant may begin inside the current one,
        // so search from the next character boundary, not from `match_end`.
        let next = start + text[start..].chars().next().map_or(0, char::len_utf8);
        if let Some((next_start, next_end)) = find_occurrence(text, &variants[index], next) {
            pending.push(Reverse((next_start, next_end, index)));
        }
        if let Some(last) = spans.last_mut()
            && start < last.1
        {
            last.1 = last.1.max(match_end);
        } else {
            spans.push((start, match_end));
        }
    }
    spans
}

fn merge_masked_spans(
    literal_spans: &[(usize, usize)],
    segments: &[RedactionSegment],
) -> Vec<MaskedSpan> {
    let mut spans = Vec::with_capacity(literal_spans.len() + segments.len());
    for &(start, end) in literal_spans {
        spans.push(MaskedSpan {
            start,
            end,
            marker: LITERAL_MARKER,
            is_literal: true,
        });
    }
    let mut zero_width_redactions = HashSet::new();
    for segment in segments {
        if let RedactionSegment::Redacted { start, end, marker } = *segment {
            if start == end && !zero_width_redactions.insert((start, marker)) {
                continue;
            }
            spans.push(MaskedSpan {
                start,
                end,
                marker,
                is_literal: false,
            });
        }
    }
    spans.sort_unstable_by_key(|span| (span.start, span.end));

    let mut merged: Vec<MaskedSpan> = Vec::with_capacity(spans.len());
    for span in spans {
        if let Some(last) = merged.last_mut()
            && span.start < last.end
        {
            last.end = last.end.max(span.end);
            if span.is_literal || last.is_literal {
                last.is_literal = true;
                last.marker = LITERAL_MARKER;
            }
        } else {
            merged.push(span);
        }
    }
    merged
}

fn render_merged(text: &str, segments: &[RedactionSegment], masked: &[MaskedSpan]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut seg_idx = 0usize;
    let mut cursor = 0usize;
    for span in masked {
        if cursor < span.start {
            emit_unmasked(text, segments, &mut seg_idx, (cursor, span.start), &mut out);
            cursor = span.start;
        }
        out.push_str(span.marker);
        cursor = cursor.max(span.end);
    }
    if cursor < text.len() {
        emit_unmasked(text, segments, &mut seg_idx, (cursor, text.len()), &mut out);
    }
    out
}

fn emit_unmasked(
    text: &str,
    segments: &[RedactionSegment],
    seg_idx: &mut usize,
    range: (usize, usize),
    out: &mut String,
) {
    let (range_start, range_end) = range;
    while *seg_idx < segments.len() {
        let seg = &segments[*seg_idx];
        let (seg_start, seg_end) = match seg {
            RedactionSegment::Original { start, end }
            | RedactionSegment::Normalized { start, end, .. }
            | RedactionSegment::Redacted { start, end, .. } => (*start, *end),
        };
        if seg_end <= range_start {
            *seg_idx += 1;
            continue;
        }
        if seg_start >= range_end {
            break;
        }
        let sub_start = seg_start.max(range_start);
        let sub_end = seg_end.min(range_end);
        if sub_start < sub_end {
            match seg {
                RedactionSegment::Original { .. } => out.push_str(&text[sub_start..sub_end]),
                RedactionSegment::Normalized {
                    start,
                    end,
                    text: norm,
                } => {
                    if sub_start == *start && sub_end == *end {
                        out.push_str(norm);
                    } else {
                        out.push_str(&text[sub_start..sub_end]);
                    }
                }
                RedactionSegment::Redacted { .. } => {}
            }
        }
        if seg_end <= range_end {
            *seg_idx += 1;
        } else {
            break;
        }
    }
}

/// The first occurrence of `secret` at or after byte offset `from`, as `(start, end)`.
fn find_occurrence(text: &str, secret: &str, from: usize) -> Option<(usize, usize)> {
    let start = from + text.get(from..)?.find(secret)?;
    Some((start, start + secret.len()))
}
