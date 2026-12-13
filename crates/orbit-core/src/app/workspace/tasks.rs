//! Aggregate fleet task listing across registered workspaces.
//!
//! Candidate selection is observational and runs concurrently across opened
//! workspaces with bounded fan-out, observing settled envelopes without
//! entering the task-commit boundary (never queueing behind a drain's
//! exclusive commit sections and never triggering recovery or index repair).
//! The `pilot_warnings` selection has no observational form and keeps the
//! coordinated read. The selected rows share one hydration deadline across
//! sections. Completion order does not affect page order or the cursor.

use orbit_common::OrbitError;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::time::{Duration, Instant};

use super::{
    AggregateCursorAnchor, AggregateTaskPage, AggregateTaskPages, AggregateTaskRequest,
    AggregateTaskRow, AggregateTaskSection, AggregateWorkspaceSource, UnavailableWorkspace,
};
use crate::Core;
use crate::app::task;
use crate::app::task::{TaskCandidateKey, TaskCandidateKeys, TaskListFilter, TaskListQuery};
use crate::fan_out::{available_workers, fan_out, fan_out_until};

/// Upper bound on the scoped threads one aggregate task read fans out to.
/// Each workspace read is independent (its own runtime and store), so the
/// aggregate waits for the slowest workspace instead of the sum while keeping
/// a host with many registered workspaces from spawning a thread per workspace
/// per poll.
const MAX_AGGREGATE_FAN_OUT: usize = 8;

const ROW_HYDRATION_BUDGET: Duration = Duration::from_millis(250);

/// Selected candidates and accounting for one section before row hydration.
struct SelectedSection {
    candidates: Vec<(TaskCandidateKey, usize)>,
    total: usize,
    candidate_count: usize,
    next_cursor: Option<AggregateCursorAnchor>,
    unavailable: Vec<UnavailableWorkspace>,
    unavailable_indices: HashSet<usize>,
}

/// Run one aggregate task listing across all requested workspaces and sections.
pub(super) fn aggregate(
    bound: &Core,
    request: &AggregateTaskRequest<'_>,
) -> Result<AggregateTaskPages, OrbitError> {
    if request.sections.is_empty() {
        return Ok(AggregateTaskPages {
            sections: Vec::new(),
        });
    }
    let selections = select_candidates(bound, request);
    let sections: Vec<_> = request
        .sections
        .iter()
        .zip(selections)
        .map(|(section, selections)| {
            select_section_candidates(selections, request.resume_index, section.limit)
        })
        .collect();
    let reads = sections
        .iter()
        .flat_map(|section| &section.candidates)
        .map(|(candidate, workspace_index)| (candidate.id.clone(), *workspace_index))
        .collect::<Vec<_>>();
    let runtimes: Vec<_> = request
        .workspaces
        .iter()
        .map(|workspace| workspace_core(bound, &workspace.source).ok().cloned())
        .collect();
    #[cfg(feature = "test-support")]
    let hydration_budget = if request.hold_row_hydration {
        Duration::from_secs(3600)
    } else {
        ROW_HYDRATION_BUDGET
    };
    #[cfg(not(feature = "test-support"))]
    let hydration_budget = ROW_HYDRATION_BUDGET;
    #[cfg(feature = "test-support")]
    let hydration_delay = request.row_hydration_delay;
    let mut results = fan_out_until(
        reads,
        Instant::now() + hydration_budget,
        move |(id, workspace_index)| {
            #[cfg(feature = "test-support")]
            std::thread::sleep(hydration_delay);
            match &runtimes[workspace_index] {
                Some(core) => task::observe_listed_task_row(core.stored()?, &id),
                None => Ok(None),
            }
        },
    )
    .into_iter();
    let sections = sections
        .into_iter()
        .map(|section| collect_section_rows(request, section, &mut results))
        .collect();
    Ok(AggregateTaskPages { sections })
}

/// Visit each opened workspace concurrently, then transpose the per-workspace
/// section results into section order. Within each section, workspace order
/// and individual errors stay independent of worker completion order.
fn select_candidates(
    bound: &Core,
    request: &AggregateTaskRequest<'_>,
) -> Vec<Vec<Result<TaskCandidateKeys, String>>> {
    let batch_indexed = request.sections.len() > 1
        && request
            .sections
            .iter()
            .all(|section| !section.pilot_warnings);
    let opened_indices: Vec<usize> = request
        .workspaces
        .iter()
        .enumerate()
        .filter_map(|(index, workspace)| {
            workspace_core(bound, &workspace.source).ok().map(|_| index)
        })
        .collect();
    let opened_results = fan_out(
        opened_indices.len(),
        available_workers(MAX_AGGREGATE_FAN_OUT),
        |slot| {
            let index = opened_indices[slot];
            let workspace = &request.workspaces[index];
            let core = match workspace_core(bound, &workspace.source) {
                Ok(core) => core,
                Err(error) => return Err(error.to_string()),
            };
            workspace_candidates(
                core,
                workspace.id,
                &request.sections,
                index,
                request.resume_index,
                batch_indexed,
            )
        },
    );
    transpose_selections(&request.workspaces, request.sections.len(), opened_results)
}

fn transpose_selections(
    workspaces: &[super::AggregateWorkspace<'_>],
    section_count: usize,
    opened_results: Vec<Result<Vec<Result<TaskCandidateKeys, String>>, String>>,
) -> Vec<Vec<Result<TaskCandidateKeys, String>>> {
    let mut opened_iter = opened_results.into_iter();
    let mut by_section: Vec<_> = (0..section_count)
        .map(|_| Vec::with_capacity(workspaces.len()))
        .collect();
    for workspace in workspaces {
        let selection = match &workspace.source {
            AggregateWorkspaceSource::Unavailable(error) => Err(error.clone()),
            AggregateWorkspaceSource::Bound | AggregateWorkspaceSource::Peer(_) => opened_iter
                .next()
                .unwrap_or_else(|| Err("missing workspace candidate selection".to_string())),
        };
        match selection {
            Ok(pages) => {
                for (section, page) in by_section.iter_mut().zip(pages) {
                    section.push(page);
                }
            }
            Err(error) => {
                for section in &mut by_section {
                    section.push(Err(error.clone()));
                }
            }
        }
    }
    by_section
}

/// Select one workspace's candidates for every requested section. A batch
/// reads every section in one indexed pass when the index answers; only a
/// batch whose index read fails skips the whole workspace across all sections.
fn workspace_candidates(
    core: &Core,
    workspace_id: &str,
    sections: &[AggregateTaskSection],
    workspace_index: usize,
    resume_index: usize,
    batch_indexed: bool,
) -> Result<Vec<Result<TaskCandidateKeys, String>>, String> {
    let filters: Vec<_> = sections
        .iter()
        .map(|section| section_filter(section, workspace_index, resume_index))
        .collect();
    let pages = if batch_indexed {
        let indexed = core
            .stored()
            .and_then(|stored| task::observe_task_candidate_key_pages(stored, &filters))
            .map_err(|error| {
                tracing::warn!(
                    workspace = %workspace_id,
                    %error,
                    "fleet task list skipped a workspace"
                );
                error.to_string()
            })?;
        indexed.unwrap_or_else(|| {
            filters
                .iter()
                .map(|(filter, limit)| observed_keys(core, filter, *limit))
                .collect()
        })
    } else {
        sections
            .iter()
            .zip(filters)
            .map(|(section, (filter, limit))| {
                section_keys(core, &filter, limit, section.pilot_warnings)
            })
            .collect()
    };
    Ok(pages
        .into_iter()
        .map(|page| {
            page.map_err(|error| {
                tracing::warn!(
                    workspace = %workspace_id,
                    %error,
                    "fleet task list skipped a workspace"
                );
                error.to_string()
            })
        })
        .collect())
}

fn section_filter(
    section: &AggregateTaskSection,
    workspace_index: usize,
    resume_index: usize,
) -> (TaskListFilter, usize) {
    match workspace_index.cmp(&resume_index) {
        // Only the total is read from a spent workspace.
        Ordering::Less => (without_cursor(&section.filter), 1),
        Ordering::Equal => (section.filter.clone(), section.limit),
        Ordering::Greater => (without_cursor(&section.filter), section.limit),
    }
}

fn without_cursor(filter: &TaskListFilter) -> TaskListFilter {
    TaskListFilter {
        scan_before: None,
        ..filter.clone()
    }
}

fn section_keys(
    core: &Core,
    filter: &TaskListFilter,
    limit: usize,
    pilot_warnings: bool,
) -> Result<TaskCandidateKeys, OrbitError> {
    if pilot_warnings {
        let page = task::query_task_rows(
            core.host()?,
            &TaskListQuery {
                filter: filter.clone(),
                pilot_warnings: true,
                limit,
                ..Default::default()
            },
        )?;
        return Ok(TaskCandidateKeys {
            items: page
                .items
                .into_iter()
                .map(|row| TaskCandidateKey {
                    id: row.task.id,
                    status: row.task.status,
                    created_at: row.task.created_at,
                })
                .collect(),
            total: page.total,
            total_without_cursor: page.total_without_cursor,
        });
    }
    if let Some(keys) = task::observe_task_candidate_keys(core.stored()?, filter, limit)? {
        return Ok(keys);
    }
    observed_keys(core, filter, limit)
}

fn observed_keys(
    core: &Core,
    filter: &TaskListFilter,
    limit: usize,
) -> Result<TaskCandidateKeys, OrbitError> {
    let page = task::observe_task_candidates(core.stored()?, filter, limit)?;
    Ok(TaskCandidateKeys {
        items: page
            .items
            .into_iter()
            .map(|task| TaskCandidateKey {
                id: task.id,
                status: task.status,
                created_at: task.created_at,
            })
            .collect(),
        total: page.total,
        total_without_cursor: page.total_without_cursor,
    })
}

/// Merge per-workspace candidates in workspace order, truncate to `limit`,
/// and capture the continuation anchor before row hydration.
fn select_section_candidates(
    selections: Vec<Result<TaskCandidateKeys, String>>,
    resume_index: usize,
    limit: usize,
) -> SelectedSection {
    let mut candidates = Vec::new();
    let mut total = 0;
    let mut remaining = 0;
    let mut unavailable = Vec::new();
    let mut unavailable_indices = HashSet::new();
    for (index, selection) in selections.into_iter().enumerate() {
        let page = match selection {
            Ok(page) => page,
            Err(error) => {
                record_unavailable(&mut unavailable, &mut unavailable_indices, index, error);
                continue;
            }
        };
        total += page.total_without_cursor;
        if index < resume_index {
            continue;
        }
        remaining += page.total;
        let mut items = page.items;
        items.sort_by(|left, right| {
            right
                .created_at
                .cmp(&left.created_at)
                .then_with(|| left.id.cmp(&right.id))
        });
        for task in items {
            candidates.push((task, index));
        }
    }
    candidates.truncate(limit);
    let candidate_count = candidates.len();
    let next_cursor = if remaining > candidate_count {
        candidates
            .last()
            .map(|(task, workspace_index)| AggregateCursorAnchor {
                workspace_index: *workspace_index,
                created_at: task.created_at,
                task_id: task.id.clone(),
            })
    } else {
        None
    };
    SelectedSection {
        candidates,
        total,
        candidate_count,
        next_cursor,
        unavailable,
        unavailable_indices,
    }
}

/// Pair each read with its candidate in selection order. A timed-out row
/// keeps its place, while a missing or unreadable bundle retains normal list
/// race/error handling.
fn collect_section_rows(
    request: &AggregateTaskRequest<'_>,
    mut selected: SelectedSection,
    results: &mut impl Iterator<Item = Option<Result<Option<task::TaskRow>, OrbitError>>>,
) -> AggregateTaskPage {
    let mut rows = Vec::with_capacity(selected.candidate_count);
    for ((candidate, workspace_index), result) in std::mem::take(&mut selected.candidates)
        .into_iter()
        .zip(results)
    {
        let row = match result {
            Some(Ok(Some(row))) => Some(row),
            None => None,
            Some(Ok(None)) => continue,
            Some(Err(error)) => {
                tracing::warn!(
                    workspace = %request.workspaces[workspace_index].id,
                    task = %candidate.id,
                    %error,
                    "fleet task list skipped an unreadable task row"
                );
                record_unavailable(
                    &mut selected.unavailable,
                    &mut selected.unavailable_indices,
                    workspace_index,
                    error.to_string(),
                );
                continue;
            }
        };
        rows.push(AggregateTaskRow {
            workspace_index,
            candidate,
            row,
        });
    }
    AggregateTaskPage {
        rows,
        total: selected.total,
        candidate_count: selected.candidate_count,
        next_cursor: selected.next_cursor,
        unavailable: selected.unavailable,
    }
}

fn workspace_core<'a>(
    bound: &'a Core,
    source: &'a AggregateWorkspaceSource<'a>,
) -> Result<&'a Core, &'a str> {
    match source {
        AggregateWorkspaceSource::Bound => Ok(bound),
        AggregateWorkspaceSource::Peer(core) => Ok(core),
        AggregateWorkspaceSource::Unavailable(error) => Err(error.as_str()),
    }
}

/// First recording wins so a workspace with several unreadable rows is named once.
fn record_unavailable(
    unavailable: &mut Vec<UnavailableWorkspace>,
    recorded: &mut HashSet<usize>,
    workspace_index: usize,
    error: String,
) {
    if recorded.insert(workspace_index) {
        unavailable.push(UnavailableWorkspace {
            workspace_index,
            error,
        });
    }
}
