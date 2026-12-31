use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::task::{
    DecisionActState, DecisionGate, DecisionRequest, DecisionRequestState, NO_DRAIN_TAG, Task,
    TaskComment, TaskHistoryEntry, TaskStatus,
};
use orbit_types::tool::{AttentionKind, ToolSessionContext};
use serde_json::json;
use std::collections::BTreeMap;
use std::ops::ControlFlow;
use std::time::{Duration, Instant};

use super::held_ready::{DependencyReadiness, held_ready_item};
use super::merge_settlement::merge_settlement_refused_item;
use super::parked_lock::read_parked_locks;
use super::provider_limit_wait::read_provider_limit_waits;
use super::stalled_review::read_stalled_reviews;
use super::subject::{self, Subject};
use super::{AttentionCandidates, AttentionSourceContext, ProviderRead, SharedOpenTasks, item};
use crate::app::attention::ATTENTION_SOURCE_TIMEOUT_SECONDS;
use crate::app::attention::drain_keeper_source::drain_keeper_items;
use crate::app::attention::notice_source::{
    friction_attention_items, notice_attention_items, resident_stalled_items,
};
use crate::app::attention::partial::ReadProgress;
use crate::app::attention::routine_source::routine_tripped_items;
use crate::app::task;
use crate::app::task::TaskRow;
use crate::app::task::pilot::observe_task_pilot_comments;
use crate::runtime::Stored;

struct PreparedTaskCandidates<'a> {
    tasks: &'a [Task],
    dependencies: Option<DependencyReadiness>,
    wants_decisions: bool,
    wants_acts: bool,
    wants_act_failures: bool,
}

struct HydratedTaskSubject {
    task: Task,
    comments: Vec<TaskComment>,
    history: Vec<TaskHistoryEntry>,
    requests: Vec<DecisionRequest>,
}

impl SharedOpenTasks {
    pub(in crate::app::attention) fn get(&self, runtime: &Stored) -> Result<&[Task], OrbitError> {
        match self
            .cell
            .get_or_init(|| task::observe_open_task_metadata(runtime).map_err(|e| e.to_string()))
        {
            Ok(tasks) => Ok(tasks),
            Err(message) => Err(OrbitError::Store(message.clone())),
        }
    }
}

/// The non-repairing claim inspection's pending-commit refusal, when one
/// is pending. Task hydration reads (`get_task`, comments, history,
/// artifacts) settle a pending commit as a side effect, so an
/// observational attention read must degrade rather than reach them while
/// a commit awaits an ordinary operational read.
pub(in crate::app::attention) fn pending_commit_message(runtime: &Stored) -> Option<String> {
    if !runtime.task().reads_visible() {
        return None;
    }
    match task::inspect_live_execution_claims(runtime) {
        Err(error) if error.to_string().contains("pending commit") => Some(error.to_string()),
        _ => None,
    }
}

/// Read every task-level and record source of `context`'s workspace.
/// `session` is the caller's, under which a live provider read runs. Each
/// source that is done is published to `progress`; the caller publishes the
/// task kinds derived together at the end.
pub(in crate::app::attention) fn read_attention_sources(
    context: &AttentionSourceContext<'_>,
    open_tasks: &SharedOpenTasks,
    session: &ToolSessionContext,
    provider_read: ProviderRead,
    progress: &ReadProgress,
    operator: bool,
) -> Result<AttentionCandidates, OrbitError> {
    let mut result = AttentionCandidates::default();
    if read_non_task_and_guard_sources(context, open_tasks, &mut result, progress).is_break() {
        return Ok(result);
    }
    let Some(candidates) = prepare_task_candidates(
        context,
        open_tasks,
        session,
        provider_read,
        &mut result,
        progress,
    )?
    else {
        return Ok(result);
    };
    derive_task_attention_items(context, &candidates, operator, &mut result);
    Ok(result)
}

fn read_non_task_and_guard_sources(
    context: &AttentionSourceContext<'_>,
    open_tasks: &SharedOpenTasks,
    result: &mut AttentionCandidates,
    progress: &ReadProgress,
) -> ControlFlow<()> {
    use AttentionKind as K;
    let AttentionSourceContext {
        runtime,
        workspace,
        host,
        filter,
        now,
    } = *context;
    // Kinds whose sources later slices own are accepted by name and reported
    // as unreadable, never as an empty all-clear. `host_unhealthy` is read by
    // the caller, beside these task-level sources.
    for kind in filter
        .kinds
        .iter()
        .filter(|kind| !AttentionKind::DEFAULT_NAMES.contains(&kind.as_str()))
    {
        result.degraded.push(item::workspace_degraded(
            workspace,
            kind.as_str(),
            "source_unavailable",
            "This source belongs to a later attention slice and is not implemented on this host",
        ));
        progress.publish(result, [*kind]);
    }
    // routine_tripped reads this host's scheduler store, never task records,
    // so a pending task commit does not hold it.
    if filter.selected(K::RoutineTripped) {
        let started = Instant::now();
        match routine_tripped_items(runtime.stored(), workspace, host, now) {
            Ok(items) => result.items.extend(items),
            Err(error) => result.degraded.push(item::workspace_degraded(
                workspace,
                K::RoutineTripped.as_str(),
                "source_unavailable",
                error.to_string(),
            )),
        }
        result
            .timings
            .insert("routine_tripped".into(), started.elapsed().as_micros());
        progress.publish(result, [K::RoutineTripped]);
    }
    // A pending task commit makes every task-backed source unreadable
    // without recovery: degrade them instead of letting selection or
    // hydration settle the journal. Notice, resident and task-level
    // sources all read task records, so they share this refusal.
    // Friction is the exception: its workspace-partitioned store reads no
    // task records, so it is read (or degraded on error) before returning
    // rather than silently omitted behind the pending guard.
    if let Some(message) = pending_commit_message(runtime.stored()) {
        for kind in filter.kinds.iter().copied().filter(|kind| {
            *kind == K::NoticeOpen
                || *kind == K::ResidentStalled
                || *kind == K::DrainPaused
                || *kind == K::DrainBreakerOpen
                || AttentionKind::TASK_LEVEL_NAMES.contains(&kind.as_str())
        }) {
            result.degraded.push(item::workspace_degraded(
                workspace,
                kind.as_str(),
                "source_unavailable",
                message.clone(),
            ));
        }
        read_friction_untriaged(context, result);
        return ControlFlow::Break(());
    }
    // notice_open is derived only on the home owner: a replica's notice
    // store is not authoritative, so it degrades like the task kinds.
    if filter.selected(K::NoticeOpen) {
        let started = Instant::now();
        if runtime.stored().task().reads_visible() {
            match notice_attention_items(runtime.stored(), workspace, host, now) {
                Ok(items) => result.items.extend(items),
                Err(error) => result.degraded.push(item::workspace_degraded(
                    workspace,
                    K::NoticeOpen.as_str(),
                    "source_unavailable",
                    error.to_string(),
                )),
            }
        } else if !filter.candidate_read {
            result.degraded.push(item::workspace_degraded(
                workspace,
                K::NoticeOpen.as_str(),
                "source_unavailable",
                "Notices on a replica are not authoritative; read the workspace owner",
            ));
        }
        result
            .timings
            .insert("notice_open".into(), started.elapsed().as_micros());
        progress.publish(result, [K::NoticeOpen]);
    }
    // resident_stalled reads the owner's task records, like the task kinds.
    if filter.selected(K::ResidentStalled) {
        let started = Instant::now();
        let read = if runtime.stored().task().reads_visible() {
            resident_stalled_items(runtime, workspace, host, now, open_tasks)
                .map_err(|error| error.to_string())
        } else {
            Err("Task records on a replica are not authoritative; read the workspace owner".into())
        };
        match read {
            Ok(items) => result.items.extend(items),
            // The aggregator's candidate read asks the owner; a replica stays silent.
            Err(_) if filter.candidate_read && !runtime.stored().task().reads_visible() => {}
            Err(message) => result.degraded.push(item::workspace_degraded(
                workspace,
                K::ResidentStalled.as_str(),
                "source_unavailable",
                message,
            )),
        }
        result
            .timings
            .insert("resident_stalled".into(), started.elapsed().as_micros());
        progress.publish(result, [K::ResidentStalled]);
    }
    // friction_untriaged is derived only on the home owner: a replica's
    // friction store is not authoritative, so it degrades like the task kinds.
    read_friction_untriaged(context, result);
    progress.publish(result, [K::FrictionUntriaged]);
    // [ORB-25991] The standing-drain keeper's items exist only while it is
    // enabled, and only the owner reports them; off, nothing is read.
    let keeper_kinds = (
        filter.selected(K::DrainPaused),
        filter.selected(K::DrainBreakerOpen),
    );
    if keeper_kinds.0 || keeper_kinds.1 {
        let started = Instant::now();
        match drain_keeper_items(runtime.host(), workspace, host, keeper_kinds, now) {
            Ok(items) => result.items.extend(items),
            Err(error) => {
                for (selected, kind) in [
                    (keeper_kinds.0, K::DrainPaused),
                    (keeper_kinds.1, K::DrainBreakerOpen),
                ] {
                    if selected {
                        result.degraded.push(item::workspace_degraded(
                            workspace,
                            kind.as_str(),
                            "source_unavailable",
                            error.to_string(),
                        ));
                    }
                }
            }
        }
        result
            .timings
            .insert("standing_drain".into(), started.elapsed().as_micros());
        progress.publish(result, [K::DrainPaused, K::DrainBreakerOpen]);
    }
    ControlFlow::Continue(())
}

fn read_friction_untriaged(context: &AttentionSourceContext<'_>, result: &mut AttentionCandidates) {
    let AttentionSourceContext {
        runtime,
        workspace,
        host,
        filter,
        now,
    } = *context;
    if !filter.selected(AttentionKind::FrictionUntriaged) {
        return;
    }
    let started = Instant::now();
    if runtime.stored().task().reads_visible() {
        match friction_attention_items(runtime.stored(), workspace, host, now) {
            Ok(items) => result.items.extend(items),
            Err(error) => result.degraded.push(item::workspace_degraded(
                workspace,
                AttentionKind::FrictionUntriaged.as_str(),
                "source_unavailable",
                error.to_string(),
            )),
        }
    } else if !filter.candidate_read {
        result.degraded.push(item::workspace_degraded(
            workspace,
            AttentionKind::FrictionUntriaged.as_str(),
            "source_unavailable",
            "Friction records on a replica are not authoritative; read the workspace owner",
        ));
    }
    result
        .timings
        .insert("friction_untriaged".into(), started.elapsed().as_micros());
}

fn prepare_task_candidates<'a>(
    context: &AttentionSourceContext<'_>,
    open_tasks: &'a SharedOpenTasks,
    session: &ToolSessionContext,
    provider_read: ProviderRead,
    result: &mut AttentionCandidates,
    progress: &ReadProgress,
) -> Result<Option<PreparedTaskCandidates<'a>>, OrbitError> {
    use AttentionKind as K;
    let AttentionSourceContext {
        runtime,
        workspace,
        filter,
        ..
    } = *context;
    let task_kinds = filter
        .kinds
        .iter()
        .copied()
        .filter(|kind| AttentionKind::TASK_LEVEL_NAMES.contains(&kind.as_str()))
        .collect::<Vec<_>>();
    if task_kinds.is_empty() {
        return Ok(None);
    }
    if !runtime.stored().task().reads_visible() {
        // A replica is not authoritative for task, decision or review
        // records. On the aggregator's candidate read the owner reports them,
        // so the replica stays silent; a direct read says where to look.
        if !filter.candidate_read {
            for kind in task_kinds {
                result.degraded.push(item::workspace_degraded(
                    workspace,
                    kind.as_str(),
                    "source_unavailable",
                    "Task records on a replica are not authoritative; read the workspace owner",
                ));
            }
        }
        return Ok(None);
    }
    let started = Instant::now();
    let tasks: &[Task] = open_tasks.get(runtime.stored())?;
    result
        .timings
        .insert("task_index".into(), started.elapsed().as_micros());
    if filter.selected(K::ReviewDeliveryStalled) {
        read_stalled_reviews(context, tasks, session, provider_read, result);
        progress.publish(result, [K::ReviewDeliveryStalled]);
    }
    if filter.selected(K::ProviderLimitWait) {
        read_provider_limit_waits(context, tasks, result);
        progress.publish(result, [K::ProviderLimitWait]);
    }
    if filter.selected(K::ParkedLock) {
        read_parked_locks(context, tasks, result);
        progress.publish(result, [K::ParkedLock]);
    }
    let wants_decisions = filter.selected(K::DecisionOpen);
    let wants_acts = filter.selected(K::ActOpen);
    let wants_act_failures = filter.selected(K::ActFailed);
    // `held_ready` and the cause of a `blocked` item read the dependency
    // projection admission reads, once.
    let dependencies = if filter.selected(K::HeldReady) || filter.selected(K::Blocked) {
        match task::observe_dependency_status_index(runtime.stored(), tasks)
            .map(DependencyReadiness::new)
        {
            Ok(dependencies) => Some(dependencies),
            Err(error) => {
                if filter.selected(K::HeldReady) {
                    result.degraded.push(item::workspace_degraded(
                        workspace,
                        K::HeldReady.as_str(),
                        "source_unavailable",
                        error.to_string(),
                    ));
                }
                if filter.selected(K::Blocked) {
                    // A blocked item is still returned, but without the
                    // dependency read its cause is incomplete; an absent
                    // `cause.dependencies` would otherwise read as "no
                    // unfinished dependency".
                    result.degraded.push(item::workspace_degraded(
                        workspace,
                        K::Blocked.as_str(),
                        "source_unavailable",
                        format!("Blocked causes are incomplete: {error}"),
                    ));
                }
                tracing::warn!(%error, "attention could not read dependency statuses");
                None
            }
        }
    } else {
        None
    };
    Ok(Some(PreparedTaskCandidates {
        tasks,
        dependencies,
        wants_decisions,
        wants_acts,
        wants_act_failures,
    }))
}

fn derive_task_attention_items(
    context: &AttentionSourceContext<'_>,
    candidates: &PreparedTaskCandidates<'_>,
    operator: bool,
    result: &mut AttentionCandidates,
) {
    use AttentionKind as K;
    let PreparedTaskCandidates {
        tasks,
        ref dependencies,
        wants_decisions,
        wants_acts,
        wants_act_failures,
    } = *candidates;
    let dependencies = dependencies.as_ref();
    let wants_any_decision = wants_decisions || wants_acts || wants_act_failures;
    let AttentionSourceContext {
        runtime,
        workspace,
        host,
        filter,
        now,
    } = *context;
    let mut elapsed = BTreeMap::<String, Duration>::new();
    for metadata in tasks {
        if metadata.status.is_terminal() {
            continue;
        }
        let held = filter.selected(K::HeldReady)
            && dependencies.is_some()
            && metadata.tags.iter().any(|tag| tag == NO_DRAIN_TAG);
        let candidate_kind = match metadata.status {
            TaskStatus::Proposed => vec![K::PilotWarning, K::PilotHold],
            TaskStatus::Backlog if held => vec![K::PilotHold, K::HeldReady, K::FinalRecoveryWait],
            TaskStatus::Backlog => vec![K::PilotHold, K::FinalRecoveryWait],
            TaskStatus::Blocked => vec![K::Blocked],
            TaskStatus::Review => vec![K::ReviewWaiting, K::MergeSettlementRefused],
            _ => vec![],
        };
        if !wants_any_decision && !candidate_kind.iter().any(|kind| filter.selected(*kind)) {
            continue;
        }
        let selected = candidate_kind
            .into_iter()
            .filter(|kind| {
                filter.selected(*kind)
                    || (wants_decisions
                        && !matches!(
                            kind,
                            K::PilotWarning
                                | K::HeldReady
                                | K::FinalRecoveryWait
                                | K::MergeSettlementRefused
                        ))
            })
            .collect::<Vec<_>>();
        let needs_decisions = wants_any_decision
            || selected.iter().any(|kind| {
                !matches!(
                    kind,
                    K::PilotWarning
                        | K::HeldReady
                        | K::FinalRecoveryWait
                        | K::MergeSettlementRefused
                )
            });
        let HydratedTaskSubject {
            task,
            comments,
            history,
            requests,
        } = match hydrate_task_subject(context, metadata, &selected, needs_decisions) {
            Ok(records) => records,
            Err(error) => {
                for kind in selected
                    .iter()
                    .copied()
                    .chain(wants_decisions.then_some(K::DecisionOpen))
                    .chain(wants_acts.then_some(K::ActOpen))
                    .chain(wants_act_failures.then_some(K::ActFailed))
                {
                    result.degraded.push(item::workspace_degraded(
                        workspace,
                        kind.as_str(),
                        "source_unavailable",
                        format!("{}: {error}", metadata.id),
                    ));
                }
                continue;
            }
        };
        let subject = Subject {
            runtime,
            task: &task,
            workspace,
            host,
            now,
        };
        let mut folded = Vec::new();
        for kind in selected {
            let gate = match kind {
                K::PilotHold => Some(DecisionGate::PilotAdmission),
                K::Blocked => Some(DecisionGate::BlockTriage),
                K::ReviewWaiting => Some(DecisionGate::ReviewApproval),
                _ => None,
            };
            let request = gate.and_then(|gate| {
                requests
                    .iter()
                    .find(|request| {
                        request.gate == DecisionGate::PluginRequest
                            && request.plugin_apply.as_ref().is_some_and(|apply| {
                                !task::is_plugin_decision_holder(&task, &apply.plugin)
                            })
                    })
                    .or_else(|| requests.iter().find(|request| request.gate == gate))
            });
            let spent = elapsed.entry(kind.as_str().into()).or_default();
            if *spent >= Duration::from_secs(ATTENTION_SOURCE_TIMEOUT_SECONDS) {
                if !result
                    .degraded
                    .iter()
                    .any(|entry| entry.kind == kind.as_str() && entry.code == "source_timeout")
                {
                    result.degraded.push(item::workspace_degraded(
                        workspace,
                        kind.as_str(),
                        "source_timeout",
                        "Source read budget exhausted",
                    ));
                }
                continue;
            }
            let started = Instant::now();
            let derived = match (kind, dependencies) {
                (K::HeldReady, Some(dependencies)) => {
                    Ok(
                        held_ready_item(&subject, &history, dependencies).map(|(item, state)| {
                            item::finalize_attention_item(item, state, None, &subject, false)
                        }),
                    )
                }
                (K::FinalRecoveryWait, _) => final_recovery_wait_item(&subject, &history),
                (K::MergeSettlementRefused, _) => merge_settlement_refused_item(&subject, &history),
                _ => subject::derive_subject_kind(
                    &subject,
                    kind,
                    &subject::SubjectInputs {
                        comments: &comments,
                        history: &history,
                        request,
                        tasks,
                        dependencies,
                        operator,
                    },
                ),
            };
            match derived {
                Ok(Some(item)) => {
                    if let Some(request) = request {
                        folded.push(request.id.clone());
                    }
                    if filter.selected(kind) {
                        result.items.push(item);
                    }
                }
                Ok(None) => {}
                Err(error) => result.degraded.push(item::workspace_degraded(
                    workspace,
                    kind.as_str(),
                    "source_unavailable",
                    format!("{}: {error}", task.id),
                )),
            }
            *spent += started.elapsed();
        }
        if wants_decisions {
            let started = Instant::now();
            for request in requests.iter().filter(|request| {
                request.gate != DecisionGate::ActRequest
                    && !request.gate.is_retired()
                    && request.awaits_operator()
                    && !folded.contains(&request.id)
            }) {
                let item = subject.item_for(
                    K::DecisionOpen,
                    &json!(request.id),
                    request.raised_at,
                    request.summary.as_deref().unwrap_or(&task.title),
                    json!({"gate": request.gate}),
                    subject.show_next(),
                );
                result.items.push(item::finalize_attention_item(
                    item,
                    json!({"request_id": request.id}),
                    Some(request),
                    &subject,
                    false,
                ));
            }
            *elapsed.entry("decision_open".into()).or_default() += started.elapsed();
        }
        if wants_acts {
            let started = Instant::now();
            for request in requests.iter().filter(|request| {
                request.gate == DecisionGate::ActRequest && request.awaits_operator()
            }) {
                let act_count: usize = request.answers.iter().map(|answer| answer.acts.len()).sum();
                let (question, target_task) =
                    task::attention_act_summary(subject.runtime.host(), tasks, request);
                let mut detail = json!({
                    "gate": request.gate,
                    "act_count": act_count,
                    "question": question,
                });
                if let Some((target_id, target_title)) = target_task {
                    detail["target_task"] = json!({
                        "id": target_id,
                        "title": target_title,
                    });
                }
                if let Some(filer) = &request.filer {
                    detail["filer"] = json!(filer);
                }
                let item = subject.item_for(
                    K::ActOpen,
                    &json!(request.id),
                    request.raised_at,
                    request.summary.as_deref().unwrap_or(&task.title),
                    detail,
                    subject.show_next(),
                );
                result.items.push(item::finalize_attention_item(
                    item,
                    json!({"request_id": request.id}),
                    Some(request),
                    &subject,
                    false,
                ));
            }
            *elapsed.entry("act_open".into()).or_default() += started.elapsed();
        }
        if wants_act_failures {
            let started = Instant::now();
            for request in requests
                .iter()
                .filter(|request| request.allowed_run_failed())
            {
                let Some(resolution) = request.resolution.as_ref() else {
                    continue;
                };
                let mut detail = json!({"gate": request.gate});
                if let Some(allowed) = &resolution.allowed {
                    detail["entry"] = json!(allowed.entry);
                    detail["words"] = json!(allowed.words);
                }
                if let Some(row) = resolution.act_apply.as_ref().and_then(|apply| {
                    apply.rows.iter().find(|row| {
                        matches!(
                            row.state,
                            DecisionActState::Failed | DecisionActState::Unknown
                        )
                    })
                }) {
                    detail["state"] = json!(row.state.as_str());
                    if let Some(run_id) = &row.run_id {
                        detail["run_id"] = json!(run_id);
                    }
                    if let Some(code) = &row.code {
                        detail["code"] = json!(code);
                    }
                }
                if let Some(filer) = &request.filer {
                    detail["filer"] = json!(filer);
                }
                let item = subject.item_for(
                    K::ActFailed,
                    &json!(request.id),
                    resolution.answered_at,
                    request.summary.as_deref().unwrap_or(&task.title),
                    detail,
                    subject.show_next(),
                );
                result.items.push(item::finalize_attention_item(
                    item,
                    json!({"request_id": request.id}),
                    Some(request),
                    &subject,
                    false,
                ));
            }
            *elapsed.entry("act_failed".into()).or_default() += started.elapsed();
        }
    }
    result.timings.extend(
        elapsed
            .into_iter()
            .map(|(kind, elapsed)| (kind, elapsed.as_micros())),
    );
}

fn final_recovery_wait_item(
    subject: &Subject<'_>,
    history: &[TaskHistoryEntry],
) -> Result<Option<orbit_types::tool::AttentionItem>, OrbitError> {
    let Some(wait) = task::recovery_wait_in(subject.runtime, subject.task, history, subject.now)?
    else {
        return Ok(None);
    };
    let detail = json!({"after": wait.after, "reason": wait.reason, "expires_at": wait.expires_at});
    let item = subject.item(
        AttentionKind::FinalRecoveryWait,
        wait.since,
        &wait.detail(),
        detail.clone(),
        subject.show_next(),
    );
    Ok(Some(item::finalize_attention_item(
        item, detail, None, subject, false,
    )))
}

fn hydrate_task_subject(
    context: &AttentionSourceContext<'_>,
    metadata: &Task,
    selected: &[AttentionKind],
    needs_decisions: bool,
) -> Result<HydratedTaskSubject, OrbitError> {
    // Revision-bound decisions hash description and acceptance criteria;
    // bodyless index metadata cannot establish an effective request.
    // One listed (settled, lightweight) bundle read per candidate task
    // supplies the full task, its comments and its history together,
    // replacing the former canonical `get_task` + pilot-comments +
    // history reads. A missing settled row degrades exactly as the
    // former `get_task` not-found did.
    let row = task::observe_listed_task_row(context.runtime.stored(), &metadata.id)?
        .ok_or_else(|| OrbitError::not_found(NotFoundKind::Task, metadata.id.clone()))?;
    let TaskRow {
        task,
        comments: raw_comments,
        history: row_history,
        ..
    } = row;
    let comments =
        observe_task_pilot_comments(context.runtime.stored(), &metadata.id, &raw_comments)?;
    let requests = if needs_decisions {
        task::task_decision_requests_in(
            context.runtime,
            &task,
            &row_history,
            &comments,
            context.now,
        )?
        .into_iter()
        .filter(|request| {
            request.state == DecisionRequestState::Open || request.allowed_run_failed()
        })
        .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let history = if needs_decisions
        || selected.contains(&AttentionKind::HeldReady)
        || selected.contains(&AttentionKind::FinalRecoveryWait)
        || selected.contains(&AttentionKind::MergeSettlementRefused)
    {
        row_history
    } else {
        Vec::new()
    };
    Ok(HydratedTaskSubject {
        task,
        comments,
        history,
        requests,
    })
}
