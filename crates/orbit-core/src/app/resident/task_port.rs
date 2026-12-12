//! Resident's side of the task-owned resident port [ORB-22955].

use orbit_common::OrbitError;
use orbit_types::task::{DecisionRequest, Task, TaskStatus};

use super::archive::resident_task_archive_audit;
use super::assignment::finish_resident_mandate_attachment;
use super::comment::{ensure_resident_comment_redaction_safe, validate_resident_comment_write};
use super::consensus_hold::ConsensusHold;
use super::grant::apply_resident_grant_answer;
use super::guard::{ResidentActionTicket, resident_task_update_audit};
use super::read::check_resident_mandate;
use super::shortfall::resident_task_done_audit;
use crate::OrbitRuntime;
use crate::app::task::{
    ResidentMandateAttachment, ShortfallAcceptanceRecord, TaskResidentPort, TaskResidentTicket,
};
use crate::runtime::{Host, Stored};

/// Binds task's resident policy to the current workspace runtime.
pub(crate) struct TaskPort<'a>(pub(crate) &'a OrbitRuntime);

impl TaskResidentPort for TaskPort<'_> {
    fn apply_resident_authority_decision_answer(
        &self,
        request: &DecisionRequest,
        answer_id: &str,
        actor_label: &str,
    ) -> Result<(), OrbitError> {
        apply_resident_grant_answer(self.0, request, answer_id, actor_label)
    }

    fn apply_consensus_call_decision_answer(
        &self,
        request: &DecisionRequest,
        answer_id: &str,
        actor_label: &str,
    ) -> Result<(), OrbitError> {
        ConsensusHold(self.0).apply_answer(request, answer_id, actor_label)
    }

    fn refuse_identity_in_text(&self, fields: &[(&str, &str)]) -> Result<(), OrbitError> {
        super::blind::BlindSeats(self.0.host()).check_text(fields.iter().copied())
    }

    fn raise_consensus_as_resident(
        &self,
        action_key: &str,
        params: crate::app::task::AgentDecisionRaise,
        tags: Vec<String>,
    ) -> Result<crate::app::task::AgentDecisionRaised, OrbitError> {
        super::ConsensusReader(self.0).raise(action_key, params, tags)
    }

    fn answer_consensus_as_resident(
        &self,
        action_key: &str,
        input: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, OrbitError> {
        if !super::reader::is_reader_answer(input) {
            return Ok(None);
        }
        let request = super::ConsensusReader(self.0).answer(action_key, input)?;
        Ok(Some(crate::app::task::decision_request_json(&request)))
    }

    fn refresh_consensus_call_states(
        &self,
        requests: &mut [DecisionRequest],
    ) -> Result<(), OrbitError> {
        ConsensusHold(self.0).refresh_setting_bindings(requests)
    }

    fn admit_locked_resident_comment(
        &self,
        task: &Task,
        message: Option<&str>,
        human_writer: bool,
    ) -> Result<(), OrbitError> {
        validate_resident_comment_write(self.0, task, message, human_writer)
    }

    fn refuse_resident_comment_needing_redaction(&self, message: &str) -> Result<(), OrbitError> {
        ensure_resident_comment_redaction_safe(message)
    }

    fn resident_mandate_error(&self, task_id: &str) -> Result<Option<String>, OrbitError> {
        Ok(super::resident_mandate_from_artifact(self.0, task_id)?.err())
    }

    fn resident_crew_from_mandate(&self, content: &[u8]) -> Option<String> {
        check_resident_mandate(self.0, content)
            .ok()
            .map(|mandate| mandate.crew)
    }

    fn with_seat_admission(
        &self,
        op: &mut dyn FnMut() -> Result<(), OrbitError>,
    ) -> Result<(), OrbitError> {
        super::seat::ResidentSeats(self.0).hold_seat_admission(op)
    }

    fn ensure_seat_mandate_bytes_allowed(
        &self,
        task_id: &str,
        content: &[u8],
    ) -> Result<(), OrbitError> {
        super::seat::ResidentSeats(self.0).ensure_seat_mandate_bytes_allowed(task_id, content)
    }

    fn ensure_stored_seat_mandate_allowed(&self, task_id: &str) -> Result<(), OrbitError> {
        super::seat::ResidentSeats(self.0).ensure_stored_seat_mandate_allowed(task_id)
    }

    fn landed_task_commit(&self, task_id: &str) -> Option<String> {
        crate::unit::sweep_filing::landed_task_commit(self.0, task_id)
    }

    fn apply_task_mandate_attachment(
        &self,
        task_id: &str,
    ) -> (Option<Task>, ResidentMandateAttachment) {
        finish_resident_mandate_attachment(self.0, task_id)
    }
}

impl TaskResidentTicket for ResidentActionTicket {
    fn cycle_scope(&self) -> String {
        ResidentActionTicket::cycle_scope(self)
    }

    fn home_mandate(&self) -> Option<&str> {
        ResidentActionTicket::home_mandate(self)
    }

    fn task_update_audit(
        &self,
        task: &Task,
        status: Option<TaskStatus>,
        tags: Option<&[String]>,
        assess_held: &dyn Fn(&Task) -> Result<String, OrbitError>,
    ) -> Result<Option<String>, OrbitError> {
        resident_task_update_audit(self, task, status, tags, assess_held)
    }

    fn task_done_audit(
        &self,
        rt: &Stored,
        task: &Task,
        accept_shortfall: Option<&serde_json::Value>,
        landed_commit: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Option<ShortfallAcceptanceRecord>, OrbitError> {
        resident_task_done_audit(self, rt, task, accept_shortfall, landed_commit)
    }

    fn task_archive_audit(
        &self,
        rt: &Host,
        task: &Task,
        evidence: Option<&str>,
        reason: Option<&str>,
    ) -> Result<String, OrbitError> {
        resident_task_archive_audit(self, rt, task, evidence, reason)
    }
}
