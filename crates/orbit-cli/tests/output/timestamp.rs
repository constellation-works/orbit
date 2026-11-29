use chrono::{DateTime, Utc};
use serde_json::json;

use crate::output::timestamp::{parse_rfc3339, short_utc_at, short_utc_str_at};

fn pinned_now() -> DateTime<Utc> {
    parse_rfc3339("2026-11-29T15:00:00Z").expect("valid pinned clock")
}

#[test]
fn offset_time_on_the_utc_date_is_clock_only() {
    assert_eq!(
        short_utc_str_at("2026-11-29T12:34:56+02:00", pinned_now()),
        "10:34"
    );
}

#[test]
fn earlier_day_in_the_utc_year_drops_the_year() {
    assert_eq!(
        short_utc_str_at("2026-11-28T23:34:56Z", pinned_now()),
        "11-28 23:34"
    );
}

#[test]
fn earlier_utc_year_keeps_the_year() {
    assert_eq!(
        short_utc_str_at("2025-12-31T23:00:00Z", pinned_now()),
        "2025-12-31 23:00"
    );
}

#[test]
fn offset_that_crosses_the_utc_date_uses_the_utc_date() {
    assert_eq!(
        short_utc_str_at("2026-11-29T01:30:00+02:00", pinned_now()),
        "11-28 23:30"
    );
    assert_eq!(
        short_utc_str_at("2027-01-01T00:30:00+02:00", pinned_now()),
        "12-31 22:30"
    );
}

#[test]
fn the_year_boundary_follows_the_pinned_clock() {
    let now = parse_rfc3339("2027-01-01T00:10:00Z").expect("valid");
    assert_eq!(
        short_utc_str_at("2026-12-31T23:00:00Z", now),
        "2026-12-31 23:00"
    );
    assert_eq!(short_utc_str_at("2027-01-01T00:05:00Z", now), "00:05");
}

#[test]
fn invalid_text_is_not_parsed_and_falls_back_unchanged() {
    for raw in [
        "",
        "not-a-time",
        "2026-11-29",
        "2026-11-29 12:34:56",
        "2026-13-40T99:00:00Z",
    ] {
        assert_eq!(parse_rfc3339(raw), None, "{raw}");
        assert_eq!(short_utc_str_at(raw, pinned_now()), raw);
    }
}

#[test]
fn machine_output_keeps_the_full_utc_stamp() {
    let at = parse_rfc3339("2026-11-29T12:34:56+02:00").expect("valid");
    let value = json!({ "at": at });
    assert_eq!(value["at"], "2026-11-29T10:34:56Z");
    assert_eq!(short_utc_at(at, pinned_now()), "10:34");
}
