//! Task-level adapters over the existing authoritative predicates.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::governance::attention::cursor;
use orbit_types::record::{EffectiveStatus, Notice, NoticeKind};
use orbit_types::tool::{
    AttentionHost, AttentionItem, AttentionKind, AttentionNext, AttentionSeverity,
    AttentionWorkspace,
};
use serde_json::json;

use super::source::{
    SharedOpenTasks, Subject, attention_reason_parts, attention_task, finalize_attention_item,
};
use crate::app::notice::list_notices;
use crate::app::notice::notice_linked_task;
use crate::app::resident;
use crate::app::resident::RESIDENT_CYCLE_ROUTINE_TARGET;
use crate::app::task;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::stored::friction::store_for;

fn notice_attention_severity(notice: &Notice, now: DateTime<Utc>) -> AttentionSeverity {
    use AttentionSeverity as S;
    let base = match notice.kind {
        NoticeKind::Warn | NoticeKind::Incident => S::High,
        NoticeKind::Maintenance => S::Medium,
        NoticeKind::Info => S::Low,
    };
    let linked_terminal_not_done = notice
        .linked_task
        .as_ref()
        .is_some_and(|linked| matches!(linked.status.as_deref(), Some("rejected" | "archived")));
    let expiring_soon = (notice.expires_at - now).num_seconds() <= 2 * 3600;
    if linked_terminal_not_done || expiring_soon {
        match base {
            S::Low => S::Medium,
            S::Medium => S::High,
            S::High | S::Critical => S::Critical,
        }
    } else {
        base
    }
}

/// Effective-open notices this owner derives for `workspace`: the notices
/// homed in the runtime's own store partition, plus every global notice.
///
/// The notice record carries the store partition id, which can differ from
/// `workspace.id` (the registry selector), so home is the runtime's
/// partition rather than a comparison with the selector. A global notice is
/// listed by every workspace read, so its item id is independent of the
/// reading workspace and `attention_query` keeps one copy per read.
pub(super) fn notice_attention_items(
    runtime: &Stored,
    workspace: &AttentionWorkspace,
    host: &AttentionHost,
    now: DateTime<Utc>,
) -> Result<Vec<AttentionItem>, OrbitError> {
    use crate::app::notice::{NoticeListFilter, NoticeStatusFilter};
    let listing = list_notices(
        runtime,
        &NoticeListFilter {
            status: NoticeStatusFilter::Open,
            include_global: true,
            all_workspaces: false,
            limit: None,
            ..NoticeListFilter::default()
        },
    )?;
    let mut items = Vec::new();
    for notice in &listing.notices {
        // A resident's status line asks nothing of anyone, and lapsing is
        // how it works: it is read with its resident, not as an item.
        if notice.status != EffectiveStatus::Open || notice.is_resident_status_line() {
            continue;
        }
        let severity = notice_attention_severity(notice, now);
        let mut refs = json!({"notice_id": notice.id});
        let task = notice.linked_task.as_ref().and_then(|linked| {
            refs["task_id"] = json!(linked.id);
            notice_linked_task(runtime, &linked.id).map(|task| attention_task(&task))
        });
        let ws = workspace.id.replace('\'', "'\\''");
        let show = AttentionNext {
            summary: "Show the notice".into(),
            tool: Some("orbit.notice.show".into()),
            input: Some(json!({"id": notice.id, "workspace": workspace.id})),
            command: format!("orbit --workspace '{ws}' notice show {}", notice.id),
            needs: Vec::new(),
            also: vec![AttentionNext {
                summary: "Close the notice".into(),
                tool: Some("orbit.notice.close".into()),
                input: Some(json!({"id": notice.id, "workspace": workspace.id})),
                command: format!(
                    "orbit --workspace '{ws}' notice close {} --reason '<reason>'",
                    notice.id
                ),
                needs: vec!["reason".into()],
                also: Vec::new(),
            }],
        };
        let (reason, reason_full) = attention_reason_parts(&notice.title);
        let mut item = AttentionItem {
            id: cursor::attention_item_id(
                AttentionKind::NoticeOpen,
                &host.machine_id,
                &notice.workspace.id,
                &json!(notice.id),
            ),
            kind: AttentionKind::NoticeOpen,
            awaits: Default::default(),
            severity,
            workspace: workspace.clone(),
            host: host.clone(),
            refs,
            task,
            since: Some(notice.opened_at),
            age_seconds: Some((now - notice.opened_at).num_seconds().max(0) as u64),
            expires_at: None,
            reason,
            reason_full,
            detail: json!({
                "notice_kind": notice.kind,
                "scope": notice.scope,
                "expires_at": notice.expires_at,
            }),
            next: show,
            cause: None,
            answers: Vec::new(),
            fingerprint: String::new(),
        };
        item.fingerprint = cursor::attention_fingerprint(
            &item,
            json!({
                "revision": notice.revision,
                "status": notice.status,
                "severity": severity,
            }),
        );
        items.push(item);
    }
    Ok(items)
}

pub(super) fn friction_attention_items(
    runtime: &Stored,
    workspace: &AttentionWorkspace,
    host: &AttentionHost,
    now: DateTime<Utc>,
) -> Result<Vec<AttentionItem>, OrbitError> {
    use orbit_store::contract::FrictionListFilter;
    use orbit_types::record::FrictionStatus;
    let store = store_for(runtime)?;
    let records = store.list(&FrictionListFilter {
        statuses: vec![FrictionStatus::Open],
        ..Default::default()
    })?;
    let mut items = Vec::new();
    for stored in records {
        let record = stored.record;
        if record.status != FrictionStatus::Open {
            continue;
        }
        let title = orbit_common::governance::friction::effective_title(
            record.title.as_deref(),
            &record.body,
            &record.id,
        );
        let ws = workspace.id.replace('\'', "'\\''");
        let next = AttentionNext {
            summary: "Triage the friction record".into(),
            tool: Some("orbit.friction".into()),
            input: Some(
                json!({"action": "update", "id": record.id, "workspace": workspace.id, "status": "triaged"}),
            ),
            command: format!(
                "orbit --workspace '{ws}' friction update {} --status triaged",
                record.id
            ),
            needs: Vec::new(),
            also: Vec::new(),
        };
        let age = (now - record.created_at).num_seconds().max(0) as u64;
        let bumps = super::ATTENTION_AGE_BUMP_HOURS
            .iter()
            .filter(|hours| age >= u64::from(**hours) * 3600)
            .count();
        let severity = if bumps >= 1 {
            AttentionSeverity::Medium
        } else {
            AttentionSeverity::Low
        };
        let (reason, reason_full) = attention_reason_parts(&title);
        let mut item = AttentionItem {
            id: cursor::attention_item_id(
                AttentionKind::FrictionUntriaged,
                &host.machine_id,
                &workspace.id,
                &json!(record.id),
            ),
            kind: AttentionKind::FrictionUntriaged,
            awaits: Default::default(),
            severity,
            workspace: workspace.clone(),
            host: host.clone(),
            refs: json!({"friction_id": record.id}),
            task: None,
            since: Some(record.created_at),
            age_seconds: Some(age),
            expires_at: None,
            reason,
            reason_full,
            detail: json!({"status": "open", "tags": record.tags}),
            next,
            cause: None,
            answers: Vec::new(),
            fingerprint: String::new(),
        };
        item.fingerprint = cursor::attention_fingerprint(
            &item,
            json!({"friction_id": record.id, "status": "open"}),
        );
        items.push(item);
    }
    Ok(items)
}

/// `resident_stalled`: every active resident mandate that has not
/// checkpointed for twice its heartbeat, whose last three cycles were all
/// `incomplete`, or whose workspace cycle routine is disabled (no cycle
/// can fire at all; the next action is to enable it or stop the mandate).
/// Paused, taken-over, handed-off and ended mandates are meant
/// to wait and are never stalled.
pub(super) fn resident_stalled_items(
    runtime: &Run,
    workspace: &AttentionWorkspace,
    host: &AttentionHost,
    now: DateTime<Utc>,
    open_tasks: &SharedOpenTasks,
) -> Result<Vec<AttentionItem>, OrbitError> {
    resident::ResidentSeats(runtime).finish_pending_seat_control()?;
    let cycle_routine_disabled = resident::resident_cycle_routine_disabled(runtime);
    let mut items = Vec::new();
    for metadata in open_tasks.get(runtime.stored())? {
        if metadata.status.is_terminal()
            || !metadata
                .tags
                .iter()
                .any(|tag| tag == orbit_types::workflow::RESIDENT_TAG)
        {
            continue;
        }
        let task = task::get_task(runtime.stored(), &metadata.id)?;
        let history = task::get_task_history(runtime.stored(), &task.id)?;
        let view = resident::resident_view(runtime, task.clone(), &history)?;
        let Some(stall) = resident::resident_stall_of(
            runtime.stored(),
            &view,
            now,
            cycle_routine_disabled.as_deref(),
        )?
        else {
            continue;
        };
        let subject = Subject {
            runtime,
            task: &task,
            workspace,
            host,
            now,
        };
        let mut show = subject.tool_next("orbit.resident.show", "Inspect the resident");
        show.input = Some(json!({"task_id": task.id, "workspace": workspace.id}));
        // With the cycle routine disabled, `wake` cannot work: no cycle
        // follows it. The next steps that can work are enabling the
        // routine or stopping the mandate.
        let mut stop = subject.tool_next("orbit.resident.control", "Stop the mandate");
        stop.input = Some(json!({
            "task_id": task.id,
            "workspace": workspace.id,
            "action": "stop",
        }));
        stop.needs = vec!["reason".into()];
        stop.command = format!(
            "orbit --workspace '{}' resident control {} stop --reason '<reason>'",
            workspace.id, task.id
        );
        let mut next = if let Some(routine_name) = &cycle_routine_disabled {
            let mut enable = subject.tool_next(
                "orbit.routine.control",
                "Enable the resident cycle routine or stop the mandate",
            );
            enable.input = Some(json!({
                "workspace": workspace.id,
                "action": "toggle",
                "name": routine_name,
                "expected_enabled": false,
                "enabled": true,
                "target": RESIDENT_CYCLE_ROUTINE_TARGET,
            }));
            enable.needs = Vec::new();
            enable.command = format!(
                "orbit tool run orbit.routine.control --input '{{\"workspace\":\"{}\",\"action\":\"toggle\",\"name\":\"{}\",\"expected_enabled\":false,\"enabled\":true,\"target\":\"{}\"}}'",
                workspace.id, routine_name, RESIDENT_CYCLE_ROUTINE_TARGET,
            );
            enable
        } else {
            let mut wake = subject.tool_next(
                "orbit.resident.control",
                "Ask the resident for a status checkpoint",
            );
            wake.input = Some(json!({
                "task_id": task.id,
                "workspace": workspace.id,
                "action": "wake",
                "status_request": true,
            }));
            wake.needs = vec!["reason".into()];
            wake.command = format!(
                "orbit --workspace '{}' resident control {} wake --status-request --reason '<reason>'",
                workspace.id, task.id
            );
            wake
        };
        next.also = if cycle_routine_disabled.is_some() {
            vec![stop, show]
        } else {
            vec![show]
        };
        let detail = json!({
            "stall": stall.reason,
            "last_checkpoint_at": stall.last_checkpoint_at,
            "cycle_routine_disabled": cycle_routine_disabled.is_some(),
            "cycle_routine_name": cycle_routine_disabled,
        });
        let item = subject.item(
            AttentionKind::ResidentStalled,
            stall.since,
            &format!("Resident stalled: {}", stall.reason),
            detail.clone(),
            next,
        );
        items.push(finalize_attention_item(item, detail, None, &subject, false));
    }
    if let Some(unfilled) = resident::ResidentSeats(runtime).unfilled_seat_stall()? {
        let ws = workspace.id.replace('\'', "'\\''");
        let seat_escaped = unfilled.seat.replace('\'', "'\\''");
        let age = (now - unfilled.since).num_seconds().max(0) as u64;
        let bumps = super::ATTENTION_AGE_BUMP_HOURS
            .iter()
            .filter(|hours| age >= u64::from(**hours) * 3600)
            .count();
        let severity = if bumps >= 1 {
            AttentionSeverity::High
        } else {
            AttentionSeverity::Medium
        };
        let next = AttentionNext {
            summary: "Inspect the unfilled resident seat".into(),
            tool: Some("orbit.resident.show".into()),
            input: Some(json!({"task_id": unfilled.seat, "workspace": workspace.id})),
            command: format!("orbit --workspace '{ws}' resident show '{seat_escaped}'"),
            needs: Vec::new(),
            also: vec![AttentionNext {
                summary: "Pause the seat until its configuration is fixed".into(),
                tool: Some("orbit.resident.control".into()),
                input: Some(json!({
                    "task_id": unfilled.seat,
                    "workspace": workspace.id,
                    "action": "pause",
                })),
                command: format!(
                    "orbit --workspace '{ws}' resident control '{seat_escaped}' pause --reason '<reason>'"
                ),
                needs: vec!["reason".into()],
                also: Vec::new(),
            }],
        };
        let detail = json!({
            "kind": "seat_unfilled",
            "seat": unfilled.seat,
            "crew": unfilled.crew,
            "stall": unfilled.reason,
            "last_attempt_at": unfilled.last_attempt_at,
        });
        let (reason, reason_full) = attention_reason_parts(&format!(
            "Resident seat `{}` could not be filled: {}",
            unfilled.seat, unfilled.reason
        ));
        let mut item = AttentionItem {
            id: cursor::attention_item_id(
                AttentionKind::ResidentStalled,
                &host.machine_id,
                &workspace.id,
                &json!({"seat": unfilled.seat}),
            ),
            kind: AttentionKind::ResidentStalled,
            awaits: Default::default(),
            severity,
            workspace: workspace.clone(),
            host: host.clone(),
            refs: json!({"seat": unfilled.seat}),
            task: None,
            since: Some(unfilled.since),
            age_seconds: Some(age),
            expires_at: None,
            reason,
            reason_full,
            detail,
            next,
            cause: None,
            answers: Vec::new(),
            fingerprint: String::new(),
        };
        item.fingerprint = cursor::attention_fingerprint(
            &item,
            json!({"seat": unfilled.seat, "stall": unfilled.reason}),
        );
        items.push(item);
    }
    Ok(items)
}
