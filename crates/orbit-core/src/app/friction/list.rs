//! `list`: list friction records through the wire filter.

use chrono::{DateTime, TimeZone, Utc};
use orbit_common::OrbitError;
use orbit_common::governance::friction::FRICTION_LIST_RESPONSE_MODE_WITH_NOTES;
use orbit_common::governance::operation::OperationInput;
use orbit_store::contract::{FrictionListFilter, FrictionReadFilter};
use orbit_types::record::FrictionStatus;
use serde_json::{Value, json};

use super::record::parse_status;
use crate::app::search::whitespace_query_note;
use crate::runtime::Stored;
use crate::runtime::stored::friction::WorkspaceFrictions;
use crate::unit::friction::ReadOptions;
use crate::unit::friction::identify;
use crate::unit::friction::record_to_json;
use crate::unit::friction::render_applicability;
use crate::unit::friction::shared_record_json;
use crate::unit::friction::workspace_names;

type DateBounds = (Option<DateTime<Utc>>, Option<DateTime<Utc>>);

pub(super) fn list(
    runtime: &Stored,
    store: &WorkspaceFrictions,
    input: &OperationInput,
    hub_granted: bool,
) -> Result<Value, OrbitError> {
    let options = ReadOptions::parse(input)?;
    list_in(runtime, store, input, &options, hub_granted)
}

/// Translate the wire filter into the store filter, including the page, so
/// SQLite decides which rows exist before any body is decoded.
fn list_in(
    runtime: &crate::runtime::Stored,
    store: &WorkspaceFrictions,
    input: &OperationInput,
    options: &ReadOptions,
    hub_granted: bool,
) -> Result<Value, OrbitError> {
    let response_mode = input.optional_string("response_mode")?;
    let with_notes = match response_mode.as_deref() {
        None => false,
        Some(FRICTION_LIST_RESPONSE_MODE_WITH_NOTES) => true,
        Some(value) => {
            return Err(OrbitError::InvalidInput(format!(
                "`response_mode` must be `{FRICTION_LIST_RESPONSE_MODE_WITH_NOTES}`, got '{value}'"
            )));
        }
    };
    let (from, to) = date_bounds(input)?;
    let newest_first = match input.optional_string("order")?.as_deref() {
        None | Some("oldest") => false,
        Some("newest") => true,
        Some(value) => {
            return Err(OrbitError::InvalidInput(format!(
                "`order` must be `oldest` or `newest`, got '{value}'"
            )));
        }
    };
    let filter = FrictionListFilter {
        model: input.optional_string("model")?,
        statuses: input
            .optional_string("status")?
            .map(|statuses| parse_status_filter(&statuses))
            .transpose()?
            .unwrap_or_default(),
        tag: input.optional_string("tag")?,
        q: input.optional_string("q")?,
        from,
        to,
        limit: input.optional_count("limit")?,
        offset: input.optional_count("offset")?.unwrap_or(0),
        newest_first,
    };
    if options.uses_hub_query() {
        let scope = options.resolve(runtime, hub_granted)?;
        let query = filter.q.clone();
        let read = FrictionReadFilter {
            page: filter,
            applicable_workspace_id: scope.applies_to.clone(),
            ..Default::default()
        };
        let records = runtime
            .sqlite_store()?
            .read()?
            .friction()
            .list_visible(&scope.origins.keys().cloned().collect::<Vec<_>>(), &read)?;
        let names = workspace_names(runtime);
        let records = records
            .into_iter()
            .map(|row| shared_record_json(row, &scope.origins, &names))
            .collect::<Result<Vec<_>, OrbitError>>()?;
        // The bare array has no place to say a partition is missing, so it
        // refuses rather than pass a partial page off as the whole one.
        let coverage = scope.coverage_note();
        if let Some(note) = coverage.as_ref().filter(|_| !with_notes) {
            return Err(OrbitError::Migration(format!(
                "{note}; request `response_mode` `{FRICTION_LIST_RESPONSE_MODE_WITH_NOTES}` to read the partial list"
            )));
        }
        let mut payload = list_payload(records, query.as_deref(), with_notes);
        if let (Some(note), Some(notes)) = (coverage, payload["notes"].as_array_mut()) {
            notes.push(json!(note));
        }
        return Ok(payload);
    }
    let stored = store.list(&filter)?;
    let ids = stored
        .iter()
        .map(|stored| stored.record.id.as_str())
        .collect::<Vec<_>>();
    let mut canonical = store.canonical_ids(&ids)?;
    let names = if stored
        .iter()
        .any(|row| !row.applicable_workspace_ids.is_empty())
    {
        workspace_names(runtime)
    } else {
        Default::default()
    };
    let records = stored
        .into_iter()
        .map(|stored| {
            let canonical_id = canonical.remove(&stored.record.id);
            let targets = stored.applicable_workspace_ids.clone();
            let mut value = identify(
                record_to_json(stored)?,
                store.workspace_id(),
                canonical_id.as_deref(),
            );
            render_applicability(&mut value, &targets, &names);
            Ok(value)
        })
        .collect::<Result<Vec<_>, OrbitError>>()?;
    Ok(list_payload(records, filter.q.as_deref(), with_notes))
}

/// Preserve the historical array unless the caller explicitly requests the
/// stable notes envelope. The envelope shape does not depend on query results.
fn list_payload(records: Vec<Value>, query: Option<&str>, with_notes: bool) -> Value {
    if with_notes {
        let notes = if records.is_empty() {
            query
                .and_then(|query| whitespace_query_note(query, true))
                .into_iter()
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        return json!({ "records": records, "notes": notes });
    }
    Value::Array(records)
}

pub(super) fn date_bounds(input: &OperationInput) -> Result<DateBounds, OrbitError> {
    let month = input
        .optional_string("month")?
        .map(|month| parse_month_bounds(&month))
        .transpose()?;
    let from = input
        .optional_string("from")?
        .map(|raw| parse_timestamp("from", &raw))
        .transpose()?
        .or(month.map(|(date, _)| date));
    let to = input
        .optional_string("to")?
        .map(|raw| parse_timestamp("to", &raw))
        .transpose()?
        .or(month.map(|(_, date)| date));
    Ok((from, to))
}

fn parse_timestamp(field: &str, raw: &str) -> Result<DateTime<Utc>, OrbitError> {
    DateTime::parse_from_rfc3339(raw)
        .map(|value| value.with_timezone(&Utc))
        .map_err(|error| OrbitError::InvalidInput(format!("`{field}` must be RFC3339: {error}")))
}

fn parse_month_bounds(raw: &str) -> Result<(DateTime<Utc>, DateTime<Utc>), OrbitError> {
    let bytes = raw.as_bytes();
    let format_ok = bytes.len() == 7
        && bytes[4] == b'-'
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[5..].iter().all(u8::is_ascii_digit);
    if !format_ok {
        return Err(OrbitError::InvalidInput(format!(
            "`month` must be in YYYY-MM format, got '{raw}'"
        )));
    }
    let year = raw[..4].parse::<i32>().map_err(|_| {
        OrbitError::InvalidInput(format!("invalid year component in `month`: {raw}"))
    })?;
    let month = raw[5..].parse::<u32>().map_err(|_| {
        OrbitError::InvalidInput(format!("invalid month component in `month`: {raw}"))
    })?;
    if !(1..=12).contains(&month) {
        return Err(OrbitError::InvalidInput(format!(
            "`month` component must be 01-12, got '{raw}'"
        )));
    }
    let start = Utc
        .with_ymd_and_hms(year, month, 1, 0, 0, 0)
        .single()
        .ok_or_else(|| OrbitError::InvalidInput(format!("invalid `month`: {raw}")))?;
    let (next_year, next_month) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let end_exclusive = Utc
        .with_ymd_and_hms(next_year, next_month, 1, 0, 0, 0)
        .single()
        .ok_or_else(|| OrbitError::InvalidInput(format!("invalid `month`: {raw}")))?;
    Ok((start, end_exclusive - chrono::Duration::nanoseconds(1)))
}

/// A list's status filter: one status, several comma-separated, or `all`
/// for every status (an empty filter).
fn parse_status_filter(raw: &str) -> Result<Vec<FrictionStatus>, OrbitError> {
    if raw.trim() == "all" {
        return Ok(Vec::new());
    }
    raw.split(',')
        .map(str::trim)
        .filter(|status| !status.is_empty())
        .map(parse_status)
        .collect()
}
