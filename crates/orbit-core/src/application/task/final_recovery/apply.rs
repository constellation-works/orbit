//! Plan and write a final-recovery decision under the task write lock.

use chrono::{Duration, Utc};
use orbit_common::OrbitError;
use orbit_types::task::{
    DecisionAction, DecisionAnswer, DecisionBinding, DecisionGate, DecisionOption, DecisionRequest,
    FINAL_RECOVERY_DECIDED_EVENT, Task, TaskComment, TaskDecision, TaskHistoryEntry, TaskStatus,
    decision_option_answers,
};
use orbit_types::workflow::{
    FaultAttribution, FinalRecoveryDecision, TRANSIENT_INFRA_BLOCKED_EVENT, TransientInfraBlock,
};
use serde_json::Value;

use super::super::TaskRecordUpdateParams as StoreTaskUpdateParams;
use super::super::helpers::{self, SYSTEM_ACTOR_LABEL};
use super::super::lifecycle;
use super::mechanical::FrictionRef;
use super::request::{
    FinalRecoveryCompletion, FinalRecoveryOutcome, FinalRecoveryRequest, TERMINAL_REFUSAL_MARK,
};
use super::revision::FinalRecoveryTaskRevision;
use super::verify::verify_on_base;
use super::{FINAL_RECOVERY_REQUEUED_EVENT, FINAL_RECOVERY_RESUMED_EVENT};
use crate::OrbitRuntime;
use crate::application::task::{TaskJobPort, TaskRecords};

pub(in super::super) const FINAL_RECOVERY_COMPLETED_EVENT: &str = "final_recovery_completed";
const REJECTED_EVENT: &str = "final_recovery_rejected";
const ARCHIVED_EVENT: &str = "final_recovery_archived";
const ESCALATED_EVENT: &str = "final_recovery_escalated";

/// The one answer a held completion observation's request offers: it keeps
/// the task blocked for this episode and applies nothing.
const HELD_OBSERVATION_ANSWER_ID: &str = "dismiss";

#[cfg(test)]
thread_local! {
    pub(in super::super) static FAIL_SIDE_EFFECT_READ: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(in super::super) static FAIL_REQUEUE_COUNT_READ: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// One planned write: the status, its history event and note, and the
/// comment that records the decision.
pub(super) struct Plan {
    pub(super) status: TaskStatus,
    pub(super) event: &'static str,
    pub(super) note: String,
    pub(super) comment: String,
    pub(super) execution_summary: Option<String>,
    pub(super) outcome: FinalRecoveryOutcome,
    /// The engine's transient-infrastructure classification an escalation
    /// carries, recorded beside it for the cleared-infra requeue.
    pub(super) infra: Option<TransientInfraBlock>,
    /// A step already moved the task out of `blocked` (a resume readmits
    /// it), so the write expects whatever status it now has.
    pub(super) readmitted: bool,
    /// History the write appends beside the decision's own.
    pub(super) history: Vec<TaskHistoryEntry>,
    /// The decision request a blocked task carries for its human.
    pub(super) raise: Option<RaisedDecision>,
}

impl Plan {
    fn refused(
        task: &Task,
        request: &FinalRecoveryRequest,
        decision: &FinalRecoveryDecision,
        reason: String,
    ) -> Self {
        Self {
            status: task.status,
            event: ESCALATED_EVENT,
            note: String::new(),
            comment: format!(
                "{} outcome=refused\nreason: {reason}",
                comment_header(request, decision)
            ),
            execution_summary: None,
            outcome: FinalRecoveryOutcome::Refused { reason },
            infra: None,
            readmitted: false,
            history: Vec::new(),
            raise: None,
        }
    }

    pub(super) fn escalated(
        request: &FinalRecoveryRequest,
        header: &str,
        diagnosis: &str,
        detail: &str,
        override_reason: Option<String>,
    ) -> Self {
        Self {
            status: TaskStatus::Blocked,
            event: ESCALATED_EVENT,
            note: format!(
                "final recovery (run_id={}) escalated: {diagnosis}",
                request.run_id
            ),
            comment: format!("{header} outcome=escalated\ndiagnosis: {diagnosis}\n{detail}"),
            execution_summary: None,
            outcome: FinalRecoveryOutcome::Escalated {
                reason: override_reason,
            },
            infra: None,
            readmitted: false,
            history: Vec::new(),
            raise: None,
        }
    }

    /// An escalation that opens `raise`, the request that carries what the
    /// human is asked. Its comment is the header and diagnosis, any `facts`
    /// the request does not carry, then the request's id (see [`OrbitRuntime::raise_final_recovery_decision`]).
    pub(super) fn escalated_with_decision(
        request: &FinalRecoveryRequest,
        header: &str,
        diagnosis: &str,
        facts: &str,
        override_reason: Option<String>,
        mut raise: RaisedDecision,
    ) -> Self {
        raise.comment_head = format!("{header} outcome=escalated\ndiagnosis: {diagnosis}");
        if !facts.is_empty() {
            raise.comment_head.push('\n');
            raise.comment_head.push_str(facts);
        }
        Self {
            comment: raise.comment_head.clone(),
            raise: Some(raise),
            ..Self::escalated(request, header, diagnosis, "", override_reason)
        }
    }

    /// An escalation that asks only for an action outside Orbit: a request
    /// of `summary`, the exact `human_action` and one "Done — requeue"
    /// answer.
    pub(super) fn escalated_asking_action(
        request: &FinalRecoveryRequest,
        header: &str,
        diagnosis: &str,
        facts: &str,
        override_reason: Option<String>,
        summary: &str,
        human_action: &str,
    ) -> Self {
        Self::escalated_with_decision(
            request,
            header,
            diagnosis,
            facts,
            override_reason,
            RaisedDecision {
                summary: summary.trim().to_string(),
                answers: vec![DecisionAnswer {
                    risk_tier: Default::default(),
                    id: "done".to_string(),
                    label: "Done — requeue".to_string(),
                    consequence: "Confirms the action was taken; the task returns to backlog."
                        .to_string(),
                    option: Some(DecisionOption {
                        summary: "Done — requeue".to_string(),
                        rewrite: None,
                        action: Some(DecisionAction::Requeue),
                    }),
                }],
                recommended: Some("done".to_string()),
                human_action: Some(human_action.trim().to_string()),
                comment_head: String::new(),
            },
        )
    }

    /// Re-ask a requeue-only question for a run the engine will end `held`
    /// on a read-only completion observation.
    ///
    /// A park applied for such a run leaves it `held` as
    /// `delivery_forge_observation_unavailable`. A requeue of a held source
    /// is refused (it is not a conclusively stopped failed delivery), so a
    /// "Done — requeue" answer could never apply. The request instead keeps
    /// the task blocked and names the candidate-preserving route: resuming
    /// the held run re-reads the pull request at its published head and
    /// readmits the task. Requests with options of their own are left as
    /// they are.
    pub(super) fn held_on_completion_observation(&mut self, request: &FinalRecoveryRequest) {
        let Some(raise) = self.raise.as_mut() else {
            return;
        };
        let requeue_only = !raise.answers.is_empty()
            && raise.answers.iter().all(|answer| {
                answer
                    .option
                    .as_ref()
                    .is_some_and(|option| option.action == Some(DecisionAction::Requeue))
            });
        if !requeue_only {
            return;
        }
        let run_id = &request.run_id;
        raise.answers = vec![DecisionAnswer {
            risk_tier: Default::default(),
            id: HELD_OBSERVATION_ANSWER_ID.to_string(),
            label: "Keep blocked — resume the held run".to_string(),
            consequence: format!(
                "The task stays blocked and its pull request is kept; nothing is requeued. \
                 Resume run {run_id} with `orbit job resume {run_id}` once the forge answers."
            ),
            option: None,
        }];
        raise.recommended = Some(HELD_OBSERVATION_ANSWER_ID.to_string());
        let earlier = raise
            .human_action
            .take()
            .filter(|action| !action.trim().is_empty());
        let mut action = format!(
            "Run {run_id} ends held on a read-only forge observation \
             (delivery_forge_observation_unavailable); its pull request and published head are \
             kept, and a requeue is refused while it is held. Once the forge answers, run \
             `orbit job resume {run_id}`: it reads the pull request again at its published head \
             and readmits the task on the same candidate."
        );
        if let Some(earlier) = earlier {
            action.push_str(&format!(" If the candidate itself must change: {earlier}"));
        }
        raise.human_action = Some(action);
    }
}

/// The decision request an escalation opens on the task it blocks.
pub(super) struct RaisedDecision {
    summary: String,
    answers: Vec<DecisionAnswer>,
    recommended: Option<String>,
    human_action: Option<String>,
    /// The `final_recovery` comment up to the `diagnosis:` line. The
    /// request carries the options, consequences, recommendation and human
    /// action, so the comment adds only the request's id after this.
    comment_head: String,
}

impl OrbitRuntime {
    /// Apply a `final_recovery` activity result to its task.
    ///
    /// `output` is the activity's raw result; a missing or malformed one
    /// escalates. `resume` returns without writing. Every other decision is
    /// re-checked under the task write lock and recorded as one task comment
    /// naming the run, whether it was applied, overridden or refused:
    ///
    /// - a run whose comment the task already holds was applied before; its
    ///   recorded outcome is returned without another decision write. Pending
    ///   resolves and open PRs from its terminal transition are retried;
    /// - a task that is already terminal, or whose lifecycle changed after
    ///   `request.observed` ([`FinalRecoveryTaskRevision`]), is refused;
    /// - `complete_no_diff` completes only when `evidence_commit` is reachable
    ///   from `request.base_ref`, and otherwise escalates;
    /// - `requeue` past `request.requeue_bound` escalates;
    /// - `escalate` blocks the task with the diagnosis and the human action.
    pub fn apply_final_recovery(
        &self,
        request: &FinalRecoveryRequest,
        output: Option<&Value>,
    ) -> Result<FinalRecoveryOutcome, OrbitError> {
        self.apply_classified_final_recovery(request, output, None, false)
    }

    /// [`Self::apply_final_recovery`] for a decision the engine made itself
    /// after classifying the failure as transient infrastructure. `infra`
    /// is set only by that engine path, never from an agent's output; an
    /// `escalate` it accompanies is recorded as an infra block.
    /// `completion_observation` is the engine's report that the failed step
    /// was a read-only completion observation, whose park ends the run
    /// `held` ([`Plan::held_on_completion_observation`]).
    pub(crate) fn apply_classified_final_recovery(
        &self,
        request: &FinalRecoveryRequest,
        output: Option<&Value>,
        infra: Option<TransientInfraBlock>,
        completion_observation: bool,
    ) -> Result<FinalRecoveryOutcome, OrbitError> {
        let decision = FinalRecoveryDecision::from_output(output);
        // Recorded beside the decision; a decision without one, such as an
        // older follower's, reads as `unknown`.
        let fault = FaultAttribution::of_output(output);
        if let FinalRecoveryDecision::Resume { step_id, .. } = &decision {
            return Ok(FinalRecoveryOutcome::Resume {
                step_id: step_id.trim().to_string(),
            });
        }
        self.ensure_coordination_task_write_permitted()?;
        // The status and note this run wrote, for the after-lock PR closure.
        let (outcome, replayed, transition) =
            self.with_task_write_locked(&request.task_id, || {
                if let Some(recorded) =
                    self.recorded_final_recovery(&request.task_id, &request.run_id)?
                {
                    let transition = self
                        .get_task_history(&request.task_id)?
                        .into_iter()
                        .find(|entry| {
                            matches!(
                                entry.event.as_str(),
                                FINAL_RECOVERY_COMPLETED_EVENT | REJECTED_EVENT | ARCHIVED_EVENT
                            ) && entry.transition_run_id() == Some(request.run_id.as_str())
                        })
                        .and_then(|entry| {
                            Some((entry.from_status?, entry.to_status?, entry.note?))
                        });
                    return Ok((recorded, true, transition));
                }
                let task = self.get_task(&request.task_id)?;
                let current = self.final_recovery_revision_after(&request.observed, &task)?;
                let mut plan = match refusal(&task, &current, request) {
                    Some(reason) => Plan::refused(&task, request, &decision, reason),
                    None => self.plan(&task, request, &decision, infra.as_ref())?,
                };
                if completion_observation {
                    plan.held_on_completion_observation(request);
                }
                // Completion checks guard a transition into done. `Plan::refused`
                // copies the current status, so an already-done task is not a
                // completion: the refusal comment and decision must still be
                // recorded, including when a mutation proposal is unapplied.
                if plan.status == TaskStatus::Done && task.status != TaskStatus::Done {
                    lifecycle::ensure_completion_gates(self, &task)?;
                    lifecycle::ensure_completion_run_stopped(
                        self,
                        &task,
                        None,
                        Some(&request.run_id),
                    )?;
                }
                self.write_plan(&task, request, &decision, &fault, &plan)?;
                let transition = Some((task.status, plan.status, plan.note.clone()));
                Ok((plan.outcome, false, transition))
            })?;
        if let Some((previous_status, committed_status, note)) = transition
            && committed_status.is_terminal()
        {
            let task = self.final_recovery_side_effect_task(&request.task_id)?;
            // A later lifecycle decision wins over this run's transition.
            if task.status != committed_status {
                return Ok(outcome);
            }
            self.record_resolves_side_effects(
                if replayed {
                    task.status
                } else {
                    previous_status
                },
                &task,
            );
            self.close_task_prs_after_transition(previous_status, &task, Some(&note));
        }
        Ok(outcome)
    }

    /// The revision `task` is at now, for a later [`Self::apply_final_recovery`]
    /// to compare against.
    pub fn final_recovery_revision(
        &self,
        task: &Task,
    ) -> Result<FinalRecoveryTaskRevision, OrbitError> {
        Ok(FinalRecoveryTaskRevision::of(
            task,
            &self.get_task_comments(&task.id)?,
            &self.get_task_history(&task.id)?,
        ))
    }

    /// The revision `task` is at now, measured against `observed`
    /// ([`FinalRecoveryTaskRevision::after`]), for judging whether it changed
    /// since.
    pub(crate) fn final_recovery_revision_after(
        &self,
        observed: &FinalRecoveryTaskRevision,
        task: &Task,
    ) -> Result<FinalRecoveryTaskRevision, OrbitError> {
        Ok(FinalRecoveryTaskRevision::after(
            observed,
            task,
            &self.get_task_comments(&task.id)?,
            &self.get_task_history(&task.id)?,
        ))
    }

    /// The outcome the applier recorded on the task for `run_id`'s decision,
    /// when it already applied one: read back from the typed decision it
    /// recorded with the task change. An operator or cleared-infra requeue of
    /// that run's block records a later one, which supersedes it.
    pub(crate) fn recorded_final_recovery(
        &self,
        task_id: &str,
        run_id: &str,
    ) -> Result<Option<FinalRecoveryOutcome>, OrbitError> {
        self.recorded_final_recovery_with(task_id, run_id, None)
    }

    pub(crate) fn recorded_final_recovery_with(
        &self,
        task_id: &str,
        run_id: &str,
        history: Option<&[TaskHistoryEntry]>,
    ) -> Result<Option<FinalRecoveryOutcome>, OrbitError> {
        let loaded;
        let history = match history {
            Some(history) => history,
            None => {
                loaded = self.get_task_history(task_id)?;
                &loaded
            }
        };
        Ok(helpers::authoritative_recovery_outcome(history, run_id)
            .map(|outcome| FinalRecoveryOutcome::from(outcome.clone())))
    }

    fn final_recovery_side_effect_task(&self, task_id: &str) -> Result<Task, OrbitError> {
        #[cfg(test)]
        if FAIL_SIDE_EFFECT_READ.with(|fail| fail.replace(false)) {
            return Err(OrbitError::Execution(
                "injected post-lock task read failure".to_string(),
            ));
        }
        self.get_task(task_id)
    }

    fn plan(
        &self,
        task: &Task,
        request: &FinalRecoveryRequest,
        decision: &FinalRecoveryDecision,
        infra: Option<&TransientInfraBlock>,
    ) -> Result<Plan, OrbitError> {
        let header = comment_header(request, decision);
        Ok(match decision {
            FinalRecoveryDecision::Resume { step_id, .. } => {
                return Err(OrbitError::Execution(format!(
                    "final recovery resume from `{step_id}` is applied by the workflow engine"
                )));
            }
            FinalRecoveryDecision::CompleteNoDiff {
                evidence_commit,
                rationale,
            } => match verify_on_base(&request.repo_root, &request.base_ref, evidence_commit) {
                Ok(commit) => {
                    let status = match request.completion {
                        FinalRecoveryCompletion::Review => TaskStatus::Review,
                        FinalRecoveryCompletion::Done => TaskStatus::Done,
                    };
                    let note = format!(
                        "final recovery (run_id={}): covering commit {commit} is reachable from \
                         '{}'",
                        request.run_id, request.base_ref
                    );
                    let execution_summary = task.execution_summary.trim().is_empty().then(|| {
                        format!(
                            "Outcome: success\nAlready delivered on '{}' by {commit} \
                             (verified by final recovery, run_id={}).\n{}",
                            request.base_ref,
                            request.run_id,
                            rationale.trim()
                        )
                    });
                    Plan {
                        status,
                        event: FINAL_RECOVERY_COMPLETED_EVENT,
                        note,
                        comment: format!(
                            "{header} outcome=completed status={status}\n\
                         evidence_commit: {commit}\nbase_ref: {}\nrationale: {}",
                            request.base_ref,
                            rationale.trim()
                        ),
                        execution_summary,
                        outcome: FinalRecoveryOutcome::Completed {
                            status,
                            evidence_commit: commit,
                        },
                        infra: None,
                        readmitted: false,
                        history: Vec::new(),
                        raise: None,
                    }
                }
                Err(reason) => {
                    let reason = format!("complete_no_diff refused: {reason}");
                    Plan::escalated_asking_action(
                        request,
                        &header,
                        &reason,
                        &format!(
                            "evidence_commit: {}\nrationale: {}",
                            evidence_commit.trim(),
                            rationale.trim()
                        ),
                        Some(reason.clone()),
                        &reason,
                        &format!(
                            "Find the commit that delivers this task on '{}', or move the task \
                             by hand.",
                            request.base_ref
                        ),
                    )
                }
            },
            FinalRecoveryDecision::Reject { reason, evidence } => Plan {
                status: TaskStatus::Rejected,
                event: REJECTED_EVENT,
                note: format!(
                    "final recovery (run_id={}): {}",
                    request.run_id,
                    reason.trim()
                ),
                comment: format!(
                    "{header} outcome=rejected\nreason: {}\nevidence: {}",
                    reason.trim(),
                    evidence.trim()
                ),
                execution_summary: None,
                outcome: FinalRecoveryOutcome::Rejected,
                infra: None,
                readmitted: false,
                history: Vec::new(),
                raise: None,
            },
            FinalRecoveryDecision::Archive { reason } => Plan {
                status: TaskStatus::Archived,
                event: ARCHIVED_EVENT,
                note: format!(
                    "final recovery (run_id={}): {}",
                    request.run_id,
                    reason.trim()
                ),
                comment: format!("{header} outcome=archived\nreason: {}", reason.trim()),
                execution_summary: None,
                outcome: FinalRecoveryOutcome::Archived,
                infra: None,
                readmitted: false,
                history: Vec::new(),
                raise: None,
            },
            FinalRecoveryDecision::Requeue { reason } => {
                let bound = request.requeue_bound;
                let recent = self.recent_requeues(&task.id, bound.window)?;
                if recent >= bound.max_requeues {
                    let limit = format!(
                        "requeue refused: final recovery already requeued this task {recent} \
                         time(s) in the last {} hour(s) (limit {})",
                        bound.window.num_hours(),
                        bound.max_requeues
                    );
                    Plan::escalated_asking_action(
                        request,
                        &header,
                        &limit,
                        &format!("requeue_reason: {}", reason.trim()),
                        Some(limit.clone()),
                        &limit,
                        "The failure keeps recurring; fix its cause before moving the task back \
                         to backlog.",
                    )
                } else if let Some(plan) =
                    self.unresumable_publication(task, request, &header, "requeue")?
                {
                    plan
                } else {
                    Plan {
                        status: TaskStatus::Backlog,
                        event: FINAL_RECOVERY_REQUEUED_EVENT,
                        note: format!(
                            "final recovery (run_id={}): {}",
                            request.run_id,
                            reason.trim()
                        ),
                        comment: format!(
                            "{header} outcome=requeued requeue={} of {} per {} hour(s)\n\
                             reason: {}",
                            recent + 1,
                            bound.max_requeues,
                            bound.window.num_hours(),
                            reason.trim()
                        ),
                        execution_summary: None,
                        outcome: FinalRecoveryOutcome::Requeued,
                        infra: None,
                        readmitted: false,
                        history: Vec::new(),
                        raise: None,
                    }
                }
            }
            FinalRecoveryDecision::ResumeRun { run_id, reason } => {
                self.plan_resume_run(task, request, &header, run_id.trim(), reason)
            }
            FinalRecoveryDecision::RerunCi { head_sha, reason } => {
                self.plan_rerun_ci(task, request, &header, head_sha.trim(), reason)
            }
            FinalRecoveryDecision::FrictionReported {
                friction_id,
                friction_title,
                friction_body,
                human_action,
                summary,
            } => {
                let friction = match (friction_id, friction_title, friction_body) {
                    (Some(id), _, _) if !id.trim().is_empty() => FrictionRef::Existing(id.trim()),
                    (_, Some(title), Some(body)) => FrictionRef::File {
                        title: title.trim(),
                        body: body.trim(),
                    },
                    _ => {
                        return Err(OrbitError::Execution(
                            "friction_reported reached the applier without a friction".to_string(),
                        ));
                    }
                };
                self.plan_friction_reported(
                    task,
                    request,
                    &header,
                    friction,
                    human_action,
                    summary.as_deref(),
                )
            }
            FinalRecoveryDecision::Decide {
                summary,
                options,
                recommended,
            } => {
                let answers = decision_option_answers(options, *recommended).map_err(|error| {
                    OrbitError::InvalidInput(format!("final recovery decide: {error}"))
                })?;
                let recommended_id = recommended.to_string();
                Plan::escalated_with_decision(
                    request,
                    &header,
                    summary.trim(),
                    "",
                    None,
                    RaisedDecision {
                        summary: summary.trim().to_string(),
                        answers,
                        recommended: Some(recommended_id),
                        human_action: None,
                        comment_head: String::new(),
                    },
                )
            }
            FinalRecoveryDecision::Escalate {
                diagnosis,
                human_action,
                summary,
            } => match infra {
                // The engine classified the failure; the block names its
                // condition so a passing probe requeues it.
                Some(infra) => Plan {
                    infra: Some(infra.clone()),
                    ..Plan::escalated(
                        request,
                        &header,
                        diagnosis.trim(),
                        &format!("human_action: {}", human_action.trim()),
                        Some(format!(
                            "blocked on transient infrastructure ({})",
                            infra.class.as_str()
                        )),
                    )
                },
                None => Plan::escalated_asking_action(
                    request,
                    &header,
                    diagnosis.trim(),
                    "",
                    None,
                    summary
                        .as_deref()
                        .unwrap_or_else(|| first_sentences(diagnosis)),
                    human_action,
                ),
            },
        })
    }

    /// Final-recovery requeues and resumes (and the retired blocked-task triage's) recorded in
    /// the trailing `window`: the one count the requeue bound reads, shared
    /// by final recovery and the blocked-task triage. A caller that cannot
    /// read it must not requeue or resume.
    pub(crate) fn recent_requeues(
        &self,
        task_id: &str,
        window: Duration,
    ) -> Result<usize, OrbitError> {
        #[cfg(test)]
        if FAIL_REQUEUE_COUNT_READ.with(|fail| fail.replace(false)) {
            return Err(OrbitError::Store(
                "injected requeue count read failure".to_string(),
            ));
        }
        let since = Utc::now() - window;
        Ok(self
            .get_task_history(task_id)?
            .iter()
            .filter(|entry| {
                matches!(
                    entry.event.as_str(),
                    FINAL_RECOVERY_REQUEUED_EVENT
                        | FINAL_RECOVERY_RESUMED_EVENT
                        | super::super::blocked_recovery::BLOCKED_TASK_TRIAGE_RESUMED_EVENT
                ) && entry.at >= since
            })
            .count())
    }

    /// The escalation a requeue of `task` (by `step`) takes instead when the
    /// failed run published a candidate whose source the next run's
    /// candidate resume would refuse: preserving it would only admit a
    /// successor that fails before implementation. The plan records the
    /// failed identity predicate as a typed history entry and asks for a
    /// discard. `None` when nothing is published or the source passes.
    pub(super) fn unresumable_publication(
        &self,
        task: &Task,
        request: &FinalRecoveryRequest,
        header: &str,
        step: &str,
    ) -> Result<Option<Plan>, OrbitError> {
        let Some(reason) = crate::app::port::TaskJob(self)
            .published_requeue_identity_refusal(task, &request.run_id)?
        else {
            return Ok(None);
        };
        let diagnosis = format!(
            "{step} refused: run {} published a candidate the next run cannot resume; its \
             source is not an exact owner-local single-task execution: {reason}",
            request.run_id
        );
        let human_action = format!(
            "Discard the candidate (orbit task update {} --status backlog --discard-candidate) \
             so the next run implements fresh, or repair the published pull request through \
             explicit source repair.",
            task.id
        );
        let note = serde_json::json!({
            "source_run_id": request.run_id,
            "step": step,
            "reason": reason.code(),
        });
        let mut plan = Plan::escalated_asking_action(
            request,
            header,
            &diagnosis,
            "",
            Some(diagnosis.clone()),
            &diagnosis,
            &human_action,
        );
        plan.history.push(TaskHistoryEntry {
            at: Utc::now(),
            by: SYSTEM_ACTOR_LABEL.to_string(),
            event: super::FINAL_RECOVERY_UNRESUMABLE_PUBLICATION_EVENT.to_string(),
            note: Some(note.to_string()),
            from_status: None,
            to_status: None,
            operation_id: None,
            decision: None,
            surface: None,
            caller: None,
        });
        Ok(Some(plan))
    }

    fn write_plan(
        &self,
        task: &Task,
        request: &FinalRecoveryRequest,
        decision: &FinalRecoveryDecision,
        fault: &FaultAttribution,
        plan: &Plan,
    ) -> Result<(), OrbitError> {
        let comment = TaskComment {
            at: Utc::now(),
            by: SYSTEM_ACTOR_LABEL.to_string(),
            message: plan.comment.clone(),
            operation_id: None,
        };
        // An escalation that raises a decision request writes its comment
        // with the request, which names the request's id; the store stamps
        // that id's block episode, so it is known only after this write.
        let raised = plan
            .raise
            .as_ref()
            .filter(|_| plan.status == TaskStatus::Blocked);
        // The comment is the human-readable record; the typed decision is
        // what a replay and the blocked-task backstop read back.
        let decided = plan.outcome.applied().map(|outcome| TaskHistoryEntry {
            at: comment.at,
            by: SYSTEM_ACTOR_LABEL.to_string(),
            event: FINAL_RECOVERY_DECIDED_EVENT.to_string(),
            note: plan.comment.lines().next().map(str::to_string),
            from_status: None,
            to_status: None,
            operation_id: None,
            decision: Some(TaskDecision::FinalRecovery {
                run_id: request.run_id.clone(),
                decision: decision.kind().to_string(),
                outcome,
                fault: fault.fault,
                fault_evidence: fault.fault_evidence.clone(),
                fault_judged_by: fault.judged_by.clone(),
            }),
            surface: None,
            caller: None,
        });
        let published = if matches!(plan.outcome, FinalRecoveryOutcome::Requeued)
            && !plan.readmitted
        {
            crate::app::port::TaskJob(self).published_owner_preservation(task, &request.run_id)?
        } else {
            None
        };
        let infra = plan
            .infra
            .as_ref()
            .map(|infra| {
                serde_json::to_string(infra).map(|note| TaskHistoryEntry {
                    at: comment.at,
                    by: SYSTEM_ACTOR_LABEL.to_string(),
                    event: TRANSIENT_INFRA_BLOCKED_EVENT.to_string(),
                    note: Some(note),
                    from_status: None,
                    to_status: None,
                    operation_id: None,
                    decision: None,
                    surface: None,
                    caller: None,
                })
            })
            .transpose()
            .map_err(|error| OrbitError::Execution(format!("encode infra block: {error}")))?;
        let transition = plan.status != task.status;
        // A requeue is a new retry decision even if the task is already in
        // backlog. Its event must guard cleanup and count toward the bound.
        let record_status = !plan.readmitted
            && (transition || matches!(plan.outcome, FinalRecoveryOutcome::Requeued));
        let append_comments = if raised.is_some() {
            Vec::new()
        } else {
            vec![comment.clone()]
        };
        self.stores().task_records().update(
            &task.id,
            StoreTaskUpdateParams {
                actor: SYSTEM_ACTOR_LABEL.to_string(),
                execution_summary: plan.execution_summary.clone(),
                status: transition.then_some(plan.status),
                status_event: record_status.then(|| plan.event.to_string()),
                status_note: record_status.then(|| plan.note.clone()),
                status_decision: record_status.then(|| TaskDecision::RunTransition {
                    run_id: request.run_id.clone(),
                }),
                append_history: decided
                    .clone()
                    .into_iter()
                    .chain(published.clone())
                    .chain(infra.clone())
                    .chain(plan.history.clone())
                    .collect(),
                append_comments,
                expected_status: (!plan.readmitted).then(|| vec![task.status]),
                ..Default::default()
            },
        )?;
        if let Some(raise) = raised {
            self.raise_final_recovery_decision(&task.id, raise, comment)?;
        }
        Ok(())
    }

    /// Open the decision request a blocked task's human answers, bound to
    /// the block episode this decision just recorded (or the current one,
    /// when the task was already blocked). Raised unconditionally: the
    /// request is how final recovery asks, whatever the digest channel
    /// setting says. `comment` is the run's `final_recovery` comment, which
    /// is written here, ending with the raised request's id. The caller
    /// holds the task write lock.
    fn raise_final_recovery_decision(
        &self,
        task_id: &str,
        raise: &RaisedDecision,
        mut comment: TaskComment,
    ) -> Result<(), OrbitError> {
        let history = self.get_task_history(task_id)?;
        let Some(blocked) = history
            .iter()
            .rfind(|entry| entry.to_status == Some(TaskStatus::Blocked))
        else {
            // No block episode to bind a request to: record the comment alone.
            comment.message = raise.comment_head.clone();
            self.stores().task_records().update(
                task_id,
                StoreTaskUpdateParams {
                    actor: SYSTEM_ACTOR_LABEL.to_string(),
                    append_comments: vec![comment],
                    ..Default::default()
                },
            )?;
            return Ok(());
        };
        let now = Utc::now().max(blocked.at);
        let mut answers = raise.answers.clone();
        let task = self.get_task(task_id)?;
        if self.handoff_receipt(&task)?.is_none()
            && !self.run_published_through_pipeline(&task)?
            && self.held_candidate_requeue(&task)?.is_none()
            && self
                .kept_claim_requeue(&task)
                .is_ok_and(|kept| kept.is_none())
            && let Err(error) = self.guard_uncommitted_requeue(&task)
        {
            for answer in &mut answers {
                if answer.option.as_ref().is_some_and(|option| {
                    !matches!(
                        option.action,
                        Some(
                            DecisionAction::Reject | DecisionAction::Land | DecisionAction::Archive
                        )
                    )
                }) {
                    answer.consequence = format!(
                        "This answer's backlog return is refused while the retained worktree needs attention. {error}"
                    );
                }
            }
        }
        let mut request = DecisionRequest::new(
            task_id.to_string(),
            DecisionGate::BlockTriage,
            answers,
            DecisionBinding::BlockEpisode {
                episode: blocked
                    .at
                    .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
            },
            "final_recovery".to_string(),
            now,
        )
        .with_summary(raise.summary.clone(), raise.recommended.clone())
        .with_category(&self.workspace_id()?);
        if let Some(action) = &raise.human_action {
            request = request.with_human_action(action.clone());
        }
        let entry = request.history_entry(SYSTEM_ACTOR_LABEL);
        comment.message = format!("{}\ndecision: {}", raise.comment_head, request.id);
        self.stores().task_records().update(
            task_id,
            StoreTaskUpdateParams {
                actor: SYSTEM_ACTOR_LABEL.to_string(),
                append_history: vec![entry.clone()],
                append_comments: vec![comment],
                expected_status: Some(vec![TaskStatus::Blocked]),
                ..Default::default()
            },
        )?;
        Ok(())
    }
}

/// The opening of `text` for a card: its first two sentences, at most 280
/// characters.
fn first_sentences(text: &str) -> &str {
    let text = text.trim();
    let mut end = text.len();
    let mut sentences = 0;
    for (index, ch) in text.char_indices() {
        if matches!(ch, '.' | '!' | '?')
            && text[index + ch.len_utf8()..]
                .chars()
                .next()
                .is_none_or(char::is_whitespace)
        {
            sentences += 1;
            if sentences == 2 {
                end = index + ch.len_utf8();
                break;
            }
        }
    }
    let mut end = end.min(280);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Why the decision may not be applied to `task`, at `current`, at all, if
/// it may not.
fn refusal(
    task: &Task,
    current: &FinalRecoveryTaskRevision,
    request: &FinalRecoveryRequest,
) -> Option<String> {
    if task.status.is_terminal() {
        return Some(format!(
            "task is already {}; {TERMINAL_REFUSAL_MARK}",
            task.status
        ));
    }
    if current.changed_since(&request.observed) {
        return Some(format!(
            "task changed after the failure (was {} at {}, now {} at {}); the later decision \
             stands",
            request.observed.status,
            request.observed.updated_at.to_rfc3339(),
            current.status,
            current.updated_at.to_rfc3339()
        ));
    }
    None
}

fn comment_header(request: &FinalRecoveryRequest, decision: &FinalRecoveryDecision) -> String {
    format!(
        "final_recovery run_id={} decision={}",
        request.run_id,
        decision.kind()
    )
}
