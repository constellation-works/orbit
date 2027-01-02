use chrono::{DateTime, Duration, Utc};
use orbit_common::{NotFoundKind, OrbitError};
use orbit_store::RegisteredTaskResolution;
use orbit_types::record::RESIDENT_NOTICE_KEY_PREFIX;
use orbit_types::task::{DecisionRequest, Task, TaskComment, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    RESIDENT_MANDATE_ARTIFACT, RESIDENT_TAG, ResidentCheckpoint, ResidentComment, ResidentMandate,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use super::intervention::{self, Interventions};
use super::report::MetricsReportKind;
use super::{report, window};
use crate::app::resident::due;
use crate::app::resident::read::resident_view;
use crate::app::run::activity_invocation_evidence;
use crate::app::task;
use crate::runtime::Run;
use crate::runtime::Stored;

/// Action kinds whose subject is a standing warn's dedupe key: the warn, its
/// `warn-covered` record and its `warn-escalation`.
const STANDING_WARN_ACTION_KINDS: [&str; 3] = ["warn", "warn-covered", "warn-escalation"];

/// How one referenced task resolved for the metrics read.
enum MetricsReference {
    /// In this workspace: comments, history and decision requests count.
    Local,
    /// Held by another workspace registered on this machine: history and
    /// decision requests count; comments are not readable across workspaces.
    Foreign {
        task: Box<Task>,
        history: Vec<TaskHistoryEntry>,
        workspace: Option<String>,
    },
    /// No registered workspace holds it (or the id is malformed).
    Unreachable { reason: &'static str },
}

/// One mandate's (or one baseline task's) four measures over the window.
pub(super) struct MeasureInputs {
    pub(super) cycles: Vec<Value>,
    pub(super) warning_actions: usize,
    pub(super) warning_keys: BTreeSet<String>,
    pub(super) interventions: Interventions,
    pub(super) escalations: Vec<orbit_types::task::DecisionRequest>,
    pub(super) reversed: usize,
    pub(super) reversal_total: usize,
    pub(super) reversed_subjects: Vec<String>,
    pub(super) crashed: usize,
    pub(super) recovery_seconds: Vec<f64>,
    pub(super) recovery_slot_minutes: f64,
    pub(super) repeated_actions: usize,
    pub(super) recovery_interventions: usize,
    pub(super) has_checkpoints: bool,
    /// References read through their registered owner workspace.
    pub(super) foreign_references: Vec<Value>,
    /// References no registered workspace could supply.
    pub(super) unreachable_references: Vec<Value>,
}

/// `orbit.resident.metrics`: per-mandate measures, workspace totals and
/// an optional interactive baseline. Read-only.
pub fn resident_metrics(
    rt: &Run,
    mandate: Option<&str>,
    since: Option<&str>,
    baseline: Option<&str>,
) -> Result<Value, OrbitError> {
    let now = Utc::now();
    let start = window::parse_window_start(since, now)?;
    let window_days = ((now - start).num_seconds().max(0) as f64 / 86_400.0)
        .ceil()
        .max(1.0);
    let window = json!({
        "since": since,
        "start": start,
        "end": now,
        "days": window_days,
    });

    let explicit_mandate = mandate.map(str::trim).filter(|value| !value.is_empty());
    let mut mandate_ids: Vec<String> = Vec::new();
    if let Some(task_id) = explicit_mandate {
        let task = task::get_task(rt.stored(), task_id)?;
        if task::get_task_artifact(rt.stored(), &task.id, RESIDENT_MANDATE_ARTIFACT)?.is_some() {
            mandate_ids.push(task.id.to_string());
        }
    } else if baseline.is_none() {
        for task in task::list_task_metadata(rt.stored())? {
            if task.tags.iter().any(|tag| tag == RESIDENT_TAG)
                && task::get_task_artifact(rt.stored(), &task.id, RESIDENT_MANDATE_ARTIFACT)?
                    .is_some()
            {
                mandate_ids.push(task.id.to_string());
            }
        }
        mandate_ids.sort();
        mandate_ids.dedup();
    }

    let mut mandates = Vec::new();
    let mut totals = MeasureInputs {
        cycles: Vec::new(),
        warning_actions: 0,
        warning_keys: BTreeSet::new(),
        interventions: Interventions::default(),
        escalations: Vec::new(),
        reversed: 0,
        reversal_total: 0,
        reversed_subjects: Vec::new(),
        crashed: 0,
        recovery_seconds: Vec::new(),
        recovery_slot_minutes: 0.0,
        repeated_actions: 0,
        recovery_interventions: 0,
        has_checkpoints: false,
        foreign_references: Vec::new(),
        unreachable_references: Vec::new(),
    };
    let mut mandate_days = 0.0f64;
    for task_id in &mandate_ids {
        let task = task::get_task(rt.stored(), task_id)?;
        let history = task::get_task_history(rt.stored(), task_id)?;
        let comments = task::get_task_comments(rt.stored(), task_id)?;
        let manifest_created_at = task::get_task_artifact_manifest(rt.stored(), task_id)?
            .into_iter()
            .find(|file| file.path == RESIDENT_MANDATE_ARTIFACT)
            .map(|file| file.created_at);
        let parsed_mandate =
            task::get_task_artifact(rt.stored(), task_id, RESIDENT_MANDATE_ARTIFACT)?
                .and_then(|artifact| ResidentMandate::parse(&artifact.content).ok());
        let activated_at =
            window::mandate_activated_at(&task, &history, &comments, manifest_created_at);
        let ended_at = window::mandate_ended_at(&task, &history, parsed_mandate.as_ref(), now);
        if explicit_mandate.is_none()
            && (ended_at.is_some_and(|end| end < start) || activated_at > now)
        {
            continue;
        }
        let span_start = activated_at.max(start);
        let span_end = ended_at.map_or(now, |end| end.min(now));
        let days = window::active_days(span_start, span_end);
        mandate_days += days;
        let inputs = measure_task(rt, task_id, span_start, span_end, now)?;
        totals.reversed += inputs.reversed;
        totals.reversal_total += inputs.reversal_total;
        totals.crashed += inputs.crashed;
        totals.recovery_seconds.extend(&inputs.recovery_seconds);
        totals.recovery_slot_minutes += inputs.recovery_slot_minutes;
        totals.repeated_actions += inputs.repeated_actions;
        totals.recovery_interventions += inputs.recovery_interventions;
        totals.has_checkpoints |= inputs.has_checkpoints;
        mandates.push(report::mandate_json(
            task_id,
            days,
            window_days,
            &inputs,
            MetricsReportKind::Mandate,
        ));
        totals.reversed_subjects.extend(inputs.reversed_subjects);
        totals.warning_actions += inputs.warning_actions;
        totals.warning_keys.extend(inputs.warning_keys);
        totals.cycles.extend(inputs.cycles);
        totals.interventions.extend(inputs.interventions);
        totals.escalations.extend(inputs.escalations);
        totals.foreign_references.extend(inputs.foreign_references);
        totals
            .unreachable_references
            .extend(inputs.unreachable_references);
    }

    let mut value = json!({
        "window": window,
        "mandates": mandates,
    });
    if mandate.is_some() || baseline.is_none() {
        value["totals"] = report::totals_json(window_days, mandate_days, &totals);
    }
    if let Some(baseline_id) = baseline.map(str::trim).filter(|value| !value.is_empty()) {
        let task = task::get_task(rt.stored(), baseline_id)?;
        let history = task::get_task_history(rt.stored(), &task.id)?;
        let active_start = task.created_at.max(start);
        let active_end =
            window::assignment_closed_at(&task, &history).map_or(now, |end| end.min(now));
        let days = window::active_days(active_start, active_end);
        let inputs = measure_task(rt, &task.id.to_string(), active_start, active_end, now)?;
        value["baseline"] = report::mandate_json(
            &task.id.to_string(),
            days,
            window_days,
            &inputs,
            MetricsReportKind::Baseline,
        );
    }
    Ok(value)
}

/// Resolve a task the measures reference: this workspace first, then
/// the registered owner on this machine (read-only, the dependency
/// route), else unreachable. Only a not-found or malformed id degrades
/// to unreachable; any other read failure still fails the report.
fn metrics_reference(rt: &Stored, id: &str) -> Result<MetricsReference, OrbitError> {
    match task::get_task(rt, id) {
        Ok(_) => return Ok(MetricsReference::Local),
        Err(OrbitError::NotFound {
            kind: NotFoundKind::Task,
            ..
        }) => {}
        Err(OrbitError::InvalidInput(_)) => {
            return Ok(MetricsReference::Unreachable {
                reason: "invalid_id",
            });
        }
        Err(error) => return Err(error),
    }
    let task = match task::resolve_dependency_task(rt, id)? {
        RegisteredTaskResolution::Resolved(task) => task,
        RegisteredTaskResolution::Missing => {
            return Ok(MetricsReference::Unreachable { reason: "missing" });
        }
        RegisteredTaskResolution::ForeignAuthority => {
            return Ok(MetricsReference::Unreachable {
                reason: "foreign_authority",
            });
        }
    };
    let history = task::get_dependency_history(rt, id)?.unwrap_or_default();
    let workspace = task::registered_task_workspace(rt, id)?;
    Ok(MetricsReference::Foreign {
        task,
        history,
        workspace,
    })
}

/// The four measures for one assignment task (resident or interactive),
/// bounded to `[span_start, span_end]` inside the report window ending at `now`.
fn measure_task(
    rt: &Run,
    task_id: &str,
    span_start: DateTime<Utc>,
    span_end: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<MeasureInputs, OrbitError> {
    let task = task::get_task(rt.stored(), task_id)?;
    let history = task::get_task_history(rt.stored(), task_id)?;
    let comments = task::get_task_comments(rt.stored(), task_id)?;
    let timed_checkpoints = due::checkpoints_with_times(task_id, &comments);
    let watched = metrics_watched_tasks(rt, task_id, &task, &history, &timed_checkpoints)?;
    let mut references = metrics_references(rt.stored(), task_id, &watched)?;
    let interventions =
        measure_interventions(rt.stored(), &watched, &references, span_start, span_end)?;
    let escalations = measure_escalations(
        rt,
        task_id,
        &watched,
        &mut references,
        (&comments, &timed_checkpoints),
        (span_start, span_end),
        now,
    )?;
    let (reversed, reversal_total, reversed_subjects) = measure_reversals(
        rt.stored(),
        &comments,
        &timed_checkpoints,
        &references,
        span_start,
        span_end,
    )?;
    let (
        crashed,
        recovery_seconds,
        recovery_slot_minutes,
        repeated_actions,
        recovery_interventions,
    ) = measure_recovery(
        task_id,
        &history,
        &timed_checkpoints,
        &interventions,
        span_start,
        span_end,
    );
    let (foreign_references, unreachable_references) = reference_summary(&references);
    let mut cycles = Vec::new();
    let mut warning_actions = 0;
    let mut warning_keys = BTreeSet::new();
    for (at, checkpoint) in &timed_checkpoints {
        if *at < span_start || *at > span_end {
            continue;
        }
        for action in checkpoint
            .actions
            .iter()
            .filter(|action| action.kind == "warn")
        {
            warning_actions += 1;
            warning_keys.insert(action.subject.clone());
        }
        let evidence = activity_invocation_evidence(rt.stored(), &checkpoint.run_id)?;
        let invocations: Vec<_> = evidence
            .iter()
            .filter(|row| matches!(row.activity_id.as_str(), "cycle" | "cycle_fallback"))
            .collect();
        let measured = !invocations.is_empty() && invocations.iter().all(|row| row.usage.is_some());
        let priced = measured && invocations.iter().all(|row| row.derived_cost_usd.is_some());
        let sum = |f: fn(&orbit_types::telemetry::TokenUsage) -> u64| {
            invocations
                .iter()
                .filter_map(|row| row.usage.as_ref())
                .map(f)
                .sum::<u64>()
        };
        cycles.push(json!({
            "cycle": checkpoint.cycle, "run_id": checkpoint.run_id, "outcome": checkpoint.outcome,
            "input_tokens": measured.then(|| sum(|u| u.input)),
            "output_tokens": measured.then(|| sum(|u| u.output)),
            "cache_read_tokens": measured.then(|| sum(|u| u.cache_read)),
            "cache_create_tokens": measured.then(|| sum(|u| u.cache_create)),
            "cache_create_1h_tokens": measured.then(|| sum(|u| u.cache_create_1h)),
            "cost_usd": priced.then(|| invocations.iter()
                .filter_map(|row| row.derived_cost_usd).sum::<f64>()),
        }));
    }
    Ok(MeasureInputs {
        cycles,
        warning_actions,
        warning_keys,
        interventions,
        escalations,
        reversed,
        reversal_total,
        reversed_subjects,
        crashed,
        recovery_seconds,
        recovery_slot_minutes,
        repeated_actions,
        recovery_interventions,
        has_checkpoints: !timed_checkpoints.is_empty(),
        foreign_references,
        unreachable_references,
    })
}

/// Whether an action's subject names a task the metrics resolve. A notice
/// action or subject is not a task, and a standing warn's dedupe key
/// (`resident:<mandate>:warn:<blocker>`) names its notice, not a task. A
/// `warn-escalation` of a blocked task names that task and still resolves.
fn metrics_action_targets_task(kind: &str, subject: &str) -> bool {
    if kind.starts_with("notice.") || subject.starts_with("ntc_") {
        return false;
    }
    !(STANDING_WARN_ACTION_KINDS.contains(&kind) && subject.starts_with(RESIDENT_NOTICE_KEY_PREFIX))
}

// This test-only visibility lets the sibling unit test exercise the private
// predicate without widening the production API.
#[cfg(test)]
pub(super) fn metrics_action_targets_task_for_test(kind: &str, subject: &str) -> bool {
    metrics_action_targets_task(kind, subject)
}

fn metrics_watched_tasks(
    rt: &Run,
    task_id: &str,
    task: &Task,
    history: &[TaskHistoryEntry],
    timed_checkpoints: &[(DateTime<Utc>, ResidentCheckpoint)],
) -> Result<BTreeSet<String>, OrbitError> {
    // Watched tasks: the mandate's watch plus checkpoint action subjects.
    let mut watched: BTreeSet<String> = [task_id.to_string()].into_iter().collect();
    if let Ok(view) = resident_view(rt, task.clone(), history)
        && let Ok(mandate) = &view.mandate
    {
        watched.extend(mandate.watch.tasks.iter().cloned());
        for other in due::resident_watch_tag_tasks(rt.stored(), &mandate.watch.tags)? {
            watched.insert(other.id.to_string());
        }
    }
    for (_, checkpoint) in timed_checkpoints {
        for action in &checkpoint.actions {
            if metrics_action_targets_task(&action.kind, &action.subject) {
                watched.insert(action.subject.clone());
            }
        }
    }
    for relation in &task.relations {
        watched.insert(relation.target.to_string());
    }

    Ok(watched)
}

fn metrics_references(
    rt: &Stored,
    task_id: &str,
    watched: &BTreeSet<String>,
) -> Result<BTreeMap<String, MetricsReference>, OrbitError> {
    // Every referenced task, resolved once: watched tasks plus the
    // escalation tasks gathered below.
    let mut references: BTreeMap<String, MetricsReference> = BTreeMap::new();
    for id in watched {
        if id != task_id {
            references.insert(id.clone(), metrics_reference(rt, id)?);
        }
    }
    Ok(references)
}

fn measure_interventions(
    rt: &Stored,
    watched: &BTreeSet<String>,
    references: &BTreeMap<String, MetricsReference>,
    span_start: DateTime<Utc>,
    span_end: DateTime<Utc>,
) -> Result<Interventions, OrbitError> {
    let mut interventions = Interventions::default();
    for watched_id in watched {
        let (history, comments) = match references.get(watched_id) {
            None | Some(MetricsReference::Local) => (
                task::get_task_history(rt, watched_id)?,
                task::get_task_comments(rt, watched_id)?,
            ),
            Some(MetricsReference::Foreign { history, .. }) => (history.clone(), Vec::new()),
            Some(MetricsReference::Unreachable { .. }) => continue,
        };
        interventions.record_task(watched_id, &comments, &history, (span_start, span_end));
    }
    interventions.sort_by_time();
    Ok(interventions)
}

fn measure_escalations(
    rt: &Run,
    task_id: &str,
    watched: &BTreeSet<String>,
    references: &mut BTreeMap<String, MetricsReference>,
    records: (&[TaskComment], &[(DateTime<Utc>, ResidentCheckpoint)]),
    span: (DateTime<Utc>, DateTime<Utc>),
    now: DateTime<Utc>,
) -> Result<Vec<DecisionRequest>, OrbitError> {
    let (comments, timed_checkpoints) = records;
    let (span_start, span_end) = span;
    // --- Escalation load ------------------------------------------
    let mut resident_requests = BTreeSet::new();
    for (_, checkpoint) in timed_checkpoints {
        for request in &checkpoint.requests {
            resident_requests.insert((request.task.clone(), request.decision_request.clone()));
        }
    }
    for comment in comments {
        if let Ok(ResidentComment::Request(request)) = ResidentComment::parse(&comment.message) {
            resident_requests.insert((request.task, request.decision_request));
        }
    }
    // Agent requests on watched and related tasks count implicitly.
    let mut escalation_task_ids: BTreeSet<String> = watched.clone();
    for other in task::list_task_metadata(rt.stored())? {
        if other
            .relations
            .iter()
            .any(|relation| relation.target == task_id)
        {
            escalation_task_ids.insert(other.id.to_string());
        }
    }
    // Explicitly named holders are read for the named request only; their
    // other agent requests do not become associated with this mandate.
    let holder_ids: BTreeSet<_> = escalation_task_ids
        .iter()
        .cloned()
        .chain(resident_requests.iter().map(|(task, _)| task.clone()))
        .collect();
    for id in &holder_ids {
        if id != task_id && !references.contains_key(id) {
            references.insert(id.clone(), metrics_reference(rt.stored(), id)?);
        }
    }
    let mut escalations: Vec<orbit_types::task::DecisionRequest> = Vec::new();
    let mut seen_requests: BTreeSet<String> = BTreeSet::new();
    for id in &holder_ids {
        let requests = match references.get(id) {
            None | Some(MetricsReference::Local) => task::get_task_decision_requests(rt, id)?,
            // A foreign task's requests come from its owner-read record
            // and history; its comments are not readable here.
            Some(MetricsReference::Foreign { task, history, .. }) => {
                task::task_decision_requests_in(rt, task, history, &[], now)?
            }
            Some(MetricsReference::Unreachable { .. }) => continue,
        };
        for request in requests {
            let resident_raised = resident_requests.contains(&(id.clone(), request.id.clone()))
                || request.gate == orbit_types::task::DecisionGate::AgentRequest
                    && escalation_task_ids.contains(&request.task_id)
                    && request.task_id != task_id;
            if resident_raised && seen_requests.insert(request.id.clone()) {
                escalations.push(request);
            }
        }
    }
    // A resident request record is authoritative even when its task read
    // resolves through the assignment itself.
    escalations.retain(|request| request.raised_at >= span_start && request.raised_at <= span_end);
    escalations.sort_by_key(|request| request.raised_at);

    Ok(escalations)
}

fn measure_reversals(
    rt: &Stored,
    comments: &[TaskComment],
    timed_checkpoints: &[(DateTime<Utc>, ResidentCheckpoint)],
    references: &BTreeMap<String, MetricsReference>,
    span_start: DateTime<Utc>,
    span_end: DateTime<Utc>,
) -> Result<(usize, usize, Vec<String>), OrbitError> {
    // --- Reversal rate --------------------------------------------
    let answers: Vec<(DateTime<Utc>, String)> = comments
        .iter()
        .filter_map(
            |comment| match ResidentComment::parse(&comment.message).ok()? {
                ResidentComment::Answer(answer) => Some((comment.at, answer.reverses.clone()?)),
                _ => None,
            },
        )
        .collect();
    // Human status writes per subject task, read once.
    let mut subject_histories: BTreeMap<String, Vec<orbit_types::task::TaskHistoryEntry>> =
        BTreeMap::new();
    for (_, checkpoint) in timed_checkpoints {
        for action in &checkpoint.actions {
            if let std::collections::btree_map::Entry::Vacant(slot) =
                subject_histories.entry(action.subject.clone())
            {
                let history = match references.get(&action.subject) {
                    Some(MetricsReference::Foreign { history, .. }) => history.clone(),
                    Some(MetricsReference::Unreachable { .. }) => Vec::new(),
                    None | Some(MetricsReference::Local) => subject_history(rt, &action.subject)?,
                };
                slot.insert(history);
            }
        }
    }
    let mut reversal_total = 0usize;
    let mut reversed = 0usize;
    let mut reversed_subjects: Vec<String> = Vec::new();
    for (at, checkpoint) in timed_checkpoints {
        let at = *at;
        if at < span_start || at > span_end {
            continue;
        }
        let window_end = at + Duration::days(window::REVERSAL_WINDOW_DAYS);
        let mut counted_decisions = BTreeSet::new();
        for id in checkpoint.decisions.iter().map(|decision| &decision.id) {
            if !counted_decisions.insert(id) {
                continue;
            }
            reversal_total += 1;
            let undone = answers.iter().any(|(answer_at, reverses)| {
                reverses == id && *answer_at > at && *answer_at <= window_end
            });
            if undone {
                reversed += 1;
                reversed_subjects.push(id.clone());
            }
        }
        for action in &checkpoint.actions {
            if action.result != "ok" {
                continue;
            }
            reversal_total += 1;
            let by_answer = answers.iter().any(|(answer_at, reverses)| {
                reverses == &action.key && *answer_at > at && *answer_at <= window_end
            });
            let by_write = subject_histories
                .get(&action.subject)
                .into_iter()
                .flatten()
                .any(|entry| {
                    intervention::is_human_history(entry)
                        && entry.at > at
                        && entry.at <= window_end
                        && (matches!(
                            entry.to_status,
                            Some(TaskStatus::Proposed | TaskStatus::Rejected)
                        ) || entry.event.contains("revert"))
                });
            if by_answer || by_write {
                reversed += 1;
                reversed_subjects.push(action.key.clone());
            }
        }
    }

    Ok((reversed, reversal_total, reversed_subjects))
}

/// The history of an action's subject, empty when the subject names no task
/// (a notice, a warn's dedupe key, a run). Any other read failure is an error,
/// so it is never counted as no human reversal.
fn subject_history(rt: &Stored, subject: &str) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
    match task::get_task_history(rt, subject) {
        Err(
            OrbitError::NotFound {
                kind: NotFoundKind::Task,
                ..
            }
            | OrbitError::InvalidInput(_),
        ) => Ok(Vec::new()),
        history => history,
    }
}

fn measure_recovery(
    task_id: &str,
    history: &[TaskHistoryEntry],
    timed_checkpoints: &[(DateTime<Utc>, ResidentCheckpoint)],
    interventions: &Interventions,
    span_start: DateTime<Utc>,
    span_end: DateTime<Utc>,
) -> (usize, Vec<f64>, f64, usize, usize) {
    // --- Recovery cost --------------------------------------------
    let cycles = due::started_cycles(history);
    let cycle_start: BTreeMap<String, DateTime<Utc>> = cycles
        .iter()
        .map(|cycle| (cycle.live.cycle.clone(), cycle.at))
        .collect();
    let mut crashed = 0usize;
    let mut recovery_seconds: Vec<f64> = Vec::new();
    let mut recovery_interventions = 0usize;
    for (at, checkpoint) in timed_checkpoints {
        if checkpoint.outcome != "incomplete" || *at < span_start || *at > span_end {
            continue;
        }
        crashed += 1;
        let dead_start = cycle_start.get(&checkpoint.cycle).copied().unwrap_or(*at);
        let next_good = timed_checkpoints
            .iter()
            .filter(|(good_at, good)| good.outcome != "incomplete" && *good_at > *at)
            .map(|(good_at, _)| *good_at)
            .min();
        if let Some(good_at) = next_good {
            recovery_seconds.push((good_at - dead_start).num_seconds().max(0) as f64);
        }
        let until = next_good.unwrap_or(span_end);
        recovery_interventions += interventions
            .times()
            .filter(|time| *time > dead_start && *time <= until)
            .count();
    }
    let mut recovery_slot_minutes = 0.0f64;
    let mut repeated_actions = 0usize;
    let mut ok_keys: BTreeSet<String> = BTreeSet::new();
    for (at, checkpoint) in timed_checkpoints {
        let in_span = *at >= span_start && *at <= span_end;
        let dead_prefix = checkpoint
            .recovery_of
            .as_ref()
            .map(|dead| format!("resident:{task_id}:{dead}:"));
        for action in &checkpoint.actions {
            if action.result == "ok" {
                let seen_before = !ok_keys.insert(action.key.clone());
                // Recovery keys also carry ledger evidence when the dead
                // checkpoint omitted the completed action.
                let recovered = dead_prefix
                    .as_ref()
                    .is_some_and(|prefix| action.key.starts_with(prefix));
                if in_span && (seen_before || recovered) {
                    repeated_actions += 1;
                }
            }
        }
        if in_span
            && checkpoint.recovery_of.is_some()
            && let Some(recovery_start) = cycle_start.get(&checkpoint.cycle)
        {
            recovery_slot_minutes += (*at - *recovery_start).num_seconds().max(0) as f64 / 60.0;
        }
    }

    (
        crashed,
        recovery_seconds,
        recovery_slot_minutes,
        repeated_actions,
        recovery_interventions,
    )
}

fn reference_summary(references: &BTreeMap<String, MetricsReference>) -> (Vec<Value>, Vec<Value>) {
    let mut foreign_references = Vec::new();
    let mut unreachable_references = Vec::new();
    for (id, reference) in references {
        match reference {
            MetricsReference::Local => {}
            MetricsReference::Foreign { workspace, .. } => foreign_references.push(json!({
                "task_id": id,
                "workspace": workspace,
                "read": ["history", "decision_requests"],
                "not_read": ["comments"],
            })),
            MetricsReference::Unreachable { reason } => unreachable_references.push(json!({
                "task_id": id,
                "reason": reason,
            })),
        }
    }

    (foreign_references, unreachable_references)
}
