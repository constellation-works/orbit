//! Coordinated task document, history, artifact, and search-index writes.

/// Deterministic synchronization points for search-index write and
/// clock-manager health probe contention regressions.
#[cfg(feature = "test-support")]
pub(crate) mod search_index_checkpoint {
    use orbit_common::OrbitError;
    use std::cell::RefCell;

    type ReadHook = Box<dyn FnOnce() -> Option<OrbitError>>;

    thread_local! {
        static BEFORE_INDEX_WRITE: RefCell<Option<Box<dyn FnOnce()>>> =
            const { RefCell::new(None) };
        static BEFORE_CLOCK_PROBE: RefCell<Option<Box<dyn FnOnce()>>> =
            const { RefCell::new(None) };
        static BEFORE_ROW_READ: RefCell<Option<ReadHook>> = const { RefCell::new(None) };
        static BEFORE_FIELDS_READ: RefCell<Option<ReadHook>> = const { RefCell::new(None) };
    }

    pub(super) fn notify_before_row_read() -> Option<OrbitError> {
        let hook = BEFORE_ROW_READ.with(|slot| slot.borrow_mut().take());
        hook.and_then(|hook| hook())
    }

    pub(super) fn notify_before_fields_read() -> Option<OrbitError> {
        let hook = BEFORE_FIELDS_READ.with(|slot| slot.borrow_mut().take());
        hook.and_then(|hook| hook())
    }

    pub(super) fn notify_before_index_write() {
        let hook = BEFORE_INDEX_WRITE.with(|slot| slot.borrow_mut().take());
        if let Some(hook) = hook {
            hook();
        }
    }

    pub(super) fn notify_before_clock_probe() {
        let hook = BEFORE_CLOCK_PROBE.with(|slot| slot.borrow_mut().take());
        if let Some(hook) = hook {
            hook();
        }
    }

    /// Run `operation` with `hook` invoked once, on this thread, immediately
    /// before writing the task's lexical search chunks to `semantic.db`.
    pub fn with_search_index_write_checkpoint<T>(
        hook: impl FnOnce() + 'static,
        operation: impl FnOnce() -> T,
    ) -> T {
        struct Clear;
        impl Drop for Clear {
            fn drop(&mut self) {
                BEFORE_INDEX_WRITE.with(|slot| *slot.borrow_mut() = None);
            }
        }
        BEFORE_INDEX_WRITE.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        let _clear = Clear;
        operation()
    }

    /// Run `operation` with `hook` invoked once, on this thread, immediately
    /// before probing the host clock manager after a search-index busy failure.
    pub fn with_search_clock_probe_checkpoint<T>(
        hook: impl FnOnce() + 'static,
        operation: impl FnOnce() -> T,
    ) -> T {
        struct Clear;
        impl Drop for Clear {
            fn drop(&mut self) {
                BEFORE_CLOCK_PROBE.with(|slot| *slot.borrow_mut() = None);
            }
        }
        BEFORE_CLOCK_PROBE.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        let _clear = Clear;
        operation()
    }

    /// Run `operation` with `hook` invoked once, on this thread, immediately
    /// before reading the task bundle row during lexical indexing. Returning
    /// `Some(error)` substitutes that error for the row read.
    pub fn with_search_row_read_checkpoint<T>(
        hook: impl FnOnce() -> Option<OrbitError> + 'static,
        operation: impl FnOnce() -> T,
    ) -> T {
        struct Clear;
        impl Drop for Clear {
            fn drop(&mut self) {
                BEFORE_ROW_READ.with(|slot| *slot.borrow_mut() = None);
            }
        }
        BEFORE_ROW_READ.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        let _clear = Clear;
        operation()
    }

    /// Run `operation` with `hook` invoked once, on this thread, immediately
    /// before the task-fields read that backs a sidecar-free fallback. Returning
    /// `Some(error)` substitutes that error for the fields read.
    pub fn with_search_fields_read_checkpoint<T>(
        hook: impl FnOnce() -> Option<OrbitError> + 'static,
        operation: impl FnOnce() -> T,
    ) -> T {
        struct Clear;
        impl Drop for Clear {
            fn drop(&mut self) {
                BEFORE_FIELDS_READ.with(|slot| *slot.borrow_mut() = None);
            }
        }
        BEFORE_FIELDS_READ.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        let _clear = Clear;
        operation()
    }
}

use orbit_common::fs::io::{FileLockOptions, with_exclusive_file_lock_options};
use orbit_common::{NotFoundKind, OrbitError, StorageLayer};
use orbit_search::TaskSidecarSearchText;
use orbit_store::TaskCommitBoundary;
use orbit_store::contract::{
    TaskArtifactUpdateParams, TaskCreateParams, TaskDocumentUpdateParams, TaskHistoryUpdateParams,
    TaskRow,
};
use orbit_store::{
    TaskArtifactRepository, TaskDocumentRepository, TaskHistoryRepository, TaskV2Store,
};
use orbit_types::task::Task;
use std::path::{Path, PathBuf};
use std::time::Instant;

use super::params::TaskRecordUpdateParams;
use crate::runtime::Host;
use crate::runtime::context::OrbitStores;

/// Coordinated task-record writes over [`OrbitStores`], which the runtime
/// kernel crate owns.
pub(crate) trait TaskRecords {
    fn task_records(&self) -> TaskRecordService<'_>;
}

impl TaskRecords for OrbitStores {
    fn task_records(&self) -> TaskRecordService<'_> {
        TaskRecordService {
            store: self.tasks(),
            document: self.task_documents(),
            history: self.task_history(),
            artifact: self.task_artifacts(),
            stores: self,
        }
    }
}

/// Coordinates task writes that span multiple persistence and indexing services.
///
/// Read-only calls use the typed backends exposed by [`OrbitStores`] directly.
pub(crate) struct TaskRecordService<'a> {
    store: &'a TaskV2Store,
    document: &'a TaskDocumentRepository,
    history: &'a TaskHistoryRepository,
    artifact: &'a TaskArtifactRepository,
    stores: &'a OrbitStores,
}

impl TaskRecordService<'_> {
    pub(crate) fn repair_search(&self, deadline: Option<Instant>) -> Result<(), OrbitError> {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Ok(());
        }
        let pending = self.stores.task_coordination().pending_search_repairs()?;
        if pending.is_empty() {
            return Ok(());
        }
        match deadline {
            Some(deadline) if Instant::now() >= deadline => Ok(()),
            Some(deadline) => orbit_common::storage::sqlite::with_sqlite_deadline(deadline, || {
                // Do not wait for a shared lazy open or its connection mutex. The
                // dedicated handle and its busy handler live only inside this scope.
                let Some(index) = self.stores.open_repair_index()? else {
                    return Ok(());
                };
                self.repair_search_with_index(&index, Some(deadline), pending)
            }),
            None => self.repair_search_with_index(self.stores.lexical_index()?, None, pending),
        }
    }

    fn repair_search_with_index(
        &self,
        index: &orbit_search::LexicalIndex,
        deadline: Option<Instant>,
        pending: Vec<String>,
    ) -> Result<(), OrbitError> {
        if index.is_read_only() {
            return Ok(());
        }
        for id in pending {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                break;
            }
            let mut database_busy = false;
            let result = self.index_current_task_with_index(
                &id,
                index,
                deadline.is_some(),
                &mut database_busy,
            );
            if let Err(error) = result {
                orbit_common::tracing::warn!(
                    task_id = %id, %error, "search repair failed; retrying on the next pass"
                );
                if database_busy {
                    break;
                }
            }
        }
        Ok(())
    }

    /// Index the saved state serialized by a per-task search-index lock rather
    /// than holding the task-commit boundary or bundle lock during the index
    /// write, so an older attempt cannot overwrite newer text and SQLite
    /// contention cannot stall unrelated reads or admission sections.
    fn index_current_task(&self, id: &str) -> Result<bool, OrbitError> {
        let index = self.stores.lexical_index()?;
        if index.is_read_only() {
            return Ok(false);
        }
        self.index_current_task_with_index(id, index, false, &mut false)
    }

    fn index_current_task_with_index(
        &self,
        id: &str,
        index: &orbit_search::LexicalIndex,
        skip_contended_shard: bool,
        database_busy: &mut bool,
    ) -> Result<bool, OrbitError> {
        if TaskCommitBoundary::actions_deferred() {
            return Err(OrbitError::StorageLockBusy {
                layer: StorageLayer::Store,
                message: format!(
                    "search indexing for task {id} deferred while task or admission locks are active"
                ),
            });
        }
        let lock_target = search_lock_target(self.stores.search_index_path(), id);
        let options = FileLockOptions {
            timeout: if skip_contended_shard {
                std::time::Duration::ZERO
            } else {
                FileLockOptions::default().timeout
            },
            ..FileLockOptions::default()
        };
        with_exclusive_file_lock_options(&lock_target, "task search index", options, || {
            self.index_current_task_locked(id, index, database_busy)
        })
    }

    fn index_current_task_locked(
        &self,
        id: &str,
        index: &orbit_search::LexicalIndex,
        database_busy: &mut bool,
    ) -> Result<bool, OrbitError> {
        const MAX_RETRIES: usize = 3;
        for _ in 0..MAX_RETRIES {
            // Observe the repair token before reading the bundle so a newer
            // pending mark written concurrently can never be cleared below.
            let repair_state = self.stores.task_coordination().search_repair_state(id)?;
            #[cfg(feature = "test-support")]
            let row_read = match search_index_checkpoint::notify_before_row_read() {
                Some(error) => Err(error),
                None => self.store.get_task_row_uncached(id),
            };
            #[cfg(not(feature = "test-support"))]
            let row_read = self.store.get_task_row_uncached(id);
            let write = match row_read {
                Ok(Some(row)) => {
                    let sidecars = TaskSidecarSearchText {
                        comments: row.comments.into_iter().map(|c| c.message).collect(),
                        artifact_paths: row.artifacts.into_iter().map(|a| a.path).collect(),
                    };
                    #[cfg(feature = "test-support")]
                    search_index_checkpoint::notify_before_index_write();
                    index
                        .store()?
                        .index_task_with_sidecar_text(&row.task, &sidecars)
                        .map(|_| ())
                }
                // A delete queues the same post-lock refresh as an update. An
                // earlier snapshot must finish under this shard before we retract
                // its chunks and coverage, including on a retry after contention.
                Ok(None) => index.store()?.delete_source("task", id),
                Err(row_error) if row_error.is_lock_busy() => return Err(row_error),
                Err(row_error) => {
                    #[cfg(feature = "test-support")]
                    let fields_read = match search_index_checkpoint::notify_before_fields_read() {
                        Some(error) => Err(error),
                        None => self.store.get_task_search_fields(id),
                    };
                    #[cfg(not(feature = "test-support"))]
                    let fields_read = self.store.get_task_search_fields(id);
                    let task = match fields_read {
                        Ok(task) => task,
                        // A lock-busy fields read is transient, not a sidecar
                        // failure: surface it so the caller records a repair mark.
                        Err(fields_error) if fields_error.is_lock_busy() => {
                            return Err(fields_error);
                        }
                        Err(_) => return Err(row_error),
                    };
                    index.store()?.index_task(&task).inspect_err(|error| {
                        *database_busy = error.is_lock_busy();
                    })?;
                    // Task-only coverage is a downgrade that only a pending mark
                    // lets a later pass undo. Record it on every fallback: the
                    // repair snapshot may already be stale, and a mark settled
                    // before this shard lock would otherwise leave no retry.
                    if let Err(mark_error) = self
                        .stores
                        .task_coordination()
                        .set_search_repair_pending(id, true)
                    {
                        orbit_common::tracing::warn!(
                            task_id = %id, error = %row_error, %mark_error,
                            "search indexed task fields only but could not record a pending repair mark; \
                             run orbit search reindex to repair"
                        );
                        return Ok(false);
                    }
                    orbit_common::tracing::warn!(
                        task_id = %id, error = %row_error,
                        "search repair indexed task fields only; sidecars unreadable, retrying on the next pass"
                    );
                    return Ok(false);
                }
            };
            write.inspect_err(|error| {
                *database_busy = error.is_lock_busy();
            })?;
            if self
                .stores
                .task_coordination()
                .settle_search_repair_if_unchanged(id, repair_state.as_deref())?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn refresh_search(&self, id: &str) {
        if !TaskCommitBoundary::actions_deferred() {
            self.index_task_outside_boundary(id);
            return;
        }
        let stores = self.stores.clone();
        let task_id = id.to_owned();
        let dedupe_key = search_post_boundary_key(self.stores.search_index_path(), &task_id);
        TaskCommitBoundary::run_outside_boundary(Some(dedupe_key), move || {
            stores.task_records().index_task_outside_boundary(&task_id);
        });
    }

    fn index_task_outside_boundary(&self, task_id: &str) {
        if let Err(error) = self.index_current_task(task_id) {
            if error.is_lock_busy() {
                match self
                    .stores
                    .task_coordination()
                    .set_search_repair_pending(task_id, true)
                {
                    Ok(()) if scheduled_search_repair_active(self.stores.global_root()) => {
                        orbit_common::tracing::warn!(task_id = %task_id, %error,
                            "task change saved; search will catch up automatically");
                    }
                    Ok(()) => {
                        orbit_common::tracing::warn!(task_id = %task_id, %error,
                            "task change saved but search indexing was busy and no scheduled sweep is active; run orbit search reindex to repair");
                    }
                    Err(mark_error) => {
                        orbit_common::tracing::warn!(task_id = %task_id, %error, %mark_error,
                            "task change saved but search indexing failed; run orbit search reindex to repair");
                    }
                }
            } else if error.is_readonly_or_access_failure() {
                orbit_common::tracing::debug!(
                    target: "orbit.search.indexer", task_id = %task_id, %error,
                    "search index refused the change; run orbit search reindex to refresh results");
            } else {
                orbit_common::tracing::warn!(task_id = %task_id, %error,
                    "task change saved but search indexing failed; run orbit search reindex to repair");
            }
        }
    }
}

impl TaskRecordService<'_> {
    pub(crate) fn index_task(&self, task: &Task) {
        self.refresh_search(&task.id);
    }

    pub(crate) fn create(&self, mut params: TaskCreateParams) -> Result<Task, OrbitError> {
        if params.write_provenance.is_none() {
            params.write_provenance = Some(super::record_actor::write_provenance(&params.actor));
        }
        let task = self.store.create_task(params)?;
        self.index_task(&task);
        Ok(task)
    }

    pub(crate) fn create_with_key(
        &self,
        mut params: TaskCreateParams,
        key: Option<&str>,
    ) -> Result<(Task, bool), OrbitError> {
        if params.write_provenance.is_none() {
            params.write_provenance = Some(super::record_actor::write_provenance(&params.actor));
        }
        let (task, replayed) = match key {
            Some(key) => self.store.create_task_idempotent(params, key)?,
            None => return self.create(params).map(|task| (task, false)),
        };
        self.index_task(&task);
        Ok((task, replayed))
    }

    pub(crate) fn create_guarded(
        &self,
        mut params: TaskCreateParams,
        key: Option<&str>,
        digest: Option<&str>,
    ) -> Result<(Task, bool), OrbitError> {
        if params.write_provenance.is_none() {
            params.write_provenance = Some(super::record_actor::write_provenance(&params.actor));
        }
        if let (Some(key), Some(digest)) = (key, digest) {
            let result = self.store.create_desktop_task(params, key, digest)?;
            self.index_task(&result.0);
            Ok(result)
        } else {
            self.create_with_key(params, key)
        }
    }

    pub(crate) fn update(
        &self,
        id: &str,
        params: TaskRecordUpdateParams,
    ) -> Result<Task, OrbitError> {
        Ok(self.update_returning_row(id, params)?.task)
    }

    /// [`Self::update`], keeping the post-write row a document or history
    /// commit already holds so the response is not another bundle read.
    /// Artifact-only and no-op writes still read the row once.
    pub(crate) fn update_returning_row(
        &self,
        id: &str,
        params: TaskRecordUpdateParams,
    ) -> Result<TaskRow, OrbitError> {
        let (row, has_changes) = self.commit_update_returning_row(id, params)?;
        if has_changes {
            self.index_task(&row.task);
        }
        Ok(row)
    }

    /// Commit a task record update without running lexical search indexing.
    ///
    /// Callers that hold an outer task, seat, or partition lock commit here
    /// and invoke [`Self::index_task`] once every outer lock has been released.
    pub(crate) fn commit_update_returning_row(
        &self,
        id: &str,
        params: TaskRecordUpdateParams,
    ) -> Result<(TaskRow, bool), OrbitError> {
        #[cfg(test)]
        if FAIL_NEXT_UPDATE.with(|fail| fail.replace(false)) {
            return Err(OrbitError::Execution(
                "injected task record update failure".to_string(),
            ));
        }
        let has_changes = params.has_document_changes()
            || params.has_history_changes()
            || params.has_artifact_changes();
        // The status compare-and-set guards the whole multi-part write, not
        // only its history commit. Its artifact, document and history commits
        // each take the task's write lock; holding that (re-entrant) lock
        // across all three keeps a concurrent status change from landing
        // between the pre-check and the history commit, so a CAS failure
        // leaves no companion edit behind. Lock order is unchanged: every
        // commit inside already takes this lock, boundary first.
        let written = if params.expected_status.is_some() && has_changes {
            let mut outcome = None;
            self.store.with_task_write_lock(id, &mut || {
                outcome = Some(self.commit_parts(id, &params));
                Ok(())
            })?;
            outcome.ok_or_else(|| {
                OrbitError::Execution("task record write did not run under its lock".into())
            })??
        } else {
            self.commit_parts(id, &params)?
        };

        let row = match written {
            Some(row) => row,
            None => self
                .store
                .get_task_row(id, false)?
                .ok_or_else(|| OrbitError::not_found(NotFoundKind::Task, id.to_string()))?,
        };
        Ok((row, has_changes))
    }

    pub(crate) fn delete(&self, id: &str) -> Result<bool, OrbitError> {
        let deleted = self.store.delete_task(id)?;
        if deleted {
            self.refresh_search(id);
        }
        Ok(deleted)
    }

    /// The artifact, document and history commits of one record write, in
    /// that order, after its status pre-check. Returns the row the last
    /// document or history commit holds.
    fn commit_parts(
        &self,
        id: &str,
        params: &TaskRecordUpdateParams,
    ) -> Result<Option<TaskRow>, OrbitError> {
        // Evaluate the CAS before any artifact, document or history change
        // lands. The history commit re-evaluates it under its own lock, which
        // stays authoritative.
        if let Some(expected) = &params.expected_status {
            let row = self
                .store
                .get_task_row(id, false)?
                .ok_or_else(|| OrbitError::not_found(NotFoundKind::Task, id.to_string()))?;
            if !expected.contains(&row.task.status) {
                return Err(OrbitError::InvalidInput(format!(
                    "task '{id}' status changed to '{}' before this write; \
                     expected one of [{}]",
                    row.task.status,
                    expected
                        .iter()
                        .map(|status| status.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
        }

        // The history commit refuses a status change that the operator's
        // reopening holds. A companion edit must not land before it does.
        if params.status.is_some()
            && !params.answers_reopening
            && (params.has_document_changes() || params.has_artifact_changes())
            && let Some(row) = self.store.get_task_row(id, true)?
            && params.status != Some(row.task.status)
            && orbit_types::task::reopening_holds(&row.history)
        {
            return Err(OrbitError::PolicyDenied(
                orbit_types::task::reopening_hold_reason(id),
            ));
        }

        // A work-starting write the claim footprint guard will refuse must
        // refuse before any companion artifact, document or history write:
        // the store's in-lock guard stays authoritative, and this pre-flight
        // keeps its deterministic refusal from leaving field edits behind.
        if params.has_history_changes() {
            self.history.check_ordinary_work_start_footprint_with_tags(
                id,
                params.status,
                params.status_event.as_deref(),
                params.context_files.as_deref(),
                params.tags.as_deref(),
            )?;
        }

        let write_provenance = Some(super::record_actor::write_provenance(&params.actor));

        // Let the artifact store finish its rejection checks before publishing
        // document or status/history edits. Keeping those checks in the store
        // also covers reserved evidence paths and malformed coverage payloads.
        if params.has_artifact_changes() {
            self.artifact.upsert_task_artifacts(
                id,
                TaskArtifactUpdateParams {
                    origin: params.artifact_origin.clone(),
                    owner_run_id: params.artifact_owner_run_id.clone(),
                    writer: params.artifact_writer,
                    actor: params.actor.clone(),
                    upsert_artifacts: params.upsert_artifacts.clone(),
                    write_provenance: write_provenance.clone(),
                },
            )?;
        }

        let attribution_in_history = params.attribution_joins_history_commit();
        // History runs after the document commit and its bundle includes both,
        // so the later row replaces the earlier one.
        let mut written = None;
        if params.has_document_changes() && !attribution_in_history {
            written = Some(self.document.update_task_document(
                id,
                TaskDocumentUpdateParams {
                    actor: params.actor.clone(),
                    title: params.title.clone(),
                    description: params.description.clone(),
                    acceptance_criteria: params.acceptance_criteria.clone(),
                    dependencies: params.dependencies.clone(),
                    relations: params.relations.clone(),
                    tags: params.tags.clone(),
                    hold: params.hold.clone(),
                    granted_tools: params.granted_tools.clone(),
                    requires_labels: params.requires_labels.clone(),
                    not_before: params.not_before,
                    plan: params.plan.clone(),
                    execution_summary: params.execution_summary.clone(),
                    context_files: params.context_files.clone(),
                    created_by: params.created_by.clone(),
                    planned_by: params.planned_by.clone(),
                    implemented_by: params.implemented_by.clone(),
                    priority: params.priority,
                    complexity: params.complexity,
                    task_type: params.task_type,
                    external_refs: params.external_refs.clone(),
                    pr_status: params.pr_status.clone(),
                    source_task_id: params.source_task_id.clone(),
                    job_run_id: params.job_run_id.clone(),
                    job_run_machine: params.job_run_machine.clone(),
                    crew: params.crew.clone(),
                    crew_source: params.crew_source.clone(),
                    orchestrator: params.orchestrator.clone(),
                    origin: params.origin,
                    context_creation: params.context_creation.clone(),
                    operator_hold: params.operator_hold,
                    write_provenance: write_provenance.clone(),
                },
            )?);
        }

        if params.has_history_changes() {
            #[cfg(test)]
            if let Some(checkpoint) = BEFORE_HISTORY_COMMIT.with(std::cell::RefCell::take) {
                checkpoint();
            }
            let history_update = TaskHistoryUpdateParams {
                actor: params.actor.clone(),
                status: params.status,
                status_event: params.status_event.clone(),
                status_note: params.status_note.clone(),
                status_decision: params.status_decision.clone(),
                append_history: params.append_history.clone(),
                append_comments: params.append_comments.clone(),
                expected_status: params.expected_status.clone(),
                operator_comment: params.operator_comment,
                answers_reopening: params.answers_reopening,
                planned_by: params.planned_by.clone().filter(|_| attribution_in_history),
                implemented_by: params
                    .implemented_by
                    .clone()
                    .filter(|_| attribution_in_history),
                write_provenance,
            };
            written = Some(match &params.status_event_followup {
                Some(entry) => self.history.update_task_history_with_status_followup(
                    id,
                    history_update,
                    entry,
                )?,
                None => self.history.update_task_history(id, history_update)?,
            });
        }
        Ok(written)
    }
}

#[cfg(test)]
thread_local! {
    /// Fails this thread's next [`TaskRecordService::update`] before it writes
    /// anything, as a store error would. Production builds do not have it.
    pub(super) static FAIL_NEXT_UPDATE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Runs once on this thread between a record write's document commit
    /// and its history commit, so a test can interleave a concurrent writer.
    pub(super) static BEFORE_HISTORY_COMMIT: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Internal trusted invocation seam. Transport adapters must supply managed context,
/// never construct it from tool arguments or advisory environment labels.
pub fn mutate_execution_claim(
    rt: &Host,
    context: Option<&orbit_store::contract::ClaimInvocation>,
    mutation_id: &str,
    mutation: &orbit_store::contract::ClaimMutation,
) -> Result<orbit_store::contract::ClaimMutationResult, OrbitError> {
    Ok(mutate_execution_claim_outcome(rt, context, mutation_id, mutation)?.result)
}

/// [`mutate_execution_claim`], also reporting whether this call
/// committed the mutation rather than replaying its receipt: the only
/// authority for a side effect that must follow the commit exactly once.
pub(crate) fn mutate_execution_claim_outcome(
    rt: &Host,
    context: Option<&orbit_store::contract::ClaimInvocation>,
    mutation_id: &str,
    mutation: &orbit_store::contract::ClaimMutation,
) -> Result<orbit_store::contract::ClaimMutationOutcome, OrbitError> {
    mutate_execution_claim_inner(rt, context, mutation_id, mutation, None)
}

pub(crate) fn mutate_execution_claim_guarded(
    rt: &Host,
    context: Option<&orbit_store::contract::ClaimInvocation>,
    mutation_id: &str,
    mutation: &orbit_store::contract::ClaimMutation,
    guard: impl Fn() -> Result<(), OrbitError>,
) -> Result<orbit_store::contract::ClaimMutationOutcome, OrbitError> {
    mutate_execution_claim_inner(rt, context, mutation_id, mutation, Some(&guard))
}

/// Refuse a worker whose claim could no longer take its own update: the
/// read-side fence that matches [`mutate_execution_claim`]'s.
pub(crate) fn verify_worker_claim(
    rt: &crate::runtime::Stored,
    context: &orbit_store::contract::ClaimInvocation,
) -> Result<(), OrbitError> {
    rt.stores().task_coordination().verify_worker_claim(context)
}

/// A claimed worker's mid-run steering records, behind the same fence
/// as [`verify_worker_claim`].
pub(crate) fn worker_claim_steering(
    rt: &crate::runtime::Stored,
    context: &orbit_store::contract::ClaimInvocation,
) -> Result<orbit_store::contract::ClaimSteeringReading, OrbitError> {
    rt.stores().tasks().worker_claim_steering(context)
}

pub fn inspect_execution_claims(
    rt: &crate::runtime::Stored,
) -> Result<Vec<orbit_store::contract::ClaimInspection>, OrbitError> {
    rt.stores().tasks().inspect_execution_claims()
}

pub fn inspect_live_execution_claims(
    rt: &crate::runtime::Stored,
) -> Result<Vec<orbit_store::contract::ClaimInspection>, OrbitError> {
    rt.stores().tasks().inspect_live_execution_claims()
}

pub fn inspect_task_execution_claims(
    rt: &crate::runtime::Stored,
    task_id: &str,
) -> Result<Vec<orbit_store::contract::ClaimInspection>, OrbitError> {
    rt.stores().tasks().inspect_task_execution_claims(task_id)
}

/// Repairing counterpart of [`inspect_execution_claims`] for live
/// commands: an interrupted coordination commit is recovered first.
pub fn resolve_execution_claims(
    rt: &crate::runtime::Stored,
) -> Result<Vec<orbit_store::contract::ClaimInspection>, OrbitError> {
    rt.stores().task_coordination().resolve_execution_claims()
}

/// Repairing counterpart of [`inspect_live_execution_claims`] for
/// live commands: an interrupted coordination commit is recovered first.
#[cfg(feature = "test-support")]
pub fn resolve_live_execution_claims(
    rt: &crate::runtime::Stored,
) -> Result<Vec<orbit_store::contract::ClaimInspection>, OrbitError> {
    rt.stores().tasks().resolve_live_execution_claims()
}

/// Repairing counterpart of [`inspect_task_execution_claims`] for
/// live commands: an interrupted coordination commit is recovered first.
pub fn resolve_task_execution_claims(
    rt: &crate::runtime::Stored,
    task_id: &str,
) -> Result<Vec<orbit_store::contract::ClaimInspection>, OrbitError> {
    rt.stores().tasks().resolve_task_execution_claims(task_id)
}

/// Retain a CI receipt or defer it under a protecting claim.
///
/// The store checks the current claim inside the same boundary that queues
/// or retains the receipt. Settlement writes receipts still deferred.
pub(crate) fn record_deferred_branch_observation(
    rt: &crate::runtime::Stored,
    observation: &orbit_store::contract::DeferredBranchObservation,
) -> Result<orbit_store::contract::BranchObservationOutcome, OrbitError> {
    let tasks = rt.task().writer()?;
    let outcome = tasks.record_deferred_branch_observation(observation)?;
    // A retained receipt lands an artifact (and maybe a comment)
    // outside `update_task`, and both are indexed search fields now:
    // refresh the owner's chunks or its recorded sidecar coverage
    // would vouch for text the index does not hold. A deferred
    // receipt has written nothing yet; settlement lands it inside a
    // claim commit, and the claim seam in
    // `mutate_execution_claim_outcome` re-indexes that commit before
    // it returns, so no later ordinary write is needed.
    if matches!(
        outcome,
        orbit_store::contract::BranchObservationOutcome::Retained
    ) && let Ok(Some(task)) = tasks.get_task(&observation.task_id)
    {
        rt.stores().task_records().index_task(&task);
    }
    Ok(outcome)
}

fn mutate_execution_claim_inner(
    rt: &Host,
    context: Option<&orbit_store::contract::ClaimInvocation>,
    mutation_id: &str,
    mutation: &orbit_store::contract::ClaimMutation,
    guard: Option<&dyn Fn() -> Result<(), OrbitError>>,
) -> Result<orbit_store::contract::ClaimMutationOutcome, OrbitError> {
    let context_with_limits = match (context, mutation) {
        (Some(context), orbit_store::contract::ClaimMutation::Release(evidence))
            if evidence
                .failure
                .as_ref()
                .is_some_and(|failure| failure.required_os().is_some()) =>
        {
            Some(
                context
                    .clone()
                    .with_executor_host_os(rt.executor_host_os_limits()?),
            )
        }
        _ => None,
    };
    let context = context_with_limits.as_ref().or(context);
    let tasks = rt.stored().task().writer()?;
    let outcome = match guard {
        Some(guard) => {
            tasks.mutate_execution_claim_guarded(context, mutation_id, mutation, guard)?
        }
        None => tasks.mutate_execution_claim_outcome(context, mutation_id, mutation)?,
    };
    // Claim evidence and deferred branch observations can change searchable
    // text outside TaskRecordService::update. Queue the same best-effort
    // refresh as an ordinary write. Replays leave the index untouched.
    if outcome.committed
        && let Some(task_id) = context.map(|invocation| invocation.task_id())
        && let Ok(Some(task)) = tasks.get_task(task_id)
    {
        rt.stored().stores().task_records().index_task(&task);
    }
    Ok(outcome)
}

fn search_post_boundary_key(search_index_path: &Path, task_id: &str) -> String {
    format!("search-index:{}:{task_id}", search_index_path.display())
}

fn search_lock_target(search_index_path: &Path, task_id: &str) -> PathBuf {
    let parent = search_index_path.parent().unwrap_or(search_index_path);
    let shard = blake3::hash(task_id.as_bytes()).as_bytes()[0];
    parent
        .join(".search-index-locks")
        .join(format!("shard-{shard:02x}"))
}

fn scheduled_search_repair_active(global_root: &Path) -> bool {
    if TaskCommitBoundary::actions_deferred() {
        debug_assert!(
            false,
            "clock-manager health probe must run outside task, partition and seat admission sections"
        );
        return false;
    }
    #[cfg(feature = "test-support")]
    search_index_checkpoint::notify_before_clock_probe();
    orbit_clock::clock_status(global_root).is_ok_and(|status| status.enabled && status.schedulable)
}
