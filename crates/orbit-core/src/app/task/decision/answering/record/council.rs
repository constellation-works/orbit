//! Act council and pre-approved allow-line answer entries.

use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_types::task::{
    ACT_ALLOW_ACTOR, ACT_COUNCIL_ACTOR, ActAllowCitation, ActCouncilState, DecisionRequest,
    MachineApproval,
};

use super::entry::{AnswerAuthor, answer_decision_request_admitted};
use crate::app::task;
use crate::app::task::decision::allow_settle::ActAllows;
use crate::app::task::decision::council::ActCouncils;
use crate::runtime::record_actor::actor_for_label;

impl ActCouncils<'_> {
    /// Answer the act request `request_id` with `answer_id` as the council of
    /// run `run_id`, whose ballots reached its threshold. The writer is
    /// `act:council`, an automation actor, and the provenance names the run.
    ///
    /// Under the holder's write lock the approval is judged again as the host's
    /// `[acts]` table reads now: refused, with nothing applied, unless the
    /// table is `on` and unchanged since the council sat, and every act of the
    /// option is still one a council may approve. A refusal leaves the request
    /// open for the operator.
    pub(in crate::app::task::decision) fn answer(
        &self,
        request_id: &str,
        answer_id: &str,
        run_id: &str,
    ) -> Result<DecisionRequest, OrbitError> {
        let rt = self.0;
        rt.stored().ensure_coordination_task_write_permitted()?;
        let mut write = task::current_task_write_provenance().unwrap_or_default();
        write.actor = Some(Box::new(actor_for_label(ACT_COUNCIL_ACTOR)));
        task::with_task_write_provenance(write, || {
            answer_decision_request_admitted(
                rt,
                request_id,
                answer_id,
                None,
                AnswerAuthor {
                    human: false,
                    label: ACT_COUNCIL_ACTOR.to_string(),
                    provenance: Some(format!("council {run_id}")),
                    allowed: None,
                },
                (
                    |request| self.approval_admitted(request, answer_id, run_id),
                    || {},
                ),
            )
        })
    }

    /// Whether the council of run `run_id` may approve `request` with
    /// `answer_id` now.
    fn approval_admitted(
        &self,
        request: &DecisionRequest,
        answer_id: &str,
        run_id: &str,
    ) -> Result<(), OrbitError> {
        let refused = |why: String| {
            OrbitError::decision_refused(
                DecisionRefusalCode::CallerNotAllowed,
                format!(
                    "decision request `{}` was not approved by its council: {why}. Nothing was applied; it is the operator's",
                    request.id
                ),
            )
        };
        let council = request
            .act_council
            .as_deref()
            .filter(|council| council.run_id == run_id)
            .ok_or_else(|| refused(format!("run `{run_id}` is not its council run")))?;
        if council.shadow {
            return Err(refused(
                "the council sat in shadow, where its ballots are only recorded".to_string(),
            ));
        }
        if council.state != ActCouncilState::Approved || council.answer_id != answer_id {
            return Err(refused(
                "its ballots have not reached the threshold for this option".to_string(),
            ));
        }
        let plan = self.plan(request).map_err(&refused)?;
        if plan.acts.machine_approval != MachineApproval::On {
            return Err(refused(format!(
                "acts.machine_approval is {}",
                plan.acts.machine_approval
            )));
        }
        if plan.table_revision() != council.table_revision || plan.answer_id != answer_id {
            return Err(refused(
                "the [acts] table changed since the council sat".to_string(),
            ));
        }
        Ok(())
    }
}

impl ActAllows<'_> {
    /// Answer the act request `request_id` with `answer_id` as a pre-approved
    /// line: the writer is `act:allow`, an automation actor, the provenance
    /// names the entry, and the resolution records `allowed`, the entry and the
    /// words its run executes. `admit` judges the request again on the fresh
    /// read under the holder's write lock; a refusal applies nothing and leaves
    /// the request open for its approval.
    pub(in crate::app::task::decision) fn answer(
        &self,
        request_id: &str,
        answer_id: &str,
        allowed: ActAllowCitation,
        admit: impl Fn(&DecisionRequest) -> Result<(), OrbitError>,
    ) -> Result<DecisionRequest, OrbitError> {
        let rt = self.0;
        rt.stored().ensure_coordination_task_write_permitted()?;
        let mut write = task::current_task_write_provenance().unwrap_or_default();
        write.actor = Some(Box::new(actor_for_label(ACT_ALLOW_ACTOR)));
        let provenance = Some(allowed.entry.clone());
        task::with_task_write_provenance(write, || {
            answer_decision_request_admitted(
                rt,
                request_id,
                answer_id,
                None,
                AnswerAuthor {
                    human: false,
                    label: ACT_ALLOW_ACTOR.to_string(),
                    provenance,
                    allowed: Some(allowed),
                },
                (admit, || {}),
            )
        })
    }
}
