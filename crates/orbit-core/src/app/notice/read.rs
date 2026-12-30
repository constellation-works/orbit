//! Notice listing, history and linked-task projection.

use chrono::{DateTime, Duration, Utc};
use orbit_common::governance::notice::NOTICE_LIST_MAX_LIMIT;
use orbit_common::{NoticeRefusalCode, OrbitError};
use orbit_store::contract::{NoticeRow, NoticeScopeFilter};
use orbit_types::record::{EffectiveStatus, Notice, NoticeKind};
use orbit_types::task::{ExternalRef, GITHUB_PR_EXTERNAL_REF_SYSTEM, TaskStatus};
use std::collections::{BTreeMap, BTreeSet};

use super::{
    LinkedDone, NoticeHistoryEntry, NoticeListFilter, NoticeListing, NoticeView, linked_done_at,
    parse_notice_row, refuse,
};
use crate::app::task;
use crate::runtime::Base;
use crate::runtime::Stored;

/// A pull request a `pull_request` evidence value names.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PullRequestRef {
    /// The `owner/repo` it names. Another host keeps its hostname.
    pub(crate) repository: Option<String>,
    pub(crate) number: u64,
}

pub(super) struct LinkedNoticeTask {
    pub(super) status: TaskStatus,
    updated_at: DateTime<Utc>,
    pub(super) pull_request: Option<ExternalRef>,
}

/// One listing's linked-task resolutions, by task id: each distinct id is
/// read through its registered owner at most once, however many notices
/// link to it and whether auto-close or linked status asks first. `None`
/// keeps the unknown case (no workspace on this host holds the task).
#[derive(Default)]
pub(super) struct LinkedTaskCache {
    resolved: BTreeMap<String, Option<LinkedNoticeTask>>,
}

impl LinkedTaskCache {
    pub(super) fn resolve(&mut self, runtime: &Stored, id: &str) -> Option<&LinkedNoticeTask> {
        self.resolved
            .entry(id.to_string())
            .or_insert_with(|| {
                notice_linked_task(runtime, id).map(|task| LinkedNoticeTask {
                    status: task.status,
                    updated_at: task.updated_at,
                    pull_request: task
                        .external_refs
                        .into_iter()
                        .rfind(|reference| reference.system == GITHUB_PR_EXTERNAL_REF_SYSTEM),
                })
            })
            .as_ref()
    }
}

/// The registered name of this workspace, or its checkout label when the
/// registry cannot be read.
pub(super) fn notice_workspace_name(rt: &Base, workspace_id: &str) -> String {
    let path = orbit_registry::workspace_registry::registry_path_for(&rt.global_root());
    orbit_registry::workspace_registry::load_registry_from_read_only(&path)
        .ok()
        .and_then(|load| {
            orbit_registry::workspace_registry::find_workspace_by_id(&load.registry, workspace_id)
                .map(|workspace| workspace.name.clone())
        })
        .unwrap_or_else(|| rt.workspace_label())
}

/// The linked tasks of `rows` that are done, with when they last
/// changed, resolved through this owner's registered workspaces: a link
/// may name a task in another workspace the same host owns, never one
/// on another host.
pub(super) fn linked_done_tasks(rt: &Stored, rows: &[NoticeRow]) -> LinkedDone {
    let mut cache = LinkedTaskCache::default();
    linked_done_tasks_cached(rt, rows.iter(), &mut cache)
}

pub(super) fn linked_done_tasks_cached<'a>(
    rt: &Stored,
    rows: impl IntoIterator<Item = &'a NoticeRow>,
    cache: &mut LinkedTaskCache,
) -> LinkedDone {
    rows.into_iter()
        .filter(|row| row.closed_at.is_none() && row.close_on_linked_done)
        .filter_map(|row| row.linked_task_id.as_deref())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter_map(|id| {
            let task = cache.resolve(rt, id)?;
            (task.status == TaskStatus::Done).then(|| (id.to_string(), task.updated_at))
        })
        .collect()
}

/// A notice's linked task as this owner holds it, in whichever of its
/// workspaces owns the task. `None` when no workspace on this host
/// holds it (deleted, or held by another host): the notice then stays
/// open and reports the link's status as unknown.
pub(crate) fn notice_linked_task(rt: &Stored, id: &str) -> Option<orbit_types::task::Task> {
    use orbit_store::RegisteredTaskResolution;
    match task::resolve_dependency_task(rt, id) {
        Ok(RegisteredTaskResolution::Resolved(task)) => Some(*task),
        Ok(_) => None,
        Err(error) => {
            tracing::warn!(task = id, %error, "failed to resolve a notice's linked task");
            None
        }
    }
}

/// The notices of this workspace (and global ones) matching `filter`,
/// in listing order.
pub(crate) fn list_notices(
    rt: &Stored,
    filter: &NoticeListFilter,
) -> Result<NoticeListing, OrbitError> {
    let workspace_id = rt.base().workspace_id()?;
    let store = rt.sqlite_store()?;
    let scope = if filter.all_workspaces {
        NoticeScopeFilter::AllWorkspaces
    } else if filter.include_global {
        NoticeScopeFilter::WorkspaceAndGlobal(&workspace_id)
    } else {
        NoticeScopeFilter::Workspace(&workspace_id)
    };
    let mut degraded = Vec::new();
    let rows = if filter.isolate_unreadable {
        let scan = store.read()?.notice().list_isolating(scope)?;
        degraded.extend(
            scan.unreadable
                .into_iter()
                .map(|row| format!("notice {} is unreadable: {}", row.id, row.reason)),
        );
        scan.rows
    } else {
        store.read()?.notice().list(scope)?
    };
    let now = Utc::now();
    let retention_cutoff = now - Duration::days(i64::from(super::limit::RETENTION_DAYS));
    // Decide from stored columns what can be decided there, before
    // parsing a row or resolving its linked task: scope, kind, link and
    // author are columns, and a stored-closed or plainly expired row
    // already knows its effective state and when it ended. Only an
    // unclosed `close_on_linked_done` row needs a linked resolution to
    // know its state, so only those rows reach the resolver below.
    let candidates: Vec<&NoticeRow> = rows
        .iter()
        .filter(|row| {
            if filter
                .scope
                .is_some_and(|scope| scope.as_str() != row.scope)
                || (!filter.kinds.is_empty()
                    && !filter.kinds.iter().any(|kind| kind.as_str() == row.kind))
                || filter.linked_task.as_deref().is_some_and(|task| {
                    row.linked_task_id
                        .as_deref()
                        .is_none_or(|linked| !linked.eq_ignore_ascii_case(task))
                })
                || filter.author_class.is_some_and(|class| {
                    orbit_types::record::AuthorClass::parse(&row.author_class) != Some(class)
                })
                || (filter.host.is_some() && row.kind != NoticeKind::Maintenance.as_str())
            {
                return false;
            }
            if let Some(closed_at) = row.closed_at {
                return closed_at >= retention_cutoff
                    && filter.status.admits(EffectiveStatus::Closed)
                    && filter.ended_since.is_none_or(|since| closed_at >= since);
            }
            if !row.close_on_linked_done || row.linked_task_id.is_none() {
                let status = if now >= row.expires_at {
                    EffectiveStatus::Expired
                } else {
                    EffectiveStatus::Open
                };
                if status == EffectiveStatus::Expired
                    && (row.expires_at < retention_cutoff
                        || filter
                            .ended_since
                            .is_some_and(|since| row.expires_at < since))
                {
                    return false;
                }
                return filter.status.admits(status);
            }
            true
        })
        .collect();
    let mut linked_cache = LinkedTaskCache::default();
    let done = linked_done_tasks_cached(rt, candidates.iter().copied(), &mut linked_cache);
    let mut notices = Vec::new();
    for row in &candidates {
        // A linked task can close even an expired notice. Once its
        // status is known, discard old effective endings before parsing.
        let linked_at = row
            .close_on_linked_done
            .then(|| linked_done_at(row, &done))
            .flatten();
        let ended_at = row
            .closed_at
            .or(linked_at)
            .or_else(|| (now >= row.expires_at).then_some(row.expires_at));
        if ended_at.is_some_and(|at| {
            at < retention_cutoff || filter.ended_since.is_some_and(|since| at < since)
        }) {
            continue;
        }
        let mut notice = match parse_notice_row(row) {
            Ok(notice) => notice,
            Err(error) if filter.isolate_unreadable => {
                degraded.push(error.to_string());
                continue;
            }
            Err(error) => return Err(error),
        };
        notice.resolve_effective_status(now, linked_at);
        let inactive_since = match notice.status {
            EffectiveStatus::Open => None,
            EffectiveStatus::Closed => notice.closed.as_ref().map(|closed| closed.at),
            EffectiveStatus::Expired => Some(notice.expires_at),
        };
        if inactive_since.is_some_and(|at| at < retention_cutoff)
            || !filter.status.admits(notice.status)
            || filter.scope.is_some_and(|scope| scope != notice.scope)
            || (!filter.kinds.is_empty() && !filter.kinds.contains(&notice.kind))
            || filter.linked_task.as_deref().is_some_and(|task| {
                notice
                    .linked_task
                    .as_ref()
                    .is_none_or(|linked| !linked.id.eq_ignore_ascii_case(task))
            })
            || filter
                .author_class
                .is_some_and(|class| class != notice.author.class)
            || filter.host.as_deref().is_some_and(|host| {
                notice.kind != NoticeKind::Maintenance
                    || !notice.hosts.iter().any(|named| named == host)
            })
            || (notice.status != EffectiveStatus::Open
                && filter
                    .ended_since
                    .is_some_and(|since| inactive_since.is_none_or(|at| at < since)))
        {
            continue;
        }
        notices.push(notice);
    }
    notices.sort_by(Notice::cmp_list_order);
    let total = degraded.is_empty().then_some(notices.len());
    let mut truncated = false;
    if let Some(limit) = filter.limit {
        let limit = limit.clamp(1, NOTICE_LIST_MAX_LIMIT);
        truncated = notices.len() > limit;
        notices.truncate(limit);
    }
    // Linked status is display data: resolve it only for rows that
    // survive every filter and the limit, once per distinct task.
    for notice in &mut notices {
        fill_linked_status(rt, notice, &mut linked_cache);
    }
    Ok(NoticeListing {
        notices,
        degraded,
        total,
        truncated,
    })
}

/// One notice in any effective state; the history is included for the
/// operator capability.
pub(super) fn show_notice(
    rt: &Stored,
    id: &str,
    with_history: bool,
) -> Result<NoticeView, OrbitError> {
    let store = rt.sqlite_store()?;
    let workspace_id = rt.base().workspace_id()?;
    let (row, events) = {
        let snapshot = store.read()?;
        let notices = snapshot.notice();
        let not_found = || {
            refuse(
                NoticeRefusalCode::NotFound,
                format!(
                    "no such notice '{id}'{}",
                    orbit_common::not_found_guidance::NOTICE_LIST_ALL
                ),
            )
        };
        let row = notices.get(id)?.ok_or_else(not_found)?;
        if row.workspace_id != workspace_id && row.scope != "global" {
            return Err(not_found());
        }
        let events = if with_history {
            Some(notices.events(&row.id)?)
        } else {
            None
        };
        (row, events)
    };
    let now = Utc::now();
    let mut notice = parse_notice_row(&row)?;
    let mut linked_cache = LinkedTaskCache::default();
    let done = linked_done_tasks_cached(rt, std::iter::once(&row), &mut linked_cache);
    notice.resolve_effective_status(now, linked_done_at(&row, &done));
    fill_linked_status(rt, &mut notice, &mut linked_cache);
    let history = events.map(|events| {
        events
            .into_iter()
            .map(|event| NoticeHistoryEntry {
                at: event.at,
                action: event.action,
                poster_class: event.poster_class,
                poster_crew: event.poster_crew,
                poster_task_id: event.poster_task_id,
                detail: serde_json::from_str(&event.detail_json).unwrap_or(serde_json::Value::Null),
            })
            .collect()
    });
    Ok(NoticeView { notice, history })
}

/// The status line of the resident mandate on `mandate_task_id`: the
/// newest notice under its status key in this workspace, in whatever
/// state it is in. An expired one is the mandate's last word before it
/// went silent.
pub(crate) fn resident_status_line(
    rt: &Stored,
    mandate_task_id: &str,
) -> Result<Option<Notice>, OrbitError> {
    let key = orbit_types::record::resident_status_notice_key(mandate_task_id);
    let workspace_id = rt.base().workspace_id()?;
    let store = rt.sqlite_store()?;
    let now = Utc::now();
    let mut newest: Option<Notice> = None;
    for row in store
        .read()?
        .notice()
        .list(NoticeScopeFilter::Workspace(&workspace_id))?
        .iter()
        .filter(|row| row.dedupe_key == key)
    {
        let mut notice = parse_notice_row(row)?;
        notice.resolve_effective_status(now, None);
        if newest
            .as_ref()
            .is_none_or(|kept| notice.updated_at > kept.updated_at)
        {
            newest = Some(notice);
        }
    }
    Ok(newest)
}

/// Status lines for many mandates in one notice scan.
pub(crate) fn resident_status_lines(
    rt: &Stored,
    mandate_task_ids: &[String],
) -> Result<std::collections::BTreeMap<String, Notice>, OrbitError> {
    let workspace_id = rt.base().workspace_id()?;
    let store = rt.sqlite_store()?;
    let now = Utc::now();
    let keys: std::collections::BTreeMap<String, String> = mandate_task_ids
        .iter()
        .map(|id| {
            (
                orbit_types::record::resident_status_notice_key(id),
                id.clone(),
            )
        })
        .collect();
    let mut newest: std::collections::BTreeMap<String, Notice> = Default::default();
    for row in store
        .read()?
        .notice()
        .list(NoticeScopeFilter::Workspace(&workspace_id))?
        .iter()
        .filter(|row| keys.contains_key(&row.dedupe_key))
    {
        let mut notice = match parse_notice_row(row) {
            Ok(notice) => notice,
            Err(error) => {
                tracing::warn!(
                    %error,
                    notice = %row.id,
                    "resident card skipped an unreadable status line"
                );
                continue;
            }
        };
        notice.resolve_effective_status(now, None);
        let Some(task_id) = keys.get(&row.dedupe_key) else {
            continue;
        };
        let replace = newest
            .get(task_id)
            .is_none_or(|kept| notice.updated_at > kept.updated_at);
        if replace {
            newest.insert(task_id.clone(), notice);
        }
    }
    Ok(newest)
}

fn fill_linked_status(rt: &Stored, notice: &mut Notice, cache: &mut LinkedTaskCache) {
    if let Some(linked) = notice.linked_task.as_mut() {
        linked.status = Some(
            cache
                .resolve(rt, &linked.id)
                .map(|task| task.status.to_string())
                .unwrap_or_else(|| "unknown".to_string()),
        );
    }
}

/// A `pull_request` evidence value: `412`, `#412`, `owner/repo#412`, or a
/// `.../pull/412` URL with an optional sub-page (`/checks`, `/files`), query or
/// fragment.
pub(crate) fn parse_notice_pull_request(value: &str) -> Option<PullRequestRef> {
    let value = value.trim();
    let url_path = value.split(['?', '#']).next().unwrap_or(value);
    let (qualifier, number) = match url_path.rsplit_once("/pull/") {
        Some((qualifier, rest)) => (qualifier, rest.split('/').next().unwrap_or_default()),
        None => value.rsplit_once('#').unwrap_or(("", value)),
    };
    Some(PullRequestRef {
        repository: named_repository(qualifier),
        number: number.parse().ok()?,
    })
}

/// The repository a qualifier names, lowercase: `owner/repo`, optionally
/// behind `github.com/` or a URL scheme. A qualifier that is not empty always
/// names a repository, so one that cannot be read is never the local one.
fn named_repository(qualifier: &str) -> Option<String> {
    let qualifier = qualifier.trim();
    if qualifier.is_empty() {
        return None;
    }
    let qualifier = qualifier.trim_end_matches('/').to_ascii_lowercase();
    let host_path = qualifier
        .strip_prefix("https://")
        .or_else(|| qualifier.strip_prefix("http://"))
        .unwrap_or(&qualifier);
    let host_path = host_path.strip_prefix("www.").unwrap_or(host_path);
    Some(
        host_path
            .strip_prefix("github.com/")
            .unwrap_or(host_path)
            .to_string(),
    )
}
