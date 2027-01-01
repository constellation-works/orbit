//! The state scheduler's side of the task-owned automation port
//! [ORB-17924], [ORB-17943].

use orbit_automation::AutomationError;
use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskPilotState};
use orbit_types::workflow::automation::BatchAttempt;
use orbit_types::workflow::automation::members::{MemberAttempt, PreparationPolicy};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

use crate::app::automation::members;
use crate::app::automation::preparation;
use crate::app::automation::reserve_pilot_run_tasks;
use crate::app::automation::source::Source;
use crate::app::task::PilotFingerprints;
use crate::app::task::PilotTaskReservation;
use crate::app::task::{SourceGit, TaskAutomationPort};
use crate::runtime::Run;

impl SourceGit for Source<'_> {
    fn git(&self, args: &[&str]) -> Result<String, AutomationError> {
        Source::git(self, args)
    }

    fn git_preserving_output(&self, args: &[&str]) -> Result<String, AutomationError> {
        Source::git_preserving_output(self, args)
    }

    fn is_ancestor(&self, older: &str, newer: &str) -> Result<bool, AutomationError> {
        Source::is_ancestor(self, older, newer)
    }
}

/// The state scheduler's implementation of the task-owned
/// [`TaskAutomationPort`], bound in `app::port`.
pub(crate) struct TaskPort<'a>(pub(crate) &'a Run);

impl TaskAutomationPort for TaskPort<'_> {
    fn task_pilot_state(&self) -> TaskPilotState {
        preparation::FootprintPilots::load(self.0.stored()).state()
    }

    fn bounded_source(&self) -> Box<dyn SourceGit + '_> {
        Box::new(Source::new(
            &self.0.base().paths().repo_root,
            self.0.base().env(),
        ))
    }

    fn reserve_pilot_tasks(
        &self,
        run_id: Option<&str>,
        task_ids: &[String],
    ) -> Result<PilotTaskReservation, OrbitError> {
        reserve_pilot_run_tasks(self.0, run_id, task_ids)
    }

    fn state_claim(&self, value: &Value) -> Result<Option<MemberAttempt>, OrbitError> {
        members::claim(self.0.stored(), value)
    }

    fn stale_claimed_tasks(
        &self,
        claim: &MemberAttempt,
        policy: &PreparationPolicy,
        prepared: &Value,
        task_ids: &[String],
        material: &BTreeMap<String, Vec<String>>,
    ) -> Result<BTreeMap<String, String>, OrbitError> {
        members::stale_tasks(self.0.stored(), claim, policy, prepared, task_ids, material)
    }

    fn claim_preparation_policy(
        &self,
        claim: Option<&MemberAttempt>,
    ) -> Result<PreparationPolicy, OrbitError> {
        preparation::claim_policy(self.0.base(), claim)
    }

    fn task_material_fingerprint(
        &self,
        task: &Task,
        revision: &str,
        policy: &PreparationPolicy,
    ) -> Result<String, AutomationError> {
        preparation::fingerprint(self.0.host(), task, revision, policy)
    }

    fn task_pilot_fingerprint(
        &self,
        task: &Task,
        revision: Option<&str>,
        policy: &PreparationPolicy,
    ) -> Result<String, AutomationError> {
        preparation::pilot_fingerprint(self.0.host(), task, revision, policy)
    }

    fn task_pilot_fingerprints(
        &self,
        task: &Task,
        revision: &str,
        policy: &PreparationPolicy,
    ) -> Result<PilotFingerprints, AutomationError> {
        preparation::fingerprints(self.0.host(), task, revision, policy)
    }

    fn task_freshness_digests(
        &self,
        task: &Task,
        revision: &str,
        policy: &PreparationPolicy,
    ) -> Result<BTreeMap<String, String>, AutomationError> {
        preparation::component_digests(self.0.host(), task, revision, policy)
    }

    fn pilot_preparation_holders(&self) -> Result<BTreeMap<String, BTreeSet<String>>, OrbitError> {
        preparation::active_task_pilot_preparations(self.0)
    }

    fn escalation_triage_holders(&self) -> Result<BTreeMap<String, BTreeSet<String>>, OrbitError> {
        preparation::active_escalation_triages(self.0)
    }

    fn escalation_triage_checkpoints(
        &self,
        task_id: &str,
    ) -> Result<BTreeMap<String, Value>, OrbitError> {
        preparation::escalation_triage_checkpoints_holding(self.0, task_id)
    }

    fn open_delivery_batch_attempt(
        &self,
        task_id: &str,
    ) -> Result<Option<BatchAttempt>, OrbitError> {
        super::actions::open_delivery_batch_attempt(self.0.stored(), task_id)
    }

    fn superseded_delivery_attempt(&self, task_id: &str) -> Result<Option<String>, OrbitError> {
        super::actions::superseded_delivery_attempt(self.0.stored(), task_id)
    }

    fn is_task_own_orbit_run(&self, task: &Task, run_id: Option<&str>) -> Result<bool, OrbitError> {
        super::actions::is_task_own_orbit_run(self.0, task, run_id)
    }

    fn is_task_pilot_routine(&self, routine: &str) -> bool {
        preparation::is_task_pilot_routine(self.0.base(), routine)
    }
}
