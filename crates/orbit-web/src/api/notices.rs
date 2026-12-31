//! Fleet notices for the dashboard: the banner read, the Notices dock tab and
//! the operator post/close forms.
//!
//! Reads go through the notice app's effective-state read, the one
//! `orbit.notice.list` answers from; writes go through the same core post/close
//! the tool uses, with the poster resolved as the operator when this server
//! holds an operator session. Notice title and body are plain text on the
//! wire; the dashboard renders them as text nodes.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use chrono::{DateTime, Duration, Utc};
use orbit_core::Core;
use orbit_core::app::notice::{
    self, Command, NoticeCaller, NoticeListFilter, NoticePostRawFields, NoticeStatusFilter, Outcome,
};
use orbit_types::record::{EffectiveStatus, Notice, NoticeKind};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path as StdPath, PathBuf};
use std::sync::Arc;

use super::{bad_request, blocking};
use crate::api::workspaces::entry_is_owned;
use crate::state::{DashboardState, Pinned};

/// `?workspace=<id|all>` selects the shown workspaces.
#[derive(Debug, Default, Deserialize)]
pub(super) struct NoticesQuery {
    #[serde(default)]
    pub(super) workspace: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct NoticePostBody {
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    dedupe_key: Option<String>,
    #[serde(default)]
    linked_task: Option<String>,
    #[serde(default)]
    close_on_linked_done: Option<bool>,
    #[serde(default)]
    hosts: Vec<String>,
    #[serde(default)]
    expires_in_hours: Option<u64>,
    #[serde(default)]
    expires_at: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct NoticeCloseBody {
    #[serde(default)]
    reason: Option<String>,
}

/// Pinned lookup from a notice's stored `linked_task.workspace_id` (a store
/// partition ID, or an already-logical workspace ID) to the dashboard's active,
/// owned workspace selector (`WsEntry.id`).
struct NoticeWorkspaceIds {
    by_partition: HashMap<String, String>,
    active_ids: HashSet<String>,
}

impl NoticeWorkspaceIds {
    fn from_pinned(pinned: &Pinned, global_root: &StdPath) -> Self {
        let mut by_partition = HashMap::new();
        let mut ambiguous_partitions: HashSet<String> = HashSet::new();
        let mut active_ids = HashSet::new();
        // Canonicalizing the global root once keeps the per-entry explicit
        // root check lexical for the common case.
        let canonical_global_root = global_root.canonicalize().ok();
        for entry in pinned.entries() {
            if !entry.active || !entry_is_owned(entry) {
                continue;
            }
            active_ids.insert(entry.id.clone());
            if let Some(binding) = entry.binding.as_ref() {
                // An entry on an explicit shared root carries the root's
                // single compatibility partition id (its first workspace's
                // id), not a partition of its own: tasks there are stored
                // under the logical id, which `active_ids` already matches
                // exactly. Never key that shared id to this entry, or a
                // sibling's notice resolves here (and still does after the
                // owning workspace is removed).
                if orbit_dir_is_global_root(
                    global_root,
                    canonical_global_root.as_deref(),
                    &entry.orbit_dir,
                ) {
                    continue;
                }
                let partition_id = &binding.task_partition_id;
                if ambiguous_partitions.contains(partition_id) {
                    continue;
                }
                match by_partition.get(partition_id) {
                    Some(existing) if *existing != entry.id => {
                        // Two entries claim one partition: the stored id
                        // names neither unambiguously, so drop the mapping
                        // and let the exact-id match (or omission) decide.
                        by_partition.remove(partition_id);
                        ambiguous_partitions.insert(partition_id.clone());
                    }
                    Some(_) => {}
                    None => {
                        by_partition.insert(partition_id.clone(), entry.id.clone());
                    }
                }
            }
        }
        Self {
            by_partition,
            active_ids,
        }
    }

    fn resolve(&self, raw: &str) -> Option<&str> {
        // An exact active workspace id wins over any partition mapping: a
        // stored id that already is a dashboard selector names that
        // workspace itself.
        self.active_ids
            .get(raw)
            .map(String::as_str)
            .or_else(|| self.by_partition.get(raw).map(String::as_str))
    }
}

struct ResolvedNoticeWorkspaces {
    cores: Vec<Arc<Core>>,
    degraded: Vec<String>,
    workspaces: NoticeWorkspaceIds,
}

/// Whether `orbit_dir` is the explicit global root itself, lexically or
/// after canonicalization — the shared explicit-root layout the runtime
/// detects the same way (`is_explicit_data_dir` in orbit-runtime).
fn orbit_dir_is_global_root(
    global_root: &StdPath,
    canonical_global_root: Option<&StdPath>,
    orbit_dir: &StdPath,
) -> bool {
    if global_root == orbit_dir {
        return true;
    }
    let canonical_orbit_dir: Option<PathBuf> = orbit_dir.canonicalize().ok();
    match (canonical_global_root, canonical_orbit_dir) {
        (Some(global), Some(orbit)) => global == orbit.as_path(),
        _ => false,
    }
}

fn ended_at(notice: &Notice) -> Option<DateTime<Utc>> {
    match notice.status {
        EffectiveStatus::Closed => notice.closed.as_ref().map(|closed| closed.at),
        EffectiveStatus::Expired => Some(notice.expires_at),
        EffectiveStatus::Open => None,
    }
}

fn ended_label(notice: &Notice) -> Option<String> {
    match notice.status {
        EffectiveStatus::Open => None,
        EffectiveStatus::Expired => Some(format!("expired at {}", notice.expires_at.to_rfc3339())),
        EffectiveStatus::Closed => {
            let closed = notice.closed.as_ref()?;
            match closed.cause {
                orbit_types::record::NoticeCloseCause::LinkedTaskDone => {
                    Some("linked task done".to_string())
                }
                orbit_types::record::NoticeCloseCause::LinkedPullRequestTaskFinished => {
                    Some("pull request task finished".to_string())
                }
                orbit_types::record::NoticeCloseCause::ResidentMandateEnded => {
                    Some("resident mandate ended".to_string())
                }
                orbit_types::record::NoticeCloseCause::ResidentWarningResolved => {
                    Some("resident warning resolved".to_string())
                }
                orbit_types::record::NoticeCloseCause::Manual => {
                    let mut by = closed.by.class.as_str().to_string();
                    if let Some(crew) = &closed.by.crew {
                        by = format!("{by} {crew}");
                    }
                    if let Some(task) = &closed.by.task_id {
                        by = format!("{by} {task}");
                    }
                    let mut label = format!("closed by {by}");
                    if let Some(reason) = &closed.reason {
                        label = format!("{label}: {reason}");
                    }
                    Some(label)
                }
            }
        }
    }
}

fn notice_json(notice: &Notice, workspaces: &NoticeWorkspaceIds) -> Value {
    let mut value = serde_json::to_value(notice)
        .unwrap_or_else(|_| json!({"id": notice.id, "title": notice.title}));
    if let Some(object) = value.as_object_mut() {
        if let Some(linked) = object.get_mut("linked_task").and_then(Value::as_object_mut) {
            match linked
                .get("workspace_id")
                .and_then(Value::as_str)
                .and_then(|raw| workspaces.resolve(raw))
                .map(str::to_string)
            {
                Some(workspace_id) => {
                    linked.insert("workspace_id".into(), json!(workspace_id));
                }
                None => {
                    linked.remove("workspace_id");
                }
            }
        }
        object.insert("ended_label".into(), json!(ended_label(notice)));
        object.insert("ended_at".into(), json!(ended_at(notice)));
    }
    value
}

fn notice_cores(
    state: &DashboardState,
    workspace: Option<&str>,
) -> Result<ResolvedNoticeWorkspaces, Box<Response>> {
    let pinned = state.pin();
    let workspaces = NoticeWorkspaceIds::from_pinned(&pinned, state.global_root());
    match workspace {
        Some("all") => {
            let mut cores = Vec::new();
            let mut degraded = Vec::new();
            // The cache is only an optimization: cold and config-invalidated
            // homes still belong to this aggregate's pinned workspace set.
            for entry in pinned.entries() {
                if !entry.active {
                    degraded.push(format!("workspace '{}' is unavailable", entry.id));
                    continue;
                }
                match pinned.core_for(&entry.id) {
                    Ok(core) => cores.push(core),
                    Err(_) => {
                        tracing::warn!(workspace = %entry.id, "notice list could not open workspace");
                        degraded.push(format!("failed to open workspace '{}'", entry.id));
                    }
                }
            }
            Ok(ResolvedNoticeWorkspaces {
                cores,
                degraded,
                workspaces,
            })
        }
        other => {
            let id = match other.filter(|value| !value.is_empty()) {
                Some(id) => id.to_string(),
                None => pinned
                    .default_workspace()
                    .map(str::to_string)
                    .ok_or_else(|| {
                        Box::new(bad_request(
                            "no workspace selected and no default is configured; pass ?workspace=<id>"
                                .to_string(),
                        ))
                    })?,
            };
            let core = pinned
                .core_for(&id)
                .map_err(|error| Box::new(error.into_response()))?;
            Ok(ResolvedNoticeWorkspaces {
                cores: vec![core],
                degraded: Vec::new(),
                workspaces,
            })
        }
    }
}

fn notice_core(
    state: &DashboardState,
    workspace: Option<&str>,
) -> Result<(Arc<Core>, NoticeWorkspaceIds), Box<Response>> {
    if workspace == Some("all") {
        return Err(Box::new(bad_request(
            "select one workspace to write a notice".to_string(),
        )));
    }
    let mut resolved = notice_cores(state, workspace)?;
    let core = resolved
        .cores
        .pop()
        .ok_or_else(|| Box::new(bad_request("no workspace selected".to_string())))?;
    Ok((core, resolved.workspaces))
}

fn operator_caller(state: &DashboardState) -> Result<NoticeCaller, Box<Response>> {
    if !state.operator_session() {
        return Err(Box::new(
            (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "error": "an operator session is required to write notices",
                    "code": "authorization_denied",
                })),
            )
                .into_response(),
        ));
    }
    let mut session = ToolSessionContext::default();
    session.effective_capabilities.insert(McpCapability::Agent);
    session
        .effective_capabilities
        .insert(McpCapability::Operator);
    Ok(NoticeCaller {
        session,
        scope_task_id: None,
        activity: None,
        scope_run_id: None,
        orchestrator: None,
        model: None,
    })
}

/// The notice app's answer to a dashboard command, which is always the record
/// that command asked for.
fn mismatched(command: &str) -> orbit_common::OrbitError {
    orbit_common::OrbitError::Execution(format!(
        "the notice {command} answered with another record"
    ))
}

/// `GET /api/notices` — open notices plus the last 24h of closed/expired.
pub(super) async fn list_notices(
    State(state): State<DashboardState>,
    Query(query): Query<NoticesQuery>,
) -> Response {
    let can_write = state.operator_session();
    // Registry refresh and cold/config-invalidated runtime construction do
    // filesystem and store I/O, so keep resolution on the blocking pool.
    let resolved = blocking("resolve notice workspaces", move || {
        Ok(notice_cores(&state, query.workspace.as_deref()))
    })
    .await
    .and_then(|resolved| resolved);
    let ResolvedNoticeWorkspaces {
        cores,
        mut degraded,
        workspaces,
    } = match resolved {
        Ok(resolved) => resolved,
        Err(response) => return *response,
    };
    // The recent window is computed before the blocking read; core applies
    // it as `ended_since` and this handler re-applies it below with its own
    // `now`, so the final selection is unchanged.
    let recent_cutoff = Utc::now() - Duration::hours(24);
    match blocking("list notices", move || {
        let mut by_id: BTreeMap<String, Notice> = BTreeMap::new();
        for core in &cores {
            // Read open plus recently ended effective states before
            // choosing what to show: the core listing sorts by kind and
            // truncates at `limit`, so a bounded `All` read lets retained
            // closed/expired rows consume the cap and silently hide an open
            // notice of a later kind. `limit: None` with `ended_since`
            // returns every open notice and every notice that ended in
            // the window; the open/recent selection below is the only
            // other bounding this endpoint applies.
            let filter = NoticeListFilter {
                status: NoticeStatusFilter::All,
                limit: None,
                ended_since: Some(recent_cutoff),
                ..Default::default()
            };
            let listing = match notice::exec(core, Command::List(filter))? {
                Outcome::Listed(listing) => listing,
                Outcome::Value(_) | Outcome::Posted(_) | Outcome::Closed(_) => {
                    return Err(mismatched("list"));
                }
            };
            degraded.extend(listing.degraded);
            for notice in listing.notices {
                by_id.entry(notice.id.clone()).or_insert(notice);
            }
        }
        Ok::<_, orbit_common::OrbitError>((by_id.into_values().collect::<Vec<_>>(), degraded))
    })
    .await
    {
        Ok((notices, degraded)) => {
            let now = Utc::now();
            let cutoff = now - Duration::hours(24);
            // A resident's status line is read on its row in the Residents
            // panel. Here it would only push the notices that ask something
            // down, and a lapsed one would fill "Recently closed" each cycle.
            let notices: Vec<Notice> = notices
                .into_iter()
                .filter(|notice| !notice.is_resident_status_line())
                .collect();
            let mut open: Vec<&Notice> = notices
                .iter()
                .filter(|notice| notice.status == EffectiveStatus::Open)
                .collect();
            open.sort_by(|a, b| a.cmp_list_order(b));
            let mut recent: Vec<&Notice> = notices
                .iter()
                .filter(|notice| {
                    notice.status != EffectiveStatus::Open
                        && ended_at(notice).is_some_and(|at| at >= cutoff)
                })
                .collect();
            recent.sort_by_key(|notice| std::cmp::Reverse(ended_at(notice)));
            let banner: Vec<Value> = open
                .iter()
                .filter(|notice| {
                    matches!(
                        notice.kind,
                        NoticeKind::Warn | NoticeKind::Incident | NoticeKind::Maintenance
                    )
                })
                .map(|notice| notice_json(notice, &workspaces))
                .collect();
            let open_json: Vec<Value> = open
                .iter()
                .map(|notice| notice_json(notice, &workspaces))
                .collect();
            let recent_json: Vec<Value> = recent
                .iter()
                .map(|notice| notice_json(notice, &workspaces))
                .collect();
            Json(json!({
                "open": open_json,
                "recent": recent_json,
                "banner": banner,
                "can_write": can_write,
                "degraded": degraded,
            }))
            .into_response()
        }
        Err(response) => *response,
    }
}

/// `POST /api/notices` — operator post, through the core notice post.
pub(super) async fn post_notice(
    State(state): State<DashboardState>,
    Query(query): Query<NoticesQuery>,
    Json(body): Json<NoticePostBody>,
) -> Response {
    let caller = match operator_caller(&state) {
        Ok(caller) => caller,
        Err(response) => return *response,
    };
    let (core, workspaces) = match blocking("resolve notice workspace", move || {
        Ok::<_, orbit_common::OrbitError>(notice_core(&state, query.workspace.as_deref()))
    })
    .await
    {
        Ok(Ok(resolved)) => resolved,
        Ok(Err(response)) | Err(response) => return *response,
    };
    match blocking("post notice", move || {
        let fields = NoticePostRawFields {
            kind: body.kind,
            title: body.title.unwrap_or_default(),
            body: body.body,
            scope: body.scope,
            dedupe_key: body.dedupe_key,
            linked_task: body.linked_task,
            close_on_linked_done: body.close_on_linked_done,
            evidence: Vec::new(),
            hosts: body.hosts,
            expires_in_hours: body.expires_in_hours,
            expires_at: body.expires_at,
            blank_means_absent: true,
        };
        match notice::exec(&core, Command::Post { caller, fields })? {
            Outcome::Posted(result) => Ok(result),
            Outcome::Value(_) | Outcome::Listed(_) | Outcome::Closed(_) => Err(mismatched("post")),
        }
    })
    .await
    {
        Ok(result) => Json(json!({
            "notice": notice_json(&result.notice, &workspaces),
            "outcome": result.outcome,
            "narrowed": result.narrowed,
        }))
        .into_response(),
        Err(response) => *response,
    }
}

/// `POST /api/notices/{id}/close` — operator close, through the core close.
pub(super) async fn close_notice(
    State(state): State<DashboardState>,
    Query(query): Query<NoticesQuery>,
    Path(id): Path<String>,
    Json(body): Json<NoticeCloseBody>,
) -> Response {
    let caller = match operator_caller(&state) {
        Ok(caller) => caller,
        Err(response) => return *response,
    };
    let (core, workspaces) = match blocking("resolve notice workspace", move || {
        Ok::<_, orbit_common::OrbitError>(notice_core(&state, query.workspace.as_deref()))
    })
    .await
    {
        Ok(Ok(resolved)) => resolved,
        Ok(Err(response)) | Err(response) => return *response,
    };
    let reason = body.reason.unwrap_or_default();
    match blocking("close notice", move || {
        match notice::exec(&core, Command::Close { caller, id, reason })? {
            Outcome::Closed(result) => Ok(result),
            Outcome::Value(_) | Outcome::Listed(_) | Outcome::Posted(_) => Err(mismatched("close")),
        }
    })
    .await
    {
        Ok(result) => Json(json!({
            "notice": notice_json(&result.notice, &workspaces),
            "already_inactive": result.already_inactive,
        }))
        .into_response(),
        Err(response) => *response,
    }
}
