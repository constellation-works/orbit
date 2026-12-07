use orbit_types::task::{
    archived_task_completed_before_archive, satisfy_completed_archived_dependencies,
};
use std::collections::{BTreeMap, BTreeSet};

use super::*;
use crate::contract::{
    TaskCandidateKey, TaskCandidateKeys, TaskCandidates, TaskLifecycleStamp, TaskListFilter,
    TaskListHydration, TaskPage, TaskResidualFilter, TaskRow,
};
use crate::repository::task_bundle::IndexUsable;

impl TaskV2Store {
    /// How many candidates a page selects: all of them when a residual
    /// filter still decides membership, else the page size.
    pub(super) fn selection_limit(limit: usize, residual: TaskResidualFilter<'_>) -> usize {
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
        let (candidates, _) = self.select_task_candidates_bare(filter, limit, false)?;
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
        let usable = self.observe_index_tolerating_stale()?;
        self.observed_candidates(filter, limit, usable.as_ref(), &mut None)
    }

    /// One page of [`Self::observe_task_candidates`] over a freshness answer
    /// the caller already took, so several pages of one request share it.
    /// `scanned` holds the settled envelopes once a page without a usable
    /// index has listed them, for the request's later pages.
    pub(super) fn observed_candidates(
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
    pub(super) fn page_from_candidates(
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
                Ok(Some(bundle_dir)) => {
                    super::bundle_stamp::task_bundle_freshness_stamp(&bundle_dir)
                }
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
    pub(super) fn listed_row_settled(&self, id: &str) -> Result<Option<TaskRow>, OrbitError> {
        let stamp = match self.bundle_store.settled_bundle_dir(id) {
            Ok(Some(bundle_dir)) => super::bundle_stamp::task_bundle_freshness_stamp(&bundle_dir),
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
    pub(super) fn settled_envelopes_for_ids(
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

    pub(super) fn resolve_usable_overrides(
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

    pub(super) fn select_usable_index_candidates(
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

    /// Select candidates from an index accepted by a freshness scan, merging
    /// any stale or in-flight rows without scanning the workspace.
    fn candidates_from_usable_index(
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

    /// The page a fully indexed filter selects, answered by the generated
    /// index alone: ids, statuses and creation times without an envelope read.
    /// `None` when the filter needs envelope predicates or the index cannot
    /// serve, and the caller selects through [`Self::task_candidates`] instead.
    pub(crate) fn task_candidate_keys_bare(
        &self,
        filter: &TaskListFilter,
        limit: usize,
    ) -> Result<Option<TaskCandidateKeys>, OrbitError> {
        self.candidate_keys(filter, limit, false)
    }

    /// [`Self::task_candidate_keys`] under the observational terms of
    /// [`Self::observe_task_candidates`]: freshness is validated without
    /// persisting proofs and recovery is never entered.
    pub fn observe_task_candidate_keys(
        &self,
        filter: &TaskListFilter,
        limit: usize,
    ) -> Result<Option<TaskCandidateKeys>, OrbitError> {
        self.candidate_keys(filter, limit, true)
    }

    pub fn observe_task_candidate_key_pages(
        &self,
        pages: &[(TaskListFilter, usize)],
    ) -> Result<Option<Vec<Result<TaskCandidateKeys, OrbitError>>>, OrbitError> {
        if pages.is_empty() {
            return Ok(Some(Vec::new()));
        }
        let pages: Vec<_> = pages
            .iter()
            .map(|(filter, limit)| (filter.normalized(), *limit))
            .collect();
        if pages.iter().any(|(filter, _)| !filter.is_fully_indexed()) {
            return Ok(None);
        }
        let Some(unsettled) = self.validate_index_with_proofs(false)? else {
            return Ok(None);
        };
        Ok(Some(
            pages
                .iter()
                .map(|(filter, limit)| self.indexed_candidate_keys(filter, *limit, &unsettled))
                .collect(),
        ))
    }

    fn candidate_keys(
        &self,
        filter: &TaskListFilter,
        limit: usize,
        observed: bool,
    ) -> Result<Option<TaskCandidateKeys>, OrbitError> {
        if !observed {
            self.ensure_recovered()?;
        }
        let filter = filter.normalized();
        if !filter.is_fully_indexed() {
            return Ok(None);
        }
        let Some(unsettled) = (if observed {
            self.validate_index_with_proofs(false)?
        } else {
            self.validate_index()?
        }) else {
            return Ok(None);
        };
        self.indexed_candidate_keys(&filter, limit, &unsettled)
            .map(Some)
    }

    fn indexed_candidate_keys(
        &self,
        filter: &TaskListFilter,
        limit: usize,
        unsettled: &[String],
    ) -> Result<TaskCandidateKeys, OrbitError> {
        let selection = self.registry.indexed_task_selection(
            &self.workspace_id,
            &filter.index_filter(unsettled.to_vec()),
            filter.terminal_last,
            (limit < usize::MAX).then_some(limit),
        )?;
        let total_without_cursor = if filter.scan_before.is_none() {
            selection.total
        } else {
            self.registry
                .indexed_task_selection(
                    &self.workspace_id,
                    &filter.without_cursor().index_filter(unsettled.to_vec()),
                    filter.terminal_last,
                    Some(0),
                )?
                .total
        };
        let items = selection
            .rows
            .into_iter()
            .map(|row| {
                let created_at = chrono::DateTime::parse_from_rfc3339(&row.created_at)
                    .map_err(|error| {
                        OrbitError::Store(format!(
                            "invalid indexed created_at '{}' for task '{}': {error}",
                            row.created_at, row.task_id
                        ))
                    })?
                    .with_timezone(&Utc);
                let status = row.status.parse().map_err(|error| {
                    OrbitError::Store(format!(
                        "invalid indexed status '{}' for task '{}': {error}",
                        row.status, row.task_id
                    ))
                })?;
                Ok(TaskCandidateKey {
                    id: row.task_id,
                    status,
                    created_at,
                })
            })
            .collect::<Result<Vec<_>, OrbitError>>()?;
        Ok(TaskCandidateKeys {
            items,
            total: selection.total,
            total_without_cursor,
        })
    }

    pub(crate) fn query_task_rows_bare(
        &self,
        filter: &TaskListFilter,
        limit: usize,
        residual: TaskResidualFilter<'_>,
        hydration: TaskListHydration,
    ) -> Result<TaskPage, OrbitError> {
        let filter = filter.normalized();
        let selection_filter = if residual.is_some() {
            filter.without_cursor()
        } else {
            filter.clone()
        };
        let (candidates, overrides) = self.select_task_candidates_bare(
            &selection_filter,
            Self::selection_limit(limit, residual),
            true,
        )?;
        self.page_from_candidates(&filter, limit, residual, hydration, candidates, &overrides)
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
        let Some(usable) = self.validate_index_tolerating_stale()? else {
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
                let filter = filter.normalized();
                let selection_filter = if residual.is_some() {
                    filter.without_cursor()
                } else {
                    filter.clone()
                };
                let selection_limit = Self::selection_limit(*limit, residual);
                let candidates = self.select_usable_index_candidates(
                    &selection_filter,
                    selection_limit,
                    &usable,
                    overrides.as_deref(),
                )?;
                self.page_from_candidates(
                    &filter,
                    *limit,
                    residual,
                    hydration,
                    candidates,
                    overrides.as_deref().unwrap_or(&[]),
                )
            })
            .collect()
    }

    fn scan_task_page(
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
    fn listing_status_index<'a>(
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
        let whole_workspace =
            targets.is_empty() || targets.len() > crate::repository::task_index::ID_CHUNK;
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
        let events = match crate::driver::file::task_bundle::bundle_io::read_committed_events_at(
            &binding.canonical_path,
        ) {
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
        let history = super::task_history_from_events(events);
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
        crate::driver::file::task_bundle::bundle_writer_holds(&binding.canonical_path)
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
            .map(super::task_comment_from_row)
            .collect();
        let mut artifacts = bundle
            .artifact_manifest
            .take()
            .map(|manifest| manifest.files)
            .unwrap_or_default();
        artifacts.sort_by(|a, b| a.path.cmp(&b.path));
        let (task, events) = super::task_and_events_from_bundle(bundle);
        Ok(TaskRow {
            task,
            comments,
            history: super::task_history_from_events(events),
            artifacts,
        })
    }

    fn select_task_candidates_bare(
        &self,
        filter: &TaskListFilter,
        limit: usize,
        keep_scan_overrides: bool,
    ) -> Result<(TaskCandidates, Vec<TaskEnvelopeV2>), OrbitError> {
        self.ensure_recovered()?;
        let filter = filter.normalized();
        if let Some(usable) = self.validate_index_tolerating_stale()? {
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
}

/// Filter, order, count, and bound envelopes in memory: the path for a
/// rebuilt index and for predicates the index does not project.
fn select_candidates(
    envelopes: Vec<TaskEnvelopeV2>,
    filter: &TaskListFilter,
    limit: usize,
) -> TaskCandidates {
    filter.select_owned_snapshot(envelopes, limit)
}

/// A hook run inside [`TaskV2Store::listing_status_index`], after candidate
/// selection and before the dependency status lookup, so a test can publish
/// the archive index row in between and prove the listing still projects the
/// completed dependency as done without waiting.
#[cfg(test)]
pub(crate) mod listing_status_checkpoint {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    type Counts = BTreeMap<(String, &'static str), usize>;

    thread_local! {
        static HOOK: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
        static COUNTS: RefCell<Counts> = const { RefCell::new(BTreeMap::new()) };
    }

    pub(crate) fn clear_counts() {
        COUNTS.with(|counts| counts.borrow_mut().clear());
    }

    pub(crate) fn count(id: &str, operation: &'static str) -> usize {
        COUNTS.with(|counts| {
            *counts
                .borrow()
                .get(&(id.to_string(), operation))
                .unwrap_or(&0)
        })
    }

    pub(super) fn record(id: &str, operation: &'static str) {
        COUNTS.with(|counts| {
            *counts
                .borrow_mut()
                .entry((id.to_string(), operation))
                .or_default() += 1
        });
    }

    /// Run `hook` once, in the next listing status lookup on this thread.
    pub(crate) fn set(hook: impl FnOnce() + 'static) {
        HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    }

    pub(super) fn run() {
        if let Some(hook) = HOOK.with(|slot| slot.borrow_mut().take()) {
            hook();
        }
    }
}
