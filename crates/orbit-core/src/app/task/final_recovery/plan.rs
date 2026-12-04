//! The write a final-recovery decision plans for its task: the status,
//! history and comment it applies, and the decision request an escalation
//! raises beside them.

use orbit_types::task::{
    DecisionAction, DecisionAnswer, DecisionOption, Task, TaskHistoryEntry, TaskStatus,
};
use orbit_types::workflow::{FinalRecoveryDecision, TransientInfraBlock};

use super::request::{FinalRecoveryOutcome, FinalRecoveryRequest};

pub(crate) const FINAL_RECOVERY_COMPLETED_EVENT: &str = "final_recovery_completed";

pub(super) const REJECTED_EVENT: &str = "final_recovery_rejected";

pub(super) const ARCHIVED_EVENT: &str = "final_recovery_archived";

const ESCALATED_EVENT: &str = "final_recovery_escalated";

/// The one answer a held completion observation's request offers: it keeps
/// the task blocked for this episode and applies nothing.
const HELD_OBSERVATION_ANSWER_ID: &str = "dismiss";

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
    /// the request does not carry, then the request's id (see
    /// `persist::raise_final_recovery_decision`).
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
    pub(super) summary: String,
    pub(super) answers: Vec<DecisionAnswer>,
    pub(super) recommended: Option<String>,
    pub(super) human_action: Option<String>,
    /// The `final_recovery` comment up to the `diagnosis:` line. The
    /// request carries the options, consequences, recommendation and human
    /// action, so the comment adds only the request's id after this.
    pub(super) comment_head: String,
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
