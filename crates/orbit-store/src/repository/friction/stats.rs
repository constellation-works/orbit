//! Aggregate friction projections (ORB-10680).
//!
//! `orbit.friction.stats` used to load the whole corpus and count in Rust.
//! Every counter here is a `GROUP BY` instead, so the rows crossing the
//! boundary are bounded by distinct statuses, models, and tags rather than by
//! record count — and no body is ever read.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use std::collections::BTreeMap;

use super::FrictionRepository;
use super::queries::encode_timestamp;
use crate::contract::{FrictionCounts, FrictionReportedCount, FrictionTagExclusions};

/// Counts the records in `friction_records r` that no tag cell can hold.
const TAG_EXCLUSION_COLUMNS: &str = "
    COALESCE(SUM(NOT EXISTS (SELECT 1 FROM friction_record_tags t
        WHERE t.workspace_id = r.workspace_id AND t.friction_id = r.friction_id)), 0),
    COALESCE(SUM(TRIM(r.model) = '' AND EXISTS (SELECT 1 FROM friction_record_tags t
        WHERE t.workspace_id = r.workspace_id AND t.friction_id = r.friction_id)), 0)";

impl<Access> FrictionRepository<'_, Access> {
    /// Record counts by status.
    pub fn counts_by_status(
        &self,
        workspace_id: &str,
    ) -> Result<BTreeMap<String, u64>, OrbitError> {
        let mut statement = self
            .conn
            .prepare_cached(
                "SELECT status, COUNT(*) FROM friction_records
                 WHERE workspace_id = ?1 GROUP BY status",
            )
            .map_err(sqlite_store_error)?;
        let rows = statement
            .query_map(rusqlite::params![workspace_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(sqlite_store_error)?;
        let mut by_status = BTreeMap::new();
        for row in rows {
            let (status, count) = row.map_err(sqlite_store_error)?;
            by_status.insert(status, count.max(0) as u64);
        }
        Ok(by_status)
    }

    /// Records resolved inside `[start, end)`. A record with no `resolved_at`
    /// falls back to `created_at`, matching the retired in-memory aggregation.
    pub fn resolved_in_window(
        &self,
        workspace_id: &str,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Result<u64, OrbitError> {
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM friction_records
                 WHERE workspace_id = ?1 AND status = 'resolved'
                   AND COALESCE(resolved_at, created_at) >= ?2
                   AND COALESCE(resolved_at, created_at) < ?3",
                rusqlite::params![workspace_id, encode_timestamp(start), encode_timestamp(end)],
                |row| row.get(0),
            )
            .map_err(sqlite_store_error)?;
        Ok(count.max(0) as u64)
    }

    /// Record counts grouped by reporting model label.
    pub fn counts_by_model(
        &self,
        workspace_id: &str,
    ) -> Result<Vec<FrictionReportedCount>, OrbitError> {
        let mut statement = self
            .conn
            .prepare_cached(
                "SELECT model, COUNT(*) FROM friction_records
                 WHERE workspace_id = ?1 GROUP BY model",
            )
            .map_err(sqlite_store_error)?;
        let rows = statement
            .query_map([workspace_id], |row| {
                Ok(FrictionReportedCount {
                    model: row.get::<_, String>(0)?,
                    count: row.get::<_, i64>(1)?.max(0) as u64,
                })
            })
            .map_err(sqlite_store_error)?;
        rows.map(|row| row.map_err(sqlite_store_error)).collect()
    }

    /// Record counts by tag and reporting model (`(tag, model) -> count`),
    /// the input to the per-tag rate table.
    pub fn counts_by_tag_and_model(
        &self,
        workspace_id: &str,
    ) -> Result<Vec<(String, String, u64)>, OrbitError> {
        let mut statement = self
            .conn
            .prepare_cached(
                "SELECT t.tag, r.model, COUNT(*)
                 FROM friction_record_tags t
                 JOIN friction_records r
                   ON r.workspace_id = t.workspace_id AND r.friction_id = t.friction_id
                 WHERE t.workspace_id = ?1
                 GROUP BY t.tag, r.model",
            )
            .map_err(sqlite_store_error)?;
        let rows = statement
            .query_map(rusqlite::params![workspace_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?.max(0) as u64,
                ))
            })
            .map_err(sqlite_store_error)?;
        rows.map(|row| row.map_err(sqlite_store_error)).collect()
    }

    /// Records the per-tag rate table cannot place, by reason.
    pub fn tag_exclusions(&self, workspace_id: &str) -> Result<FrictionTagExclusions, OrbitError> {
        self.conn
            .prepare_cached(&format!(
                "SELECT {TAG_EXCLUSION_COLUMNS} FROM friction_records r WHERE r.workspace_id = ?1"
            ))
            .and_then(|mut statement| statement.query_row([workspace_id], tag_exclusions_row))
            .map_err(sqlite_store_error)
    }

    /// Aggregate reports from the same predicate used by a shared page.
    pub fn visible_counts(
        &self,
        workspace_ids: &[String],
        filter: &crate::contract::FrictionReadFilter,
        month_start: DateTime<Utc>,
        next_month_start: DateTime<Utc>,
    ) -> Result<crate::contract::FrictionCounts, OrbitError> {
        use super::queries::{IDENTITY_JOIN, build_predicate};
        let ids = workspace_ids.iter().map(String::as_str).collect::<Vec<_>>();
        let predicate = build_predicate(&ids, filter);

        let mut statement = self
            .conn
            .prepare_cached(&format!(
                "SELECT r.status, r.model, COUNT(*),
                SUM(r.status = 'resolved' AND COALESCE(r.resolved_at, r.created_at) >= ?{start}
                    AND COALESCE(r.resolved_at, r.created_at) < ?{end})
             FROM friction_records r {IDENTITY_JOIN} WHERE {where_sql}
             GROUP BY r.status, r.model",
                where_sql = predicate.sql,
                start = predicate.params.len() + 1,
                end = predicate.params.len() + 2,
            ))
            .map_err(sqlite_store_error)?;
        let mut params = predicate.params.clone();
        params.push(encode_timestamp(month_start).into());
        params.push(encode_timestamp(next_month_start).into());
        let mut rows = statement
            .query(rusqlite::params_from_iter(&params))
            .map_err(sqlite_store_error)?;
        let mut counts = FrictionCounts::default();
        while let Some(row) = rows.next().map_err(sqlite_store_error)? {
            let status = row.get::<_, String>(0).map_err(sqlite_store_error)?;
            let model = row.get(1).map_err(sqlite_store_error)?;
            let count = row.get::<_, i64>(2).map_err(sqlite_store_error)? as u64;
            *counts.by_status.entry(status).or_default() += count;
            counts.by_model.push(FrictionReportedCount { model, count });
            counts.resolved_this_month += row.get::<_, i64>(3).map_err(sqlite_store_error)? as u64;
        }

        // Taxonomy tag counts remain separate from applicability, even if a
        // workspace label collides with the spelling of a custom category.
        let mut statement = self
            .conn
            .prepare_cached(&format!(
                "SELECT t.tag, r.model, COUNT(*)
             FROM friction_records r {IDENTITY_JOIN}
             JOIN friction_record_tags t
               ON t.workspace_id = r.workspace_id AND t.friction_id = r.friction_id
             WHERE {} GROUP BY t.tag, r.model",
                predicate.sql,
            ))
            .map_err(sqlite_store_error)?;
        let rows = statement
            .query_map(rusqlite::params_from_iter(&predicate.params), |row| {
                Ok((row.get(0)?, row.get(1)?, row.get::<_, i64>(2)? as u64))
            })
            .map_err(sqlite_store_error)?;
        counts.by_tag_and_model = rows
            .collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_store_error)?;
        counts.tag_exclusions = self
            .conn
            .prepare_cached(&format!(
                "SELECT {TAG_EXCLUSION_COLUMNS} FROM friction_records r {IDENTITY_JOIN} WHERE {}",
                predicate.sql,
            ))
            .and_then(|mut statement| {
                statement.query_row(
                    rusqlite::params_from_iter(&predicate.params),
                    tag_exclusions_row,
                )
            })
            .map_err(sqlite_store_error)?;
        Ok(counts)
    }
}

fn tag_exclusions_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<FrictionTagExclusions> {
    Ok(FrictionTagExclusions {
        untagged: row.get::<_, i64>(0)?.max(0) as u64,
        tagged_without_model: row.get::<_, i64>(1)?.max(0) as u64,
    })
}
