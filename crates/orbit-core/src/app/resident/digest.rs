//! Read-only manager view; task comments stay canonical.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::task::ConsensusResolutionSource;
use orbit_types::workflow::{CONSENSUS_PEER_ACTOR, ConsensusList, ResidentComment};
use serde_json::{Value, json};
use std::collections::BTreeSet;

use super::ResidentMandateState;
use super::due::checkpoints;
use crate::OrbitRuntime;
use crate::app::task;

/// Days the digest covers when the caller names no window.
const DIGEST_WINDOW_DAYS: u32 = 14;

/// Assemble resident state, escalations, vetoable decisions and the metrics
/// headline in this workspace.
pub fn resident_digest(rt: &OrbitRuntime, since: Option<&str>) -> Result<Value, OrbitError> {
    let default_window = format!("{DIGEST_WINDOW_DAYS}d");
    let since = since.unwrap_or(&default_window);
    let now = Utc::now();
    let start = super::metric::parse_window_start(Some(since), now)?;
    let mut residents = Vec::new();
    let mut escalations = Vec::new();
    let mut escalation_ids = BTreeSet::new();
    let mut decisions = Vec::new();
    let mut shift_handoffs = Vec::new();
    let cycle_routine_disabled = super::read::resident_cycle_routine_disabled(rt);
    let mandates = super::read::list_resident_mandates(rt, true)?;
    for row in mandates["mandates"].as_array().into_iter().flatten() {
        let Some(id) = row["task_id"].as_str() else {
            continue;
        };
        if row["seat"].is_null()
            && matches!(
                row["status"].as_str(),
                Some("done" | "archived" | "rejected")
            )
        {
            continue;
        }
        let mut resident = super::read::show_resident_mandate(rt, id)?;
        let comments = task::get_task_comments(rt.stored(), id)?;
        let history = task::get_task_history(rt.stored(), id)?;
        let task = task::get_task(rt.stored(), id)?;
        let view = super::read::resident_view(rt, task, &history)?;
        let checkpoints = checkpoints(id, &comments);
        let seat_handoff = row["seat"]
            .as_str()
            .zip(super::shift_handoff::settlement(&history));
        if let Some((seat, handoff)) = seat_handoff
            && handoff.at >= start
        {
            let last = checkpoints
                .iter()
                .rev()
                .find(|checkpoint| checkpoint.outcome != "unchanged");
            let notes = last.and_then(|checkpoint| {
                checkpoint
                    .notes
                    .lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
            });
            shift_handoffs.push((
                handoff.at,
                json!({
                    "seat": seat,
                    "mandate": id,
                    "at": handoff.at,
                    "status": handoff.to_status,
                    "notes": notes,
                }),
            ));
        }
        let reversed: BTreeSet<String> = comments
            .iter()
            .filter_map(
                |comment| match ResidentComment::parse(&comment.message).ok()? {
                    ResidentComment::Answer(answer) => answer.reverses,
                    _ => None,
                },
            )
            .collect();
        let mut requests = if let Ok(mandate) = &view.mandate {
            super::step::resident_open_requests(rt, id, mandate, checkpoints.last(), &comments)?
        } else {
            Vec::new()
        };
        if seat_handoff.is_some() {
            for request in super::shift_handoff::ShiftHandoffs(rt).requests(id, &comments)? {
                if !requests
                    .iter()
                    .any(|entry| entry["id"] == request.brief["id"])
                {
                    requests.push(request.brief);
                }
            }
        }
        let mut open = Vec::new();
        for mut request in requests
            .into_iter()
            .filter(|request| request["state"] == "open")
        {
            if !request["raised_at"].is_null() {
                request["created_at"] = request["raised_at"].clone();
            }
            if request["created_at"].is_null() {
                let at = comments.iter().find_map(|comment| {
                    match ResidentComment::parse(&comment.message).ok()? {
                        ResidentComment::Request(record)
                            if record.id == request["request_id"].as_str().unwrap_or_default() =>
                        {
                            Some(comment.at)
                        }
                        _ => None,
                    }
                });
                request["created_at"] = json!(at);
            }
            request["mandate"] = json!(id);
            if let Some(request_id) = request["id"].as_str()
                && escalation_ids.insert(request_id.to_string())
            {
                escalations.push(request.clone());
            }
            open.push(request);
        }
        // Include authority requests even for an invalid mandate.
        for mut request in view
            .open_requests
            .iter()
            .map(crate::app::task::decision_request_json)
        {
            request["mandate"] = json!(id);
            request["created_at"] = request["raised_at"].clone();
            if let Some(request_id) = request["id"].as_str()
                && escalation_ids.insert(request_id.to_string())
            {
                escalations.push(request.clone());
                open.push(request);
            }
        }
        resident["last_outcome"] = json!(
            checkpoints
                .last()
                .map(|checkpoint| checkpoint.outcome.as_str())
        );
        resident["open_request_count"] = json!(open.len());
        resident["open_requests"] = json!(open);
        let stalled = super::read::resident_stall_of(
            rt.stored(),
            &view,
            now,
            cycle_routine_disabled.as_deref(),
        )?
        .is_some();
        resident["stalled"] = json!(stalled);
        // An ended mandate is no longer a resident and cannot take a veto.
        // Its open escalations above stay: a person may still answer them.
        if view.state().0 == ResidentMandateState::Ended {
            continue;
        }
        residents.push(resident);
        for comment in &comments {
            if comment.at < start {
                continue;
            }
            let Ok(ResidentComment::Checkpoint(checkpoint)) =
                ResidentComment::parse(&comment.message)
            else {
                continue;
            };
            if checkpoint.mandate != id {
                continue;
            }
            for decision in checkpoint
                .decisions
                .iter()
                .filter(|decision| decision.reversible && !reversed.contains(&decision.id))
            {
                decisions.push(json!({
                    "mandate": id,
                    "cycle": checkpoint.cycle,
                    "at": comment.at,
                    "decision": decision.id,
                    "summary": decision.summary,
                    "class": decision.class,
                }));
            }
            for decision in checkpoint
                .consensus_decisions
                .iter()
                .filter(|decision| !reversed.contains(&decision.id))
            {
                decisions.push(json!({
                    "mandate": id,
                    "cycle": checkpoint.cycle,
                    "at": comment.at,
                    "decision": decision.id,
                    "summary": decision.summary,
                    "class": decision.class,
                    "list": ConsensusList::NoApproval,
                    "tags": decision.tags,
                    "answer": decision.answer,
                }));
            }
        }
    }
    escalations.sort_by(|a, b| {
        let raised_at = |request: &Value| {
            request["created_at"]
                .as_str()
                .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
        };
        raised_at(a)
            .cmp(&raised_at(b))
            .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
    });
    let mut settlements = Vec::new();
    let mut disputes = Vec::new();
    for request in task::list_decision_requests(rt, None, None, true)? {
        let Some(route) = request.consensus_route() else {
            continue;
        };
        for dispute in request
            .consensus_disputes()
            .iter()
            .filter(|dispute| dispute.at >= start)
        {
            disputes.push((
                dispute.at,
                json!({
                    "request_id": dispute.request_id,
                    "gate": request.gate,
                    "seat": dispute.seat,
                    "reason": dispute.reason,
                    "ran": dispute.ran,
                    "moved_to": dispute.route.as_ref().map(|route| route.list),
                    "at": dispute.at,
                }),
            ));
        }
        let Some(reader) = &route.reader else {
            continue;
        };
        let tags = request
            .consensus_decision
            .as_ref()
            .map(|decision| &decision.tags);
        if let Some(panel) = &route.panel
            && let Some(resolution) = request.resolution.as_ref()
            && resolution.answered_by == CONSENSUS_PEER_ACTOR
            && resolution.consensus_resolution_source()
                == Some(ConsensusResolutionSource::QuorumPanel)
            && resolution.answered_at >= start
        {
            settlements.push((
                resolution.answered_at,
                json!({
                    "request_id": request.id,
                    "gate": request.gate,
                    "list": route.list,
                    "tags": tags,
                    "requester": reader.requester,
                    "requester_family": reader.requester_family,
                    "reader": "quorum panel",
                    "answer": resolution.answer_id,
                    "ballots": panel.ballots,
                    "tally": panel.tally,
                    "at": resolution.answered_at,
                }),
            ));
        }
        for verdict in request
            .consensus_verdicts()
            .iter()
            .filter(|verdict| !verdict.shadow && verdict.at >= start)
        {
            let mut row = json!({
                "request_id": verdict.request_id,
                "gate": verdict.gate,
                "list": ConsensusList::LeaderApproval,
                "requester": reader.requester,
                "reader": verdict.reader,
                "reader_family": verdict.reader_family,
                "requester_family": reader.requester_family,
                "same_family": verdict.same_family,
                "answer": verdict.answer_id,
                "checked": verdict.checked,
                "term": verdict.term,
                "at": verdict.at,
            });
            if let Some(tags) = tags {
                row["tags"] = json!(tags);
            }
            settlements.push((verdict.at, row));
        }
    }
    settlements.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    let settlements: Vec<_> = settlements.into_iter().map(|(_, row)| row).collect();
    disputes.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    let disputes: Vec<_> = disputes.into_iter().map(|(_, row)| row).collect();
    let metrics = super::metric::resident_metrics(rt, None, Some(since), None)?;
    shift_handoffs.sort_by(|(left, _), (right, _)| right.cmp(left));
    let shift_handoffs: Vec<_> = shift_handoffs.into_iter().map(|(_, row)| row).collect();
    Ok(json!({
        "workspace": rt.workspace_id()?,
        "since": start,
        "residents": residents,
        "shift_handoffs": shift_handoffs,
        "consensus_settlements": settlements,
        "consensus_disputes": disputes,
        "open_escalations": escalations,
        "decisions_awaiting_veto": decisions,
        "metrics": metrics["totals"],
    }))
}
