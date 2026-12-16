use chrono::Utc;
use orbit_common::OrbitError;

use crate::contract::{TaskCandidateKey, TaskCandidateKeys, TaskListFilter};
use crate::task::TaskV2Store;

impl TaskV2Store {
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
}
