use orbit_common::OrbitError;
use orbit_store::contract::TaskListFilter;

use super::candidate::BranchContext;
use super::filter::{SearchStatusFilters, resolve_decision_states};
use super::{GlobalSearchParams, GlobalSearchResponse, merge_round_robin, whitespace_query_note};
use crate::OrbitRuntime;
use crate::app::task;
use crate::runtime::Stored;

/// Rebuild the lexical task corpus, including previously unindexed tasks.
///
/// Each task is rebuilt with the sidecars its listed row carries
/// (comment bodies, artifact paths), so a reindexed store is fully
/// covered and search answers it without bundle-document reads. A task
/// whose row cannot be read is rebuilt from its task fields alone and
/// keeps the lesser coverage.
pub fn search_reindex(rt: &Stored) -> Result<orbit_search::SearchIndexStats, OrbitError> {
    let tasks = rt.stores().tasks().list_tasks()?;
    let mut records = Vec::with_capacity(tasks.len());
    for task in tasks {
        let sidecars = match task::get_listed_task_row(rt, &task.id) {
            Ok(Some(row)) => Some(orbit_search::TaskSidecarSearchText {
                comments: row
                    .comments
                    .into_iter()
                    .map(|comment| comment.message)
                    .collect(),
                artifact_paths: row
                    .artifacts
                    .into_iter()
                    .map(|artifact| artifact.path)
                    .collect(),
            }),
            _ => None,
        };
        records.push((task, sidecars));
    }
    rt.stores()
        .lexical_index()
        .store()?
        .reindex_tasks_with_sidecar_text(&records)
}

pub(super) fn search_index_stats(
    rt: &Stored,
) -> Result<orbit_search::SearchIndexStats, OrbitError> {
    rt.stores().lexical_index().store()?.stats()
}

/// Report lexical index stats and the local task count for coverage checks.
///
/// Reindexing uses the workspace's physical task store, including on
/// replicas where coordination listings hide local task records. Count
/// that same corpus through the store's observational metadata path.
///
/// A fresh workspace may have no index file before its first writable
/// runtime open. Opening that runtime creates the empty index, even if no
/// task is written. With no stored task there is nothing to cover, so a
/// missing file reports an empty index. A missing file over stored tasks,
/// or a file that exists but cannot be read, stays an error.
pub(crate) fn search_index_coverage(
    rt: &Stored,
) -> Result<(orbit_search::SearchIndexStats, usize), OrbitError> {
    let stats = search_index_stats(rt);
    let tasks = rt
        .stores()
        .tasks()
        .observe_task_candidates(&TaskListFilter::default(), 0)?
        .total;
    match stats {
        Ok(stats) => Ok((stats, tasks)),
        Err(error) => {
            if tasks == 0 && !rt.base().search_index_file_exists()? {
                Ok((
                    orbit_search::SearchIndexStats {
                        chunks: 0,
                        tasks: 0,
                    },
                    0,
                ))
            } else {
                Err(error)
            }
        }
    }
}

/// Unified search entry point.
///
/// A `Current` scope — the default — runs the single-workspace path
/// unchanged. Anything wider fans out through the workspace catalog and
/// fuses the per-workspace result sets [ORB-11027].
pub fn global_search(
    rt: &OrbitRuntime,
    params: GlobalSearchParams,
) -> Result<GlobalSearchResponse, OrbitError> {
    if params.workspaces.is_federated() {
        return super::federated::federated_search(rt.stored(), params, true);
    }
    workspace_search(rt, params, None, true)
}

/// Search one checkout, optionally with an authorized shared friction branch.
pub(super) fn workspace_search(
    rt: &OrbitRuntime,
    params: GlobalSearchParams,
    scope: Option<(&crate::unit::friction::ReadScope, usize)>,
    include_frictions: bool,
) -> Result<GlobalSearchResponse, OrbitError> {
    let limit = params.normalized_limit();
    let status_filters = SearchStatusFilters::parse(&params.status)?;
    let mut notes = Vec::new();

    let query_owned = params
        .query
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_string);
    let has_path = params.path.is_some();
    let tag_filter: Vec<String> = params
        .tags
        .iter()
        .map(|tag| tag.trim().to_lowercase())
        .filter(|tag| !tag.is_empty())
        .collect();

    let listing = params.is_friction_listing();
    if query_owned.is_none() && !has_path && tag_filter.is_empty() && !listing {
        let message = if params.kind == super::GlobalSearchKind::Friction {
            "search requires a `query` or a `tag`; with `kind` `friction` and neither, it lists friction records"
        } else {
            "search requires a `query` or a `tag`"
        };
        return Err(OrbitError::InvalidInput(message.to_string()));
    }

    let mut branches = Vec::new();
    let mut skipped_kinds = Vec::new();
    let branch_context = BranchContext {
        params: &params,
        status_filters: &status_filters,
        query: query_owned.as_deref(),
        tag_filter: &tag_filter,
        limit,
    };

    if params.kind.includes_tasks() {
        branches.push(super::candidate::task_branch(rt.stored(), branch_context)?);
    }

    if include_frictions && params.kind.includes_frictions() {
        if has_path {
            notes.push(
                "friction branch skipped: --path is set; frictions are not path-filtered"
                    .to_string(),
            );
            skipped_kinds.push("friction".to_string());
        } else {
            let (hits, truncated) = super::friction::friction_branch(
                rt.stored(),
                &params,
                &status_filters,
                query_owned.as_deref(),
                &tag_filter,
                limit,
                scope,
            )?;
            notes.extend(scope.and_then(|(scope, _)| scope.coverage_note()));
            if listing && truncated {
                notes.push(format!(
                    "friction listing truncated at {limit} records; narrow it with a `friction:` status or a tag"
                ));
            }
            branches.push(hits);
        }
    }

    if params.kind.includes_decisions() {
        if has_path || !tag_filter.is_empty() {
            notes.push(
                "decision branch skipped: decision requests carry no tags or path".to_string(),
            );
            skipped_kinds.push("decision".to_string());
        } else if let Some(query) = query_owned.as_deref() {
            let states = resolve_decision_states(&params, &status_filters);
            let found = task::search_decision_history(rt, query, &states, limit)?;
            let (hits, note) = super::decision::decision_branch(found, query);
            notes.extend(note);
            branches.push(hits);
        }
    }

    let results = merge_round_robin(branches, limit);
    let partial = results.iter().any(|hit| {
        hit.matched_by
            .as_ref()
            .is_some_and(|labels| labels.iter().any(|label| label == "partial"))
    });
    if (results.is_empty() || partial)
        && let Some(query) = query_owned.as_deref()
        && let Some(note) = whitespace_query_note(query, results.is_empty())
    {
        notes.push(note);
    }
    Ok(GlobalSearchResponse {
        mode: "lexical",
        kind: params.kind,
        results,
        notes,
        skipped_kinds,
        workspaces: Vec::new(),
    })
}
