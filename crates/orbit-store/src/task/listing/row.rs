use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::task::{
    TaskEnvelopeV2, TaskRelationType, TaskStatus, archived_task_completed_before_archive,
    satisfy_completed_archived_dependencies,
};
use std::collections::{BTreeMap, BTreeSet};

use super::candidate::select_candidates;
#[cfg(test)]
use super::listing_status_checkpoint;
use crate::contract::{
    TaskCandidates, TaskListFilter, TaskListHydration, TaskPage, TaskResidualFilter, TaskRow,
};
use crate::driver::file::task_bundle;
use crate::driver::file::task_bundle::bundle_io;
use crate::repository::task_bundle::{
    IndexScope, IndexUsable, TaskBundleV2, task_and_events_from_bundle, task_comment_from_row,
    task_history_from_events,
};
use crate::repository::task_index::ID_CHUNK;
use crate::task::TaskV2Store;

impl TaskV2Store {
    pub(in crate::task) fn page_selection_filter(
        filter: &TaskListFilter,
        residual: TaskResidualFilter<'_>,
    ) -> TaskListFilter {
        if residual.is_some() {
            filter.without_cursor()
        } else {
            filter.clone()
        }
    }

    pub(crate) fn query_task_rows_bare(
        &self,
        filter: &TaskListFilter,
        limit: usize,
        residual: TaskResidualFilter<'_>,
        hydration: TaskListHydration,
    ) -> Result<TaskPage, OrbitError> {
        let filter = filter.normalized();
        let selection_filter = Self::page_selection_filter(&filter, residual);
        let (candidates, overrides) = self.select_task_candidates_bare(
            &selection_filter,
            Self::selection_limit(limit, residual),
            IndexScope::Registered,
            true,
        )?;
        self.page_from_candidates(&filter, limit, residual, hydration, candidates, &overrides)
    }

    pub(crate) fn open_task_candidates_bare(
        &self,
        filter: &TaskListFilter,
        limit: usize,
    ) -> Result<TaskCandidates, OrbitError> {
        let scope = IndexScope::narrowest(filter);
        let (candidates, _) = self.select_task_candidates_bare(filter, limit, scope, false)?;
        Ok(candidates)
    }

    /// The fully hydrated rows `filter` selects, through the narrowest
    /// freshness scan that serves it.
    pub(crate) fn open_task_rows_bare(
        &self,
        filter: &TaskListFilter,
    ) -> Result<Vec<TaskRow>, OrbitError> {
        let filter = filter.normalized();
        let (candidates, overrides) = self.select_task_candidates_bare(
            &filter,
            usize::MAX,
            IndexScope::narrowest(&filter),
            true,
        )?;
        let page = self.page_from_candidates(
            &filter,
            usize::MAX,
            None,
            TaskListHydration::Full,
            candidates,
            &overrides,
        )?;
        Ok(page.items)
    }

    /// [`Self::query_task_rows`] for several pages of one request, in
    /// request order, sharing one recovery check and one whole-workspace
    /// index freshness validation. Each page still runs its own indexed
    /// selection and hydration, and hydration still compares every bundle
    /// with its selected envelope, so a write racing the request sends that
    /// page to the strict bundle scan as before. When the index cannot serve
    /// (missing, incomplete or stale), every page takes the unbatched route,
    /// whose first read scans and repairs the index for the rest.
    pub(crate) fn query_task_row_pages_bare(
        &self,
        pages: &[(TaskListFilter, usize)],
        residual: TaskResidualFilter<'_>,
        hydration: TaskListHydration,
    ) -> Result<Vec<TaskPage>, OrbitError> {
        if pages.is_empty() {
            return Ok(Vec::new());
        }
        self.ensure_recovered()?;
        let Some(usable) = self.validate_index_tolerating_stale(IndexScope::Registered)? else {
            return pages
                .iter()
                .map(|(filter, limit)| {
                    self.query_task_rows_bare(filter, *limit, residual, hydration)
                })
                .collect();
        };
        let overrides = self.resolve_usable_overrides(&usable, true)?;
        pages
            .iter()
            .map(|(filter, limit)| {
                self.page_from_usable_index(
                    filter,
                    *limit,
                    residual,
                    hydration,
                    &usable,
                    overrides.as_deref().unwrap_or(&[]),
                )
            })
            .collect()
    }

    pub(in crate::task) fn page_from_usable_index(
        &self,
        filter: &TaskListFilter,
        limit: usize,
        residual: TaskResidualFilter<'_>,
        hydration: TaskListHydration,
        usable: &IndexUsable,
        overrides: &[TaskEnvelopeV2],
    ) -> Result<TaskPage, OrbitError> {
        let filter = filter.normalized();
        let selection_filter = Self::page_selection_filter(&filter, residual);
        let candidates = self.indexed_candidates(
            &selection_filter,
            Self::selection_limit(limit, residual),
            usable,
            overrides,
        )?;
        self.page_from_candidates(&filter, limit, residual, hydration, candidates, overrides)
    }

    pub(super) fn scan_task_page(
        &self,
        filter: &TaskListFilter,
        limit: usize,
        residual: TaskResidualFilter<'_>,
    ) -> Result<TaskPage, OrbitError> {
        let unbounded = filter.without_cursor();
        let mut bundles = self.bundle_store.list_bundles()?;
        let scanned_envelopes = bundles
            .iter()
            .map(|bundle| bundle.envelope.clone())
            .collect::<Vec<_>>();
        bundles.retain(|bundle| unbounded.matches(&bundle.envelope));
        let status_by_id = self.listing_status_index(
            bundles.iter().map(|bundle| &bundle.envelope),
            &scanned_envelopes,
        )?;
        let mut items = Vec::with_capacity(bundles.len());
        for bundle in bundles {
            let row = self.row_from_bundle(bundle)?;
            if residual.is_none_or(|matches| matches(&row.task, &status_by_id)) {
                items.push(row);
            }
        }
        filter.sort_task_listing(
            &mut items,
            |row| row.task.not_before,
            |row| &row.task.created_at,
            |row| &row.task.id,
            |row| row.task.status,
        );
        let total_without_cursor = items.len();
        if let Some((at, id)) = &filter.scan_before {
            items.retain(|row| {
                row.task.created_at < *at || (row.task.created_at == *at && row.task.id > *id)
            });
        }
        let total = items.len();
        items.truncate(limit);
        Ok(TaskPage {
            items,
            total,
            total_without_cursor,
            status_by_id,
        })
    }

    /// The dependency-status projection one listing needs: this workspace
    /// plus every relation target the selected envelopes name, resolved
    /// wherever it is registered (see `TaskRegistryStore::task_status_index_for`),
    /// overlaid with any in-flight or unrepaired stale `override_envelopes`
    /// before checking `satisfy_completed_archived_dependencies`.
    /// Archived `blocked_by` targets that reached `done` first project as
    /// `done` (see `satisfy_completed_archived_dependencies`).
    /// A residual predicate needs this before hydration so it can run row by row.
    pub(super) fn listing_status_index<'a>(
        &self,
        selected: impl IntoIterator<Item = &'a TaskEnvelopeV2>,
        override_envelopes: &[TaskEnvelopeV2],
    ) -> Result<BTreeMap<String, TaskStatus>, OrbitError> {
        #[cfg(test)]
        listing_status_checkpoint::run();
        let relations = selected
            .into_iter()
            .flat_map(|envelope| envelope.relations.iter())
            .collect::<Vec<_>>();
        let targets = relations
            .iter()
            .map(|relation| relation.target.clone())
            .collect::<BTreeSet<_>>();
        let blocking_targets = relations
            .iter()
            .filter(|relation| relation.relation_type == TaskRelationType::BlockedBy)
            .map(|relation| relation.target.clone())
            .collect::<BTreeSet<_>>();
        let mut status_by_id = self
            .registry
            .task_status_index_for(&self.workspace_id, &targets)?;
        let whole_workspace = targets.is_empty() || targets.len() > ID_CHUNK;
        // Archives whose writer still holds the bundle and whose index row
        // still carries the pre-archive status keep that projection without
        // reading history (which would wait for the writer). Once the index
        // row itself is archived, the history on disk is already complete, so
        // resolve it from an unsynchronized event-log read instead of waiting.
        let mut in_flight_archives = BTreeSet::new();
        let mut unlocked_archives = BTreeSet::new();
        for envelope in override_envelopes {
            if whole_workspace
                || targets.contains(&envelope.id)
                || status_by_id.contains_key(&envelope.id)
            {
                if blocking_targets.contains(&envelope.id)
                    && envelope.status == TaskStatus::Archived
                    && {
                        #[cfg(test)]
                        listing_status_checkpoint::record(&envelope.id, "override_probe");
                        self.bundle_writer_holds(&envelope.id)
                    }
                {
                    if status_by_id.get(&envelope.id) == Some(&TaskStatus::Archived) {
                        if self.archived_completed_unsynchronized(&envelope.id) {
                            status_by_id.insert(envelope.id.clone(), TaskStatus::Done);
                        }
                        in_flight_archives.insert(envelope.id.clone());
                        continue;
                    }
                    in_flight_archives.insert(envelope.id.clone());
                    continue;
                }
                if blocking_targets.contains(&envelope.id)
                    && envelope.status == TaskStatus::Archived
                {
                    unlocked_archives.insert(envelope.id.clone());
                }
                status_by_id.insert(envelope.id.clone(), envelope.status);
            }
        }
        let mut blocking = Vec::new();
        for target in blocking_targets {
            if in_flight_archives.contains(&target) {
                continue;
            }
            if status_by_id.get(&target) != Some(&TaskStatus::Archived) {
                continue;
            }
            if !unlocked_archives.contains(&target) && self.dependency_writer_holds(&target) {
                if self.archived_completed_unsynchronized(&target) {
                    status_by_id.insert(target, TaskStatus::Done);
                }
                continue;
            }
            blocking.push(target);
        }
        // A listing must not fail on one unreadable dependency owner; that
        // edge keeps its archived dead end, as it did before this rule.
        let Ok(()) = satisfy_completed_archived_dependencies::<std::convert::Infallible>(
            &mut status_by_id,
            blocking,
            |id| {
                #[cfg(test)]
                listing_status_checkpoint::record(id, "history");
                Ok(self
                    .registered_task_history_bare(id)
                    .unwrap_or_else(|error| {
                        orbit_common::tracing::warn!(
                            task_id = id,
                            %error,
                            "archived dependency history unreadable; keeping it a dead end"
                        );
                        None
                    }))
            },
        );
        Ok(status_by_id)
    }

    pub(crate) fn get_task_row_uncached_bare(
        &self,
        id: &str,
    ) -> Result<Option<TaskRow>, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        self.ensure_recovered()?;
        let Some(bundle) = self.bundle_store.read_bundle_if_settled(id)? else {
            return Ok(None);
        };
        self.row_from_bundle(bundle).map(Some)
    }

    pub(crate) fn get_task_row_bare(
        &self,
        id: &str,
        list_read: bool,
    ) -> Result<Option<TaskRow>, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        self.ensure_recovered()?;
        if list_read {
            return self.listed_row_settled(id);
        }
        let bundle = match self.bundle_store.read_bundle(id) {
            Ok(bundle) => Some(bundle),
            Err(OrbitError::NotFound {
                kind: NotFoundKind::Task,
                ..
            }) => None,
            Err(error) => return Err(error),
        };
        bundle
            .map(|bundle| self.row_from_bundle(bundle))
            .transpose()
    }

    /// The settled envelopes of `ids`: one keyed envelope read per id, so the
    /// cost follows the ids asked for rather than the workspace. The envelope
    /// file is read directly, not through the envelope cache, which is only
    /// proven current inside a freshness scan.
    pub(crate) fn task_envelopes_for_ids_bare(
        &self,
        ids: &BTreeSet<String>,
    ) -> Result<Vec<TaskEnvelopeV2>, OrbitError> {
        self.ensure_recovered()?;
        self.settled_envelopes_for_ids(ids)
    }

    pub(crate) fn row_from_bundle(&self, mut bundle: TaskBundleV2) -> Result<TaskRow, OrbitError> {
        let comments = std::mem::take(&mut bundle.comments)
            .into_iter()
            .map(task_comment_from_row)
            .collect();
        let mut artifacts = bundle
            .artifact_manifest
            .take()
            .map(|manifest| manifest.files)
            .unwrap_or_default();
        artifacts.sort_by(|a, b| a.path.cmp(&b.path));
        let (task, events) = task_and_events_from_bundle(bundle);
        Ok(TaskRow {
            task,
            comments,
            history: task_history_from_events(events),
            artifacts,
        })
    }

    pub(super) fn select_task_candidates_bare(
        &self,
        filter: &TaskListFilter,
        limit: usize,
        scope: IndexScope,
        keep_scan_overrides: bool,
    ) -> Result<(TaskCandidates, Vec<TaskEnvelopeV2>), OrbitError> {
        self.ensure_recovered()?;
        let filter = filter.normalized();
        if let Some(usable) = self.validate_index_tolerating_stale(scope)? {
            return self.candidates_from_usable_index(&filter, limit, &usable, true);
        }
        // The scan validates task fields on every encountered bundle
        // (envelope, bodies, events, event/envelope status) and fails on any
        // error; only the index repair it feeds is gated and best effort.
        // Artifact payload hashing is deferred.
        let envelopes = self
            .scan_and_repair_index("missing or stale index")?
            .into_iter()
            .map(|bundle| bundle.envelope)
            .collect::<Vec<_>>();
        let overrides = if keep_scan_overrides {
            envelopes.clone()
        } else {
            Vec::new()
        };
        Ok((select_candidates(envelopes, &filter, limit), overrides))
    }

    /// Whether `id`'s archived history ends in an archive that reached `done`
    /// first, read without taking its bundle lock. The writer that still holds
    /// the lock has either already appended the archive transition (once the
    /// index row itself reads `archived`) or holds a live pending document
    /// write over a committed archive (whose committed event prefix
    /// `.pending-write.yaml` preserves). A torn tail truncates to the
    /// pre-archive prefix and keeps the dead end. Any unreadable log or
    /// pending record also keeps the dead end, never failing the listing.
    fn archived_completed_unsynchronized(&self, id: &str) -> bool {
        #[cfg(test)]
        listing_status_checkpoint::record(id, "events");
        let binding = match self.registry.find_task_binding(id) {
            Ok(Some(binding)) => binding,
            Ok(None) => return false,
            Err(error) => {
                orbit_common::tracing::warn!(
                    task_id = id,
                    %error,
                    "archived dependency binding unreadable; keeping it a dead end"
                );
                return false;
            }
        };
        let events = match bundle_io::read_committed_events_at(&binding.canonical_path) {
            Ok(events) => events,
            Err(error) => {
                orbit_common::tracing::warn!(
                    task_id = id,
                    %error,
                    "archived dependency history unreadable; keeping it a dead end"
                );
                return false;
            }
        };
        let history = task_history_from_events(events);
        archived_task_completed_before_archive(&history)
    }

    /// Whether the bundle lock for `id`'s owning partition is currently held,
    /// without waiting for it. Unlike [`Self::bundle_writer_holds`], which
    /// probes this workspace's bundle path, this follows the task's registered
    /// binding so cross-partition dependencies probe their owner's lock.
    fn dependency_writer_holds(&self, id: &str) -> bool {
        #[cfg(test)]
        listing_status_checkpoint::record(id, "probe");
        let binding = match self.registry.find_task_binding(id) {
            Ok(Some(binding)) => binding,
            _ => return false,
        };
        task_bundle::bundle_writer_holds(&binding.canonical_path)
    }
}
