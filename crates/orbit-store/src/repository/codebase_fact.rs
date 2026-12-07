//! Concrete repositories for derived per-task analytics fact caches
//! (`codebase_task_facts` and `agent_task_facts`).
//!
//! Reached only through [`Snapshot::codebase_fact`], [`Tx::codebase_fact`],
//! [`Snapshot::agent_fact`], and [`Tx::agent_fact`].
//!
//! Both tables are created in the ordered schema list (v91 `agent_task_facts`
//! and v96 `codebase_task_facts`). Because dropping either derived-cache table
//! while the store is open is a documented reset path, reads return empty and
//! writes rebuild the table only when the table is missing; normal writes run
//! no DDL.

use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::{Connection, params};
use std::marker::PhantomData;

use crate::contract::{AgentTaskFactsRow, CodebaseTaskFactsRow};
use crate::store::{Snapshot, Tx};

macro_rules! fact_row {
    ($row:ty) => {
        impl FactRow for $row {
            fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
                Ok(Self {
                    task_id: row.get(0)?,
                    format_version: row.get(1)?,
                    source: row.get(2)?,
                    facts_json: row.get(3)?,
                })
            }
            fn fields(&self) -> (&str, u32, &str, &str) {
                (
                    &self.task_id,
                    self.format_version,
                    &self.source,
                    &self.facts_json,
                )
            }
        }
    };
}

macro_rules! fact_repository {
    ($repo:ident, $row:ty, $table:expr, $doc:literal) => {
        #[doc = $doc]
        pub struct $repo<'a, Access> {
            conn: &'a Connection,
            _access: PhantomData<&'a Access>,
        }
        impl<'a, 's> $repo<'a, Snapshot<'s>> {
            pub(crate) fn for_snapshot(snapshot: &'a Snapshot<'s>) -> Self {
                Self {
                    conn: snapshot.connection(),
                    _access: PhantomData,
                }
            }
        }
        impl<'a, 'tx> $repo<'a, Tx<'tx>> {
            pub(crate) fn for_tx(tx: &'a Tx<'tx>) -> Self {
                Self {
                    conn: tx.connection(),
                    _access: PhantomData,
                }
            }
            /// Upsert rows for the workspace.
            pub fn put_many(&self, workspace_id: &str, rows: &[$row]) -> Result<(), OrbitError> {
                put_many(self.conn, $table, workspace_id, rows)
            }
            /// Delete stored facts for the given task IDs.
            pub fn delete_many(
                &self,
                workspace_id: &str,
                task_ids: &[String],
            ) -> Result<(), OrbitError> {
                delete_many(self.conn, $table, workspace_id, task_ids)
            }
        }
        impl<Access> $repo<'_, Access> {
            /// List the workspace's stored facts.
            pub fn list(&self, workspace_id: &str) -> Result<Vec<$row>, OrbitError> {
                list(self.conn, $table, workspace_id)
            }
        }
    };
}

const CODEBASE_TABLE: &str = "codebase_task_facts";

const AGENT_TABLE: &str = "agent_task_facts";

#[derive(Clone, Copy)]
enum FactTable {
    Codebase,
    Agent,
}

impl FactTable {
    fn name(self) -> &'static str {
        match self {
            Self::Codebase => CODEBASE_TABLE,
            Self::Agent => AGENT_TABLE,
        }
    }
}

trait FactRow: Sized {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self>;
    fn fields(&self) -> (&str, u32, &str, &str);
}

fact_row!(CodebaseTaskFactsRow);

fact_row!(AgentTaskFactsRow);

fact_repository!(
    CodebaseFactRepository,
    CodebaseTaskFactsRow,
    FactTable::Codebase,
    "Codebase facts scoped to a snapshot or transaction."
);

fact_repository!(
    AgentFactRepository,
    AgentTaskFactsRow,
    FactTable::Agent,
    "Agent facts scoped to a snapshot or transaction."
);

fn put_many<R: FactRow>(
    conn: &Connection,
    table: FactTable,
    workspace_id: &str,
    rows: &[R],
) -> Result<(), OrbitError> {
    if rows.is_empty() {
        return Ok(());
    }
    let table = table.name();
    ensure_cache_table_if_dropped(conn, table)?;
    let mut stmt = conn
        .prepare(&format!(
            "INSERT INTO {table} (workspace_id, task_id, format_version, source, facts_json) \
         VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT (workspace_id, task_id) DO UPDATE SET \
         format_version = excluded.format_version, source = excluded.source, \
         facts_json = excluded.facts_json"
        ))
        .map_err(sqlite_store_error)?;
    for row in rows {
        let (task_id, version, source, json) = row.fields();
        stmt.execute(params![workspace_id, task_id, version, source, json])
            .map_err(sqlite_store_error)?;
    }
    Ok(())
}

fn delete_many(
    conn: &Connection,
    table: FactTable,
    workspace_id: &str,
    task_ids: &[String],
) -> Result<(), OrbitError> {
    let table = table.name();
    if task_ids.is_empty() || !table_exists(conn, table)? {
        return Ok(());
    }
    let mut stmt = conn
        .prepare(&format!(
            "DELETE FROM {table} WHERE workspace_id = ?1 AND task_id = ?2"
        ))
        .map_err(sqlite_store_error)?;
    for id in task_ids {
        stmt.execute(params![workspace_id, id])
            .map_err(sqlite_store_error)?;
    }
    Ok(())
}

fn list<R: FactRow>(
    conn: &Connection,
    table: FactTable,
    workspace_id: &str,
) -> Result<Vec<R>, OrbitError> {
    let table = table.name();
    if !table_exists(conn, table)? {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(&format!(
        "SELECT task_id, format_version, source, facts_json FROM {table} WHERE workspace_id = ?1"
    )).map_err(sqlite_store_error)?;
    let rows = stmt
        .query_map([workspace_id], R::from_row)
        .map_err(sqlite_store_error)?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(sqlite_store_error)
}

fn table_exists(conn: &Connection, table: &str) -> Result<bool, OrbitError> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1)",
        [table],
        |row| row.get(0),
    )
    .map_err(sqlite_store_error)
}

/// Rebuild a derived-cache table only if an external reset dropped it after
/// `Store::open` ran schema migrations v91 (`agent_task_facts`) and v96
/// (`codebase_task_facts`). Normal writes never enter this branch.
fn ensure_cache_table_if_dropped(conn: &Connection, table: &str) -> Result<(), OrbitError> {
    if table_exists(conn, table)? {
        return Ok(());
    }
    conn.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS {table} (
            workspace_id TEXT NOT NULL,
            task_id TEXT NOT NULL,
            format_version INTEGER NOT NULL,
            source TEXT NOT NULL,
            facts_json TEXT NOT NULL,
            PRIMARY KEY (workspace_id, task_id)
        ) WITHOUT ROWID;",
    ))
    .map_err(sqlite_store_error)
}
