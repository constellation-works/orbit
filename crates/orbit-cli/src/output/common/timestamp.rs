//! The one short UTC time form every human CLI view prints. Machine output
//! (JSON, NDJSON) keeps its full RFC 3339 value and never calls this.

use chrono::{DateTime, Datelike, Utc};

/// A UTC time as `HH:MM` on `now`'s UTC date, `MM-DD HH:MM` earlier in
/// `now`'s UTC year, and `YYYY-MM-DD HH:MM` in any other year, so a stamp from
/// last year cannot read as this year's.
pub(crate) fn short_utc_at(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    if at.date_naive() == now.date_naive() {
        at.format("%H:%M").to_string()
    } else if at.year() == now.year() {
        at.format("%m-%d %H:%M").to_string()
    } else {
        at.format("%Y-%m-%d %H:%M").to_string()
    }
}

/// [`short_utc_at`] against the current UTC time.
pub(crate) fn short_utc(at: DateTime<Utc>) -> String {
    short_utc_at(at, Utc::now())
}

/// Like [`short_utc_at`] for a stamp that is only text, such as an RFC 3339
/// value a tool serialized. Text that is not a valid RFC 3339 time is returned
/// unchanged.
pub(crate) fn short_utc_str_at(raw: &str, now: DateTime<Utc>) -> String {
    parse_rfc3339(raw).map_or_else(|| raw.to_string(), |at| short_utc_at(at, now))
}

/// [`short_utc_str_at`] against the current UTC time.
pub(crate) fn short_utc_str(raw: &str) -> String {
    short_utc_str_at(raw, Utc::now())
}

/// A record timestamp as the tool serializes it (RFC 3339), in UTC.
pub(crate) fn parse_rfc3339(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

/// `prose` with every RFC 3339 timestamp it carries rewritten in the short
/// UTC form, for a human sentence a core read model built with full RFC 3339
/// values (whose JSON and stored forms keep them). Text that only resembles
/// a timestamp is left unchanged.
pub(crate) fn short_utc_prose(prose: &str) -> String {
    let now = Utc::now();
    let bytes = prose.as_bytes();
    let mut out = String::with_capacity(prose.len());
    let mut index = 0;
    while index < bytes.len() {
        // A digit just before the pattern is part of a longer number, not
        // the start of a timestamp.
        let found = (index == 0 || !bytes[index - 1].is_ascii_digit())
            .then(|| scan_timestamp(&bytes[index..]))
            .flatten();
        match found {
            Some((at, len)) => {
                out.push_str(&short_utc_at(at, now));
                index += len;
            }
            None => {
                let len = utf8_len(bytes[index]);
                out.push_str(&prose[index..index + len]);
                index += len;
            }
        }
    }
    out
}

/// The timestamp at the start of `bytes` and its length, when the bytes open
/// with an RFC 3339 date-time (`YYYY-MM-DD` then `T` or a space, a time with
/// seconds, optional fraction and zone) that parses. Anything else is not a
/// timestamp a core sentence can carry.
fn scan_timestamp(bytes: &[u8]) -> Option<(DateTime<Utc>, usize)> {
    let digits = |range: std::ops::Range<usize>| {
        bytes
            .get(range)
            .is_some_and(|part| part.iter().all(u8::is_ascii_digit))
    };
    if !(digits(0..4)
        && bytes.get(4) == Some(&b'-')
        && digits(5..7)
        && bytes.get(7) == Some(&b'-')
        && digits(8..10)
        && matches!(bytes.get(10), Some(b'T' | b' '))
        && digits(11..13)
        && bytes.get(13) == Some(&b':')
        && digits(14..16)
        && bytes.get(16) == Some(&b':')
        && digits(17..19))
    {
        return None;
    }
    let mut end = 19;
    if bytes.get(end) == Some(&b'.') {
        end += 1;
        let start = end;
        while bytes.get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
        }
        if end == start {
            return None;
        }
    }
    match bytes.get(end) {
        Some(b'Z' | b'z') => end += 1,
        Some(b'+' | b'-')
            if digits(end + 1..end + 3)
                && bytes.get(end + 3) == Some(&b':')
                && digits(end + 4..end + 6) =>
        {
            end += 6;
        }
        _ => {}
    }
    let raw = std::str::from_utf8(&bytes[..end]).ok()?;
    let parsed = parse_rfc3339(raw).or_else(|| {
        // The space separator a core `%Y-%m-%d %H:%M:%SZ` format carries:
        // parse it as the RFC 3339 value it denotes.
        let mut normalized = raw.to_string();
        normalized.replace_range(10..11, "T");
        parse_rfc3339(&normalized)
    })?;
    Some((parsed, end))
}

/// The length in bytes of the UTF-8 scalar starting with `first`.
fn utf8_len(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first >= 0xF0 {
        4
    } else if first >= 0xE0 {
        3
    } else {
        2
    }
}
