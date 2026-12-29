//! Permanent action-key mapping at the task allocation authority.

use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::{OptionalExtension, params};

use super::TaskRegistryStore;

impl TaskRegistryStore {
    pub(crate) fn task_action_id(
        &self,
        workspace: &str,
        key: &str,
    ) -> Result<Option<String>, OrbitError> {
        self.read()?
            .query_row(
                "SELECT task_id FROM task_action_keys WHERE workspace_id=?1 AND action_key=?2",
                params![workspace, key],
                |row| row.get(0),
            )
            .optional()
            .map_err(sqlite_store_error)
    }

    /// The key [`Self::task_action_id`] resolves to `task_id`, through the
    /// table's unique index on the task.
    pub(crate) fn task_action_key(
        &self,
        workspace: &str,
        task_id: &str,
    ) -> Result<Option<String>, OrbitError> {
        self.read()?
            .query_row(
                "SELECT action_key FROM task_action_keys WHERE task_id=?1 AND +workspace_id=?2",
                params![task_id, workspace],
                |row| row.get(0),
            )
            .optional()
            .map_err(sqlite_store_error)
    }

    pub(crate) fn reserve_task_action(
        &self,
        workspace: &str,
        key: &str,
        digest: &str,
    ) -> Result<String, OrbitError> {
        if key.is_empty() || key.len() > 256 {
            return Err(OrbitError::InvalidInput("invalid task action key".into()));
        }
        // Allocation can leave a harmless hole if another process wins; it can
        // never reissue an ID. The winning key mapping commits before bundle I/O.
        if let Some(id) = self.task_action(workspace, key, digest)? {
            return Ok(id);
        }
        let candidate = self.allocate_task_id(workspace)?;
        self.db.write(|tx| {
            tx.execute(
                "INSERT OR IGNORE INTO task_action_keys VALUES (?1,?2,?3,?4)",
                params![workspace, key, candidate, digest],
            )
            .map_err(sqlite_store_error)
        })?;
        self.task_action(workspace, key, digest)?
            .ok_or_else(|| OrbitError::Store("task action reservation disappeared".into()))
    }

    pub(crate) fn task_action(
        &self,
        workspace: &str,
        key: &str,
        digest: &str,
    ) -> Result<Option<String>, OrbitError> {
        let conn = self.read()?;
        let row: Option<(String, String)> = conn
            .query_row(
                "SELECT task_id,input_digest FROM task_action_keys WHERE workspace_id=?1 AND action_key=?2",
                params![workspace, key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(sqlite_store_error)?;
        row.map(|(id, stored)| {
            if stored == digest {
                Ok(id)
            } else {
                Err(OrbitError::InvalidInput("action key input changed".into()))
            }
        })
        .transpose()
    }
}
