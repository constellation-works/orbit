//! One-line human summary of a JSON task history note.
//!
//! A history note often holds a machine record: schema ids, run and operation
//! ids, digests. Only human-oriented fields are eligible for a summary, so a
//! timeline row never shows bookkeeping. The stored note is never rewritten.
//! The dashboard's `historyJsonSummary` (`task-history.js`) mirrors this
//! allowlist and filter; change both together.

use serde_json::Value;

/// Longest summary kept, in characters, before it is cut with an ellipsis.
const SUMMARY_MAX_CHARS: usize = 75;

/// What a JSON object note with no human-oriented field summarizes to.
const STRUCTURED_NOTE: &str = "structured note";

/// String fields shown as-is, in this order.
const TEXT_FIELDS: [&str; 13] = [
    "summary",
    "disposition",
    "verdict",
    "blocker",
    "detail",
    "tool",
    "phase",
    "ref",
    "outcome",
    "status",
    "code",
    "action",
    "reason",
];

/// The summary of a history note: a JSON object note reduces to its
/// human-oriented fields, a JSON array note to its item count, and a
/// `[marker] {json} trailing text` note to the marker, the object's
/// human-oriented fields and the trailing text. Any other note is returned
/// unchanged.
///
/// Arbitrary scalar fields can hold ledger keys, identifiers or hashes, so
/// only `summary`, `disposition`, `verdict`, `blocker`, `detail`, `tool`,
/// `phase`, `ref`, `outcome`, `status`, `code`, `action`, `reason`, `class`,
/// `provider`, `classification` and `attempts` are eligible (the last four,
/// with their labels). Words containing `sha256` or a 32+ character hex run are
/// dropped.
pub fn history_note_summary(note: &str) -> String {
    let summary = match serde_json::from_str::<Value>(note) {
        Ok(Value::Object(object)) => {
            let parts = object_parts(&object);
            if parts.is_empty() {
                STRUCTURED_NOTE.to_owned()
            } else {
                parts.join(" · ")
            }
        }
        Ok(Value::Array(items)) => {
            let count = items.len();
            format!("{count} item{}", if count == 1 { "" } else { "s" })
        }
        _ => match marker_note(note) {
            Some((marker, object, trailing)) => {
                let mut parts = vec![history_text_words(marker)];
                parts.extend(object_parts(&object));
                parts.push(history_text_words(trailing));
                parts.retain(|part| !part.is_empty());
                parts.join(" · ")
            }
            None => return note.to_owned(),
        },
    };
    let mut chars = summary.chars();
    let prefix: String = chars.by_ref().take(SUMMARY_MAX_CHARS).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

/// The human-oriented parts of a JSON object note, in display order.
fn object_parts(object: &serde_json::Map<String, Value>) -> Vec<String> {
    let words = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(history_text_words)
            .filter(|value| !value.is_empty())
    };
    let mut parts: Vec<String> = TEXT_FIELDS.iter().copied().filter_map(words).collect();
    for label in ["class", "provider", "classification"] {
        parts.extend(words(label).map(|value| format!("{label}={value}")));
    }
    parts.extend(
        object
            .get("attempts")
            .and_then(Value::as_u64)
            .map(|attempts| format!("attempts={attempts}")),
    );
    parts
}

/// Splits a `[marker] {json-object} trailing text` note into the marker, the
/// object and the trimmed trailing text.
fn marker_note(note: &str) -> Option<(&str, serde_json::Map<String, Value>, &str)> {
    let (marker, rest) = note.trim().strip_prefix('[')?.split_once(']')?;
    if marker.is_empty()
        || !marker
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        return None;
    }
    let rest = rest.trim_start();
    if !rest.starts_with('{') {
        return None;
    }
    let mut stream = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
    let Value::Object(object) = stream.next()?.ok()? else {
        return None;
    };
    Some((marker, object, rest[stream.byte_offset()..].trim()))
}

/// Keeps the words of a note field that are not digests or long hex identifiers.
fn history_text_words(value: &str) -> String {
    value
        .split_whitespace()
        .filter(|word| {
            let lower = word.to_ascii_lowercase();
            !lower.contains("sha256")
                && !word
                    .split(|c: char| !c.is_ascii_hexdigit())
                    .any(|part| part.len() >= 32)
        })
        .collect::<Vec<_>>()
        .join(" ")
}
