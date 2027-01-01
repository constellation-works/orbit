//! What task-owned deterministic steps need from the state scheduler
//! [ORB-17924], [ORB-17943].
//!
//! Task-pilot prepare, apply and verified-no-diff proof, finding verification
//! and escalation triage recheck the scheduler's claim, judge member
//! freshness, fingerprint task material, read which live runs hold a task,
//! reserve pilot tasks inside the commit boundary and read Git under a
//! shared bounded command budget. `automation` owns all of that, and it also
//! drives these steps, so a direct call from here would close a cycle. This
//! port is the way in: `app::automation` implements it on its `TaskPort`,
//! bound in `app::port`.

use orbit_automation::AutomationError;
use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskPilotState};
use orbit_types::workflow::automation::BatchAttempt;
use orbit_types::workflow::automation::members::{MemberAttempt, PreparationPolicy};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

use crate::app::task::{PilotFingerprints, PilotTaskReservation};

/// One bounded Git reader pass whose commands share a single time and output
/// budget, implemented by `automation`'s `Source`.
pub(crate) trait SourceGit {
    /// Run `git` with `args` under the pass's shared budget, trimming stdout.
    fn git(&self, args: &[&str]) -> Result<String, AutomationError>;

    /// [`Self::git`] without trimming stdout, for NUL-delimited path output.
    fn git_preserving_output(&self, args: &[&str]) -> Result<String, AutomationError>;

    /// Whether `older` is an ancestor of `newer`. A missing object is false;
    /// a source deadline or other operational error propagates.
    fn is_ancestor(&self, older: &str, newer: &str) -> Result<bool, AutomationError>;
}

/// The state-scheduler operations task steps call, implemented by
/// `automation`.
pub(crate) trait TaskAutomationPort {
    /// The versioned preparation routine setting used in backlog readiness.
    fn task_pilot_state(&self) -> TaskPilotState;

    /// Open one bounded Git reader on the workspace repository root whose
    /// commands share a single deadline.
    fn bounded_source(&self) -> Box<dyn SourceGit + '_>;

    /// Atomically reserve `task_ids` for pilot run `run_id` inside the
    /// workspace's commit boundary, returning those another live pilot run
    /// already holds, with their holding run IDs.
    /// A busy acquisition before the reservation operation ran defers it.
    fn reserve_pilot_tasks(
        &self,
        run_id: Option<&str>,
        task_ids: &[String],
    ) -> Result<PilotTaskReservation, OrbitError>;

    /// The live state claim `value` carries under `state_automation`,
    /// rechecked at a deterministic prepare/apply boundary; `None` when it
    /// carries none.
    fn state_claim(&self, value: &Value) -> Result<Option<MemberAttempt>, OrbitError>;

    /// Which of `task_ids` the branch made stale since `claim` froze its
    /// source, each with the reason.
    fn stale_claimed_tasks(
        &self,
        claim: &MemberAttempt,
        policy: &PreparationPolicy,
        prepared: &Value,
        task_ids: &[String],
        material: &BTreeMap<String, Vec<String>>,
    ) -> Result<BTreeMap<String, String>, OrbitError>;

    /// The freshness policy a run evaluates: its claim's consumer policy, or
    /// the unrouted one without a claim.
    fn claim_preparation_policy(
        &self,
        claim: Option<&MemberAttempt>,
    ) -> Result<PreparationPolicy, OrbitError>;

    /// The material fingerprint of `task` at `revision`.
    fn task_material_fingerprint(
        &self,
        task: &Task,
        revision: &str,
        policy: &PreparationPolicy,
    ) -> Result<String, AutomationError>;

    /// The task-pilot fingerprint, which also covers a workspace with no
    /// pinned source revision.
    fn task_pilot_fingerprint(
        &self,
        task: &Task,
        revision: Option<&str>,
        policy: &PreparationPolicy,
    ) -> Result<String, AutomationError>;

    /// Both task-pilot hashes and the per-field digests, from one read.
    fn task_pilot_fingerprints(
        &self,
        task: &Task,
        revision: &str,
        policy: &PreparationPolicy,
    ) -> Result<PilotFingerprints, AutomationError>;

    /// The per-field freshness digests of `task` at `revision`.
    fn task_freshness_digests(
        &self,
        task: &Task,
        revision: &str,
        policy: &PreparationPolicy,
    ) -> Result<BTreeMap<String, String>, AutomationError>;

    /// Tasks live pilot runs hold, by reservation or prepare checkpoint,
    /// with the holding run IDs.
    fn pilot_preparation_holders(&self) -> Result<BTreeMap<String, BTreeSet<String>>, OrbitError>;

    /// Tasks live escalation-triage runs hold, with the holding run IDs.
    fn escalation_triage_holders(&self) -> Result<BTreeMap<String, BTreeSet<String>>, OrbitError>;

    /// The prepared checkpoint of each live escalation-triage run holding
    /// `task_id`, by run ID.
    fn escalation_triage_checkpoints(
        &self,
        task_id: &str,
    ) -> Result<BTreeMap<String, Value>, OrbitError>;

    /// The open (`Claimed` or `Admitted`) delivery batch attempt `task_id`
    /// owes in this workspace, if any.
    fn open_delivery_batch_attempt(
        &self,
        task_id: &str,
    ) -> Result<Option<BatchAttempt>, OrbitError>;

    /// Reason this task is an earlier, superseded delivery attempt, if any.
    fn superseded_delivery_attempt(&self, task_id: &str) -> Result<Option<String>, OrbitError>;

    /// Whether `run_id` is the local Orbit run owning `task` for coverage
    /// evidence attribution.
    fn is_task_own_orbit_run(&self, task: &Task, run_id: Option<&str>) -> Result<bool, OrbitError>;

    /// Whether `routine` is the workspace's seeded `task_pilot` routine.
    fn is_task_pilot_routine(&self, routine: &str) -> bool;
}
