//! The run reads task code calls, implemented by `job` [ORB-17936].
//!
//! Completion and requeue ask whether a run's owner is still executing,
//! task code reads stored runs and pipeline states, the dashboard reads the
//! run data of a task page, and completion asks what a task's newest
//! delivery run authorised. `job` owns the runs and also drives task writes,
//! so a direct call from here would close a cycle. This port is implemented
//! by the run app and bound in `app::port`.

use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskHistoryEntry};
use orbit_types::workflow::{JobRun, PipelineState, RunDeliveryObservation};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::app::task::TaskRow;

/// What a task's newest delivery run says about merging its pull request.
pub(crate) enum DeliveryCompletion {
    /// A delivery run is still live; it finishes the task itself.
    Live,
    /// No delivery run authorised completion: there is none, or the newest
    /// one did not carry `completion: done`.
    NotAuthorized,
    /// The newest run carried `completion: done` but failed or ended on a hold
    /// a forge read cannot clear. It had the authority; the stop's own
    /// disposition decides what happens next, so nothing here lands it or
    /// calls it unauthorised.
    Stopped,
    /// Owner run held on a completion rule; only an exact dashboard approval answers it.
    RuleHeld(String),
    /// The newest run carried `completion: done` and ended `success`, or held
    /// on a delivery hold a fresh forge read can clear.
    Authorized {
        /// That run.
        run_id: String,
        /// The run held. Its hold says the run could not establish the head's
        /// check evidence, so a merge needs a required check that has since
        /// passed on it: a forge read that reports no required check at all
        /// is not that evidence [ORB-26389].
        needs_passed_check: bool,
        /// The run is a claimed follower's delivery, which operator source
        /// repair refuses.
        claimed: bool,
    },
}

/// The delivery attention read for a set of task rows.
#[derive(Debug, Default)]
pub struct DeliveryAttentionRead {
    /// Attention per task; a task without an entry has none.
    pub attention: BTreeMap<String, Value>,
    /// Per task whose stored delivery history could not be read: its
    /// `task_id` and the `error`. Such a task's attention is unknown, not absent.
    pub unavailable: BTreeMap<String, Value>,
}

/// Run data fetched in batches for the rows of one dashboard task page.
pub(crate) struct TaskPageRunReads {
    pub(crate) delivery_attention: DeliveryAttentionRead,
    pub(crate) run_branches: BTreeMap<String, String>,
}

/// The run reads task code calls, implemented by `job`.
pub(crate) trait TaskRunReadPort {
    /// The run `run_id` as recorded, without stale-run reconciliation.
    fn observed_job_run(&self, run_id: &str) -> Result<JobRun, OrbitError>;

    /// Whether `run` is running under a recorded owner process whose
    /// identity is verified to still be executing it.
    fn run_owner_verified(&self, run: &JobRun) -> bool;

    /// Whether `run`'s recorded owner process is conclusively gone, asked
    /// independently of the run's persisted state.
    fn run_owner_stopped(&self, run: &JobRun) -> bool;

    /// Whether a cancellation request may still settle this run.
    fn run_cancellation_pending(&self, run_id: &str) -> Result<bool, OrbitError>;

    /// The run `run_id` as stored, without reconciliation or liveness checks.
    fn stored_job_run(&self, run_id: &str) -> Result<Option<JobRun>, OrbitError>;

    /// The persisted pipeline state of `run_id`, as stored.
    fn stored_run_state(&self, run_id: &str) -> Result<Option<PipelineState>, OrbitError>;

    /// The persisted pipeline states of `run_ids` in one exact read: an
    /// unreadable state fails the whole read.
    fn stored_run_states_exact(
        &self,
        run_ids: &[String],
    ) -> Result<HashMap<String, Option<PipelineState>>, OrbitError>;

    /// What a delivery run committed and landed for `task_id`.
    fn delivery_observation(
        &self,
        task_id: &str,
        run_id: Option<&str>,
    ) -> Result<RunDeliveryObservation, OrbitError>;

    /// Whether `task_id`'s newest delivery run authorised completion and ended
    /// where a fresh forge read may finish it.
    fn delivery_completion(&self, task_id: &str) -> Result<DeliveryCompletion, OrbitError>;

    /// Whether `task_id`'s newest delivery run (single-task or multi-task)
    /// carried completion authority (`completion: done`) or is still live.
    fn delivery_run_authorized_completion(&self, task_id: &str) -> Result<bool, OrbitError>;

    /// The tasks `task_id`'s newest delivery run carried; none when it has
    /// no such run.
    fn delivery_run_task_ids(&self, task_id: &str) -> Result<BTreeSet<String>, OrbitError>;

    /// The repairs pull request `pr_number` has spent of its automatic
    /// repair budget, read from the task's repair ledger in `history`.
    fn pr_repairs_spent(
        &self,
        history: &[TaskHistoryEntry],
        pr_number: &str,
    ) -> Result<u32, OrbitError>;

    /// The stopped owner run's stored publication revision, if no delivery superseded it.
    fn current_publication_run_digest(
        &self,
        task: &Task,
        publisher: Option<&str>,
    ) -> Result<Option<blake3::Hash>, OrbitError>;

    /// Whether `task`'s next run would still adopt a kept publication,
    /// failure-handoff ones included.
    fn has_kept_publication(&self, task: &Task) -> Result<bool, OrbitError>;

    /// Read the run data for a dashboard task page without per-row queries.
    fn task_page_run_reads(&self, rows: &[TaskRow]) -> Result<TaskPageRunReads, OrbitError>;

    /// Attach triage eligibility, run stage and recorded worktree to a task detail.
    fn attach_task_run_detail(
        &self,
        row: &TaskRow,
        detail: &mut Map<String, Value>,
    ) -> Result<(), OrbitError>;

    /// Attach the blocked-task or held-run explanation, using the detail's block evidence.
    fn attach_why_stuck(
        &self,
        row: &TaskRow,
        detail: &mut Map<String, Value>,
    ) -> Result<(), OrbitError>;

    /// The delivery attention marker for one task row, if any.
    fn task_row_delivery_attention(
        &self,
        row: &TaskRow,
    ) -> Result<DeliveryAttentionRead, OrbitError>;
}
