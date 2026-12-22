use super::*;

impl<'a> TaskAccess<'a> {
    pub(in crate::stored) fn new(stored: &'a Stored) -> Self {
        Self { stored }
    }

    /// Whether this checkout exposes coordination task listings and projections.
    pub fn reads_visible(&self) -> bool {
        self.stored.task_route.reads_visible()
    }

    /// Whether the drain owner holds this process's task records, as it does
    /// for a claimed worker. Reads are then answered from the owner's
    /// projections, and nothing local describes a task or takes a write for
    /// one: not the index, a read stamp, the history or a task lock.
    pub fn held_by_owner(&self) -> bool {
        self.stored.task_route.owner().is_some()
    }

    /// The local task store for a coordination write, or this checkout's refusal.
    pub fn writer(&self) -> Result<&'a orbit_store::TaskV2Store, OrbitError> {
        self.stored.task_route.ensure_write()?;
        Ok(self.stored.stores.tasks())
    }

    /// One task. Local: the store's `get_task`. Owner: the `task` projection.
    pub fn get(&self, id: &str) -> Result<Task, OrbitError> {
        match self.chosen() {
            Chosen::Owner(owner) => owner.projection(id, "task"),
            Chosen::Local(stores) => stores
                .tasks()
                .get_task(id)?
                .ok_or_else(|| task_not_found(id)),
        }
    }

    /// One task with its comments, history and artifact manifest; when the
    /// task itself cannot be read, `unreadable` decides from that error.
    /// Local: the store's `get_task_row`. Owner: the `task`, `comments`,
    /// `history` and `manifest` projections, the last three failing the read.
    pub fn row_or(
        &self,
        id: &str,
        unreadable: impl FnOnce(OrbitError) -> Result<TaskRow, OrbitError>,
    ) -> Result<TaskRow, OrbitError> {
        let task = match self.chosen() {
            Chosen::Owner(_) => self.get(id),
            Chosen::Local(stores) => {
                return match stores.tasks().get_task_row(id, false) {
                    Ok(Some(row)) => Ok(row),
                    Ok(None) => unreadable(task_not_found(id)),
                    Err(error) => unreadable(error),
                };
            }
        };
        match task {
            Ok(task) => Ok(TaskRow {
                task,
                comments: self.comments(id)?,
                history: self.history(id)?,
                artifacts: self.artifact_manifest(id)?,
            }),
            Err(error) => unreadable(error),
        }
    }

    /// The listed row of a task whose bundle could not be read. Local: the
    /// store's listed `get_task_row`. Owner: the `listed_task` projection,
    /// `null` when the owner lists none.
    pub fn listed_row(&self, id: &str) -> Result<ListedRow, OrbitError> {
        match self.visible_read() {
            None => Ok(ListedRow::Absent),
            Some(Chosen::Owner(owner)) => match owner.projection::<Value>(id, "listed_task") {
                Ok(Value::Null) => Ok(ListedRow::Absent),
                Ok(value) => serde_json::from_value(value)
                    .map(|row| ListedRow::Row(Box::new(row)))
                    .map_err(|decode| {
                        OrbitError::Store(format!("worker listed task row: {decode}"))
                    }),
                Err(error) => Ok(ListedRow::Unserved(error)),
            },
            Some(Chosen::Local(stores)) => Ok(match stores.tasks().get_task_row(id, true)? {
                Some(row) => ListedRow::Row(Box::new(row)),
                None => ListedRow::Absent,
            }),
        }
    }

    /// A dependency target through this machine's registered owner. Local:
    /// the store's `registered_task`. Owner: the `dependency` projection,
    /// which answers a dangling or foreign id as missing.
    pub fn resolve_dependency(&self, id: &str) -> Result<RegisteredTaskResolution, OrbitError> {
        match self.chosen() {
            Chosen::Owner(owner) => Ok(match owner.dependency(id)? {
                Some(task) => RegisteredTaskResolution::Resolved(Box::new(task)),
                None => RegisteredTaskResolution::Missing,
            }),
            Chosen::Local(stores) => stores.tasks().registered_task(id),
        }
    }

    /// The workspace partition holding `id`. Local: the store's
    /// `registered_task_workspace`. Owner: the `dependency` projection.
    pub fn registered_workspace(&self, id: &str) -> Result<Option<String>, OrbitError> {
        match self.chosen() {
            // The owner read carries no partition; the binding's workspace
            // is the workspace the owner route serves this call for.
            Chosen::Owner(owner) => Ok(owner
                .dependency(id)?
                .map(|_| owner.route.invocation().owner_workspace_id.clone())),
            Chosen::Local(stores) => stores.tasks().registered_task_workspace(id),
        }
    }

    /// Status history of a dependency target. Local: the store's
    /// `registered_task_history`. Owner: the `dependency_history` projection.
    pub fn dependency_history(
        &self,
        id: &str,
    ) -> Result<Option<Vec<TaskHistoryEntry>>, OrbitError> {
        match self.chosen() {
            Chosen::Owner(owner) => owner.projection(id, "dependency_history"),
            Chosen::Local(stores) => stores.tasks().registered_task_history(id),
        }
    }

    /// Local: the artifact store's `get_task_artifacts`. Owner: the
    /// `artifacts` projection.
    pub fn artifacts(&self, id: &str) -> Result<Vec<TaskArtifact>, OrbitError> {
        match self.chosen() {
            Chosen::Owner(owner) => owner.projection(id, "artifacts"),
            Chosen::Local(stores) => stores
                .task_artifacts()
                .get_task_artifacts(id)?
                .ok_or_else(|| task_not_found(id)),
        }
    }

    /// Local: the artifact store's `get_task_artifact_manifest`. Owner: the
    /// `manifest` projection.
    pub fn artifact_manifest(&self, id: &str) -> Result<Vec<ArtifactManifestFileV2>, OrbitError> {
        match self.chosen() {
            Chosen::Owner(owner) => owner.projection(id, "manifest"),
            Chosen::Local(stores) => stores
                .task_artifacts()
                .get_task_artifact_manifest(id)?
                .ok_or_else(|| task_not_found(id)),
        }
    }

    /// Local: the artifact store's `get_task_artifact`. Owner: the `artifact`
    /// projection of `orbit.task.artifact.get`.
    pub fn artifact(&self, id: &str, path: &str) -> Result<Option<TaskArtifact>, OrbitError> {
        match self.chosen() {
            Chosen::Owner(owner) => owner.tool_request(
                "orbit.task.artifact.get",
                json!({"id": id, "path": path, "_worker_read": "artifact"}),
            ),
            Chosen::Local(stores) => stores.task_artifacts().get_task_artifact(id, path),
        }
    }

    /// Lowercase hex SHA-256 of a task artifact's stored bytes (the bytes
    /// `orbit.task.artifact.get` returns); `None` when the task has no
    /// artifact at `path`.
    pub fn artifact_sha256(&self, id: &str, path: &str) -> Result<Option<String>, OrbitError> {
        Ok(self
            .artifact(id, path)?
            .map(|artifact| orbit_common::security::release::sha256_hex(&artifact.content)))
    }

    /// One exact artifact through the same task and path authority, and the
    /// same inline size bound, as the public artifact tool. A missing artifact
    /// stays distinguishable from a refused one. The task lookup is a strict
    /// full-bundle read; the blob itself is verified selectively, so an
    /// unrelated unreadable payload still fails this lookup.
    pub fn artifact_inline(
        &self,
        id: &str,
        path: &str,
    ) -> Result<Option<TaskArtifact>, OrbitError> {
        orbit_types::task::validate_relative_artifact_path(path)?;
        let task = self.get(id)?;
        let artifact = self.artifact(&task.id, path)?;
        if let Some(artifact) = &artifact {
            artifact.validate_inline_size(&task.id)?;
        }
        Ok(artifact)
    }

    /// Local: the history store's `get_task_comments`. Owner: the `comments`
    /// projection.
    pub fn comments(&self, id: &str) -> Result<Vec<TaskComment>, OrbitError> {
        match self.chosen() {
            Chosen::Owner(owner) => owner.request(json!({
                "id": id,
                "_worker_read": "comments",
                // Older owners ignore this hint and return inline audits.
                // Other tasks' artifacts are outside a worker's claim, so
                // keep their audits expanded at the owner.
                "pilot_artifacts": id == owner.route.invocation().task_id,
            })),
            Chosen::Local(stores) => stores
                .task_history()
                .get_task_comments(id)?
                .ok_or_else(|| task_not_found(id)),
        }
    }

    /// Local: the history store's `get_task_history`. Owner: the `history`
    /// projection.
    pub fn history(&self, id: &str) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
        match self.chosen() {
            Chosen::Owner(owner) => owner.projection(id, "history"),
            Chosen::Local(stores) => stores
                .task_history()
                .get_task_history(id)?
                .ok_or_else(|| task_not_found(id)),
        }
    }

    /// The history of each listed task in request order. Local: one batch
    /// read, checking partition settledness once. Owner: one `history`
    /// projection per task.
    pub fn histories(&self, ids: &[String]) -> Vec<Result<Vec<TaskHistoryEntry>, OrbitError>> {
        match self.chosen() {
            Chosen::Owner(_) => ids.iter().map(|id| self.history(id)).collect(),
            Chosen::Local(stores) => {
                let rows = stores.task_history().get_task_histories(ids);
                ids.iter()
                    .zip(rows)
                    .map(|(id, row)| match row {
                        Ok(Some(history)) => Ok(history),
                        Ok(None) => Err(task_not_found(id)),
                        Err(error) => Err(error),
                    })
                    .collect()
            }
        }
    }

    /// Evidence that each listed task's history and comments are unchanged.
    /// Local: the history store's stamps. Owner: none, since nothing local
    /// can vouch for a log the owner holds.
    pub fn history_stamps(&self, ids: &[String]) -> Result<BTreeMap<String, String>, OrbitError> {
        match self.chosen() {
            Chosen::Owner(_) => Ok(BTreeMap::new()),
            Chosen::Local(stores) => stores.task_history().task_history_stamps(ids),
        }
    }

    /// Evidence that each listed task's whole bundle is unchanged. Local: the
    /// history store's bundle stamps. Owner: none.
    pub fn bundle_stamps(&self, ids: &[String]) -> Result<BTreeMap<String, String>, OrbitError> {
        match self.chosen() {
            Chosen::Owner(_) => Ok(BTreeMap::new()),
            Chosen::Local(stores) => stores.task_history().task_bundle_stamps(ids),
        }
    }

    /// Stream the tasks matching `query` to `visit` until it returns `false`.
    /// Local: the store's `search_tasks_visit`, which skips the body read of
    /// every task `statuses` or `admit` rejects. Owner: the whole `search`
    /// projection, filtered here, since the owner answers whole searches only.
    pub fn search_visit(
        &self,
        query: &str,
        tags: &[String],
        statuses: Option<&[TaskStatus]>,
        admit: &dyn Fn(&Task) -> bool,
        visit: &mut dyn FnMut(Task) -> bool,
    ) -> Result<(), OrbitError> {
        match self.visible_read() {
            None => Ok(()),
            Some(Chosen::Owner(_)) => {
                for task in self.search_filtered(query, tags)? {
                    if statuses.is_none_or(|statuses| statuses.contains(&task.status))
                        && admit(&task)
                        && !visit(task)
                    {
                        break;
                    }
                }
                Ok(())
            }
            Some(Chosen::Local(stores)) => stores
                .tasks()
                .search_tasks_visit(query, tags, statuses, admit, visit),
        }
    }

    /// Run `op` as one read section. Local: the store's `in_read_section`,
    /// so the task reads `op` makes on this thread share one acquisition of
    /// the commit boundary. Owner: `op` runs directly.
    pub fn in_read_section<T>(
        &self,
        op: impl FnOnce() -> Result<T, OrbitError>,
    ) -> Result<T, OrbitError> {
        let stores = match self.visible_read() {
            None | Some(Chosen::Owner(_)) => return op(),
            Some(Chosen::Local(stores)) => stores,
        };
        let mut op = Some(op);
        let mut output = None;
        stores.tasks().in_read_section(&mut || {
            if let Some(op) = op.take() {
                output = Some(op()?);
            }
            Ok(())
        })?;
        output
            .ok_or_else(|| OrbitError::Store("task read section did not run its operation".into()))
    }

    /// The steering records the owner holds for a claimed task. Owner: the
    /// `steering` projection. Local: refused; only a claimed worker has
    /// claim steering to read.
    pub fn claim_steering<T: serde::de::DeserializeOwned>(
        &self,
        task_id: &str,
    ) -> Result<T, OrbitError> {
        match self.chosen() {
            Chosen::Owner(owner) => {
                owner.request(json!({"id": task_id, "_worker_read": "steering"}))
            }
            Chosen::Local(_) => Err(worker_binding_missing()),
        }
    }
}
