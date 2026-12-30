use chrono::Utc;
use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::task::{TaskEnvelopeV2, TaskStatus};
use std::collections::{BTreeMap, BTreeSet};

use crate::contract::{
    TaskCandidates, TaskLifecycleStamp, TaskListFilter, TaskListHydration, TaskPage,
    TaskResidualFilter, TaskRow,
};
use crate::repository::task_bundle::{IndexScope, IndexUsable};
use crate::task::{TaskV2Store, bundle_stamp};

impl TaskV2Store {
    /// How many candidates a page selects: all of them when a residual
    /// filter still decides membership, else the page size.
    pub(in crate::task) fn selection_limit(
        limit: usize,
        residual: TaskResidualFilter<'_>,
    ) -> usize {
        if residual.is_some() {
            usize::MAX
        } else {
            limit
        }
    }

    pub(crate) fn task_candidates_bare(
        &self,
        filter: &TaskListFilter,
        limit: usize,
    ) -> Result<TaskCandidates, OrbitError> {
        let (candidates, _) =
            self.select_task_candidates_bare(filter, limit, IndexScope::Registered, false)?;
        Ok(candidates)
    }

    /// Settled tasks whose status is in `statuses` or whose `updated_at` is at
    /// or after `updated_since`, projected directly from the validated index
    /// snapshot without hydrating every envelope on disk. Falls back to the
    /// strict bundle scan when the index is missing or stale.
    pub(crate) fn task_lifecycle_stamps_matching_bare(
        &self,
        statuses: &[TaskStatus],
        updated_since: chrono::DateTime<Utc>,
    ) -> Result<Vec<TaskLifecycleStamp>, OrbitError> {
        self.ensure_recovered()?;
        if let Some(usable) = self.validate_index_with_snapshot()?
            && let Some(rows) = &usable.snapshot.rows
        {
            let unsettled_set: BTreeSet<&str> =
                usable.unsettled.iter().map(String::as_str).collect();
            let mut stamps = Vec::new();
            for row in rows {
                if !unsettled_set.is_empty() && unsettled_set.contains(row.task_id.as_str()) {
                    continue;
                }
                let status = row.indexed.status.parse::<TaskStatus>().map_err(|error| {
                    OrbitError::Store(format!(
                        "invalid indexed status '{}' for task '{}': {error}",
                        row.indexed.status, row.task_id
                    ))
                })?;
                let updated_at = chrono::DateTime::parse_from_rfc3339(&row.indexed.updated_at)
                    .map_err(|error| {
                        OrbitError::Store(format!(
                            "invalid indexed updated_at '{}' for task '{}': {error}",
                            row.indexed.updated_at, row.task_id
                        ))
                    })?
                    .with_timezone(&Utc);
                if !statuses.contains(&status) && updated_at < updated_since {
                    continue;
                }
                let created_at = chrono::DateTime::parse_from_rfc3339(&row.indexed.created_at)
                    .map_err(|error| {
                        OrbitError::Store(format!(
                            "invalid indexed created_at '{}' for task '{}': {error}",
                            row.indexed.created_at, row.task_id
                        ))
                    })?
                    .with_timezone(&Utc);
                stamps.push(TaskLifecycleStamp {
                    id: row.task_id.clone(),
                    status,
                    created_at,
                });
            }
            return Ok(stamps);
        }
        Ok(self
            .scan_and_repair_index("missing or stale index")?
            .into_iter()
            .filter_map(|bundle| {
                TaskLifecycleStamp::from_matching_envelope(bundle.envelope, statuses, updated_since)
            })
            .collect())
    }

    /// Read one task's settled envelope under its shared bundle lock, waiting
    /// for any live writer to finish rather than treating an in-flight write
    /// as absent.
    pub(crate) fn task_envelope_bare(
        &self,
        id: &str,
    ) -> Result<Option<TaskEnvelopeV2>, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        self.ensure_recovered()?;
        match self.bundle_store.read_envelope(id) {
            Ok(envelope) => Ok(Some(envelope)),
            Err(OrbitError::NotFound {
                kind: NotFoundKind::Task,
                ..
            }) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Informational read: never enter coordination, settle pending writes,
    /// repair the index or persist freshness proofs. When an index row
    /// disagrees with its envelope, selection merges metadata from the
    /// settled bundle or the in-flight commit's decided envelope. An unusable
    /// index falls back to a strict bundle scan without publishing a repair.
    pub fn observe_task_candidates(
        &self,
        filter: &TaskListFilter,
        limit: usize,
    ) -> Result<TaskCandidates, OrbitError> {
        let usable = self.observe_index_tolerating_stale(IndexScope::Registered)?;
        self.observed_candidates(filter, limit, usable.as_ref(), &mut None)
    }

    /// [`Self::observe_task_candidates`] at the terms of
    /// [`Self::open_task_candidates`].
    pub fn observe_open_task_candidates(
        &self,
        filter: &TaskListFilter,
        limit: usize,
    ) -> Result<TaskCandidates, OrbitError> {
        let usable = self.observe_index_tolerating_stale(IndexScope::narrowest(filter))?;
        self.observed_candidates(filter, limit, usable.as_ref(), &mut None)
    }

    /// One page of [`Self::observe_task_candidates`] over a freshness answer
    /// the caller already took, so several pages of one request share it.
    /// `scanned` holds the settled envelopes once a page without a usable
    /// index has listed them, for the request's later pages.
    pub(in crate::task) fn observed_candidates(
        &self,
        filter: &TaskListFilter,
        limit: usize,
        usable: Option<&IndexUsable>,
        scanned: &mut Option<Vec<TaskEnvelopeV2>>,
    ) -> Result<TaskCandidates, OrbitError> {
        let filter = filter.normalized();
        if let Some(usable) = usable {
            let (candidates, _) =
                self.candidates_from_usable_index(&filter, limit, usable, false)?;
            return Ok(candidates);
        }
        let envelopes = match scanned {
            Some(envelopes) => envelopes.clone(),
            None => {
                let envelopes = self
                    .bundle_store
                    .list_bundles()?
                    .into_iter()
                    .map(|bundle| bundle.envelope)
                    .collect::<Vec<_>>();
                scanned.insert(envelopes).clone()
            }
        };
        Ok(select_candidates(envelopes, &filter, limit))
    }

    /// Hydrate the page `candidates` select for the normalized `filter`.
    /// `override_envelopes` supplies authoritative statuses for in-flight or
    /// unrepaired stale tasks whose SQLite index rows still lag behind disk.
    pub(in crate::task) fn page_from_candidates(
        &self,
        filter: &TaskListFilter,
        limit: usize,
        residual: TaskResidualFilter<'_>,
        hydration: TaskListHydration,
        candidates: TaskCandidates,
        override_envelopes: &[TaskEnvelopeV2],
    ) -> Result<TaskPage, OrbitError> {
        let mut selected = candidates.items;
        let mut status_by_id = BTreeMap::new();
        if let Some(matches) = residual {
            status_by_id = self.listing_status_index(&selected, override_envelopes)?;
            // The residual is decidable from envelope metadata (see
            // [`TaskResidualFilter`]), so selection applies it to every
            // candidate here and only the survivors that fit the page pay for
            // a bundle: a lock, seven file reads and their parses. Each
            // hydrated task is checked again below, which is the authority.
            selected.retain(|candidate| matches(&Self::metadata_task(candidate), &status_by_id));
        }
        let residual_total_without_cursor = selected.len();
        if residual.is_some() && filter.scan_before.is_some() {
            selected.retain(|candidate| filter.matches_cursor(candidate));
        }
        let selected_total = selected.len();
        let mut items = Vec::with_capacity(selected_total.min(limit));
        for candidate in &selected {
            if items.len() >= limit {
                break;
            }
            if hydration == TaskListHydration::EnvelopeOnly {
                // Compact page: the candidate envelope is the whole row.
                // No bundle read, so no body documents or sidecars, and a
                // task a concurrent writer holds still lists from the
                // envelope selection already validated.
                let task = Self::metadata_task(candidate);
                if residual.is_none_or(|matches| matches(&task, &status_by_id)) {
                    items.push(TaskRow {
                        task,
                        comments: Vec::new(),
                        history: Vec::new(),
                        artifacts: Vec::new(),
                    });
                }
                continue;
            }
            // A settled bundle with a provable freshness stamp may serve
            // its remembered row; anything else is read exactly as before.
            // The stamp is taken before any read below, so it labels that
            // read or something older, never something newer.
            let stamp = match self.bundle_store.settled_bundle_dir(&candidate.id) {
                Ok(Some(bundle_dir)) => bundle_stamp::task_bundle_freshness_stamp(&bundle_dir),
                _ => None,
            };
            if let Some(stamp) = &stamp
                && let Some((envelope, row)) = self.row_cache.cached_row(&candidate.id, stamp)
            {
                if &envelope != candidate {
                    // An update raced selection. One strict scan re-evaluates
                    // filters before the limit; no stale row escapes.
                    return self.scan_task_page(filter, limit, residual);
                }
                if residual.is_none_or(|matches| matches(&row.task, &status_by_id)) {
                    items.push(row);
                }
                continue;
            }
            let Some(bundle) = self.bundle_store.read_bundle_if_settled(&candidate.id)? else {
                self.row_cache.forget(&candidate.id);
                continue;
            };
            if &bundle.envelope != candidate {
                // An update raced selection. One strict scan re-evaluates filters
                // before the limit; no retry loop or stale selected row escapes.
                return self.scan_task_page(filter, limit, residual);
            }
            let envelope = bundle.envelope.clone();
            let row = self.row_from_bundle(bundle)?;
            if let Some(stamp) = stamp {
                self.row_cache
                    .remember(&candidate.id, stamp, envelope, row.clone());
            }
            if residual.is_none_or(|matches| matches(&row.task, &status_by_id)) {
                items.push(row);
            }
        }
        if residual.is_none() {
            // Full hydration can wait for a commit selected by its decided
            // envelope. Read dependency statuses after that wait so the
            // projection reflects the index after apply.
            status_by_id = self.listing_status_index(&selected, override_envelopes)?;
        }
        let total = if residual.is_some() {
            selected_total
        } else {
            candidates.total
        };
        let total_without_cursor = if residual.is_some() {
            residual_total_without_cursor
        } else {
            candidates.total_without_cursor
        };
        items.truncate(limit);
        Ok(TaskPage {
            items,
            total,
            total_without_cursor,
            status_by_id,
        })
    }

    /// The listed row of `id` from its settled bundle, served from the
    /// freshness-stamped row cache when the stamp proves it current. Listed
    /// rows serve observational listings: a readiness snapshot reads one per
    /// backlog task on every request. The stamp is taken before the read it
    /// labels, and a bundle that is not settled is never served from the
    /// cache. Settles nothing; callers decide whether to recover first.
    pub(in crate::task) fn listed_row_settled(
        &self,
        id: &str,
    ) -> Result<Option<TaskRow>, OrbitError> {
        let stamp = match self.bundle_store.settled_bundle_dir(id) {
            Ok(Some(bundle_dir)) => bundle_stamp::task_bundle_freshness_stamp(&bundle_dir),
            _ => None,
        };
        if let Some(stamp) = &stamp
            && let Some((_, row)) = self.row_cache.cached_row(id, stamp)
        {
            return Ok(Some(row));
        }
        let Some(bundle) = self.bundle_store.read_bundle_if_settled(id)? else {
            self.row_cache.forget(id);
            return Ok(None);
        };
        let envelope = bundle.envelope.clone();
        let row = self.row_from_bundle(bundle)?;
        if let Some(stamp) = stamp {
            self.row_cache.remember(id, stamp, envelope, row.clone());
        }
        Ok(Some(row))
    }

    /// [`Self::task_envelopes_for_ids_bare`] without settling a pending
    /// commit first: an id whose bundle is in flight is absent.
    pub(in crate::task) fn settled_envelopes_for_ids(
        &self,
        ids: &BTreeSet<String>,
    ) -> Result<Vec<TaskEnvelopeV2>, OrbitError> {
        let mut envelopes = Vec::with_capacity(ids.len());
        for id in ids {
            let _span = orbit_common::tracing::trace_span!(
                target: "orbit.store.task_query",
                "task_metadata_read",
                task_id = %id,
            )
            .entered();
            if let Some(envelope) = self.bundle_store.read_envelope_if_settled(id)? {
                envelopes.push(envelope);
            }
        }
        Ok(envelopes)
    }

    pub(in crate::task) fn resolve_usable_overrides(
        &self,
        usable: &IndexUsable,
        repair_stale: bool,
    ) -> Result<Option<Vec<TaskEnvelopeV2>>, OrbitError> {
        if usable.stale.is_empty() && usable.in_flight.is_empty() {
            return Ok(None);
        }
        self.resolve_override_envelopes(usable, repair_stale)
            .map(Some)
    }

    pub(in crate::task) fn select_usable_index_candidates(
        &self,
        filter: &TaskListFilter,
        limit: usize,
        usable: &IndexUsable,
        overrides: Option<&[TaskEnvelopeV2]>,
    ) -> Result<TaskCandidates, OrbitError> {
        match overrides {
            Some(overrides) => {
                self.indexed_candidates_with_overrides(filter, limit, usable, overrides)
            }
            None => self.indexed_candidates(filter, limit, usable.unsettled.clone()),
        }
    }

    /// Select candidates from an index accepted by a freshness scan, merging
    /// any stale or in-flight rows without scanning the workspace.
    pub(super) fn candidates_from_usable_index(
        &self,
        filter: &TaskListFilter,
        limit: usize,
        usable: &IndexUsable,
        repair_stale: bool,
    ) -> Result<(TaskCandidates, Vec<TaskEnvelopeV2>), OrbitError> {
        let overrides = self.resolve_usable_overrides(usable, repair_stale)?;
        let candidates =
            self.select_usable_index_candidates(filter, limit, usable, overrides.as_deref())?;
        Ok((candidates, overrides.unwrap_or_default()))
    }

    /// Selection over a validated index. SQL answers every predicate it
    /// projects, the ordering, and — when nothing is left for `matches` —
    /// the limit and the total, so only the selected envelopes leave the
    /// cache. Otherwise the index narrows the candidates and the remaining
    /// predicates run over those envelopes before the limit.
    fn indexed_candidates(
        &self,
        filter: &TaskListFilter,
        limit: usize,
        unsettled: Vec<String>,
    ) -> Result<TaskCandidates, OrbitError> {
        if filter.statuses.as_ref().is_some_and(Vec::is_empty) {
            return Ok(TaskCandidates::default());
        }
        let bounded = filter.is_fully_indexed();
        // Non-indexed predicates need the pre-cursor match set so
        // `total_without_cursor` is the untruncated count. Fully indexed
        // pages keep SQL `LIMIT` and COUNT the unbounded total separately
        // when a cursor is present.
        let unbounded = filter.without_cursor();
        let index_source = if bounded { filter } else { &unbounded };
        let selection = self.registry.indexed_task_selection(
            &self.workspace_id,
            &index_source.index_filter(unsettled.clone()),
            filter.terminal_last,
            (bounded && limit < usize::MAX).then_some(limit),
        )?;
        let total_without_cursor = if !bounded {
            0
        } else if filter.scan_before.is_none() {
            selection.total
        } else {
            self.registry
                .indexed_task_selection(
                    &self.workspace_id,
                    &unbounded.index_filter(unsettled),
                    filter.terminal_last,
                    Some(0),
                )?
                .total
        };
        // A row that no longer matches was rewritten after the scan; leaving
        // it out here keeps every returned candidate true to the filter, and
        // hydration re-checks the selected page against the bundle anyway.
        let mut envelopes = Vec::with_capacity(selection.rows.len());
        for row in &selection.rows {
            if let Some(envelope) = self.selected_envelope(&row.task_id)?
                && index_source.matches(&envelope)
            {
                envelopes.push(envelope);
            }
        }
        if bounded {
            return Ok(TaskCandidates {
                items: envelopes,
                total: selection.total,
                total_without_cursor,
            });
        }
        Ok(select_candidates(envelopes, filter, limit))
    }

    /// Resolve the current envelopes for rows that disagreed with the index:
    /// in-flight writers reuse the volatile envelope already cached during the
    /// freshness scan (without waiting on the bundle lock), while settled stale
    /// rows are read from their bundles with full task-field checks.
    fn resolve_override_envelopes(
        &self,
        usable: &IndexUsable,
        repair_stale: bool,
    ) -> Result<Vec<TaskEnvelopeV2>, OrbitError> {
        let mut envelopes = Vec::with_capacity(usable.in_flight.len() + usable.stale.len());
        for task_id in &usable.in_flight {
            if let Some(envelope) = self.selected_envelope(task_id)? {
                envelopes.push(envelope);
            }
        }
        let can_repair = repair_stale && !self.registry.is_read_only()?;
        for task_id in &usable.stale {
            let envelope = if can_repair {
                self.read_and_repair_stale_task_envelope(task_id)?
            } else {
                self.bundle_store
                    .read_bundle_if_settled(task_id)?
                    .map(|bundle| bundle.envelope)
            };
            if let Some(envelope) = envelope {
                envelopes.push(envelope);
            }
        }
        Ok(envelopes)
    }

    /// Selection over an index that a freshness scan accepted apart from
    /// `usable.stale` and `usable.in_flight` rows. The index answers every
    /// other task (bounded by SQL `LIMIT` when the filter is fully indexed);
    /// the disagreeing tasks' envelopes are merged in memory so a stale or
    /// mid-commit row can neither drop nor add a task.
    fn indexed_candidates_with_overrides(
        &self,
        filter: &TaskListFilter,
        limit: usize,
        usable: &IndexUsable,
        override_envelopes: &[TaskEnvelopeV2],
    ) -> Result<TaskCandidates, OrbitError> {
        if filter.statuses.as_ref().is_some_and(Vec::is_empty) {
            return Ok(TaskCandidates::default());
        }
        let mut excluded = Vec::with_capacity(
            usable.unsettled.len() + usable.stale.len() + usable.in_flight.len(),
        );
        excluded.extend(usable.unsettled.iter().cloned());
        excluded.extend(usable.stale.iter().cloned());
        excluded.extend(usable.in_flight.iter().cloned());

        let bounded = filter.is_fully_indexed();
        let unbounded = filter.without_cursor();
        let index_source = if bounded { filter } else { &unbounded };
        let selection = self.registry.indexed_task_selection(
            &self.workspace_id,
            &index_source.index_filter(excluded.clone()),
            filter.terminal_last,
            (bounded && limit < usize::MAX).then_some(limit),
        )?;
        let mut envelopes = Vec::with_capacity(selection.rows.len() + override_envelopes.len());
        for row in &selection.rows {
            if let Some(envelope) = self.selected_envelope(&row.task_id)?
                && index_source.matches(&envelope)
            {
                envelopes.push(envelope);
            }
        }
        if !bounded {
            envelopes.extend(override_envelopes.iter().cloned());
            return Ok(select_candidates(envelopes, filter, limit));
        }
        let healthy_total_without_cursor = if filter.scan_before.is_none() {
            selection.total
        } else {
            self.registry
                .indexed_task_selection(
                    &self.workspace_id,
                    &unbounded.index_filter(excluded),
                    filter.terminal_last,
                    Some(0),
                )?
                .total
        };
        let mut override_total_without_cursor = 0usize;
        let mut override_total = 0usize;
        for envelope in override_envelopes {
            if unbounded.matches(envelope) {
                override_total_without_cursor += 1;
                if filter.matches_cursor(envelope) {
                    override_total += 1;
                    envelopes.push(envelope.clone());
                }
            }
        }
        filter.sort_snapshot(&mut envelopes);
        envelopes.truncate(limit);
        Ok(TaskCandidates {
            items: envelopes,
            total: selection.total + override_total,
            total_without_cursor: healthy_total_without_cursor + override_total_without_cursor,
        })
    }
}

/// Filter, order, count, and bound envelopes in memory: the path for a
/// rebuilt index and for predicates the index does not project.
pub(super) fn select_candidates(
    envelopes: Vec<TaskEnvelopeV2>,
    filter: &TaskListFilter,
    limit: usize,
) -> TaskCandidates {
    filter.select_owned_snapshot(envelopes, limit)
}
