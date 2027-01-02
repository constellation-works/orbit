//! Shared strict parser for relative duration spans such as `14d` or `2hours`.
//!
//! A leaf: it imports no application module, so both agent queries and
//! resident metric windows share one unit rule while keeping their own
//! timestamp wrappers and error messages.

/// Why [`parse_span`] refused a duration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SpanError {
    /// Not a non-negative integer amount followed by a known unit.
    Malformed,
    /// Well formed, but too large for a `chrono::Duration`.
    OutOfRange,
}

/// Parse a non-negative relative duration span such as `14d`, ignoring
/// whitespace.
///
/// Supported units are `m`/`min`/`minute`, `h`/`hour`, `d`/`day` and
/// `w`/`week`. A plural trailing `s` is accepted once and only on the long
/// unit names (`min`, `minute`, `hour`, `day`, `week`), so `5ms`, `2hs`,
/// `3dss` and `10wss` are rejected as [`SpanError::Malformed`].
pub(crate) fn parse_span(raw: &str) -> Result<chrono::Duration, SpanError> {
    let compact: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    let split = compact
        .find(|c: char| c.is_ascii_alphabetic())
        .ok_or(SpanError::Malformed)?;
    let (amount, unit) = compact.split_at(split);
    // A plural is one `s` on a long unit name. Any other trailing `s` stays on
    // the unit, so `5ms`, `2hs`, `3dss` and `10wss` are refused below.
    let unit = match unit.strip_suffix('s') {
        Some(singular) if matches!(singular, "min" | "minute" | "hour" | "day" | "week") => {
            singular
        }
        _ => unit,
    };
    let amount = amount
        .parse::<i64>()
        .ok()
        .filter(|amount| *amount >= 0)
        .ok_or(SpanError::Malformed)?;
    let span = match unit {
        "m" | "min" | "minute" => chrono::Duration::try_minutes(amount),
        "h" | "hour" => chrono::Duration::try_hours(amount),
        "d" | "day" => chrono::Duration::try_days(amount),
        "w" | "week" => chrono::Duration::try_weeks(amount),
        _ => return Err(SpanError::Malformed),
    };
    span.ok_or(SpanError::OutOfRange)
}
