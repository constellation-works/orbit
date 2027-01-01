//! The write a final-recovery decision plans for its task: the status,
//! history and comment it applies, and the decision request an escalation
//! raises beside them.

use orbit_types::task::{
    DecisionAction, DecisionAnswer, DecisionOption, RecordedEscalation, Task, TaskHistoryEntry,
    TaskStatus,
};
use orbit_types::workflow::{FinalRecoveryAct, FinalRecoveryDecision, TransientInfraBlock};

use super::planning::first_sentences;
use super::request::{FinalRecoveryOutcome, FinalRecoveryRequest};
use crate::app::task::decision::{RESUME_PR_LABEL, option_returns_blocked_task_to_backlog};
use crate::app::task::requeue::job_resume_command;
use crate::app::task::{
    OwnerSourceIdentityRefusal, PipelineWaitPublication, PublicationAct, RunResumableCheck,
};

pub(super) const REJECTED_EVENT: &str = "final_recovery_rejected";

pub(super) const ARCHIVED_EVENT: &str = "final_recovery_archived";

const ESCALATED_EVENT: &str = "final_recovery_escalated";

/// The one answer a held completion observation's request offers: it keeps
/// the task blocked for this episode and applies nothing.
const HELD_OBSERVATION_ANSWER_ID: &str = "dismiss";

/// How a reader starts over: the task's own button, by its label.
pub(super) const START_OVER: &str =
    "To start over, press \"Discard and re-implement\" on this task.";

/// How a reader resumes the stopped run: the task's next step, by its label.
pub(super) const RESUME_STEP: &str = "press \"Run\" next to \"Resume\" on this task";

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
    /// What an escalation records and asks its human.
    pub(super) raise: Option<Escalation>,
}

impl Plan {
    /// An escalation that opens no decision request. `detail` is empty or
    /// the `human_action: ` to take.
    pub(super) fn escalated(
        request: &FinalRecoveryRequest,
        header: &str,
        diagnosis: &str,
        detail: &str,
        override_reason: Option<String>,
    ) -> Self {
        let summary = one_line(
            override_reason
                .as_deref()
                .unwrap_or_else(|| first_sentences(diagnosis)),
        );
        let record = RecordedEscalation {
            summary,
            diagnosis: diagnosis.to_string(),
            facts: None,
            next_action: detail.strip_prefix("human_action: ").map(str::to_string),
        };
        Self {
            status: TaskStatus::Blocked,
            event: ESCALATED_EVENT,
            note: record.line(&request.run_id),
            comment: format!("{header} outcome=escalated"),
            execution_summary: None,
            outcome: FinalRecoveryOutcome::Escalated {
                reason: override_reason,
            },
            infra: None,
            readmitted: false,
            history: Vec::new(),
            raise: Some(Escalation {
                record,
                request: None,
            }),
        }
    }

    /// An escalation that opens `raise`, the request that carries what the
    /// human is asked, and says the request's summary. `facts` are any the
    /// request does not carry.
    pub(super) fn escalated_with_decision(
        request: &FinalRecoveryRequest,
        header: &str,
        diagnosis: &str,
        facts: &str,
        override_reason: Option<String>,
        raise: RaisedDecision,
    ) -> Self {
        let mut plan = Self::escalated(request, header, diagnosis, "", override_reason);
        if let Some(escalation) = plan.raise.as_mut() {
            let summary = one_line(&raise.summary);
            if !summary.is_empty() {
                escalation.record.summary = summary;
            }
            escalation.record.facts = (!facts.is_empty()).then(|| facts.to_string());
            plan.note = escalation.record.line(&request.run_id);
            escalation.request = Some(raise);
        }
        plan
    }

    pub(super) fn refused(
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

    /// Re-ask a requeue-only question for a run the engine will end `held`
    /// on a read-only completion observation.
    ///
    /// A park applied for such a run leaves it `held` as
    /// `delivery_forge_observation_unavailable`. A requeue of a held source
    /// is refused (it is not a conclusively stopped failed delivery), so a
    /// "Done — requeue" answer could never apply. The request instead keeps
    /// the task blocked and names the candidate-preserving act: resuming
    /// the held run re-reads the pull request at its published head and
    /// readmits the task. Requests with options of their own are left as
    /// they are.
    pub(super) fn held_on_completion_observation(&mut self, request: &FinalRecoveryRequest) {
        let Some(raise) = self.decision_request_mut() else {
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
            consequence: "The task stays blocked and its pull request is kept. Nothing runs \
                          until the held run is resumed."
                .to_string(),
            option: None,
            acts: Vec::new(),
        }];
        raise.recommended = Some(HELD_OBSERVATION_ANSWER_ID.to_string());
        raise.lead_with(
            &format!(
                "Once GitHub answers again, {RESUME_STEP}. The run then reads the pull request \
                 again and goes on with the same change."
            ),
            &format!(
                "Run {run_id} ends held on a read-only forge observation \
                 (delivery_forge_observation_unavailable); its pull request and published head \
                 are kept, and a requeue is refused while it is held. Once the forge answers, run \
                 `orbit job resume {run_id}`: it reads the pull request again at its published \
                 head and readmits the task on the same candidate."
            ),
        );
    }

    /// An interrupted published run cannot be requeued as a repair source,
    /// even after its original worker exits, so the answer refuses every
    /// backlog return without a changing rewrite. Strip those options, keep
    /// `dismiss` when none remain, and direct the operator to the checkpoint
    /// resume after the worker stops.
    pub(super) fn interrupted_run(&mut self, request: &FinalRecoveryRequest, task: &Task) {
        let run_id = &request.run_id;
        let act = format!(
            "The run was interrupted and may still be working. Once it has stopped, {RESUME_STEP}."
        );
        let route = format!(
            "Run {run_id} is interrupted and its original worker may still be running. \
             Wait for that worker to stop, then run `orbit job resume {run_id}` to resume \
             its checkpoints. A requeue cannot repair an interrupted published source."
        );
        self.strip_unrequeueable_backlog_options(task, &act, &route);
    }

    /// A published run whose non-rewrite backlog return is locally refused
    /// (such as a terminal non-review hold or a run outside the bound
    /// publication lineage) must not raise options that would be refused on
    /// apply. Strip those options, keep `dismiss` when none remain, and record
    /// the act that moves the task on, with its exact route.
    pub(super) fn unrequeueable_publication(&mut self, task: &Task, act: &PublicationAct) {
        self.strip_unrequeueable_backlog_options(task, act.act, &act.route);
        if act.clear_recommendation
            && let Some(raise) = self.decision_request_mut()
        {
            raise.recommended = None;
        }
    }

    /// The decision request this plan raises, if it raises one.
    pub(super) fn decision_request_mut(&mut self) -> Option<&mut RaisedDecision> {
        self.raise.as_mut()?.request.as_mut()
    }

    fn strip_unrequeueable_backlog_options(&mut self, task: &Task, act: &str, route: &str) {
        let Some(raise) = self.decision_request_mut() else {
            return;
        };
        raise.answers.retain(|answer| {
            !answer.option.as_ref().is_some_and(|option| {
                let changes_spec =
                    option.rewrite.as_ref().is_some_and(|rewrite| {
                        rewrite.description.as_ref().is_some_and(|description| {
                            description.trim() != task.description.trim()
                        }) || rewrite
                            .acceptance_criteria
                            .as_ref()
                            .is_some_and(|criteria| *criteria != task.acceptance_criteria)
                    });
                !changes_spec && option_returns_blocked_task_to_backlog(&option.action)
            })
        });
        if raise.answers.is_empty() {
            raise.answers = vec![DecisionAnswer {
                risk_tier: Default::default(),
                id: "dismiss".to_string(),
                label: "Keep blocked".to_string(),
                consequence: "The task stays blocked and nothing is requeued.".to_string(),
                option: None,
                acts: Vec::new(),
            }];
            raise.recommended = Some("dismiss".to_string());
        } else if raise
            .recommended
            .as_ref()
            .is_some_and(|id| !raise.answers.iter().any(|answer| &answer.id == id))
        {
            raise.recommended = None;
        }
        raise.lead_with(act, route);
    }
}

/// What an escalation records on its block, and the decision request it
/// raises there, if any.
pub(super) struct Escalation {
    pub(super) record: RecordedEscalation,
    pub(super) request: Option<RaisedDecision>,
}

impl Escalation {
    /// The comment's one line under its header: the summary, then the next
    /// step or, when none is asked, the decision request to answer.
    pub(super) fn comment_line(&self, decision_id: Option<&str>) -> String {
        let summary = &self.record.summary;
        let action = self
            .request
            .as_ref()
            .and_then(|request| request.human_action.as_deref())
            .or(self.record.next_action.as_deref())
            .map(one_line)
            .filter(|action| !action.is_empty());
        let stop = if summary.ends_with(['.', '!', '?']) {
            ""
        } else {
            "."
        };
        match (action, decision_id) {
            (Some(action), _) => format!("{summary}{stop} Next step: {action}"),
            (None, Some(id)) => format!("{summary}{stop} decision: {id}"),
            (None, None) => summary.clone(),
        }
    }
}

/// The decision request an escalation opens on the task it blocks.
///
/// `summary` and `human_action` are what its card says: plain words that name
/// no command and no internal check, since the reader may have only the
/// card's buttons. `finding` and `route` are the technical text behind them.
pub(super) struct RaisedDecision {
    pub(super) summary: String,
    pub(super) answers: Vec<DecisionAnswer>,
    pub(super) recommended: Option<String>,
    pub(super) human_action: Option<String>,
    /// What was found, in full, when `summary` is a shorter account of it.
    pub(super) finding: Option<String>,
    /// How an operator at a shell does what `human_action` asks.
    pub(super) route: Option<String>,
    pub(super) act: Option<FinalRecoveryAct>,
    pub(super) wait_history: Vec<String>,
}

impl RaisedDecision {
    pub(super) fn asking_action(
        summary: &str,
        act: Option<FinalRecoveryAct>,
        human_action: &str,
    ) -> Self {
        Self {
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
                acts: Vec::new(),
            }],
            recommended: Some("done".to_string()),
            human_action: Some(human_action.trim().to_string()),
            finding: None,
            route: None,
            act,
            wait_history: Vec::new(),
        }
    }

    pub(super) fn review_wait(summary: &str, wait_history: Vec<String>) -> Self {
        Self {
            summary: summary.to_string(),
            answers: vec![DecisionAnswer {
                risk_tier: Default::default(),
                id: "done".to_string(),
                label: "Requeue the task".to_string(),
                consequence: "The task returns to backlog for another attempt.".to_string(),
                option: Some(DecisionOption {
                    summary: "Requeue the task".to_string(),
                    rewrite: None,
                    action: Some(DecisionAction::Requeue),
                }),
                acts: Vec::new(),
            }],
            recommended: Some("done".to_string()),
            human_action: None,
            finding: None,
            route: None,
            act: Some(FinalRecoveryAct::Reversible),
            wait_history,
        }
    }

    /// Choose the wait-review decision request for `task` based on whether its
    /// bound run has an authenticated pipeline pull request, recorded pipeline
    /// output that a requeue cannot resume as a pipeline PR, or neither.
    pub(super) fn review_wait_decision(
        publication: Option<PipelineWaitPublication>,
        resumable: Option<(&str, RunResumableCheck)>,
        summary: &str,
        wait_history: Vec<String>,
        task: &Task,
    ) -> Self {
        match publication {
            Some(PipelineWaitPublication::AuthenticatedPr) => {
                Self::review_published_wait(summary, wait_history, task)
            }
            Some(PipelineWaitPublication::Unresumable(refusal)) => {
                Self::review_unresumable_pipeline_wait(
                    summary,
                    wait_history,
                    task,
                    refusal,
                    resumable,
                )
            }
            None => Self::review_wait(summary, wait_history),
        }
    }

    /// The wait review for `task` when its bound run pushed or recorded a
    /// pipeline publication that a requeue cannot resume as a pipeline pull
    /// request (for example, `push` succeeded without an authenticated `pr_open`
    /// checkpoint). Offers keeping the task blocked as a settleable option
    /// and gives actionable guidance for that recorded state.
    pub(super) fn review_unresumable_pipeline_wait(
        summary: &str,
        wait_history: Vec<String>,
        task: &Task,
        refusal: Option<OwnerSourceIdentityRefusal>,
        resumable: Option<(&str, RunResumableCheck)>,
    ) -> Self {
        let run = task
            .job_run_id
            .as_deref()
            .map_or_else(|| "The task's run".to_string(), |id| format!("Run {id}"));
        let resume_prefix = match &resumable {
            Some((run_id, RunResumableCheck::Resumable)) => Some((
                format!(
                    "The run can still be resumed with its change. To continue with that change, \
                     {RESUME_STEP}."
                ),
                format!(
                    "Run {run_id} can still be resumed from its checkpoints with `{}`. ",
                    job_resume_command(run_id)
                ),
                false,
            )),
            Some((run_id, RunResumableCheck::Unavailable(why))) => Some((
                "Orbit could not check without side effects whether this run can be resumed. \
                 Inspect the run before discarding its change."
                    .to_string(),
                format!(
                    "Orbit could not check without side effects whether `{}` can resume run \
                     {run_id} ({why}). ",
                    job_resume_command(run_id)
                ),
                true,
            )),
            _ => None,
        };
        let base_route = match refusal {
            Some(OwnerSourceIdentityRefusal::PrCheckpointMissing) => format!(
                "{run} pushed a branch, but recorded no authenticated pull request \
                 (`pr_open` did not succeed), so there is no pipeline pull request to \
                 resume or wait on checks for. Answer `dismiss` to keep the task blocked; \
                 once the run stops, discard the candidate with `orbit task requeue {id} \
                 --discard-candidate --reason '<why the candidate should be discarded>'` \
                 so the next run implements fresh (or run `orbit task requeue {id} \
                 --reason '<why the candidate can continue>'` only if its failure handoff \
                 separately published a `[BLOCKED]` pull request). Without inherited \
                 source-repair input and an authenticated failed `pr_open` attempt, \
                 explicit source repair cannot adopt this push.",
                id = task.id
            ),
            Some(reason) => format!(
                "{run} published a candidate that a pipeline requeue cannot resume \
                 ({reason}). Answer `dismiss` to keep the task blocked; once the run \
                 stops, discard the candidate with `orbit task requeue {id} \
                 --discard-candidate --reason '<why the candidate should be discarded>'` \
                 so the next run implements fresh, or repair it through explicit source \
                 repair.",
                id = task.id
            ),
            None => format!(
                "{run} pushed or recorded pipeline output outside an owner pull-request \
                 publication, so a pipeline requeue cannot resume a pull request. Answer \
                 `dismiss` to keep the task blocked; once the run stops, discard the \
                 candidate with `orbit task requeue {id} --discard-candidate --reason \
                 '<why the candidate should be discarded>'` so the next run implements \
                 fresh.",
                id = task.id
            ),
        };
        let stands = match refusal {
            Some(OwnerSourceIdentityRefusal::PrCheckpointMissing) | None => {
                "The run pushed its change but opened no pull request of its own, so there is \
                 nothing to wait for."
            }
            Some(_) => "A new run cannot go on from the change this run published.",
        };
        let (human_action, route, clear_recommended) = match resume_prefix {
            Some((act, prefix, clear)) => (
                format!(
                    "{stands} {act} Only if you want to start over, press \"Discard and \
                     re-implement\" on this task."
                ),
                format!("{prefix}{base_route}"),
                clear,
            ),
            None => (format!("{stands} {START_OVER}"), base_route, false),
        };
        let mut decision =
            Self::keep_blocked(summary, human_action, wait_history).with_route(route);
        if clear_recommended {
            decision.recommended = None;
        }
        decision
    }

    pub(super) fn keep_blocked(
        summary: &str,
        human_action: String,
        wait_history: Vec<String>,
    ) -> Self {
        Self {
            summary: summary.to_string(),
            answers: vec![DecisionAnswer {
                risk_tier: Default::default(),
                id: "dismiss".to_string(),
                label: "Keep blocked".to_string(),
                consequence: "The task stays blocked and nothing is requeued.".to_string(),
                option: None,
                acts: Vec::new(),
            }],
            recommended: Some("dismiss".to_string()),
            human_action: Some(human_action),
            finding: None,
            route: None,
            act: Some(FinalRecoveryAct::Reversible),
            wait_history,
        }
    }

    /// The wait review for `task` when its bound run published its pull
    /// request through its own pipeline. Its requeue resumes that pull
    /// request, which is admitted only once every required check on the
    /// recorded head has passed, and an expired wait or a spent requeue
    /// bound means that has not happened. The request also offers keeping
    /// the task blocked, which always applies, recommends it, and names the
    /// routes that move the task on.
    pub(super) fn review_published_wait(
        summary: &str,
        wait_history: Vec<String>,
        task: &Task,
    ) -> Self {
        let mut raise = Self::review_wait(summary, wait_history);
        if let Some(done) = raise.answers.first_mut() {
            done.label = RESUME_PR_LABEL.to_string();
            done.consequence = "The task returns to backlog and its next run goes on with the \
                                published pull request. Refused until every required check of \
                                that pull request has passed."
                .to_string();
            if let Some(option) = done.option.as_mut() {
                option.summary.clone_from(&done.label);
            }
        }
        raise.answers.push(DecisionAnswer {
            risk_tier: Default::default(),
            id: "dismiss".to_string(),
            label: "Keep blocked".to_string(),
            consequence: "The task stays blocked and its pull request is kept; nothing is \
                          requeued."
                .to_string(),
            option: None,
            acts: Vec::new(),
        });
        raise.recommended = Some("dismiss".to_string());
        let run = task
            .job_run_id
            .as_deref()
            .map_or_else(|| "The task's run".to_string(), |id| format!("Run {id}"));
        raise.human_action = Some(format!(
            "The pull request can go on once all its required checks pass. When the base branch \
             passes them, run the failed ones again on GitHub, then press \"{RESUME_PR_LABEL}\". \
             {START_OVER}"
        ));
        raise.route = Some(format!(
            "{run} published this task's pull request, and a requeue resumes it only \
             once every required check on its recorded head has passed. Once the base branch \
             is green, rerun the pull request's failed required checks, then answer `done` \
             (or run `orbit task requeue {id} --reason '<why the candidate can continue>'`). \
             To start over instead, discard the candidate with `orbit task requeue {id} \
             --discard-candidate --reason '<why the candidate should be discarded>'`.",
            id = task.id
        ));
        raise
    }

    /// This request with the technical finding its summary stands for.
    pub(super) fn with_finding(mut self, finding: &str) -> Self {
        self.finding = Some(finding.trim().to_string());
        self
    }

    /// This request with the exact route its act stands for.
    pub(super) fn with_route(mut self, route: String) -> Self {
        self.route = Some(route);
        self
    }

    /// The technical text behind the card, if there is more than it says.
    pub(super) fn operator_detail(&self) -> Option<String> {
        let parts: Vec<&str> = [&self.finding, &self.route]
            .into_iter()
            .flatten()
            .map(String::as_str)
            .filter(|part| *part != self.summary)
            .collect();
        (!parts.is_empty()).then(|| parts.join("\n"))
    }

    /// Put `act` and its `route` before what the request already asks, which
    /// says how to start over only if `act` does not.
    fn lead_with(&mut self, act: &str, route: &str) {
        if act.contains("Discard and re-implement")
            && let Some(asked) = self.human_action.as_mut()
        {
            *asked = asked.replace(START_OVER, "");
        }
        let before = |first: &str, earlier: Option<String>| match earlier {
            Some(earlier) if !earlier.trim().is_empty() => format!("{first} {}", earlier.trim()),
            _ => first.to_string(),
        };
        self.human_action = Some(before(act, self.human_action.take()));
        self.route = Some(before(route, self.route.take()));
    }
}

/// `text` with every run of whitespace, line breaks included, as one space.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn comment_header(
    request: &FinalRecoveryRequest,
    decision: &FinalRecoveryDecision,
) -> String {
    format!(
        "final_recovery run_id={} decision={}",
        request.run_id,
        decision.kind()
    )
}
