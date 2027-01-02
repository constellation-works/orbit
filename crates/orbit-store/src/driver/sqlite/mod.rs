pub(crate) mod authority;
pub(crate) mod commit_step;
pub mod host;
pub(crate) mod standing_act;
pub(crate) mod task_index;

// SQLite text ordering requires every writer to use the same timestamp encoding.
pub(crate) mod codec {
    use chrono::{DateTime, SecondsFormat, Utc};
    use orbit_common::OrbitError;
    use orbit_common::storage::sqlite::sqlite_store_error;
    use rusqlite::{Connection, Row, params};

    use crate::contract::{HostResourceMinute, RunResourceMinute};

    /// Column order consumed by `run_minute_from_row`.
    pub(crate) const RUN_MINUTE_COLUMNS: &str =
        "workspace_id, run_id, minute_index, minute_started_at, task_id,
            work_class, complexity, resumed, delivery_admitted_at,
            cpu_cores, memory_bytes, samples, cpu_accounting, crew_model, orbit_version";

    /// Fixed-width UTC RFC3339 text (microseconds, `Z`) for lexical comparisons.
    pub(crate) fn stamp(at: DateTime<Utc>) -> String {
        at.to_rfc3339_opts(SecondsFormat::Micros, true)
    }

    /// Clamp negative SQLite integers to zero.
    pub(crate) fn unsigned(value: i64) -> u64 {
        u64::try_from(value).unwrap_or(0)
    }

    pub(crate) fn run_minute_from_row(row: &Row<'_>) -> rusqlite::Result<RunResourceMinute> {
        let workspace_id = row.get(0)?;
        let run_id = row.get(1)?;
        let minute_index = row.get(2)?;
        let minute_started_at = crate::parse_timestamp_column(&row.get::<_, String>(3)?, 3)?;
        let task_id = row.get(4)?;
        let work_class = row.get(5)?;
        let complexity = row.get(6)?;
        let resumed = row.get(7)?;
        let delivery_admitted_at = row
            .get::<_, Option<String>>(8)?
            .map(|at| crate::parse_timestamp_column(&at, 8))
            .transpose()?;
        let cpu_cores = row.get(9)?;
        let memory_bytes = unsigned(row.get(10)?);
        let samples = row.get(11)?;
        let cpu_accounting = row.get(12)?;
        Ok(RunResourceMinute {
            workspace_id,
            run_id,
            minute_index,
            minute_started_at,
            task_id,
            work_class,
            complexity,
            resumed,
            delivery_admitted_at,
            cpu_cores,
            cpu_accounting,
            memory_bytes,
            samples,
            crew_model: row.get(13)?,
            orbit_version: row.get(14)?,
        })
    }

    /// The host's minutes starting at or after `since`, oldest first.
    pub(crate) fn host_minutes(
        conn: &Connection,
        since: DateTime<Utc>,
    ) -> Result<Vec<HostResourceMinute>, OrbitError> {
        let mut statement = conn
            .prepare(
                "SELECT minute_at, cpu_cores, cpu_count, memory_bytes, memory_total_bytes,
                        samples, recorded_by_run_id
                 FROM host_resource_minutes
                 WHERE minute_at >= ?1
                 ORDER BY minute_at",
            )
            .map_err(sqlite_store_error)?;
        let rows = statement
            .query_map(params![stamp(since)], |row| {
                Ok(HostResourceMinute {
                    minute_at: crate::parse_timestamp_column(&row.get::<_, String>(0)?, 0)?,
                    cpu_cores: row.get(1)?,
                    cpu_count: row.get(2)?,
                    memory_bytes: unsigned(row.get(3)?),
                    memory_total_bytes: unsigned(row.get(4)?),
                    samples: row.get(5)?,
                    recorded_by_run_id: row.get(6)?,
                })
            })
            .map_err(sqlite_store_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_store_error)
    }
}
