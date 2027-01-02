//! SQL for the friction record tables (ORB-10680).
//!
//! Every predicate the file scan used to apply in Rust — workspace, status,
//! model, tag, date range, free text — is expressed here as SQL, together with
//! ordering and the `LIMIT`/`OFFSET` page. SQLite therefore decides which rows
//! exist before any body reaches Rust, which is what keeps list memory
//! proportional to the requested page rather than to the retained corpus.

use chrono::{DateTime, SecondsFormat, Utc};
use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use orbit_common::text::unicode_lower;
use orbit_types::record::{FrictionDedupeKey, FrictionRecord, FrictionStatus};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, Row};
use std::path::PathBuf;
use std::str::FromStr;

use super::FrictionRepository;
use crate::contract::{
    FrictionListFilter, FrictionReadFilter, IdentifiedFriction, StoredFrictionRecord,
};
use crate::driver::sqlite::host::connection::UNICODE_LOWER_SQL;

/// Columns every record read selects, in decode order.
const RECORD_COLUMNS: &str = "r.friction_id, r.title, r.model, r.status, \
     r.created_at, r.resolved_at, r.during_task, r.resolved_by_task, r.tags_json, \
     r.body, r.legacy_path, r.rehome_to, r.applicable_workspace_ids, r.actor_json";

pub(super) const IDENTITY_JOIN: &str = "LEFT JOIN friction_identity i \
    ON i.workspace_id = r.workspace_id AND i.friction_id = r.friction_id";

/// A `WHERE` fragment plus its bound parameters, built once and reused by the
/// list and count paths.
pub(super) struct RecordPredicate {
    pub(super) sql: String,
    pub(super) params: Vec<SqlValue>,
}

impl<Access> FrictionRepository<'_, Access> {
    /// Reads one page of friction records. Ordering matches the retired scan
    /// (`created_at`, then id), reversed when the filter asks for newest first,
    /// so pagination is stable across calls.
    pub fn list(
        &self,
        workspace_id: &str,
        filter: &FrictionListFilter,
    ) -> Result<Vec<StoredFrictionRecord>, OrbitError> {
        let filter = FrictionReadFilter {
            page: filter.clone(),
            ..Default::default()
        };
        list_page(self.conn, &[workspace_id], &filter, false)
            .map(|rows| rows.into_iter().map(|row| row.stored).collect())
    }

    /// One ordered page over explicitly authorized origin partitions.
    pub fn list_visible(
        &self,
        workspace_ids: &[String],
        filter: &FrictionReadFilter,
    ) -> Result<Vec<IdentifiedFriction>, OrbitError> {
        let workspaces = workspace_ids.iter().map(String::as_str).collect::<Vec<_>>();
        list_page(self.conn, &workspaces, filter, true)
    }

    /// Oldest row in `workspace_id` matching `dedupe_key`.
    ///
    /// Current rows match on the typed `automatic_dedupe_key` column directly.
    /// Legacy rows whose typed column is `NULL` fall back to the full
    /// `dedupe-key:` marker line (including its trailing newline, so a longer key
    /// sharing this prefix stays distinct). Ordering stays `(created_at,
    /// friction_id)` across coexisting typed and legacy rows. Callers hold the
    /// write transaction when this result decides whether to insert.
    pub fn first_with_dedupe_key(
        &self,
        workspace_id: &str,
        dedupe_key: &FrictionDedupeKey,
    ) -> Result<Option<StoredFrictionRecord>, OrbitError> {
        let legacy_marker = dedupe_key.legacy_body_marker_line();
        let mut statement = self
            .conn
            .prepare(&format!(
                "SELECT {RECORD_COLUMNS} FROM friction_records r \
                 WHERE r.workspace_id = ?1 \
                   AND ( \
                       r.automatic_dedupe_key = ?2 \
                       OR (r.automatic_dedupe_key IS NULL AND instr(r.body, ?3) > 0) \
                   ) \
                 ORDER BY r.created_at ASC, r.friction_id ASC \
                 LIMIT 1"
            ))
            .map_err(sqlite_store_error)?;
        let mut rows = statement
            .query(rusqlite::params![
                workspace_id,
                dedupe_key.as_str(),
                legacy_marker
            ])
            .map_err(sqlite_store_error)?;
        match rows.next().map_err(sqlite_store_error)? {
            Some(row) => Ok(Some(decode_record(row)?)),
            None => Ok(None),
        }
    }

    /// Persisted typed automatic dedupe key for one friction row, if any.
    pub fn dedupe_key(
        &self,
        workspace_id: &str,
        id: &str,
    ) -> Result<Option<FrictionDedupeKey>, OrbitError> {
        let raw = self
            .conn
            .query_row(
                "SELECT automatic_dedupe_key FROM friction_records
                 WHERE workspace_id = ?1 AND friction_id = ?2",
                rusqlite::params![workspace_id, id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .map_err(sqlite_store_error)?
            .flatten();
        match raw {
            Some(value) => FrictionDedupeKey::new(value).map(Some).map_err(|error| {
                OrbitError::Store(format!(
                    "friction record {id} has invalid automatic_dedupe_key: {error}"
                ))
            }),
            None => Ok(None),
        }
    }

    /// One friction row by its workspace-local ID.
    pub fn get(
        &self,
        workspace_id: &str,
        id: &str,
    ) -> Result<Option<StoredFrictionRecord>, OrbitError> {
        let mut statement = self
            .conn
            .prepare(&format!(
                "SELECT {RECORD_COLUMNS} FROM friction_records r \
                 WHERE r.workspace_id = ?1 AND r.friction_id = ?2"
            ))
            .map_err(sqlite_store_error)?;
        let mut rows = statement
            .query(rusqlite::params![workspace_id, id])
            .map_err(sqlite_store_error)?;
        match rows.next().map_err(sqlite_store_error)? {
            Some(row) => Ok(Some(decode_record(row)?)),
            None => Ok(None),
        }
    }

    /// Workspace IDs outside this partition that already hold `id`.
    ///
    /// Friction IDs are workspace-local (ORB-11078). This lookup is the
    /// ownership probe that distinguishes a dangling local miss from a
    /// cross-workspace ID that must not count as coverage.
    pub fn foreign_owners_of(
        &self,
        workspace_id: &str,
        id: &str,
    ) -> Result<Vec<String>, OrbitError> {
        let mut statement = self
            .conn
            .prepare(
                "SELECT workspace_id FROM friction_records \
                 WHERE friction_id = ?1 AND workspace_id != ?2 \
                 ORDER BY workspace_id",
            )
            .map_err(sqlite_store_error)?;
        let rows = statement
            .query_map(rusqlite::params![id, workspace_id], |row| {
                row.get::<_, String>(0)
            })
            .map_err(sqlite_store_error)?;
        let mut owners = Vec::new();
        for row in rows {
            owners.push(row.map_err(sqlite_store_error)?);
        }
        Ok(owners)
    }
}

/// Canonical, fixed-width, lexicographically ordered timestamp encoding.
///
/// Ordering and range predicates run against the stored text directly, so the
/// encoding has to sort the same way the instants do.
pub(super) fn encode_timestamp(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(SecondsFormat::Nanos, true)
}

pub(super) fn decode_timestamp(raw: &str) -> Result<DateTime<Utc>, OrbitError> {
    DateTime::parse_from_rfc3339(raw)
        .map(|value| value.with_timezone(&Utc))
        .map_err(|error| OrbitError::Store(format!("friction timestamp '{raw}': {error}")))
}

/// Builds the predicate with explicit `?N` placeholders. The free-text clause
/// repeats one bound parameter across seven columns, so anonymous `?` would
/// mis-number every parameter after it.
pub(super) fn build_predicate(workspaces: &[&str], read: &FrictionReadFilter) -> RecordPredicate {
    let filter = &read.page;
    let mut clauses = Vec::new();
    let mut params: Vec<SqlValue> = Vec::new();
    let bind = |params: &mut Vec<SqlValue>, value: SqlValue| -> usize {
        params.push(value);
        params.len()
    };

    if workspaces.is_empty() {
        clauses.push("0".into());
    } else {
        let placeholders = workspaces
            .iter()
            .map(|id| {
                let index = bind(&mut params, SqlValue::Text((*id).to_string()));
                format!("?{index}")
            })
            .collect::<Vec<_>>();
        clauses.push(format!("r.workspace_id IN ({})", placeholders.join(", ")));
    }

    if let Some(id) = &read.applicable_workspace_id {
        let index = bind(&mut params, SqlValue::Text(id.clone()));
        clauses.push(format!(
            "EXISTS (SELECT 1 FROM json_each(r.applicable_workspace_ids) a WHERE a.value = ?{index})"
        ));
    }
    // Stored friction tags keep their case, so a `tag` needle and the stored
    // tag both take the per-character fold `exclude_tag` uses below.
    for tag in &read.tags {
        let index = bind(&mut params, SqlValue::Text(unicode_lower(tag)));
        clauses.push(format!(
            "EXISTS (SELECT 1 FROM friction_record_tags t
             WHERE t.workspace_id = r.workspace_id AND t.friction_id = r.friction_id
               AND {UNICODE_LOWER_SQL}(t.tag) = ?{index})"
        ));
    }

    // Exclusions compare the same Unicode fold the local post-filter applies
    // to stored tags. SQLite's `lower()` folds ASCII only, so `Équipe` stored
    // in a custom taxonomy would otherwise survive `exclude_tag Équipe`.
    for tag in &read.exclude_tags {
        let index = bind(&mut params, SqlValue::Text(unicode_lower(tag)));
        clauses.push(format!(
            "NOT EXISTS (SELECT 1 FROM friction_record_tags t
             WHERE t.workspace_id = r.workspace_id AND t.friction_id = r.friction_id
               AND {UNICODE_LOWER_SQL}(t.tag) = ?{index})"
        ));
    }
    for prefix in &read.exclude_tag_namespaces {
        let prefix = unicode_lower(prefix);
        let width = prefix.chars().count();
        let index = bind(&mut params, SqlValue::Text(prefix));
        clauses.push(format!(
            "NOT EXISTS (SELECT 1 FROM friction_record_tags t
             WHERE t.workspace_id = r.workspace_id AND t.friction_id = r.friction_id
               AND substr({UNICODE_LOWER_SQL}(t.tag), 1, {width}) = ?{index})"
        ));
    }

    if let Some(model) = &filter.model {
        let index = bind(&mut params, SqlValue::Text(model.clone()));
        clauses.push(format!("r.model = ?{index}"));
    }
    if !filter.statuses.is_empty() {
        let placeholders = filter
            .statuses
            .iter()
            .map(|status| {
                let index = bind(&mut params, SqlValue::Text(status.as_str().to_string()));
                format!("?{index}")
            })
            .collect::<Vec<_>>();
        clauses.push(format!("r.status IN ({})", placeholders.join(", ")));
    }
    if let Some(tag) = &filter.tag {
        let index = bind(&mut params, SqlValue::Text(tag.clone()));
        clauses.push(format!(
            "EXISTS (SELECT 1 FROM friction_record_tags t \
             WHERE t.workspace_id = r.workspace_id AND t.friction_id = r.friction_id \
             AND t.tag = ?{index})"
        ));
    }
    if let Some(from) = filter.from {
        let index = bind(&mut params, SqlValue::Text(encode_timestamp(from)));
        clauses.push(format!("r.created_at >= ?{index}"));
    }
    if let Some(to) = filter.to {
        let index = bind(&mut params, SqlValue::Text(encode_timestamp(to)));
        clauses.push(format!("r.created_at <= ?{index}"));
    }
    if let Some(query) = &filter.q {
        let needle = unicode_lower(query.trim());
        if !needle.is_empty() {
            let index = bind(&mut params, SqlValue::Text(needle));
            // Mirrors the scan predicate field for field so a saved query keeps
            // matching the same records after the cutover. Stored text is
            // lowered by the same Unicode function as the needle; SQLite's own
            // `lower()` folds ASCII only.
            let lower = UNICODE_LOWER_SQL;
            clauses.push(format!(
                "(instr({lower}(r.friction_id), ?{index}) > 0 \
                 OR instr(lower(i.canonical_id), ?{index}) > 0 \
                 OR instr({lower}(COALESCE(r.title, '')), ?{index}) > 0 \
                 OR instr({lower}(r.model), ?{index}) > 0 \
                 OR instr(r.status, ?{index}) > 0 \
                 OR instr({lower}(COALESCE(r.during_task, '')), ?{index}) > 0 \
                 OR instr({lower}(r.body), ?{index}) > 0 \
                 OR EXISTS (SELECT 1 FROM friction_record_tags t \
                    WHERE t.workspace_id = r.workspace_id \
                    AND t.friction_id = r.friction_id \
                    AND instr({lower}(t.tag), ?{index}) > 0))"
            ));
        }
    }

    RecordPredicate {
        sql: clauses.join(" AND "),
        params,
    }
}

fn list_page(
    conn: &Connection,
    workspaces: &[&str],
    filter: &FrictionReadFilter,
    canonical_order: bool,
) -> Result<Vec<IdentifiedFriction>, OrbitError> {
    let predicate = build_predicate(workspaces, filter);
    let filter = &filter.page;
    let mut params = predicate.params;
    // A negative LIMIT is SQLite's "no bound"; OFFSET still applies.
    params.push(SqlValue::Integer(match filter.limit {
        Some(limit) => i64::try_from(limit).unwrap_or(i64::MAX),
        None => -1,
    }));
    let limit_index = params.len();
    params.push(SqlValue::Integer(
        i64::try_from(filter.offset).unwrap_or(i64::MAX),
    ));
    let offset_index = params.len();
    let direction = if filter.newest_first { "DESC" } else { "ASC" };
    let tie_breaker = if canonical_order {
        format!("i.sequence {direction}, r.workspace_id {direction}, r.friction_id {direction}")
    } else {
        format!("r.friction_id {direction}")
    };
    let sql = format!(
        "SELECT {RECORD_COLUMNS}, r.workspace_id, i.canonical_id FROM friction_records r {IDENTITY_JOIN} \
         WHERE {} ORDER BY r.created_at {direction}, {tie_breaker} \
         LIMIT ?{limit_index} OFFSET ?{offset_index}",
        predicate.sql
    );

    let mut statement = conn.prepare_cached(&sql).map_err(sqlite_store_error)?;
    let rows = statement
        .query_map(rusqlite::params_from_iter(params.iter()), |row| {
            let workspace_id = row.get(14)?;
            let canonical_id = row.get(15)?;
            Ok(decode_record(row).map(|stored| IdentifiedFriction {
                stored,
                workspace_id,
                canonical_id,
            }))
        })
        .map_err(sqlite_store_error)?;

    let mut records = Vec::new();
    for row in rows {
        records.push(row.map_err(sqlite_store_error)??);
    }
    Ok(records)
}

fn decode_record(row: &Row<'_>) -> Result<StoredFrictionRecord, OrbitError> {
    let get_text = |index: usize| -> Result<String, OrbitError> {
        row.get::<_, String>(index).map_err(sqlite_store_error)
    };
    let get_optional = |index: usize| -> Result<Option<String>, OrbitError> {
        row.get::<_, Option<String>>(index)
            .map_err(sqlite_store_error)
    };

    let id = get_text(0)?;
    let status_raw = get_text(3)?;
    let status = FrictionStatus::from_str(&status_raw).map_err(|error| {
        OrbitError::Store(format!(
            "friction record {id} has status '{status_raw}': {error}"
        ))
    })?;
    let tags: Vec<String> = serde_json::from_str(&get_text(8)?)
        .map_err(|error| OrbitError::Store(format!("friction record {id} tags: {error}")))?;
    let resolved_at = get_optional(5)?
        .map(|raw| decode_timestamp(&raw))
        .transpose()?;

    let applicable_workspace_ids = serde_json::from_str(&get_text(12)?).map_err(|error| {
        OrbitError::Store(format!("friction record {id} applicability: {error}"))
    })?;
    let actor = get_optional(13)?
        .map(|value| serde_json::from_str(&value))
        .transpose()
        .map_err(|error| OrbitError::Store(format!("friction record {id} actor: {error}")))?;
    Ok(StoredFrictionRecord {
        record: FrictionRecord {
            actor,
            id,
            title: get_optional(1)?,
            model: get_text(2)?,
            created_at: decode_timestamp(&get_text(4)?)?,
            status,
            tags,
            resolved_at,
            during_task: get_optional(6)?,
            resolved_by_task: get_optional(7)?,
            rehome_to: get_optional(11)?,
            body: get_text(9)?,
        },
        applicable_workspace_ids,
        path: get_optional(10)?.map(PathBuf::from),
    })
}
