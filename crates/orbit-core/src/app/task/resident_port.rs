//! What task writes and decision answers need from resident policy
//! [ORB-22955].
//!
//! A `resident_authority` decision answer applies a human's grant, and every
//! task comment that carries a resident record is admitted against its
//! mandate and refused when its verbatim text would need redaction.
//! `resident` owns that policy and also drives task writes, so a direct call
//! from here would close a cycle. This port is the way in: `resident`
//! implements it on an adapter holding the runtime, bound in `app::port`.

use orbit_common::OrbitError;
use orbit_types::task::{DecisionRequest, Task, TaskStatus};
use serde_json::{Value, json};
use std::fmt;

/// Cycle-routine status after a resident mandate was written.
#[derive(Debug, Clone)]
pub(crate) struct ResidentMandateAttachment {
    pub(crate) disabled_routine: Option<DisabledCycleRoutine>,
}

impl ResidentMandateAttachment {
    pub(crate) fn resident_task_warning(&self, task_id: &str) -> Option<String> {
        self.warning_after(format_args!("Mandate {task_id} stored"))
    }

    pub(crate) fn insert_artifact_put_fields(&self, response: &mut Value) {
        self.insert_cycle_routine_fields(response, format_args!("Mandate stored"));
    }

    pub(crate) fn insert_cycle_routine_fields(
        &self,
        response: &mut Value,
        action: fmt::Arguments<'_>,
    ) {
        let Some(fields) = response.as_object_mut() else {
            return;
        };
        let disabled = self.disabled_routine.as_ref();
        fields.insert("cycle_routine_disabled".into(), json!(disabled.is_some()));
        fields.insert(
            "cycle_routine_name".into(),
            json!(disabled.map(|routine| &routine.name)),
        );
        if let Some(warning) = self.warning_after(action) {
            fields.insert("warning".into(), Value::String(warning));
        }
    }

    fn warning_after(&self, action: fmt::Arguments<'_>) -> Option<String> {
        let routine = self.disabled_routine.as_ref()?;
        Some(format!(
            "{action}, but {}. Enable the routine to let it act.",
            routine.reason
        ))
    }
}

#[derive(Debug, Clone)]
pub(crate) struct DisabledCycleRoutine {
    pub(crate) name: String,
    pub(crate) reason: String,
}

/// The resident-policy operations task code calls, implemented by `resident`.
pub(crate) trait TaskResidentPort {
    /// Apply an allowed answer to a `resident_authority` decision `request`
    /// as the human `actor_label`. The caller holds the task's write lock
    /// and has refused stale and disallowed answers.
    fn apply_resident_authority_decision_answer(
        &self,
        request: &DecisionRequest,
        answer_id: &str,
        actor_label: &str,
    ) -> Result<(), OrbitError>;

    /// Validate and apply an allowed answer to a `consensus_call` decision
    /// `request` as the human `actor_label`. The caller holds the task's
    /// write lock and has refused stale and disallowed answers.
    fn apply_consensus_call_decision_answer(
        &self,
        request: &DecisionRequest,
        answer_id: &str,
        actor_label: &str,
    ) -> Result<(), OrbitError>;

    /// Refuse `seat_identity_in_text` when any `(field, text)` names a crew,
    /// model or provider: the check that keeps consensus seats blind, which
    /// an act council's ballots share.
    fn refuse_identity_in_text(&self, fields: &[(&str, &str)]) -> Result<(), OrbitError>;

    /// Raise a tagged decision through a live resident ledger ticket.
    fn raise_consensus_as_resident(
        &self,
        action_key: &str,
        params: super::AgentDecisionRaise,
        tags: Vec<String>,
    ) -> Result<super::AgentDecisionRaised, OrbitError>;

    /// Handle a peer answer or appeal through a live resident ledger ticket.
    fn answer_consensus_as_resident(
        &self,
        action_key: &str,
        input: &Value,
    ) -> Result<Option<Value>, OrbitError>;

    /// Re-check any live configuration setting bindings on `consensus_call`
    /// requests after folding task history.
    fn refresh_consensus_call_states(
        &self,
        requests: &mut [DecisionRequest],
    ) -> Result<(), OrbitError>;

    /// Admit `message`, when it is a resident record, as a comment on
    /// `task`; `human_writer` is the trusted human-writer calculation. Called
    /// under the task lock, before any part of the update writes.
    fn admit_locked_resident_comment(
        &self,
        task: &Task,
        message: Option<&str>,
        human_writer: bool,
    ) -> Result<(), OrbitError>;

    /// Refuse a resident record whose verbatim `message` would need
    /// redaction, before any writer sanitizes it.
    fn refuse_resident_comment_needing_redaction(&self, message: &str) -> Result<(), OrbitError>;

    /// Explain why `task_id`'s `resident/mandate.json` artifact is missing or
    /// invalid, or `None` when a valid mandate is attached.
    fn resident_mandate_error(&self, task_id: &str) -> Result<Option<String>, OrbitError>;

    /// The crew of a valid supplied mandate, if the contents pass resident validation.
    fn resident_crew_from_mandate(&self, content: &[u8]) -> Option<String>;

    /// Run `op` under the seat admission boundary every live-mandate
    /// publication takes before any task lock, so the seat check made under
    /// the task lock cannot wait on another writer's task lock.
    fn with_seat_admission(
        &self,
        op: &mut dyn FnMut() -> Result<(), OrbitError>,
    ) -> Result<(), OrbitError>;

    /// Refuse attaching mandate artifact bytes whose `seat` already has another live mandate.
    fn ensure_seat_mandate_bytes_allowed(
        &self,
        task_id: &str,
        content: &[u8],
    ) -> Result<(), OrbitError>;

    /// Refuse tagging a task `resident` when its stored mandate's `seat`
    /// already has another live mandate.
    fn ensure_stored_seat_mandate_allowed(&self, task_id: &str) -> Result<(), OrbitError>;

    /// The full commit `task_id`'s latest delivery landed as, or `None`
    /// when no merged commit is recorded in its delivery evidence.
    fn landed_task_commit(&self, task_id: &str) -> Option<String>;

    /// Activate an eligible assignment after storage and report the cycle-routine status.
    fn apply_task_mandate_attachment(
        &self,
        task_id: &str,
    ) -> (Option<Task>, ResidentMandateAttachment);
}

/// The ledger ticket of one admitted resident-cycle call, as task writes
/// read it. `resident` implements it on its action ticket, bound in
/// `app::port`, so a tool call carries it without naming `resident`.
pub(crate) trait TaskResidentTicket {
    /// The mandate and cycle the call's key names, without that call's
    /// ordinal. Every same-cycle call shares it.
    fn cycle_scope(&self) -> String;

    /// The mandate task the cycle runs under, when it lives in the
    /// workspace the call writes to; `None` for a cross-workspace call.
    fn home_mandate(&self) -> Option<&str>;

    /// Check the resident's approval authority on the locked `task` an
    /// update to `status` and `tags` will write. Return the audit text for a
    /// held approval, whose cited pilot assessment `assess_held` reads.
    fn task_update_audit(
        &self,
        task: &Task,
        status: Option<TaskStatus>,
        tags: Option<&[String]>,
        assess_held: &dyn Fn(&Task) -> Result<String, OrbitError>,
    ) -> Result<Option<String>, OrbitError>;

    /// Check the resident's authority to move the locked `task` to `done`.
    /// `accept_shortfall` is the call's acceptance of the partly met
    /// criteria that hold it in review. Return the acceptance to record:
    /// the `shortfall_accepted` history note and the comment beside it.
    /// `None` when the task is not held on an implementer's report and the
    /// call accepts nothing. `landed_commit` reads the commit a task's
    /// delivery landed as.
    fn task_done_audit(
        &self,
        rt: &crate::runtime::Stored,
        task: &Task,
        accept_shortfall: Option<&Value>,
        landed_commit: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Option<ShortfallAcceptanceRecord>, OrbitError>;

    /// Check the resident's authority to move the locked `task` to
    /// `archived`. `evidence` is the call's `archive_superseded` (a commit
    /// on the base branch or a `done` task ID) and `reason` its `note`.
    /// Return the archive note: the verified evidence, the reason and the
    /// call's action key.
    fn task_archive_audit(
        &self,
        rt: &crate::runtime::Host,
        task: &Task,
        evidence: Option<&str>,
        reason: Option<&str>,
    ) -> Result<String, OrbitError>;
}

/// A resident's recorded acceptance of a held task's shortfall: the
/// `shortfall_accepted` history note and the task comment beside it.
pub(crate) struct ShortfallAcceptanceRecord {
    pub(crate) note: String,
    pub(crate) comment: String,
}
