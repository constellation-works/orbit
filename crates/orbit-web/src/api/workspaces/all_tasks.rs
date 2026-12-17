//! `GET /api/tasks/all`: tasks merged across every registered workspace.

use axum::extract::{RawQuery, State};
use axum::response::{IntoResponse, Json, Response};
use orbit_core::Core;
use orbit_core::app::task;
use orbit_core::app::workspace::{
    self, AggregateTaskPage, AggregateTaskPages, AggregateTaskRequest, AggregateTaskRow,
    AggregateTaskSection, AggregateWorkspace, AggregateWorkspaceSource, Command, Outcome,
    UnavailableWorkspace,
};
use orbit_core::app::workspace::{available_workers, fan_out, fan_out_until};
use orbit_types::task::TaskStatus;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::MAX_AGGREGATE_FAN_OUT;
use super::list::{abbreviate_home, entry_is_owned};
use crate::api::pagination::TaskPageQuery;
use crate::api::{bad_request, blocking, server_error};
use crate::projections::cached_riskiness_model;
use crate::state::{DashboardState, Pinned, WsCore, WsEntry};

/// Shared by every section and workspace's projection, including optional
/// reads such as an uncached risk model or live review attention.
const ROW_PROJECTION_BUDGET: Duration = Duration::from_millis(400);

/// One workspace an aggregate page opened: its app entry, and the runtime its
/// row projections still read.
#[derive(Clone)]
struct Source {
    core: Arc<Core>,
    runtime: Arc<Core>,
}

/// Shared rendering state for one `/api/tasks/all` response.
struct RenderContext<'a> {
    state: &'a DashboardState,
    scope: &'a str,
    entries: &'a [&'a WsEntry],
    opened: &'a [Result<Source, String>],
    home: Option<PathBuf>,
}

/// `GET /api/tasks/all` — dashboard tasks aggregated across active workspaces.
///
/// Each task object is tagged with its owning workspace (`workspace_id` /
/// `workspace_name`, plus the home-abbreviated `workspace_root` path added in
/// ORB-00037) so the frontend can badge the row and show the full location in
/// the task's Details box. Inactive workspaces, workspaces that fail to open,
/// and workspaces whose task read fails stay out of `items` and are named in
/// `unavailable` (`workspace_id`, `workspace_name`, `error`), the same object
/// `/api/job-runs/all` uses. One unreadable task row marks that workspace
/// unavailable for the response while rows that did read stay in `items`. The
/// aggregate stays available when one workspace is broken. `unavailable` is an
/// empty array when every source answered. Status/tag/type/search filters,
/// limit, and cursor have the same semantics as `/api/tasks`. Rows are ordered
/// workspace by workspace, in the order `/api/workspaces` lists them (the
/// dashboard's workspace picker order), and `created_at DESC, id ASC` inside
/// one workspace. The page is cut in that order, so a status section that
/// spans pages never shows one workspace's rows on both sides of another's;
/// the cursor names the workspace its last row belongs to. Repeated
/// `workspaces` parameters narrow sources before selection and bind the cursor
/// to that subset. `total` still sums only selected workspaces that answered.
///
/// `group=status` and `status_limit` answer the per-status form documented on
/// `list_tasks`: each section is cut workspace by workspace like a plain page,
/// its cursor names the workspace it resumes in, and `unavailable` names each
/// unreadable workspace once across every section. A row that misses the
/// hydration or projection deadline keeps its place and returns a summary
/// with `degraded: true` and the identity needed to open task detail.
pub(in crate::api) async fn list_all_tasks(
    State(state): State<DashboardState>,
    RawQuery(raw_query): RawQuery,
) -> Response {
    let query = match TaskPageQuery::parse(raw_query.as_deref()) {
        Ok(query) => query,
        Err(message) => return bad_request(message),
    };
    match blocking("aggregate task list", move || {
        let pinned = state.pin();
        let scope = aggregate_task_scope(&pinned);
        let mut query = query;
        query
            .bind_cursor(&scope)
            .map_err(orbit_common::OrbitError::InvalidInput)?;
        let entries = aggregate_task_entries(&pinned, &query);
        let resume_index = aggregate_resume_index(&entries, &query)?;
        Ok(aggregate_tasks_json(
            &state,
            &pinned,
            &query,
            &scope,
            &entries,
            resume_index,
        ))
    })
    .await
    {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(error)) => server_error(error),
        Err(response) => *response,
    }
}

fn aggregate_tasks_json(
    state: &DashboardState,
    pinned: &Pinned,
    query: &TaskPageQuery,
    scope: &str,
    entries: &[&WsEntry],
    resume_index: usize,
) -> Result<Value, orbit_common::OrbitError> {
    let home = orbit_common::fs::path::home_dir(state.env()).ok();
    if query.groups_by_status() {
        let section_queries = query.status_section_queries();
        if section_queries.is_empty() {
            return Ok(json!({
                "group": "status",
                "sections": [],
                "total": 0,
                "limit": query.limit(),
                "unavailable": [],
            }));
        }
        let opened = open_workspaces(pinned, entries);
        let sections = section_queries
            .iter()
            .map(|(_, section_query)| section_spec(section_query))
            .collect();
        let pages = fetch_aggregate_pages(state, entries, &opened, sections, resume_index)?;
        let context = RenderContext {
            state,
            scope,
            entries,
            opened: &opened,
            home,
        };
        return render_grouped_pages(&context, query, section_queries, pages);
    }
    let opened = open_workspaces(pinned, entries);
    let mut pages = fetch_aggregate_pages(
        state,
        entries,
        &opened,
        vec![section_spec(query)],
        resume_index,
    )?;
    let context = RenderContext {
        state,
        scope,
        entries,
        opened: &opened,
        home,
    };
    let mut rendered = project_rows(&context, &mut pages.sections);
    let page = pages.sections.pop().ok_or_else(|| {
        orbit_common::OrbitError::Execution("aggregate task list answered no page".to_string())
    })?;
    render_task_page(&context, query, page, rendered.pop().unwrap_or_default())
}

/// The workspaces `/api/tasks/all` reads, in `/api/workspaces` order.
fn aggregate_task_entries<'a>(pinned: &'a Pinned, query: &TaskPageQuery) -> Vec<&'a WsEntry> {
    pinned
        .entries()
        .iter()
        .filter(|entry| entry_is_owned(entry))
        .filter(|entry| query.workspaces.is_empty() || query.workspaces.contains(&entry.id))
        .collect()
}

/// Where an aggregate page resumes: the index of the cursor's workspace in
/// `entries`. Workspaces before it are spent: they still answer for `total`
/// but contribute no rows. The cursor's own workspace resumes after its last
/// row, and later workspaces start from their newest task.
fn aggregate_resume_index(
    entries: &[&WsEntry],
    query: &TaskPageQuery,
) -> Result<usize, orbit_common::OrbitError> {
    let Some(cursor) = query.cursor() else {
        return Ok(0);
    };
    let workspace_id = cursor.workspace_id.as_deref().ok_or_else(|| {
        orbit_common::OrbitError::InvalidInput(
            "task cursor predates workspace-ordered pages; reload the list".to_string(),
        )
    })?;
    entries
        .iter()
        .position(|entry| entry.id == workspace_id)
        .ok_or_else(|| {
            orbit_common::OrbitError::InvalidInput(
                "task cursor names a workspace outside this listing".to_string(),
            )
        })
}

fn aggregate_task_scope(pinned: &Pinned) -> String {
    let mut workspace_ids = pinned
        .entries()
        .iter()
        .filter(|entry| entry.active && entry_is_owned(entry))
        .map(|entry| entry.id.as_str())
        .collect::<Vec<_>>();
    workspace_ids.sort_unstable();
    format!("aggregate:{}", workspace_ids.join(","))
}

fn open_workspaces(pinned: &Pinned, entries: &[&WsEntry]) -> Vec<Result<Source, String>> {
    fan_out(
        entries.len(),
        available_workers(MAX_AGGREGATE_FAN_OUT),
        |index| {
            let entry = entries[index];
            if !entry.active {
                return Err("workspace is unavailable".to_string());
            }
            let runtime = pinned.runtime_for(&entry.id).map_err(|_| {
                tracing::warn!(workspace = %entry.id, "fleet task list could not open a workspace");
                "failed to open workspace".to_string()
            })?;
            Ok(Source {
                core: WsCore::over(&runtime, pinned.session()).0,
                runtime,
            })
        },
    )
}

fn section_spec(query: &TaskPageQuery) -> AggregateTaskSection {
    AggregateTaskSection {
        filter: query.filter(),
        limit: query.limit(),
        pilot_warnings: query.pilot_warnings(),
    }
}

/// Run the one aggregate workspace app operation for this request, or return
/// empty pages naming every unavailable workspace when no workspace opened.
fn fetch_aggregate_pages(
    state: &DashboardState,
    entries: &[&WsEntry],
    opened: &[Result<Source, String>],
    sections: Vec<AggregateTaskSection>,
    resume_index: usize,
) -> Result<AggregateTaskPages, orbit_common::OrbitError> {
    let Some((bound_index, bound_core)) = opened.iter().enumerate().find_map(|(index, slot)| {
        slot.as_ref()
            .ok()
            .map(|source| (index, source.core.as_ref()))
    }) else {
        return Ok(unavailable_pages(opened, sections.len()));
    };
    let workspaces = entries
        .iter()
        .zip(opened)
        .enumerate()
        .map(|(index, (entry, slot))| AggregateWorkspace {
            id: entry.id.as_str(),
            source: match slot {
                Ok(_) if index == bound_index => AggregateWorkspaceSource::Bound,
                Ok(source) => AggregateWorkspaceSource::Peer(source.core.as_ref()),
                Err(error) => AggregateWorkspaceSource::Unavailable(error.clone()),
            },
        })
        .collect();
    let _ = state;
    workspace::exec(
        bound_core,
        Command::AggregateTasks(AggregateTaskRequest {
            workspaces,
            sections,
            resume_index,
            hold_row_hydration: cfg!(feature = "test-support")
                && projection_budget(state) > ROW_PROJECTION_BUDGET,
            row_hydration_delay: test_row_delay(state, "hydration"),
        }),
    )
    .and_then(Outcome::into_aggregate_tasks)
}

fn unavailable_pages(
    opened: &[Result<Source, String>],
    section_count: usize,
) -> AggregateTaskPages {
    let unavailable: Vec<UnavailableWorkspace> = opened
        .iter()
        .enumerate()
        .filter_map(|(workspace_index, slot)| {
            slot.as_ref().err().map(|error| UnavailableWorkspace {
                workspace_index,
                error: error.clone(),
            })
        })
        .collect();
    let sections = (0..section_count)
        .map(|_| AggregateTaskPage {
            rows: Vec::new(),
            total: 0,
            candidate_count: 0,
            next_cursor: None,
            unavailable: unavailable.clone(),
        })
        .collect();
    AggregateTaskPages { sections }
}

/// Render the `group=status` answer for `/api/tasks/all`: one aggregate page
/// per status, with the sources any section could not read named once.
fn render_grouped_pages(
    context: &RenderContext<'_>,
    query: &TaskPageQuery,
    section_queries: Vec<(TaskStatus, TaskPageQuery)>,
    mut pages: AggregateTaskPages,
) -> Result<Value, orbit_common::OrbitError> {
    let rendered = project_rows(context, &mut pages.sections);
    let mut sections = Vec::with_capacity(section_queries.len());
    let mut total = 0_u64;
    let mut unavailable = Vec::new();
    let mut unavailable_ids = HashSet::new();
    for (((status, section_query), page), values) in section_queries
        .into_iter()
        .zip(pages.sections)
        .zip(rendered)
    {
        let mut section = render_task_page(context, &section_query, page, values)?;
        if let Value::Object(map) = &mut section {
            if let Some(Value::Array(sources)) = map.remove("unavailable") {
                for source in sources {
                    let id = source["workspace_id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    if unavailable_ids.insert(id) {
                        unavailable.push(source);
                    }
                }
            }
            map.insert("status".to_string(), json!(status.cli_name()));
        }
        total = total.saturating_add(section["total"].as_u64().unwrap_or(0));
        sections.push(section);
    }
    Ok(json!({
        "group": "status",
        "sections": sections,
        "total": total,
        "limit": query.limit(),
        "unavailable": unavailable,
    }))
}

fn render_task_page(
    context: &RenderContext<'_>,
    query: &TaskPageQuery,
    page: AggregateTaskPage,
    values: Vec<Value>,
) -> Result<Value, orbit_common::OrbitError> {
    let offset = query.offset();
    let next_offset = offset.saturating_add(page.candidate_count);
    let next_cursor = page
        .next_cursor
        .as_ref()
        .map(|anchor| {
            query.next_workspace_cursor(
                context.scope,
                &context.entries[anchor.workspace_index].id,
                anchor.created_at,
                anchor.task_id.clone(),
                next_offset,
            )
        })
        .transpose()
        .map_err(|error| {
            orbit_common::OrbitError::Execution(format!("encode task cursor: {error}"))
        })?;
    let total = page.total;
    let unavailable: Vec<Value> = page
        .unavailable
        .iter()
        .map(|item| {
            let entry = context.entries[item.workspace_index];
            json!({
                "workspace_id": entry.id,
                "workspace_name": entry.name,
                "error": item.error,
            })
        })
        .collect();
    Ok(json!({
        "items": values,
        "total": total,
        "limit": query.limit(),
        "truncated": total > values.len(),
        "offset": offset,
        "next_cursor": next_cursor,
        "unavailable": unavailable,
    }))
}

/// Keep workspace-wide enrichment batched within each section. The jobs
/// run across all sections together, so a workspace's enrichment cannot
/// consume another workspace or section's projection time.
fn project_rows(context: &RenderContext<'_>, pages: &mut [AggregateTaskPage]) -> Vec<Vec<Value>> {
    let mut batches = Vec::new();
    let mut projected = Vec::with_capacity(pages.len());
    for (section_index, page) in pages.iter_mut().enumerate() {
        let mut by_workspace: BTreeMap<usize, (Vec<usize>, Vec<_>)> = BTreeMap::new();
        let mut values = Vec::with_capacity(page.rows.len());
        for (position, aggregate_row) in std::mem::take(&mut page.rows).into_iter().enumerate() {
            let AggregateTaskRow {
                workspace_index,
                candidate,
                row,
            } = aggregate_row;
            let mut fallback = json!({
                "id": candidate.id,
                "created_at": candidate.created_at,
                "status": candidate.status.cli_name(),
                "projection": "summary",
                "degraded": true,
            });
            if let Some(row) = row {
                fallback["title"] = json!(row.task.title);
                fallback["status"] = json!(row.task.status.cli_name());
                let (positions, rows) = by_workspace.entry(workspace_index).or_default();
                positions.push(position);
                rows.push(row);
            }
            values.push((workspace_index, fallback));
        }
        projected.push(values);
        for (workspace_index, (positions, rows)) in by_workspace {
            if let Ok(source) = &context.opened[workspace_index] {
                batches.push((
                    section_index,
                    workspace_index,
                    positions,
                    source.clone(),
                    rows,
                ));
            }
        }
    }
    let (locations, batches): (Vec<_>, Vec<_>) = batches
        .into_iter()
        .map(|(section, workspace, positions, source, rows)| {
            ((section, workspace, positions), (source, rows))
        })
        .unzip();
    let state = context.state.clone();
    let handle = tokio::runtime::Handle::current();
    let deadline = Instant::now() + projection_budget(context.state);
    #[cfg(feature = "test-support")]
    let projection_delay = test_row_delay(context.state, "projection");
    let results = fan_out_until(batches, deadline, move |(source, rows)| {
        #[cfg(feature = "test-support")]
        std::thread::sleep(projection_delay);
        let riskiness = handle.block_on(cached_riskiness_model(&state, &source.runtime));
        task::exec(
            &source.core,
            task::Command::Read(task::Read::Rows(Box::new(task::RowsRead {
                rows,
                riskiness,
            }))),
        )
        .and_then(task::Outcome::into_rows)
    });
    for ((section, workspace, positions), result) in locations.into_iter().zip(results) {
        match result {
            Some(Ok(rows)) => {
                for (position, row) in positions.into_iter().zip(rows) {
                    projected[section][position].1 = row;
                }
            }
            Some(Err(error)) => tracing::warn!(
                workspace = %context.entries[workspace].id,
                %error,
                "fleet task row details unavailable"
            ),
            None => tracing::debug!(
                workspace = %context.entries[workspace].id,
                "fleet task row projection missed its deadline"
            ),
        }
    }
    projected
        .into_iter()
        .map(|section| {
            section
                .into_iter()
                .map(|(workspace_index, mut value)| {
                    let entry = context.entries[workspace_index];
                    value["workspace_id"] = json!(entry.id);
                    value["workspace_name"] = json!(entry.name);
                    value["workspace_root"] =
                        json!(abbreviate_home(&entry.repo_root, context.home.as_deref()));
                    value
                })
                .collect()
        })
        .collect()
}

fn projection_budget(state: &DashboardState) -> Duration {
    #[cfg(feature = "test-support")]
    if state
        .env()
        .var("ORBIT_HTTP_TEST_EXPIRE_PROJECTION")
        .is_some_and(|path| std::path::Path::new(&path).exists())
    {
        return Duration::ZERO;
    }
    // Hold both hydration and projection deadlines open for full-row readers.
    // The expiry seam above wins when both are set.
    #[cfg(feature = "test-support")]
    if state
        .env()
        .var("ORBIT_HTTP_TEST_HOLD_PROJECTION")
        .is_some_and(|value| value == "1")
    {
        return Duration::from_secs(3600);
    }
    let _ = state;
    ROW_PROJECTION_BUDGET
}

fn test_row_delay(state: &DashboardState, stage: &str) -> Duration {
    #[cfg(feature = "test-support")]
    let selected = state
        .env()
        .var("ORBIT_HTTP_TEST_DELAY_ROW_STAGE")
        .and_then(|path| std::fs::read_to_string(path).ok());
    #[cfg(feature = "test-support")]
    if selected.as_deref() == Some(stage) {
        return Duration::from_millis(550);
    }
    let _ = (state, stage);
    Duration::ZERO
}
