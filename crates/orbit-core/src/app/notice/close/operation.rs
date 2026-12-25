#[cfg(feature = "test-support")]
use super::test_support;
use super::{
    AuthorClass, DateTime, EffectiveStatus, LinkedDone, Notice, NoticeAudit, NoticeAuthor,
    NoticeCaller, NoticeCloseCause, NoticeCloseResult, NoticeClosed, NoticeEventRow,
    NoticeRefusalCode, NoticeRow, NoticeScopeFilter, NoticeSelector, OrbitError, Run, Store,
    Stored, TaskNoticePort, Utc, notice_row, parse_notice_row, refuse, resident,
};
use crate::app::notice::authority::resolve_notice_poster;
use crate::app::notice::read::linked_done_tasks;

/// The longest close reason.
const MAX_CLOSE_REASON_CHARS: usize = 240;

#[derive(Clone, Copy)]
pub(super) enum SystemNoticeCloseCause {
    LinkedTaskDone,
    ResidentMandateEnded,
    ResidentWarningResolved,
}

impl SystemNoticeCloseCause {
    fn as_str(self) -> &'static str {
        match self {
            Self::LinkedTaskDone => "linked_task_done",
            Self::ResidentMandateEnded => "resident_mandate_ended",
            Self::ResidentWarningResolved => "resident_warning_resolved",
        }
    }

    fn record_cause(self) -> NoticeCloseCause {
        match self {
            Self::LinkedTaskDone => NoticeCloseCause::LinkedTaskDone,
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
        notice.closed = Some(NoticeClosed {
            at,
            by: NoticeAuthor::system(),
            reason: None,
            cause: cause.record_cause(),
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
            detail_json: serde_json::json!({ "task": task_id }).to_string(),
        };
        let linked_done = matches!(cause, SystemNoticeCloseCause::LinkedTaskDone);
        if commit_notice_close(
            store,
            &notice_row(&notice)?,
            row.revision,
            &event,
            linked_done,
        )?
        .is_some()
        {
            let mut audit = NoticeAudit::new("close", Some(row.id.clone()));
            audit.poster = Some(AuthorClass::System);
            audit.detail = serde_json::json!({ "cause": cause_name, "task": task_id });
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
    let poster = resolve_notice_poster(rt, caller)?;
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
    let Some(stored) =
        commit_notice_close(&store, &notice_row(&notice)?, row.revision, &event, false)?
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
/// closed either way. Returns how many linked tasks it closed
/// notices for. Also reconcile local resident warnings independently of
/// cycle admission, even when the mandate is paused or disabled.
pub fn run_notice_closure_tick(runtime: &Run) -> Result<usize, OrbitError> {
    let rt = runtime.stored();
    if rt.base().role().is_replica() {
        return Ok(0);
    }
    let workspace_id = rt.base().workspace_id()?;
    let store = rt.sqlite_store()?;
    let rows = store
        .read()?
        .notice()
        .list(NoticeScopeFilter::Workspace(&workspace_id))?;
    let done = linked_done_tasks(rt, &rows);
    for task_id in done.keys() {
        materialize_notice_closures(rt, task_id)?;
    }
    resident::reconcile(runtime, &store, &rows)?;
    Ok(done.len())
}

fn materialize_notice_closures(rt: &Stored, task_id: &str) -> Result<(), OrbitError> {
    if rt.base().role().is_replica() {
        return Ok(());
    }
    let store = rt.sqlite_store()?;
    let now = Utc::now();
    let linked = store.read()?.notice().list_linked(task_id)?;
    for row in linked {
        if !row.close_on_linked_done || requires_decision(&row) {
            continue;
        }
        let notice = parse_notice_row(&row)?;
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
/// With `requires_link`, the stored link must still close the notice on its
/// done task as the snapshot saw it. Returns the stored closed row, or `None`
/// when the notice is already closed, no longer at `expected_revision` or no
/// longer has the link the closure relies on.
fn commit_notice_close(
    store: &Store,
    row: &NoticeRow,
    expected_revision: u32,
    event: &NoticeEventRow,
    requires_link: bool,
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
        if requires_link
            && (!stored.close_on_linked_done || stored.linked_task_id != row.linked_task_id)
        {
            return Ok(None);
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

// Older warnings could link a context task before decision evidence
// took precedence. Guard both stored and effective linked-task closures.
fn requires_decision(row: &NoticeRow) -> bool {
    row.kind == "warn"
        && row.author_class == "agent"
        && row.author_task_id.as_ref().is_some_and(|id| {
            row.dedupe_key
                .starts_with(&orbit_types::record::resident_notice_key_prefix(id))
        })
        && parse_notice_row(row)
            .is_ok_and(|notice| notice.evidence.iter().any(|item| item.kind == "decision"))
}

/// When a row's linked task became done, for its effective state.
pub(in crate::app::notice) fn linked_done_at(
    row: &NoticeRow,
    done: &LinkedDone,
) -> Option<DateTime<Utc>> {
    row.linked_task_id
        .as_ref()
        .and_then(|task| done.get(task).copied())
        .filter(|_| !requires_decision(row))
}
