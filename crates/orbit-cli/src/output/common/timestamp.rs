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
