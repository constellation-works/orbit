use orbit_types::record::{NoticeClosedTask, NoticeEvidence, NoticeKind, NoticeScope};
use orbit_types::task::{ExternalRef, TaskStatus};
use std::cell::OnceCell;

#[cfg(feature = "test-support")]
use super::test_support;
use super::{
    AuthorClass, DateTime, EffectiveStatus, LinkedDone, Notice, NoticeAudit, NoticeAuthor,
    NoticeCaller, NoticeCloseCause, NoticeCloseResult, NoticeClosed, NoticeEventRow,
    NoticeRefusalCode, NoticeRow, NoticeScopeFilter, NoticeSelector, OrbitError, Run, Store,
    Stored, TaskNoticePort, Utc, notice_row, parse_notice_row, refuse, resident,
};
use crate::app::notice::authority::resolve_notice_poster;
use crate::app::notice::read::{LinkedTaskCache, linked_done_tasks, linked_done_tasks_cached};
use crate::app::notice::{PullRequestRef, parse_notice_pull_request};
use crate::app::task;

/// The longest close reason.
const MAX_CLOSE_REASON_CHARS: usize = 240;

enum CloseGuard<'a> {
    Revision,
    LinkedDone,
    LinkedPullRequest(&'a [NoticeEvidence]),
}

#[derive(Clone, Copy)]
pub(super) enum SystemNoticeCloseCause {
    LinkedTaskDone,
    LinkedPullRequestTaskFinished(TaskStatus),
    ResidentMandateEnded,
    ResidentWarningResolved,
}

impl SystemNoticeCloseCause {
    fn as_str(self) -> &'static str {
        match self {
            Self::LinkedTaskDone => "linked_task_done",
            Self::LinkedPullRequestTaskFinished(_) => "linked_pull_request_task_finished",
            Self::ResidentMandateEnded => "resident_mandate_ended",
            Self::ResidentWarningResolved => "resident_warning_resolved",
        }
    }

    fn record_cause(self) -> NoticeCloseCause {
        match self {
            Self::LinkedTaskDone => NoticeCloseCause::LinkedTaskDone,
            Self::LinkedPullRequestTaskFinished(_) => {
                NoticeCloseCause::LinkedPullRequestTaskFinished
            }
            Self::ResidentMandateEnded => NoticeCloseCause::ResidentMandateEnded,
            Self::ResidentWarningResolved => NoticeCloseCause::ResidentWarningResolved,
        }
    }
}

/// Adapter binding [`TaskNoticePort`] to the notice app's closure materializer.
pub(crate) struct TaskPort<'a>(pub(crate) &'a Stored);

impl TaskPort<'_> {
    /// Persist a system-authored closure, its event and success audit through
    /// the revision-checked transaction shared by all system close causes.
    pub(super) fn materialize_system_notice_close(
        &self,
        store: &Store,
        row: &NoticeRow,
        mut notice: Notice,
        at: DateTime<Utc>,
        cause: SystemNoticeCloseCause,
        task_id: &str,
    ) -> Result<(), OrbitError> {
        let cause_name = cause.as_str();
        let mut detail = serde_json::json!({ "task": task_id });
        let task = match cause {
            SystemNoticeCloseCause::LinkedPullRequestTaskFinished(status) => {
                detail["task_status"] = serde_json::json!(status);
                Some(NoticeClosedTask {
                    id: task_id.to_string(),
                    status,
                })
            }
            _ => None,
        };
        notice.closed = Some(NoticeClosed {
            at,
            by: NoticeAuthor::system(),
            reason: None,
            cause: cause.record_cause(),
            task,
        });
        notice.status = EffectiveStatus::Closed;
        let event = NoticeEventRow {
            workspace_id: row.workspace_id.clone(),
            notice_id: row.id.clone(),
            at,
            action: cause_name.into(),
            poster_class: AuthorClass::System.as_str().to_string(),
            poster_crew: None,
            poster_task_id: None,
            detail_json: detail.to_string(),
        };
        let guard = match cause {
            SystemNoticeCloseCause::LinkedTaskDone => CloseGuard::LinkedDone,
            SystemNoticeCloseCause::LinkedPullRequestTaskFinished(_) => {
                CloseGuard::LinkedPullRequest(&notice.evidence)
            }
            _ => CloseGuard::Revision,
        };
        if commit_notice_close(store, &notice_row(&notice)?, row.revision, &event, guard)?.is_some()
        {
            let mut audit = NoticeAudit::new("close", Some(row.id.clone()));
            audit.poster = Some(AuthorClass::System);
            detail["cause"] = serde_json::json!(cause_name);
            audit.detail = detail;
            audit.record(self.0, &Ok(row.id.clone()));
        }
        Ok(())
    }

    /// Persist closure of the open status line for an ended resident mandate.
    /// Warn notices use other keys and are intentionally left in force.
    fn close_resident_status_line(&self, task_id: &str) {
        if let Err(error) = self.materialize_resident_status_line_closure(task_id) {
            tracing::warn!(
                task = task_id,
                %error,
                "resident status line close failed"
            );
        }
    }

    fn materialize_resident_status_line_closure(&self, task_id: &str) -> Result<(), OrbitError> {
        let rt = self.0;
        if rt.base().role().is_replica() {
            return Ok(());
        }
        rt.ensure_coordination_task_write_permitted()?;
        let workspace_id = rt.base().workspace_id()?;
        let key = orbit_types::record::resident_status_notice_key(task_id);
        let store = rt.sqlite_store()?;
        let now = Utc::now();
        let rows = store
            .read()?
            .notice()
            .list(NoticeScopeFilter::Workspace(&workspace_id))?;
        for row in rows
            .into_iter()
            .filter(|row| row.dedupe_key == key && row.closed_at.is_none() && now < row.expires_at)
        {
            let mut notice = parse_notice_row(&row)?;
            notice.resolve_effective_status(now, None);
            if notice.status != EffectiveStatus::Open {
                continue;
            }
            self.materialize_system_notice_close(
                &store,
                &row,
                notice,
                now,
                SystemNoticeCloseCause::ResidentMandateEnded,
                task_id,
            )?;
        }
        Ok(())
    }
}

impl TaskNoticePort for TaskPort<'_> {
    fn close_linked_notices_for_done_transition(&self, task_id: &str) {
        materialize_notice_closures_for_done_task(self.0, task_id);
    }

    fn close_resident_status_line_for_ended_mandate(&self, task_id: &str) {
        self.close_resident_status_line(task_id);
    }
}

/// Close a notice for `caller`, recording an audit row for the write or
/// the refusal.
pub fn close_notice(
    rt: &Run,
    caller: &NoticeCaller,
    selector: NoticeSelector,
    reason: &str,
) -> Result<NoticeCloseResult, OrbitError> {
    let mut audit = NoticeAudit::new(
        "close",
        match &selector {
            NoticeSelector::Id(id) => Some(id.clone()),
            NoticeSelector::DedupeKey(_) => None,
        },
    );
    audit.detail = serde_json::json!({ "reason": reason });
    if let NoticeSelector::DedupeKey(key) = &selector {
        audit.detail["dedupe_key"] = serde_json::json!(key);
    }
    let result = close_notice_unaudited(rt, caller, selector, reason, &mut audit);
    if result.as_ref().is_ok_and(|closed| closed.already_inactive) {
        // Nothing was written, so there is no write to audit.
        return result;
    }
    audit.record(
        rt.stored(),
        &result.as_ref().map(|closed| closed.notice.id.clone()),
    );
    result
}

fn close_notice_unaudited(
    rt: &Run,
    caller: &NoticeCaller,
    selector: NoticeSelector,
    reason: &str,
    audit: &mut NoticeAudit,
) -> Result<NoticeCloseResult, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let poster = resolve_notice_poster(rt.host(), caller)?;
    audit.poster = Some(poster.class);
    let reason = reason.trim();
    if reason.is_empty()
        || reason.chars().count() > MAX_CLOSE_REASON_CHARS
        || reason.chars().any(char::is_control)
    {
        return Err(refuse(
            NoticeRefusalCode::InvalidField,
            format!("`reason` is 1 to {MAX_CLOSE_REASON_CHARS} characters of single-line text"),
        ));
    }
    let store = rt.stored().sqlite_store()?;
    let workspace_id = rt.base().workspace_id()?;
    let now = Utc::now();
    let row = match &selector {
        NoticeSelector::Id(id) => store.read()?.notice().get(id)?,
        NoticeSelector::DedupeKey(key) => {
            let rows = store
                .read()?
                .notice()
                .list(NoticeScopeFilter::Workspace(&workspace_id))?;
            let done = linked_done_tasks(rt.stored(), &rows);
            rows.into_iter()
                .filter(|row| row.dedupe_key == *key)
                .find(|row| {
                    let mut notice = parse_notice_row(row).ok();
                    notice.as_mut().is_some_and(|notice| {
                        notice.resolve_effective_status(now, linked_done_at(row, &done));
                        notice.status == EffectiveStatus::Open
                    })
                })
        }
    };
    let row = row.ok_or_else(|| {
        let message = match &selector {
            NoticeSelector::Id(id) => format!(
                "no such notice '{id}' in this workspace{}",
                orbit_common::not_found_guidance::NOTICE_LIST
            ),
            NoticeSelector::DedupeKey(key) => format!(
                "no open notice with dedupe key '{key}' in this workspace{}",
                orbit_common::not_found_guidance::NOTICE_LIST_OPEN
            ),
        };
        refuse(NoticeRefusalCode::NotFound, message)
    })?;
    audit.target = Some(row.id.clone());
    let mut notice = parse_notice_row(&row)?;
    let done = linked_done_tasks(rt.stored(), std::slice::from_ref(&row));
    notice.resolve_effective_status(now, linked_done_at(&row, &done));
    if notice.status != EffectiveStatus::Open {
        return Ok(NoticeCloseResult {
            notice,
            already_inactive: true,
        });
    }
    if !poster.may_edit(&row.author_class, row.author_task_id.as_deref()) {
        return Err(refuse(
            NoticeRefusalCode::CloseRefused,
            format!(
                "this {} may not close a notice posted by an {}",
                poster.class.as_str(),
                row.author_class
            ),
        ));
    }
    notice.closed = Some(NoticeClosed {
        at: now,
        by: poster.author(),
        reason: Some(reason.to_string()),
        cause: NoticeCloseCause::Manual,
        task: None,
    });
    notice.status = EffectiveStatus::Closed;
    let event = NoticeEventRow {
        workspace_id: row.workspace_id.clone(),
        notice_id: row.id.clone(),
        at: now,
        action: "closed".into(),
        poster_class: poster.class.as_str().to_string(),
        poster_crew: poster.crew.clone(),
        poster_task_id: poster.task_id.clone(),
        detail_json: serde_json::json!({ "reason": reason }).to_string(),
    };
    // A corroboration, expiry renewal or task-link edit can commit after this
    // snapshot without moving `revision`, so the closing transaction closes
    // the stored document, not this one.
    #[cfg(feature = "test-support")]
    test_support::after_notice_close_snapshot();
    // The snapshot above can omit a corroboration that committed before
    // the write. The stored row is what the close returns.
    let Some(stored) = commit_notice_close(
        &store,
        &notice_row(&notice)?,
        row.revision,
        &event,
        CloseGuard::Revision,
    )?
    else {
        return Err(OrbitError::Execution(format!(
            "notice {} changed while closing it; read it again",
            row.id
        )));
    };
    Ok(NoticeCloseResult {
        notice: parse_notice_row(&stored)?,
        already_inactive: false,
    })
}

/// Store the closure of every open notice linked to `task_id`, now that
/// the task is done. Reads already report these notices closed; this
/// makes the closure durable and frees their dedupe keys. Best effort: a
/// failure is logged, never raised into the task update.
pub(crate) fn materialize_notice_closures_for_done_task(rt: &Stored, task_id: &str) {
    if let Err(error) = materialize_notice_closures(rt, task_id) {
        tracing::warn!(task = task_id, %error, "failed to close notices linked to a done task");
    }
}

/// One sweep pass over this workspace's open notices: store the
/// closure of every one whose linked task — in this workspace or
/// another workspace this host owns — is done. The done-task
/// transition writer covers links it can see; this covers the rest (a
/// task already done when the notice was posted, a transition another
/// workspace's runtime made). Reads already report these notices
/// closed either way. Returns the number of linked done tasks examined.
/// Also reconcile PR warnings and other local resident warnings independently
/// of cycle admission, even when the mandate is paused or disabled.
pub fn run_notice_closure_tick(runtime: &Run) -> Result<usize, OrbitError> {
    let rt = runtime.stored();
    if rt.base().role().is_replica() {
        return Ok(0);
    }
    let workspace_id = rt.base().workspace_id()?;
    let store = rt.sqlite_store()?;
    let scan = store
        .read()?
        .notice()
        .list_isolating(NoticeScopeFilter::Workspace(&workspace_id))?;
    for row in &scan.unreadable {
        tracing::warn!(
            notice = %row.id,
            error = %row.reason,
            "skipping unreadable notice during notice closure sweep"
        );
    }
    let rows = scan.rows;
    let mut linked = LinkedTaskCache::default();
    reconcile_linked_pull_request_warnings(rt, &store, &rows, &mut linked)?;
    let done = linked_done_tasks_cached(rt, &rows, &mut linked);
    for task_id in done.keys() {
        materialize_notice_closures(rt, task_id)?;
    }
    resident::reconcile(runtime, &store, &rows)?;
    Ok(done.len())
}

fn reconcile_linked_pull_request_warnings(
    rt: &Stored,
    store: &Store,
    rows: &[NoticeRow],
    linked: &mut LinkedTaskCache,
) -> Result<(), OrbitError> {
    let now = Utc::now();
    let origin = OnceCell::new();
    for row in rows.iter().filter(|row| {
        row.closed_at.is_none()
            && row.kind == NoticeKind::Warn.as_str()
            && row.scope == NoticeScope::Workspace.as_str()
            && row.linked_task_id.is_some()
    }) {
        let notice = match parse_notice_row(row) {
            Ok(notice) => notice,
            Err(error) => {
                tracing::warn!(
                    notice = %row.id,
                    %error,
                    "skipping unreadable notice during pull request closure sweep"
                );
                continue;
            }
        };
        if notice.expires_soon(now) {
            continue;
        }
        let Some(link) = &notice.linked_task else {
            continue;
        };
        let evidence = notice
            .evidence
            .iter()
            .filter(|item| item.kind == "pull_request")
            .filter_map(|item| parse_notice_pull_request(&item.value));
        let mut evidence = evidence.peekable();
        if evidence.peek().is_none() {
            continue;
        }
        let Some(task) = linked
            .resolve(rt, &link.id)
            .filter(|task| task.status.is_terminal())
        else {
            continue;
        };
        let Some(delivery) = &task.pull_request else {
            continue;
        };
        let delivery_repository = || match &delivery.url {
            Some(url) => parse_notice_pull_request(url).and_then(|reference| reference.repository),
            None if link.workspace_id == notice.workspace.id => origin
                .get_or_init(|| task::origin_repository(&rt.base().paths().repo_root))
                .clone(),
            None => None,
        };
        if !evidence.any(|reference| matches_delivery_pr(reference, delivery, delivery_repository))
        {
            continue;
        }
        let task_id = link.id.clone();
        #[cfg(feature = "test-support")]
        test_support::after_notice_close_snapshot();
        TaskPort(rt).materialize_system_notice_close(
            store,
            row,
            notice,
            now,
            SystemNoticeCloseCause::LinkedPullRequestTaskFinished(task.status),
            &task_id,
        )?;
    }
    Ok(())
}

fn matches_delivery_pr(
    evidence: PullRequestRef,
    delivery: &ExternalRef,
    delivery_repository: impl FnOnce() -> Option<String>,
) -> bool {
    delivery.id.parse::<u64>() == Ok(evidence.number)
        && evidence.repository.is_none_or(|named| {
            delivery_repository().is_some_and(|actual| actual.eq_ignore_ascii_case(&named))
        })
}

fn materialize_notice_closures(rt: &Stored, task_id: &str) -> Result<(), OrbitError> {
    if rt.base().role().is_replica() {
        return Ok(());
    }
    let store = rt.sqlite_store()?;
    let now = Utc::now();
    let scan = store.read()?.notice().list_linked_isolating(task_id)?;
    for row in &scan.unreadable {
        tracing::warn!(
            notice = %row.id,
            error = %row.reason,
            "skipping unreadable notice during linked-task closure sweep"
        );
    }
    for row in scan.rows {
        if !row.close_on_linked_done || needs_own_close_rule(&row) {
            continue;
        }
        let notice = match parse_notice_row(&row) {
            Ok(notice) => notice,
            Err(error) => {
                tracing::warn!(
                    notice = %row.id,
                    %error,
                    "skipping unreadable notice during linked-task closure sweep"
                );
                continue;
            }
        };
        // Same snapshot window as a manual close: a post committed after this
        // read shares `revision` and must survive the write.
        #[cfg(feature = "test-support")]
        test_support::after_notice_close_snapshot();
        TaskPort(rt).materialize_system_notice_close(
            &store,
            &row,
            notice,
            now,
            SystemNoticeCloseCause::LinkedTaskDone,
            task_id,
        )?;
    }
    Ok(())
}

/// Close `row` at `expected_revision` inside one IMMEDIATE transaction.
/// The stored document is the base of the closed record, so a post that
/// committed after the snapshot read without moving `revision` (a
/// corroboration, an expiry renewal or a task-link edit) survives the close.
/// The guard rechecks any conditions the closure relied on that might change
/// within a revision. Returns the stored closed row, or `None` on a stale close.
fn commit_notice_close(
    store: &Store,
    row: &NoticeRow,
    expected_revision: u32,
    event: &NoticeEventRow,
    guard: CloseGuard<'_>,
) -> Result<Option<NoticeRow>, OrbitError> {
    let Some(closed_at) = row.closed_at else {
        return Err(OrbitError::Store(format!(
            "closing notice {} without a close time",
            row.id
        )));
    };
    store.write(|tx| {
        let notices = tx.notice();
        // Read inside the write lock; the caller's snapshot may be older.
        let Some(stored) = notices.get(&row.id)? else {
            return Ok(None);
        };
        if stored.closed_at.is_some() || stored.revision != expected_revision {
            return Ok(None);
        }
        match guard {
            CloseGuard::LinkedDone => {
                if !stored.close_on_linked_done || stored.linked_task_id != row.linked_task_id {
                    return Ok(None);
                }
            }
            CloseGuard::LinkedPullRequest(evidence) => {
                let notice = parse_notice_row(&stored)?;
                if stored.linked_task_id != row.linked_task_id
                    || notice.kind != NoticeKind::Warn
                    || notice.scope != NoticeScope::Workspace
                    || notice.expires_soon(closed_at)
                    || notice.evidence.as_slice() != evidence
                {
                    return Ok(None);
                }
            }
            CloseGuard::Revision => {}
        }
        let record_json = closing_record_over_stored(&stored.record_json, &row.record_json)?;
        if !notices.close(&row.id, expected_revision, closed_at, &record_json)? {
            return Ok(None);
        }
        notices.put_event(event)?;
        let written = notices.get(&row.id)?.ok_or_else(|| {
            OrbitError::Store(format!("notice {} was missing after it closed", row.id))
        })?;
        Ok(Some(written))
    })
}

/// The stored document with only the closure (`closed`, `status`) taken from
/// the closing one. Below `u32::MAX`, a post that changes `scope`, `kind`,
/// `title`, `body`, `evidence` or `hosts` moves `revision`, and the close is
/// refused for a stored row at another revision, so those fields never differ
/// from the snapshot. At `u32::MAX` the increment saturates, so such a post
/// keeps `revision` and the close still matches; the closed record then carries
/// the stored content, which may differ from the snapshot. A post at the same
/// revision can still change `reports` (a corroboration), `expires_at` (a
/// renewal) and the task link (`linked_task`, `close_on_linked_done`), and moves
/// `updated_at` with a renewal or link edit; the stored values of these survive
/// the close.
fn closing_record_over_stored(stored_json: &str, closing_json: &str) -> Result<String, OrbitError> {
    let closing: serde_json::Value = serde_json::from_str(closing_json).map_err(|error| {
        OrbitError::Store(format!("closing notice document is unreadable: {error}"))
    })?;
    let mut stored: serde_json::Value = serde_json::from_str(stored_json).map_err(|error| {
        OrbitError::Store(format!("stored notice document is unreadable: {error}"))
    })?;
    let (Some(document), Some(closing)) = (stored.as_object_mut(), closing.as_object()) else {
        return Err(OrbitError::Store("notice document is not an object".into()));
    };
    for field in ["closed", "status"] {
        match closing.get(field) {
            Some(value) => document.insert(field.to_string(), value.clone()),
            None => document.remove(field),
        };
    }
    serde_json::to_string(&stored).map_err(|error| {
        OrbitError::Store(format!("closing notice document is unreadable: {error}"))
    })
}

// PR evidence needs the owner's proof. Older resident warnings could also
// link a context task before decision evidence took precedence.
fn needs_own_close_rule(row: &NoticeRow) -> bool {
    if row.kind != NoticeKind::Warn.as_str() {
        return false;
    }
    parse_notice_row(row).is_ok_and(|notice| {
        notice.evidence.iter().any(|item| match item.kind.as_str() {
            "pull_request" => notice.scope == NoticeScope::Workspace,
            "decision" => {
                notice.author.class == AuthorClass::Agent
                    && notice.author.task_id.as_ref().is_some_and(|id| {
                        notice
                            .dedupe_key
                            .starts_with(&orbit_types::record::resident_notice_key_prefix(id))
                    })
            }
            _ => false,
        })
    })
}

/// When a row's linked task became done, for its effective state.
pub(in crate::app::notice) fn linked_done_at(
    row: &NoticeRow,
    done: &LinkedDone,
) -> Option<DateTime<Utc>> {
    row.linked_task_id
        .as_ref()
        .and_then(|task| done.get(task).copied())
        .filter(|_| !needs_own_close_rule(row))
}
