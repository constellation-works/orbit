use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_types::task::{
    DECISION_DIGEST_EXPIRY_WINDOW_HOURS, DecisionBinding, DecisionGate, DecisionRequest,
    DecisionRequestState, TaskStatus, current_candidate_identity,
};
use std::collections::BTreeSet;

use super::model::{DecisionDigest, DecisionDigestNotice, DecisionSubmitCaller};
use crate::app::port::{
    NoticeListFilter, NoticeStatusFilter, list_notices, select_standing_notices,
};
use crate::app::task;
use crate::app::task::SYSTEM_ACTOR_LABEL;
use crate::app::task::get_task_decision_requests;
use crate::app::task::has_open_plugin_decision;
use crate::app::task::list_decision_requests_with_warnings;
use crate::app::task::task_bundle_scan_result;
use crate::app::task::{TaskRecordUpdateParams, TaskRecords};
use crate::runtime::{Run, Stored};

/// The decision digest one transport call renders (design §7):
/// raise the approval request every `proposed` task is missing (and
/// every `review` task's, bound to its candidate; a task with an open
/// plugin request gets none), then return those requests beside every
/// still-open request expiring within
/// [`DECISION_DIGEST_EXPIRY_WINDOW_HOURS`], except legacy
/// `model_answer_review` requests and approval requests on a task with an
/// open plugin request.
///
/// Raising is idempotent per (task, gate, binding): a task whose
/// current binding already has an open request raises nothing and
/// the digest returns that request, so a second call returns the
/// same request ids. The caller is the channel's bound plugin
/// through its callback session, or the operator — an agent session
/// is refused `caller_not_allowed`, and a plugin the named channel
/// is not bound to is refused `channel_not_registered`, exactly as
/// for submission. With `[decision_channel]` disabled the digest
/// raises nothing, writes nothing and returns no requests.
pub fn decision_digest(
    rt: &Run,
    channel: &str,
    caller: DecisionSubmitCaller,
) -> Result<DecisionDigest, OrbitError> {
    match &caller {
        DecisionSubmitCaller::PluginCallback { .. } | DecisionSubmitCaller::Operator => {}
        DecisionSubmitCaller::Agent | DecisionSubmitCaller::Unknown => {
            return Err(OrbitError::decision_refused(
                DecisionRefusalCode::CallerNotAllowed,
                "the decision digest is a registered channel's or the operator's; an agent session never raises requests for a human",
            ));
        }
    }
    if !rt.base().decision_channel_enabled() {
        return Ok(DecisionDigest {
            requests: Vec::new(),
            raised: Vec::new(),
            expiring: Vec::new(),
            notices: Vec::new(),
            warnings: Vec::new(),
        });
    }
    let registration = super::registration::active_registration(rt.base(), channel)?;
    if let DecisionSubmitCaller::PluginCallback { plugin } = &caller
        && plugin != &registration.plugin
    {
        return Err(OrbitError::decision_refused(
            DecisionRefusalCode::ChannelNotRegistered,
            format!(
                "decision channel `{channel}` is not bound to plugin `{plugin}`; nothing was raised"
            ),
        ));
    }
    rt.stored().ensure_coordination_task_write_permitted()?;
    let mut raised = Vec::new();
    let mut approvals = Vec::new();
    let mut warnings = Vec::new();
    let tasks = approval_candidate_tasks(rt.stored(), &mut warnings)?;
    for (status, gate) in [
        (TaskStatus::Proposed, DecisionGate::ProposedApproval),
        (TaskStatus::Review, DecisionGate::ReviewApproval),
    ] {
        for (task_id, _) in tasks
            .iter()
            .filter(|(_, task_status)| *task_status == status)
        {
            if let Some(Some((request, fresh))) = task_bundle_scan_result(
                raise_approval_decision_request(rt, task_id, gate),
                &mut warnings,
            )? {
                if fresh {
                    raised.push(request.clone());
                }
                approvals.push(request);
            }
        }
    }
    let horizon = chrono::Utc::now() + chrono::Duration::hours(DECISION_DIGEST_EXPIRY_WINDOW_HOURS);
    let mut listing = list_decision_requests_with_warnings(rt, None, None, false)?;
    listing
        .requests
        .retain(|request| request.awaits_operator() && !request.gate.is_retired());
    for warning in listing.warnings {
        if !warnings.contains(&warning) {
            warnings.push(warning);
        }
    }
    let plugin_tasks: BTreeSet<String> = listing
        .requests
        .iter()
        .filter(|request| request.gate == DecisionGate::PluginRequest)
        .map(|request| request.task_id.clone())
        .collect();
    approvals.retain(|request| !plugin_tasks.contains(&request.task_id));
    raised.retain(|request| !plugin_tasks.contains(&request.task_id));
    let expiring: Vec<DecisionRequest> = listing
        .requests
        .into_iter()
        .filter(|request| {
            request.expires_at <= horizon
                && request.gate != DecisionGate::ModelAnswerReview
                && !(matches!(
                    request.gate,
                    DecisionGate::ProposedApproval | DecisionGate::ReviewApproval
                ) && plugin_tasks.contains(&request.task_id))
        })
        .collect();
    let mut requests = approvals;
    for request in &expiring {
        if !requests.iter().any(|carried| carried.id == request.id) {
            requests.push(request.clone());
        }
    }
    requests.sort_by(|a, b| (a.raised_at, &a.id).cmp(&(b.raised_at, &b.id)));
    let now = chrono::Utc::now();
    let filter = NoticeListFilter {
        isolate_unreadable: true,
        status: NoticeStatusFilter::All,
        include_global: true,
        all_workspaces: false,
        limit: None,
        ..Default::default()
    };
    let listing = list_notices(rt.stored(), &filter)?;
    warnings.extend(listing.degraded);
    let notices = select_standing_notices(listing.notices, now)
        .into_iter()
        .map(|notice| DecisionDigestNotice {
            id: notice.id,
            title: notice.title,
            workspace: notice.workspace,
            linked_task: notice.linked_task,
            age_seconds: now
                .signed_duration_since(notice.opened_at)
                .num_seconds()
                .max(0) as u64,
        })
        .collect();
    Ok(DecisionDigest {
        requests,
        raised,
        expiring,
        notices,
        warnings,
    })
}

/// Candidate `(task_id, status)` pairs for approval request raising.
///
/// Uses task metadata on the indexed path. When index fallback hits a corrupt
/// bundle, enumerates registered task ids and reads each task's envelope
/// individually inside [`task_bundle_scan_result`] so one damaged bundle never
/// prevents healthy proposals or reviews from appearing in the digest.
fn approval_candidate_tasks(
    rt: &Stored,
    warnings: &mut Vec<String>,
) -> Result<Vec<(String, TaskStatus)>, OrbitError> {
    match task::list_task_metadata(rt) {
        Ok(tasks) => Ok(tasks
            .into_iter()
            .filter(|task| matches!(task.status, TaskStatus::Proposed | TaskStatus::Review))
            .map(|task| (task.id, task.status))
            .collect()),
        Err(OrbitError::TaskBundleCorrupt { .. })
            if !rt.task().held_by_owner() && rt.task().reads_visible() =>
        {
            let mut candidates = Vec::new();
            for id in rt.stores().tasks().registered_task_bundle_ids()? {
                let single = BTreeSet::from([id]);
                let Some(tasks) = task_bundle_scan_result(
                    task::list_task_metadata_for_ids(rt, &single),
                    warnings,
                )?
                else {
                    continue;
                };
                for task in tasks {
                    if matches!(task.status, TaskStatus::Proposed | TaskStatus::Review) {
                        candidates.push((task.id, task.status));
                    }
                }
            }
            Ok(candidates)
        }
        Err(error) => Err(error),
    }
}

/// The one open approval request for `task_id`'s current binding on
/// `gate`, raising it (`raised_by: digest`) when the binding has
/// none. The second element says whether this call raised it.
/// `None` when the task left the gate's status; the caller has
/// already checked the channel is enabled.
fn raise_approval_decision_request(
    rt: &Run,
    task_id: &str,
    gate: DecisionGate,
) -> Result<Option<(DecisionRequest, bool)>, OrbitError> {
    let mut outcome: Option<(DecisionRequest, bool)> = None;
    rt.stored()
        .stores()
        .tasks()
        .with_task_write_lock(task_id, &mut || {
            let task = task::get_task(rt.stored(), task_id)?;
            let expected = match gate {
                DecisionGate::ProposedApproval => TaskStatus::Proposed,
                DecisionGate::ReviewApproval => TaskStatus::Review,
                DecisionGate::BlockTriage
                | DecisionGate::PilotAdmission
                | DecisionGate::AgentRequest
                | DecisionGate::ActRequest
                | DecisionGate::ModelAnswerReview
                | DecisionGate::ResidentAuthority
                | DecisionGate::ScriptGrant
                | DecisionGate::PluginRequest
                | DecisionGate::ConsensusCall
                | DecisionGate::ConsensusDecision => {
                    return Ok(());
                }
            };
            if task.status != expected || has_open_plugin_decision(rt.stored(), &task)? {
                return Ok(());
            }
            let candidate = if gate == DecisionGate::ReviewApproval {
                current_candidate_identity(&task::get_task_history(rt.stored(), task_id)?)
            } else {
                None
            };
            let binding = DecisionBinding::for_task(&task, candidate);
            let existing = get_task_decision_requests(rt, task_id)?
                .into_iter()
                .find(|request| {
                    request.gate == gate
                        && request.binding == binding
                        && request.state == DecisionRequestState::Open
                });
            if let Some(existing) = existing {
                outcome = Some((existing, false));
                return Ok(());
            }
            let request = DecisionRequest::new(
                task_id.to_string(),
                gate,
                gate.approval_answers(),
                binding,
                "digest".to_string(),
                chrono::Utc::now(),
            )
            .with_category(&rt.base().workspace_id()?);
            rt.stored().stores().task_records().update(
                task_id,
                TaskRecordUpdateParams {
                    actor: SYSTEM_ACTOR_LABEL.to_string(),
                    append_history: vec![request.history_entry(SYSTEM_ACTOR_LABEL)],
                    ..Default::default()
                },
            )?;
            let stored = get_task_decision_requests(rt, task_id)?
                .into_iter()
                .find(|candidate| candidate.id == request.id)
                .unwrap_or(request);
            outcome = Some((stored, true));
            Ok(())
        })?;
    Ok(outcome)
}
