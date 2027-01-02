//! Reconcile resident asks from local records, without admitting a cycle.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_store::Store;
use orbit_store::contract::{NoticeEventRow, NoticeRow};
use orbit_types::record::{AuthorClass, Notice, resident_notice_key_prefix};
use orbit_types::task::{
    DecisionActState, DecisionApplyState, DecisionGate, DecisionRequest, DecisionRequestState,
    TaskStatus,
};

use super::{NoticeAudit, SystemNoticeCloseCause, TaskPort, notice_row, parse_notice_row};
use crate::app::task;
use crate::runtime::Run;

enum Outcome {
    Resolved,
    Unverified,
    Intervention(&'static str),
}

fn decision_outcome(request: &DecisionRequest) -> Outcome {
    let Some(answer) = &request.resolution else {
        return Outcome::Unverified;
    };
    if request.state != DecisionRequestState::Answered {
        return Outcome::Unverified;
    }
    if let Some(apply) = &answer.apply {
        return match apply.state {
            DecisionApplyState::Applied => Outcome::Resolved,
            DecisionApplyState::Pending => Outcome::Unverified,
            state => Outcome::Intervention(state.as_str()),
        };
    }
    if let Some(apply) = &answer.act_apply {
        if let Some(row) = apply.rows.iter().find(|row| {
            matches!(
                row.state,
                DecisionActState::Failed | DecisionActState::Unknown | DecisionActState::NotRun
            )
        }) {
            return Outcome::Intervention(row.state.as_str());
        }
        if !apply.rows.is_empty()
            && apply.all_applied()
            && request.answers.iter().any(|option| {
                option.id == answer.answer_id
                    && option
                        .acts
                        .iter()
                        .map(|act| act.digest())
                        .eq(apply.rows.iter().map(|row| row.digest.as_str()))
            })
        {
            return Outcome::Resolved;
        }
        return Outcome::Unverified;
    }
    // An ordinary decision asks only for a choice. A missing application
    // receipt on an executable request is never proof of success.
    if matches!(
        request.gate,
        DecisionGate::ActRequest | DecisionGate::PluginRequest
    ) {
        Outcome::Unverified
    } else {
        Outcome::Resolved
    }
}

pub(super) fn reconcile(rt: &Run, store: &Store, rows: &[NoticeRow]) -> Result<(), OrbitError> {
    let now = Utc::now();
    for row in rows {
        let Some(mandate) = &row.author_task_id else {
            continue;
        };
        if row.kind != "warn"
            || row.author_class != "agent"
            || row.closed_at.is_some()
            || row.expires_at <= now
            || !row
                .dedupe_key
                .starts_with(&resident_notice_key_prefix(mandate))
        {
            continue;
        }
        let notice = match parse_notice_row(row) {
            Ok(notice) => notice,
            Err(error) => {
                tracing::warn!(
                    notice = %row.id,
                    %error,
                    "skipping unreadable notice during resident warning reconciliation"
                );
                continue;
            }
        };
        let mut decisions = notice
            .evidence
            .iter()
            .filter(|item| item.kind == "decision")
            .peekable();
        if decisions.peek().is_none() {
            // A PR, tag or other external condition needs an independent
            // observation. Never infer it from an associated task.
            if notice.linked_task.is_some()
                || notice.evidence.is_empty()
                || !notice.evidence.iter().all(|item| {
                    item.kind == "task"
                        && task::get_task(rt.stored(), &item.value)
                            .is_ok_and(|task| task.status == TaskStatus::Done)
                })
            {
                continue;
            }
        } else {
            let mut resolved = true;
            for item in decisions {
                // Context tasks and PRs need not be the decision holder.
                let outcome = match task::find_decision_request(rt, &item.value, None, false) {
                    Ok(Some((_, request))) => decision_outcome(&request),
                    Ok(None) => Outcome::Unverified,
                    Err(error) => {
                        tracing::warn!(notice = %row.id, %error, "decision lookup failed");
                        Outcome::Unverified
                    }
                };
                match outcome {
                    Outcome::Resolved => (),
                    Outcome::Unverified => resolved = false,
                    Outcome::Intervention(state) => {
                        record_intervention(rt, store, row, &notice, &item.value, state)?;
                        resolved = false;
                        break;
                    }
                }
            }
            if !resolved {
                continue;
            }
        }
        TaskPort(rt.stored()).materialize_system_notice_close(
            store,
            row,
            notice,
            now,
            SystemNoticeCloseCause::ResidentWarningResolved,
            mandate,
        )?;
    }
    Ok(())
}

/// Keep the evidence and ask, but replace stale instructions with a safe next
/// step. Do not copy tool output (which may contain sensitive inputs) or retry.
fn record_intervention(
    rt: &Run,
    store: &Store,
    row: &NoticeRow,
    notice: &Notice,
    decision: &str,
    state: &str,
) -> Result<(), OrbitError> {
    let body = format!(
        "Decision {decision} was answered. Application state is {state}. Inspect the decision outcome and verify the target before requesting a corrected action."
    );
    if notice.body == body {
        return Ok(());
    }
    let at = Utc::now();
    let detail = serde_json::json!({"decision": decision, "application": state});
    let changed = store.write(|tx| {
        let notices = tx.notice();
        let Some(current) = notices.get(&row.id)? else {
            return Ok(false);
        };
        if current.closed_at.is_some()
            || current.revision != row.revision
            || current.expires_at <= at
        {
            return Ok(false);
        }
        let mut update = parse_notice_row(&current)?;
        update.body = body;
        update.updated_at = at;
        update.revision = update.revision.saturating_add(1);
        // The event keeps the standing post's request fingerprint and expiry
        // request: a later repeat of that ask is judged against them, so the
        // intervention must not read as a changed expiry.
        let mut event_detail = notices
            .list_latest_events(&row.workspace_id)?
            .into_iter()
            .find(|event| event.notice_id == row.id)
            .and_then(|event| serde_json::from_str::<serde_json::Value>(&event.detail_json).ok())
            .filter(serde_json::Value::is_object)
            .unwrap_or_else(|| serde_json::json!({}));
        event_detail["revision"] = update.revision.into();
        event_detail["decision"] = detail["decision"].clone();
        event_detail["application"] = detail["application"].clone();
        if !notices.replace_open(&notice_row(&update)?, row.revision)? {
            return Ok(false);
        }
        notices.put_event(&NoticeEventRow {
            workspace_id: row.workspace_id.clone(),
            notice_id: row.id.clone(),
            at,
            action: "updated".into(),
            poster_class: AuthorClass::System.as_str().into(),
            poster_crew: None,
            poster_task_id: None,
            detail_json: event_detail.to_string(),
        })?;
        Ok(true)
    })?;
    if changed {
        let mut audit = NoticeAudit::new("post", Some(row.id.clone()));
        audit.poster = Some(AuthorClass::System);
        audit.detail = detail;
        audit.record(rt.stored(), &Ok(row.id.clone()));
    }
    Ok(())
}
