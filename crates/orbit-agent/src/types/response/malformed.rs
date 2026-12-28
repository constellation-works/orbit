//! Diagnostic classification for a terminal answer that started as an Orbit
//! response envelope but is not valid JSON.
//!
//! Diagnostic only: malformed candidates are never repaired, completed, or
//! accepted, and agent text is never quoted into the returned message.

/// Prefix appended after `MISSING_ENVELOPE_MESSAGE: ` for a malformed envelope.
const MALFORMED_ENVELOPE_PREFIX: &str = "malformed JSON response envelope (";

/// Top-level keys defined by the Orbit response envelope schema.
const ENVELOPE_TOP_LEVEL_KEYS: [&str; 5] =
    ["schemaVersion", "status", "result", "error", "durationMs"];

/// Closed set of `serde_json` syntax/EOF descriptions that may appear in a
/// malformed-envelope diagnostic.
///
/// Restricting the emitted kind to this static table guarantees two properties
/// at once: no input text from the agent can ever enter the diagnostic, and
/// `is_missing_envelope_violation` can match the exact closed grammar without
/// accepting arbitrary quoted agent prose.
const KNOWN_JSON_SYNTAX_ERRORS: &[&str] = &[
    "EOF while parsing a list",
    "EOF while parsing an object",
    "EOF while parsing a string",
    "EOF while parsing a value",
    "expected `:`",
    "expected `,` or `]`",
    "expected `,` or `}`",
    "expected ident",
    "expected value",
    "expected `\"`",
    "invalid escape",
    "invalid number",
    "number out of range",
    "invalid unicode code point",
    "control character (\\u0000-\\u001F) found while parsing a string",
    "key must be a string",
    "lone leading surrogate in hex escape",
    "trailing comma",
    "trailing characters",
    "unexpected end of hex escape",
    "recursion limit exceeded",
    "unexpected EOF",
    "JSON syntax error",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MalformedEnvelope {
    kind: &'static str,
    line: usize,
    column: usize,
}

impl MalformedEnvelope {
    pub(super) fn from_serde_error(error: &serde_json::Error) -> Self {
        let line = error.line();
        let column = error.column();
        let rendered = error.to_string();
        let position_suffix = format!(" at line {line} column {column}");
        let raw_kind = rendered
            .strip_suffix(&position_suffix)
            .unwrap_or(rendered.as_str());
        let kind = KNOWN_JSON_SYNTAX_ERRORS
            .iter()
            .copied()
            .find(|known| *known == raw_kind)
            .unwrap_or_else(|| match error.classify() {
                serde_json::error::Category::Eof => "unexpected EOF",
                _ => "JSON syntax error",
            });
        Self { kind, line, column }
    }

    pub(super) fn diagnostic(&self) -> String {
        format!(
            "{MALFORMED_ENVELOPE_PREFIX}{} at line {} column {})",
            self.kind, self.line, self.column
        )
    }
}

/// Does `suffix` (the portion after `"{MISSING_ENVELOPE_MESSAGE}: "`) match
/// the closed malformed-envelope diagnostic grammar?
pub(super) fn matches_malformed_envelope_suffix(suffix: &str) -> bool {
    let Some(rest) = suffix
        .strip_prefix(MALFORMED_ENVELOPE_PREFIX)
        .and_then(|rest| rest.strip_suffix(')'))
    else {
        return false;
    };
    let Some((kind, position)) = rest.rsplit_once(" at line ") else {
        return false;
    };
    let Some((line, column)) = position.split_once(" column ") else {
        return false;
    };
    KNOWN_JSON_SYNTAX_ERRORS.contains(&kind)
        && !line.is_empty()
        && line.bytes().all(|byte| byte.is_ascii_digit())
        && !column.is_empty()
        && column.bytes().all(|byte| byte.is_ascii_digit())
}

/// Does `slice` (beginning at `{` and already rejected by `serde_json`) start
/// like an Orbit response envelope?
///
/// Requires the first JSON key after `{` to be an Orbit envelope top-level key
/// so prose containing `{foo}` alongside a later mention of `"schemaVersion"`
/// is never misclassified. The other identifying keys are searched only within
/// the candidate's own text (see `object_body`), so an unrelated malformed
/// object does not borrow keys from prose after its closing brace. The first
/// key's colon is not required: a missing colon there is the syntax error the
/// diagnostic reports. Envelopes serialized with any top-level key order (such
/// as `BTreeMap`-sorted JSON) are still recognized.
pub(super) fn starts_like_response_envelope(slice: &str) -> bool {
    let Some(rest) = slice.strip_prefix('{') else {
        return false;
    };
    let rest = trim_json_whitespace(rest);
    let Some((first_key, after_key)) = parse_envelope_key_literal(rest) else {
        return false;
    };
    let body = object_body(slice);
    let has_colon = trim_json_whitespace(after_key).starts_with(':');
    match first_key {
        "schemaVersion" => has_colon || has_json_key(body, "status"),
        "status" => has_json_key(body, "schemaVersion"),
        "result" | "error" | "durationMs" => {
            has_json_key(body, "schemaVersion") && has_json_key(body, "status")
        }
        _ => false,
    }
}

fn parse_envelope_key_literal(text: &str) -> Option<(&'static str, &str)> {
    let after_open = text.strip_prefix('"')?;
    for key in ENVELOPE_TOP_LEVEL_KEYS {
        if let Some(after_key) = after_open.strip_prefix(key)
            && let Some(after_close) = after_key.strip_prefix('"')
        {
            return Some((key, after_close));
        }
    }
    None
}

/// The text of the object that begins `slice`, through the brace that closes
/// it, or all of `slice` when the object never closes.
///
/// Braces inside strings do not count, and array brackets are ignored so an
/// unbalanced `[` or `]` cannot shift the object boundary. The scan stops at
/// the closing brace, so text after a malformed candidate is never evidence for
/// it.
fn object_body(slice: &str) -> &str {
    let bytes = slice.as_bytes();
    let mut depth = 0usize;
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return &slice[..=index];
                }
            }
            b'"' => index = closing_quote(bytes, index + 1),
            _ => {}
        }
        index += 1;
    }
    slice
}

/// Index of the quote that closes the string whose content begins at `start`,
/// or `bytes.len()` when the string is unterminated.
fn closing_quote(bytes: &[u8], start: usize) -> usize {
    let mut index = start;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 2,
            b'"' => return index,
            _ => index += 1,
        }
    }
    bytes.len()
}

fn has_json_key(haystack: &str, key: &str) -> bool {
    let bytes = haystack.as_bytes();
    let needle_len = key.len();
    let mut offset = 0;
    while let Some(pos) = haystack[offset..].find(key) {
        let start = offset + pos;
        let end = start + needle_len;
        if start >= 1
            && bytes[start - 1] == b'"'
            && !is_escaped_quote(bytes, start - 1)
            && bytes.get(end) == Some(&b'"')
            && trim_json_whitespace(&haystack[end + 1..]).starts_with(':')
        {
            return true;
        }
        offset = start + 1;
    }
    false
}

fn is_escaped_quote(bytes: &[u8], quote_index: usize) -> bool {
    let mut backslashes = 0usize;
    let mut index = quote_index;
    while index > 0 && bytes[index - 1] == b'\\' {
        backslashes += 1;
        index -= 1;
    }
    backslashes % 2 == 1
}

fn trim_json_whitespace(text: &str) -> &str {
    text.trim_start_matches([' ', '\t', '\r', '\n'])
}
