//! The publication operations task code calls, implemented by `job`
//! [ORB-17936].
//!
//! Requeue asks whether an owner publication is unbound and authenticates
//! the preservation record a failed or escalated run's published pull
//! request leaves behind; settlement and review compare a native run's
//! published identity with the forge. `job` owns those records and also
//! drives task writes, so a direct call from here would close a cycle. This
//! port is implemented by the run app and bound in `app::port`.

use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskHistoryEntry};
use orbit_types::workflow::{JobRun, SourceRepairBinding};

use crate::app::task::{
    ConflictSourceRepairRoute, OwnerSourceIdentityRefusal, PipelineWaitPublication, PublicationAct,
    RunResumableCheck,
};

/// The authenticated identity of the pull request a task's own native run
/// published, as review and settlement compare it with the forge.
pub(crate) struct NativePublicationIdentity {
    /// The published head branch.
    pub(crate) branch: String,
    /// The published head commit.
    pub(crate) head: String,
    /// The authenticated run that published this revision.
    pub(crate) publisher: String,
    /// Earlier publication replaced by a host-authenticated push, if any.
    pub(crate) replaced_head: Option<String>,
    /// Base commit pinned by publication.
    pub(crate) base_sha: String,
    /// The branch the pull request targets.
    pub(crate) base_branch: String,
    /// The pull request number, as recorded.
    pub(crate) number: String,
    /// The pull request URL, when recorded.
    pub(crate) url: Option<String>,
}

/// The publication operations task code calls, implemented by `job`.
pub(crate) trait TaskPublicationPort {
    /// Reconcile a stale delivery owner through the run's normal terminal
    /// write and reservation cleanup.
    fn reconcile_delivery_owner(&self, run: &JobRun) -> Result<bool, OrbitError>;

    /// Whether `task`, last delivered by an owner PR run, has a pull request
    /// or a publication-preservation record that no failure-handoff receipt
    /// binds, so the next admission would refuse it.
    fn unbound_publication(&self, task: &Task) -> Result<bool, OrbitError>;

    /// Observational counterpart of [`Self::unbound_publication`] over `history`.
    fn observe_unbound_publication(
        &self,
        task: &Task,
        history: &[TaskHistoryEntry],
    ) -> Result<bool, OrbitError>;

    /// Local precondition check for requeuing `task` onto the `[BLOCKED]`
    /// failure-handoff PR its stopped run published. Contacts neither remotes
    /// nor the forge; `Err` carries the refusal a requeue reports.
    fn check_failure_handoff_requeue(&self, task: &Task) -> Result<(), OrbitError>;

    /// Local precondition check for requeuing `task` onto the escalated or
    /// pipeline publication of its stopped run. Contacts neither remotes nor
    /// the forge; `Err` carries the refusal a requeue reports.
    fn check_escalated_publication_requeue(&self, task: &Task) -> Result<(), OrbitError>;

    /// Observational counterpart of [`Self::check_escalated_publication_requeue`]
    /// over already-loaded `history`.
    fn check_escalated_publication_requeue_observed(
        &self,
        task: &Task,
        history: &[TaskHistoryEntry],
    ) -> Result<(), OrbitError>;

    /// Side-effect-free check of whether `orbit job resume <run_id>` would be
    /// admitted right now.
    fn observe_run_resumable(&self, run_id: &str) -> RunResumableCheck;

    /// [`Self::observe_run_resumable`] for `final_recovery`, before finalization
    /// flips the failing run's state from `Running` to `Failed`.
    fn observe_run_resumable_for_final_recovery(&self, run_id: &str) -> RunResumableCheck;

    /// The run `task`'s candidate-preserving next step resumes: its newest
    /// delivery, stopped `held` on a read-only forge observation, an exact
    /// owner-local single-task execution of `task` with no discard since it
    /// started. Reads local records only; `None` when any prerequisite is
    /// unproven.
    fn held_forge_observation_resume(&self, task: &Task) -> Result<Option<String>, OrbitError>;

    /// The preservation record for a published owner run of `task`, when it
    /// published through its own pipeline.
    fn published_owner_preservation(
        &self,
        task: &Task,
        run_id: &str,
    ) -> Result<Option<TaskHistoryEntry>, OrbitError>;

    /// Why a requeue of `task` must not preserve `run_id`'s published
    /// candidate: the next run's candidate resume would refuse its source
    /// identity or find no authenticated `pr_open`
    /// checkpoint. `None` when nothing is published or the source passes.
    fn published_requeue_identity_refusal(
        &self,
        task: &Task,
        run_id: &str,
    ) -> Result<Option<OwnerSourceIdentityRefusal>, OrbitError>;

    /// How `task`'s bound local run published through its own pipeline, for
    /// deciding whether a wait-review request can offer to resume an
    /// authenticated pipeline PR. `None` when the bound run did not publish
    /// through its pipeline.
    fn pipeline_wait_publication(
        &self,
        task: &Task,
    ) -> Result<Option<PipelineWaitPublication>, OrbitError>;

    /// The authenticated failure-handoff preservation record for `task` and
    /// the binding its next run resumes.
    fn failure_handoff_preservation(
        &self,
        task: &Task,
    ) -> Result<(TaskHistoryEntry, SourceRepairBinding), OrbitError>;

    /// Observational counterpart of [`Self::failure_handoff_preservation`] over `history`.
    fn observe_failure_handoff_preservation(
        &self,
        task: &Task,
        history: &[TaskHistoryEntry],
    ) -> Result<(TaskHistoryEntry, SourceRepairBinding), OrbitError>;

    /// The authenticated preservation record for the pull request `task`'s
    /// escalated run published through its own pipeline steps and its
    /// failure handoff kept, and the binding its next run resumes.
    fn escalated_publication_preservation(
        &self,
        task: &Task,
    ) -> Result<(TaskHistoryEntry, SourceRepairBinding), OrbitError>;

    /// Observational counterpart of [`Self::escalated_publication_preservation`] over `history`.
    fn observe_escalated_publication_preservation(
        &self,
        task: &Task,
        history: &[TaskHistoryEntry],
    ) -> Result<(TaskHistoryEntry, SourceRepairBinding), OrbitError>;

    /// How explicit source repair can resolve a conflicting pipeline
    /// publication from `task`'s current status and source run state.
    fn conflict_source_repair_route(
        &self,
        task: &Task,
    ) -> Result<ConflictSourceRepairRoute, OrbitError>;

    /// The preservation record to append for `entry`, or `None` when an
    /// identical record is already on `task`.
    fn preservation_append(
        &self,
        task: &Task,
        entry: TaskHistoryEntry,
    ) -> Result<Option<TaskHistoryEntry>, OrbitError>;

    /// Observational counterpart of [`Self::preservation_append`] over `history`.
    fn observe_preservation_append(
        &self,
        task: &Task,
        entry: TaskHistoryEntry,
        history: &[TaskHistoryEntry],
    ) -> Result<Option<TaskHistoryEntry>, OrbitError>;

    /// The authenticated publication identity of the exact native run
    /// `task` names.
    fn native_publication_identity(
        &self,
        task: &Task,
    ) -> Result<NativePublicationIdentity, OrbitError>;

    /// The stopped completion run's authenticated publication, if it has an
    /// inline PR checkpoint. A checkpoint that cannot be verified is an error.
    fn stopped_publication_identity(
        &self,
        task: &Task,
    ) -> Result<Option<NativePublicationIdentity>, OrbitError>;

    /// Authenticate a stopped publication for an already-merged delivery.
    /// The settlement writer records any applicable hold with the verified merge.
    fn stopped_publication_for_settlement(
        &self,
        task: &Task,
    ) -> Result<Option<NativePublicationIdentity>, OrbitError>;

    /// The PR a final-recovery requeue preserved from the task's bound owner run.
    fn preserved_owner_settlement_pr(&self, task: &Task) -> Result<Option<u64>, OrbitError>;

    /// Whether `task`'s newest delivery run is a stopped held completion-retry
    /// successor of `task.job_run_id` that kept the bound run's pipeline
    /// publication (through `pr_failure_handoff` or a review-decision hold).
    fn held_completion_retry_keeps_publication(&self, task: &Task) -> Result<bool, OrbitError>;

    /// The act and the exact route when `final_recovery` on
    /// `run_id` is raising a decision for a pipeline-published task whose
    /// non-rewrite backlog return is locally refused; `None` when applicable.
    fn unrequeueable_published_recovery_action(
        &self,
        task: &Task,
        run_id: &str,
    ) -> Result<Option<PublicationAct>, OrbitError>;
}
