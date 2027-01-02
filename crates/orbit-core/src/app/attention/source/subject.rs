use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::governance::attention::cursor;
use orbit_common::process::shell::{quote_posix_arg, quote_posix_arg_if_needed};
use orbit_types::task::{
    DecisionAnswer, DecisionGate, DecisionRequest, RESIDENT_AUTHORITY_REJECT, SCRIPT_GRANT_REJECT,
    Task, TaskComment, TaskHistoryEntry, TaskStatus, is_valid_orb_task_id,
};
use orbit_types::tool::{
    AttentionAnswer, AttentionCause, AttentionCauseTask, AttentionHost, AttentionItem,
    AttentionKind, AttentionNext, AttentionSeverity, AttentionWorkspace,
};
use orbit_types::workflow::{REVIEW_GATE_ARTIFACT, ReviewAttemptState, ReviewCertificate};
use serde_json::{Value, json};

use super::held_ready::DependencyReadiness;
use super::item;
use crate::app::resident::{PartialShortfallHoldStatus, ShortfallHolds};
use crate::app::run::{
    HandedOffReviewClaim, current_review_hold, open_handed_off_claim,
    recover_handed_off_claim_command, settle_merged_command,
};
use crate::app::task;
use crate::app::task::TriageCandidacy;
use crate::app::task::pilot::observe_held_pilot_warnings;
use crate::app::task::pilot::pilot_admission_hold_in;
use crate::app::task::pilot::{self, PilotAdmissionHold};
use crate::app::task::shown_answer;
use crate::app::task::triage_candidacy;
use crate::runtime::Run;
use crate::runtime::Stored;

pub(in crate::app::attention) struct Subject<'a> {
    pub(in crate::app::attention) runtime: &'a Run,
    pub(in crate::app::attention) task: &'a Task,
    pub(in crate::app::attention) workspace: &'a AttentionWorkspace,
    pub(in crate::app::attention) host: &'a AttentionHost,
    pub(in crate::app::attention) now: DateTime<Utc>,
}

impl Subject<'_> {
    pub(in crate::app::attention) fn item(
        &self,
        kind: AttentionKind,
        since: DateTime<Utc>,
        reason: &str,
        detail: Value,
        next: AttentionNext,
    ) -> AttentionItem {
        self.item_for(kind, &json!(self.task.id), since, reason, detail, next)
    }

    /// Like [`Self::item`], with an explicit identity `subject` (a decision
    /// request id) in place of the task id.
    pub(super) fn item_for(
        &self,
        kind: AttentionKind,
        subject: &Value,
        since: DateTime<Utc>,
        reason: &str,
        detail: Value,
        next: AttentionNext,
    ) -> AttentionItem {
        let (reason, reason_full) = item::attention_reason_parts(reason);
        AttentionItem {
            id: cursor::attention_item_id(kind, &self.host.machine_id, &self.workspace.id, subject),
            kind,
            awaits: Default::default(),
            severity: AttentionSeverity::Medium,
            workspace: self.workspace.clone(),
            host: self.host.clone(),
            refs: json!({"task_id": self.task.id}),
            task: Some(item::attention_task(self.task)),
            since: Some(since),
            age_seconds: Some((self.now - since).num_seconds().max(0) as u64),
            expires_at: None,
            reason,
            reason_full,
            detail,
            next,
            cause: None,
            answers: Vec::new(),
            fingerprint: String::new(),
        }
    }

    /// A next action naming a standalone tool (not a family operation).
    /// `tool` must be a callable tool name; family operations go through
    /// [`Self::family_tool_next`] so the stored `tool` is the family a
    /// caller invokes.
    pub(in crate::app::attention) fn tool_next(&self, tool: &str, summary: &str) -> AttentionNext {
        let input = json!({"id": self.task.id, "workspace": self.workspace.id});
        AttentionNext {
            summary: summary.into(),
            tool: Some(tool.into()),
            input: Some(input),
            command: format!(
                "orbit --workspace '{}' {} {}",
                self.workspace.id,
                tool.strip_prefix("orbit.")
                    .unwrap_or(tool)
                    .replace('.', " "),
                self.task.id
            ),
            needs: Vec::new(),
            also: Vec::new(),
        }
    }

    pub(super) fn show_next(&self) -> AttentionNext {
        self.tool_next("orbit.task.show", "Inspect the task")
    }

    pub(super) fn recover_handed_off_claim_next(
        &self,
        claim_id: &str,
        summary: &str,
    ) -> AttentionNext {
        AttentionNext {
            summary: summary.into(),
            tool: Some("orbit.task.recover".into()),
            input: Some(json!({
                "action": "recover_claim",
                "claim_id": claim_id,
                "workspace": self.workspace.id,
                "expected_phase": "handed_off",
                "status": "done",
            })),
            command: recover_handed_off_claim_command(&self.workspace.id, claim_id),
            needs: vec!["reason".into(), "request_key".into()],
            also: vec![],
        }
    }

    /// A next action naming one action of a tool family: `tool` is the
    /// callable family, `input` carries its `action`, and `command` keeps
    /// the CLI verb form (`cli_verb`, such as `task requeue`). Arguments
    /// needing operator judgment stay out of `input`, are named in
    /// `needs`, and appear in `command` through `extra`.
    fn family_tool_next(
        &self,
        family: &str,
        action: &str,
        cli_verb: &str,
        summary: &str,
        needs: &[&str],
        extra: &str,
    ) -> AttentionNext {
        AttentionNext {
            summary: summary.into(),
            tool: Some(family.into()),
            input: Some(
                json!({"action": action, "id": self.task.id, "workspace": self.workspace.id}),
            ),
            command: format!(
                "orbit --workspace '{}' {} {}{extra}",
                self.workspace.id, cli_verb, self.task.id
            ),
            needs: needs.iter().map(|need| (*need).to_string()).collect(),
            also: Vec::new(),
        }
    }

    /// The approval step for a `review` task. `held` is the unmet-criteria
    /// hold it settles, when there is one. While a pull-request `handed_off`
    /// claim is open, `settle-merged` clears only a hold the merge can
    /// discharge while completion authority is not revoked; any other hold is
    /// accepted through the claim's recovery.
    fn approve_next(
        &self,
        summary: &str,
        held: Option<&PartialShortfallHoldStatus>,
    ) -> Result<(AttentionNext, Option<HandedOffReviewClaim>), OrbitError> {
        if let Some(claim) = open_handed_off_claim(self.runtime.stored(), &self.task.id)? {
            let next = if claim.local_candidate {
                let mut recover = self.recover_handed_off_claim_next(
                    &claim.claim_id,
                    "Land the local candidate, then recover the handed-off claim to done",
                );
                recover.also.push(self.show_next());
                recover
            } else if let Some(held) =
                held.filter(|held| claim.authority_revoked || !held.merge_can_discharge())
            {
                // `settle-merged` refuses this shortfall, so the claim owns its acceptance.
                let mut recover = self.recover_handed_off_claim_next(
                    &claim.claim_id,
                    &format!(
                        "Accept the unmet criteria ({}) by recovering the handed-off claim to done, or follow it up",
                        held.summary
                    ),
                );
                recover.also.push(self.show_next());
                recover
            } else {
                AttentionNext {
                    summary: match held {
                        Some(held) => format!(
                            "Merge the pull request, then settle the merged task on the owner to clear the held criteria ({})",
                            held.summary
                        ),
                        None => "Merge the pull request, then settle the merged task on the owner"
                            .into(),
                    },
                    tool: None,
                    input: None,
                    command: settle_merged_command(&self.workspace.id, &self.task.id),
                    needs: vec![],
                    also: vec![
                        self.recover_handed_off_claim_next(
                            &claim.claim_id,
                            "If settle-merged refuses, or for a local candidate, recover the handed-off claim to done after merging or landing",
                        ),
                        self.show_next(),
                    ],
                }
            };
            return Ok((next, Some(claim)));
        }
        Ok((
            AttentionNext {
                summary: summary.into(),
                tool: Some("orbit.task.update".into()),
                input: Some(json!({
                    "id": self.task.id,
                    "workspace": self.workspace.id,
                    "status": "done",
                })),
                command: format!(
                    "orbit --workspace {} task update {} --approve",
                    quote_posix_arg(&self.workspace.id),
                    quote_posix_arg_if_needed(&self.task.id),
                ),
                needs: vec![],
                also: vec![self.show_next()],
            },
            None,
        ))
    }
}

pub(super) struct SubjectInputs<'a> {
    pub(super) comments: &'a [TaskComment],
    pub(super) history: &'a [TaskHistoryEntry],
    pub(super) request: Option<&'a DecisionRequest>,
    pub(super) tasks: &'a [Task],
    pub(super) dependencies: Option<&'a DependencyReadiness>,
    pub(super) operator: bool,
}

struct KindDerivation {
    item: AttentionItem,
    state: Value,
    high: bool,
}

fn hold_description(hold: &PilotAdmissionHold) -> (&'static str, Option<String>) {
    match hold {
        PilotAdmissionHold::StableTierBreaking(hold) => {
            (pilot::STABLE_TIER_BREAKING_HOLD, Some(hold.detail()))
        }
        PilotAdmissionHold::StaleAssessment(reason) => {
            ("pilot_assessment_stale", Some(reason.clone()))
        }
        PilotAdmissionHold::Duplicate => ("pilot_duplicate", None),
        PilotAdmissionHold::AlreadyLanded => ("pilot_already_landed", None),
        PilotAdmissionHold::OperatorValidation(hold) => {
            ("operator_validation", Some(hold.detail()))
        }
        PilotAdmissionHold::HostOperational(hold) => ("host_operational", Some(hold.detail())),
        PilotAdmissionHold::FootprintUnresolved(detail) => {
            ("pilot_footprint_unresolved", Some(detail.clone()))
        }
        PilotAdmissionHold::NativeOs(_) => ("native_os", None),
    }
}

/// The request's answers in the order an item offers them: recommended first.
fn offered_answers(request: &DecisionRequest) -> Vec<&DecisionAnswer> {
    let mut answers = request.answers.iter().collect::<Vec<_>>();
    answers.sort_by_key(|answer| request.recommended.as_deref() != Some(answer.id.as_str()));
    answers
}

/// Whether choosing `answer` changes anything beyond recording it. This follows
/// what applying each gate's answer writes.
fn answer_changes(gate: DecisionGate, answer: &DecisionAnswer) -> bool {
    match gate {
        // Without an option of its own, a triage answer can only dismiss.
        DecisionGate::BlockTriage => answer.option.is_some(),
        DecisionGate::ResidentAuthority => answer.id != RESIDENT_AUTHORITY_REJECT,
        DecisionGate::ScriptGrant => answer.id != SCRIPT_GRANT_REJECT,
        DecisionGate::PilotAdmission
        | DecisionGate::ProposedApproval
        | DecisionGate::ReviewApproval
        | DecisionGate::AgentRequest
        | DecisionGate::ActRequest
        | DecisionGate::PluginRequest => true,
        // Nothing applies these any more.
        DecisionGate::ModelAnswerReview
        | DecisionGate::ConsensusCall
        | DecisionGate::ConsensusDecision => false,
    }
}

pub(super) fn answer_records(request: &DecisionRequest) -> Vec<AttentionAnswer> {
    offered_answers(request)
        .into_iter()
        .map(|answer| AttentionAnswer {
            option_id: answer.id.clone(),
            changes: answer_changes(request.gate, answer),
        })
        .collect()
}

pub(super) fn decision_answers(
    subject: &Subject<'_>,
    request: &DecisionRequest,
) -> Vec<AttentionNext> {
    offered_answers(request)
        .into_iter()
        .map(|answer| AttentionNext {
            summary: shown_answer(request, answer).0.into_owned(),
            tool: None,
            input: None,
            command: format!(
                "orbit --workspace '{}' decision answer {} '{}'",
                subject.workspace.id,
                request.id,
                answer.id.replace('\'', "'\\''")
            ),
            needs: Vec::new(),
            also: Vec::new(),
        })
        .collect()
}

pub(super) fn derive_subject_kind(
    subject: &Subject<'_>,
    kind: AttentionKind,
    inputs: &SubjectInputs<'_>,
) -> Result<Option<AttentionItem>, OrbitError> {
    let SubjectInputs {
        comments,
        history,
        request,
        tasks,
        dependencies,
        operator,
    } = *inputs;
    let derived = match kind {
        AttentionKind::PilotWarning => derive_pilot_warning(subject, comments)?,
        AttentionKind::PilotHold => derive_pilot_hold(subject, comments, history, request, tasks)?,
        AttentionKind::Blocked => derive_blocked(subject, comments, history, tasks, dependencies)?,
        AttentionKind::ReviewWaiting => derive_review_waiting(subject, history, operator)?,
        _ => return Ok(None),
    };
    let Some(derived) = derived else {
        return Ok(None);
    };
    Ok(Some(item::finalize_attention_item(
        derived.item,
        derived.state,
        request,
        subject,
        derived.high,
    )))
}

/// A task a cause names, titled while it is open. It may belong to another
/// workspace of this host, so one that is not among this workspace's open
/// `tasks` is resolved through its registered owner.
fn cause_task(subject: &Subject<'_>, tasks: &[Task], task_id: &str) -> AttentionCauseTask {
    let mut named = AttentionCauseTask {
        task_id: task_id.to_string(),
        title: None,
        workspace_id: None,
    };
    if let Some(open) = tasks.iter().find(|task| task.id == task_id) {
        named.title = Some(open.title.clone());
        return named;
    }
    let stored = subject.runtime.stored();
    match task::observe_dependency_task(stored, task_id) {
        Ok(Some((found, partition))) => {
            named.title = (!found.status.is_terminal()).then_some(found.title);
            named.workspace_id = partition
                .filter(|partition| !stored.base().serves_workspace(partition))
                .map(|partition| workspace_of_partition(stored, partition));
        }
        Ok(None) => {}
        Err(error) => tracing::warn!(%error, task_id, "attention could not read an awaited task"),
    }
    named
}

/// The id the items and pages of a task partition's workspace go by, or the
/// partition id where no catalog names another.
fn workspace_of_partition(stored: &Stored, partition: String) -> String {
    let Some(catalog) = stored.workspace_catalog() else {
        return partition;
    };
    match catalog.workspace_of_task_partition(&partition) {
        Ok(found) => found.unwrap_or(partition),
        Err(error) => {
            tracing::warn!(%error, "attention could not name an awaited task's workspace");
            partition
        }
    }
}

/// The kind of blocker the implementer declared for the current block: from the
/// entries since the task last had another status.
fn declared_blocker_kind(history: &[TaskHistoryEntry]) -> Option<String> {
    history
        .iter()
        .rev()
        .take_while(|entry| {
            entry
                .to_status
                .is_none_or(|status| status == TaskStatus::Blocked)
        })
        .find_map(TaskHistoryEntry::agent_blocker_kind)
        .map(str::to_string)
}

fn derive_pilot_warning(
    subject: &Subject<'_>,
    comments: &[TaskComment],
) -> Result<Option<KindDerivation>, OrbitError> {
    let task = subject.task;
    let runtime = subject.runtime;
    if runtime.host().is_human_crew(task.crew.as_deref()) {
        return Ok(None);
    }
    let Some(mut held) = observe_held_pilot_warnings(runtime.stored(), task, comments)? else {
        return Ok(None);
    };
    held.findings
        .sort_by(|a, b| (&a.kind, &a.text).cmp(&(&b.kind, &b.text)));
    let since = comments
        .iter()
        .rev()
        .find(|comment| {
            comment
                .receipt()
                .is_some_and(|receipt| receipt.operation_id == held.operation_id)
        })
        .map_or(task.updated_at, |comment| comment.at);
    let mut next = subject.family_tool_next(
        "orbit.task.recover",
        "repilot",
        "task repilot",
        pilot::PILOT_HOLD_CLEARANCE_SUMMARY,
        &[],
        "",
    );
    next.also.push(subject.show_next());
    // Keep the display bounded without truncating fingerprint material.
    let findings = held
        .findings
        .iter()
        .take(32)
        .map(|finding| json!({"kind": finding.kind, "text": item::attention_reason(&finding.text)}))
        .collect::<Vec<_>>();
    let hold_tags = runtime.base().approval_hold_tags();
    let operator_held =
        pilot::auto_approval_hold(hold_tags, &task.tags).is_some() || task.hold.is_some();
    let item = subject.item(
        AttentionKind::PilotWarning,
        since,
        &held.findings[0].text,
        json!({
            "findings": findings,
            "findings_truncated": held.findings.len() > findings.len(),
            "held": operator_held,
        }),
        next,
    );
    let state = json!({
        "operation_id": held.operation_id,
        "findings": held.findings,
        "held": operator_held,
    });
    let high = held
        .findings
        .iter()
        .any(|finding| finding.kind == "contract_conflicts");
    Ok(Some(KindDerivation { item, state, high }))
}

fn derive_pilot_hold(
    subject: &Subject<'_>,
    comments: &[TaskComment],
    history: &[TaskHistoryEntry],
    request: Option<&DecisionRequest>,
    tasks: &[Task],
) -> Result<Option<KindDerivation>, OrbitError> {
    let task = subject.task;
    let runtime = subject.runtime;
    if !matches!(task.status, TaskStatus::Proposed | TaskStatus::Backlog) {
        return Ok(None);
    }
    let Some(hold) = pilot_admission_hold_in(runtime, task, comments, &|| Ok(history.to_vec()))?
    else {
        return Ok(None);
    };
    let (classification, reason) = hold_description(&hold);
    let receipt = comments
        .iter()
        .rev()
        .find(|comment| comment.by == "task-pilot" && comment.receipt().is_some());
    let operation_id = receipt.and_then(|comment| {
        comment
            .receipt()
            .map(|receipt| receipt.operation_id.to_string())
    });
    let entry = history.iter().rev().find(|entry| {
        operation_id.as_deref().is_some_and(|operation| {
            entry.operation_id.as_deref() == Some(operation)
                || entry
                    .note
                    .as_deref()
                    .and_then(|note| serde_json::from_str::<Value>(note).ok())
                    .is_some_and(|note| note["operation_id"].as_str() == Some(operation))
        })
    });
    let since = entry
        .map(|entry| entry.at)
        .or_else(|| receipt.map(|comment| comment.at))
        .or_else(|| request.map(|request| request.raised_at))
        .unwrap_or(task.updated_at);
    let audit = receipt
        .and_then(|comment| comment.receipt())
        .and_then(|receipt| serde_json::from_str::<Value>(receipt.body).ok());
    let assessment = audit.as_ref().map(|audit| &audit["assessment"]);
    let assessment_reason = assessment
        .and_then(|assessment| assessment["assessment_rationale"].as_str())
        .map(str::to_owned);
    let duplicate_of = matches!(hold, PilotAdmissionHold::Duplicate)
        .then(|| assessment?["duplicate_of"]["task_id"].as_str())
        .flatten()
        .filter(|id| is_valid_orb_task_id(id))
        .map(|id| cause_task(subject, tasks, id));
    let source = reason
        .or(assessment_reason)
        .or_else(|| entry.and_then(|entry| entry.note.clone()))
        .or_else(|| receipt.map(|comment| comment.message.clone()))
        .unwrap_or_else(|| task.title.clone());
    let mut next = if matches!(hold, PilotAdmissionHold::StaleAssessment(_)) {
        subject.family_tool_next(
            "orbit.task.recover",
            "repilot",
            "task repilot",
            pilot::PILOT_HOLD_CLEARANCE_SUMMARY,
            &[],
            "",
        )
    } else {
        subject.show_next()
    };
    next.summary = if matches!(hold, PilotAdmissionHold::StableTierBreaking(_)) {
        "Record an operator sign-off (`task-pilot-admission: clear` or `approve-anyway` with evidence) or remove the `stable-tier-breaking` tag."
            .into()
    } else {
        pilot::PILOT_HOLD_CLEARANCE_SUMMARY.into()
    };
    let state = json!({
        "hold": classification,
        "operation_id": operation_id.or_else(|| entry.and_then(|entry| entry.operation_id.clone())),
        "decision_id": null,
    });
    let mut item = subject.item(
        AttentionKind::PilotHold,
        since,
        &source,
        json!({"hold": classification}),
        next,
    );
    item.cause = AttentionCause {
        duplicate_of,
        ..Default::default()
    }
    .recorded();
    Ok(Some(KindDerivation {
        item,
        state,
        high: tasks
            .iter()
            .any(|dependent| dependent.dependencies().contains(&task.id)),
    }))
}

fn derive_blocked(
    subject: &Subject<'_>,
    comments: &[TaskComment],
    history: &[TaskHistoryEntry],
    tasks: &[Task],
    dependencies: Option<&DependencyReadiness>,
) -> Result<Option<KindDerivation>, OrbitError> {
    let task = subject.task;
    if task.status != TaskStatus::Blocked {
        return Ok(None);
    }
    let artifacts = task::get_task_artifact_manifest(subject.runtime.stored(), &task.id)?;
    let episode = match triage_candidacy(task, history, comments, &artifacts, subject.now) {
        TriageCandidacy::Qualifies(episode) => episode,
        // Nobody is known to have taken the block over, so leaving the task
        // out silently would pass this read off as complete.
        TriageCandidacy::UnexplainedChange { changed_at } => {
            return Err(OrbitError::Execution(format!(
                "the task changed at {} with no record of who changed it, so whether its block still waits is unknown",
                changed_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            )));
        }
        _ => return Ok(None),
    };
    let mut next = subject.family_tool_next(
        "orbit.task.recover",
        "requeue",
        "task requeue",
        "Requeue after resolving the block",
        &["reason"],
        " --reason '<reason>'",
    );
    next.also.push(subject.show_next());
    // Put the leaf error before run metadata so the bounded reason
    // shows what the operator needs to resolve.
    let prerequisite =
        orbit_store::contract::ClaimFailedNote::parse(&episode.block_note).filter(|note| {
            note.failure_class
                .is_some_and(orbit_types::workflow::ClaimFailureClass::requires_operator_decision)
        });
    let source = prerequisite
        .as_ref()
        .map(|note| note.reason.as_str())
        .or(episode.escalation.as_deref())
        .unwrap_or(&episode.block_note);
    let mut item = subject.item(
        AttentionKind::Blocked,
        episode.blocked_at,
        source,
        json!({"basis": episode.basis}),
        next,
    );
    if let Some(run) = &episode.run_id {
        item.refs["run_id"] = json!(run);
    }
    item.cause = AttentionCause {
        blocker_kind: declared_blocker_kind(history),
        dependencies: dependencies
            .map(|readiness| readiness.unmet(task))
            .unwrap_or_default()
            .iter()
            .map(|id| cause_task(subject, tasks, id))
            .collect(),
        ..Default::default()
    }
    .recorded();
    Ok(Some(KindDerivation {
        item,
        state: json!({
            "blocked_at": episode.blocked_at,
            "basis": episode.basis,
            "escalation_at": episode.escalation_at,
            "decision_id": null,
        }),
        high: true,
    }))
}

fn derive_review_waiting(
    subject: &Subject<'_>,
    history: &[TaskHistoryEntry],
    operator: bool,
) -> Result<Option<KindDerivation>, OrbitError> {
    if subject.task.status != TaskStatus::Review {
        return Ok(None);
    }
    if let Some(derived) = derive_review_hold(subject, history, operator)? {
        return Ok(Some(derived));
    }
    if let Some(derived) = derive_shortfall_hold(subject, history)? {
        return Ok(Some(derived));
    }
    derive_settled_review_certificate(subject)
}

fn derive_review_hold(
    subject: &Subject<'_>,
    history: &[TaskHistoryEntry],
    operator: bool,
) -> Result<Option<KindDerivation>, OrbitError> {
    let Some(hold) = current_review_hold(subject.runtime.stored(), subject.task, history)? else {
        return Ok(None);
    };
    let mut state = json!({
        "waiting_on": hold.kind.as_str(),
        "run_id": hold.run_id,
        "code": hold.code,
        "rule": hold.rule,
        "matched": hold.matched,
    });
    if hold.task_held {
        state["task_held"] = json!(true);
    }
    if let Some(id) = &hold.task_hold_claim_id {
        state["claim_id"] = json!(id);
    } else if let Some(claim) = &hold.handed_off_claim {
        state["claim_id"] = json!(claim.claim_id);
        if claim.local_candidate {
            state["local_candidate"] = json!(true);
        }
    }
    Ok(Some(KindDerivation {
        item: item::review_hold_attention_item(
            subject,
            AttentionKind::ReviewWaiting,
            &hold,
            operator,
        ),
        state,
        high: false,
    }))
}

fn derive_shortfall_hold(
    subject: &Subject<'_>,
    history: &[TaskHistoryEntry],
) -> Result<Option<KindDerivation>, OrbitError> {
    let task = subject.task;
    let Some(held) = ShortfallHolds(subject.runtime).assess(task, history) else {
        return Ok(None);
    };
    let kind = AttentionKind::ReviewWaiting;
    match held {
        Ok(held) => {
            let since = held.held_at.unwrap_or(task.updated_at);
            let landed = held.landed_commit.is_some();
            let settleable = held.partial_only && landed && !held.excluded;
            let summary = if settleable {
                "Accept the partial shortfall or follow it up"
            } else {
                "Inspect the unmet criteria hold and approve or return to work"
            };
            let (next, handed_off_claim) = subject.approve_next(summary, Some(&held))?;
            let criteria_ids: Vec<usize> = held.criteria.iter().map(|c| c.criterion).collect();
            let criteria_state: Vec<(&str, usize)> = held
                .criteria
                .iter()
                .map(|c| (c.status.as_str(), c.criterion))
                .collect();
            let reason = format!(
                "held for review: the implementer of run {} handed off {}",
                held.report_run_id, held.summary
            );
            let detail = json!({
                "waiting_on": "unmet_criteria_held",
                "run_id": held.report_run_id,
                "partial_only": held.partial_only,
                "landed": landed,
                "excluded": held.excluded,
                "criteria": criteria_ids,
            });
            let mut state = json!({
                "waiting_on": "unmet_criteria_held",
                "run_id": held.report_run_id,
                "partial_only": held.partial_only,
                "landed": landed,
                "excluded": held.excluded,
                "criteria": criteria_state,
            });
            let mut item = subject.item(kind, since, &reason, detail, next);
            item::name_pull_request(&mut item, task);
            if let Some(claim) = &handed_off_claim {
                item.refs["claim_id"] = json!(claim.claim_id);
                state["claim_id"] = json!(claim.claim_id);
                if claim.local_candidate {
                    state["local_candidate"] = json!(true);
                }
                if claim.authority_revoked {
                    state["authority_revoked"] = json!(true);
                }
            }
            Ok(Some(KindDerivation {
                item,
                state,
                high: false,
            }))
        }
        Err(err) => {
            let reason = format!("held for review: {err}");
            let detail = json!({
                "waiting_on": "unmet_criteria_held",
                "partial_only": false,
                "landed": false,
                "excluded": false,
            });
            let state = detail.clone();
            let mut item =
                subject.item(kind, task.updated_at, &reason, detail, subject.show_next());
            item::name_pull_request(&mut item, task);
            Ok(Some(KindDerivation {
                item,
                state,
                high: false,
            }))
        }
    }
}

fn derive_settled_review_certificate(
    subject: &Subject<'_>,
) -> Result<Option<KindDerivation>, OrbitError> {
    let task = subject.task;
    let runtime = subject.runtime;
    let Some(artifact) = task::get_task_artifact(runtime.stored(), &task.id, REVIEW_GATE_ARTIFACT)?
    else {
        // No certificate yet: the review has not settled (not run, still
        // running, or in owner landing). A status or approval request alone
        // cannot prove settlement, so this is not waiting and not a read failure.
        return Ok(None);
    };
    let certificate: ReviewCertificate = serde_json::from_slice(&artifact.content)
        .map_err(|error| OrbitError::Execution(format!("decode review certificate: {error}")))?;
    let Some(ledger) = runtime
        .stored()
        .sqlite_store()?
        .read()
        .and_then(|snapshot| {
            snapshot
                .review()
                .ledger(&runtime.base().workspace_id()?, &certificate.lineage_key)
        })?
    else {
        return Err(OrbitError::Execution(
            "review certificate has no lineage ledger; settlement cannot be verified".into(),
        ));
    };
    if ledger.attempts.iter().any(|attempt| {
        matches!(attempt.state, ReviewAttemptState::Open) || attempt.reviewer_running.is_some()
    }) {
        return Ok(None);
    }
    let Some(latest) = ledger.latest_attempt() else {
        return Ok(None);
    };
    if latest.attempt_id != certificate.attempt_id
        || !matches!(latest.state, ReviewAttemptState::Settled { .. })
    {
        return Ok(None);
    }
    let waiting_on =
        if !certificate.verdict.passed() && ledger.remaining_at(subject.now).seconds == 0 {
            "review_budget"
        } else if certificate.verdict.passed() {
            "approval"
        } else {
            return Ok(None);
        };
    let (next, handed_off_claim) = if waiting_on == "approval" {
        subject.approve_next("Approve the settled review", None)?
    } else {
        (
            AttentionNext {
                summary: "Reset the exhausted review budget".into(),
                tool: Some("orbit.task.recover".into()),
                input: Some(json!({
                    "action": "review_reset",
                    "id": task.id,
                    "workspace": subject.workspace.id,
                })),
                command: format!(
                    "orbit --workspace '{}' task review-reset {} --lineage '<lineage>' --reason '<reason>'",
                    subject.workspace.id, task.id
                ),
                needs: vec!["lineage_key".into(), "reason".into()],
                also: vec![subject.show_next()],
            },
            None,
        )
    };
    let reason = certificate
        .escalation
        .as_deref()
        .unwrap_or_else(|| certificate.verdict.as_str());
    let mut item = subject.item(
        AttentionKind::ReviewWaiting,
        certificate.issued_at,
        reason,
        json!({
            "waiting_on": waiting_on,
            "lineage": certificate.lineage_key,
            "review_id": certificate.attempt_id,
        }),
        next,
    );
    item::name_pull_request(&mut item, task);
    let mut state = json!({
        "waiting_on": waiting_on,
        "review_id": certificate.attempt_id,
    });
    if let Some(claim) = &handed_off_claim {
        item.refs["claim_id"] = json!(claim.claim_id);
        state["claim_id"] = json!(claim.claim_id);
        if claim.local_candidate {
            state["local_candidate"] = json!(true);
        }
    }
    Ok(Some(KindDerivation {
        item,
        state,
        high: false,
    }))
}
