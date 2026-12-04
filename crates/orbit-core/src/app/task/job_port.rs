//! What task writes and task-owned steps need from job dispatch and the
//! crew pools [ORB-17936].
//!
//! Task creation and re-rating draw a crew, provider-hold and provider-limit
//! admission narrow a task's candidates within the pools its admitting
//! pipeline captured, task-pilot preparation asks whether the PR route would
//! find a forge, light delivery reads the candidate's validation gates, the
//! baseline-hold refresh and the blocked-task backstop submit their routine
//! runs, completion and requeue ask whether a run's owner is still
//! executing, requeue asks whether an owner publication is unbound, backlog
//! reads ask for a task's host-OS wait, mock admission asks which delivery
//! runs are live, and filing and task-pilot ask whether a required tool is
//! one the implementer can be granted. `job` owns all of that, and it also
//! drives task writes, so a direct call from here would close a cycle. This
//! port is implemented by the run app and bound in `app::port`. The values both sides name live in
//! [`contracts`](crate::application::contracts).

use orbit_common::OrbitError;
use orbit_common::governance::operation::OperationInput;
use orbit_tools::ReservationOwnerContext;
use orbit_types::identity::{AutoEffortChoice, Crew};
use orbit_types::task::{
    CrewSource, DecisionRequest, ExecutorOsLimit, HostOs, Task, TaskComplexity, TaskHistoryEntry,
};
use orbit_types::workflow::{
    CrewPurpose, HostValidationGates, JobRun, JobRunTrigger, PipelineState, RunDeliveryObservation,
    ShipMode, SourceRepairBinding,
};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap};

use super::pilot::{PilotRequestMode, TaskPilotSubmission, TaskPilotSubmitError};
use super::{TaskRow, ToolCaller};
use crate::application::contracts::{
    AutoEffortSubject, ConflictSourceRepairRoute, CreationCrewAssignment, CrewCandidate,
    CrewPoolDraw, InspectionPool, OwnerSourceIdentityRefusal, RetryKey,
};

/// The crew pools an admitting pipeline captured, as task code names them.
pub(crate) type CrewPools = <crate::app::port::TaskJob<'static> as TaskJobPort>::CrewPools;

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
    },
}

/// The authenticated identity of the pull request a task's own native run
/// published, as review and settlement compare it with the forge.
pub(crate) struct NativePublicationIdentity {
    /// The published head branch.
    pub(crate) branch: String,
    /// The published head commit.
    pub(crate) head: String,
    /// The branch the pull request targets.
    pub(crate) base_branch: String,
    /// The pull request number, as recorded.
    pub(crate) number: String,
    /// The pull request URL, when recorded.
    pub(crate) url: Option<String>,
}

/// Run data fetched in batches for the rows of one dashboard task page.
pub(crate) struct TaskPageRunReads {
    pub(crate) delivery_attention: BTreeMap<String, Value>,
    pub(crate) run_branches: BTreeMap<String, String>,
}

/// The job-dispatch and crew-pool operations task code calls, implemented
/// by `job`.
pub(crate) trait TaskJobPort {
    /// The crew pools an admitting pipeline captured. Task code passes them
    /// through without reading them; `job` owns their shape.
    type CrewPools;

    /// One admission pass's view of whether the PR route would find a forge;
    /// it reads the checkout's remotes at most once.
    type PrForge: Default;

    /// Why an exact task tool name cannot be made available to an agent:
    /// canonical spelling, registration, agent surface or enablement.
    /// `None` means the activity availability rule admits it.
    fn task_tool_availability_refusal(&self, tool_name: &str)
    -> Result<Option<String>, OrbitError>;

    /// The activity whose tool contract `required_tools` names.
    fn implementer_activity_name(&self) -> &'static str;

    /// That activity's deny list when it is a deny-mode agent loop.
    ///
    /// `Ok(None)` when the activity is absent, not an agent loop, or still in
    /// allow mode, so filing does not invent a refusal. A catalog that fails
    /// to load is an error.
    fn required_tool_implementer_disallow_list(&self) -> Result<Option<Vec<String>>, OrbitError>;

    /// Why `required_tools` cannot name `tool_name` against `disallow_list`,
    /// using the same classification dispatch admission uses. `None` when the
    /// name is not covered, or an exact read/repeat-safe grant could lift the
    /// denial later.
    fn unliftable_implementer_requirement(
        &self,
        disallow_list: &[String],
        tool_name: &str,
    ) -> Option<String>;

    /// The crew a task is created or re-rated with: `explicit` verbatim,
    /// else the purpose pool its tags name, then its complexity pool, then
    /// the default crew; `None` when the workspace names no crew or every
    /// drawable member of the selected pool is provider-limited. `random`
    /// supplies the draw's tickets.
    fn creation_crew(
        &self,
        complexity: Option<TaskComplexity>,
        explicit: Option<&str>,
        tags: &[String],
        requires_labels: &[String],
        context_files: &[String],
        random: &mut dyn FnMut() -> Result<u64, OrbitError>,
    ) -> Result<Option<CreationCrewAssignment>, OrbitError>;

    /// A fresh ticket from the system RNG for a crew draw.
    fn random_crew_draw_ticket(&self) -> Result<u64, OrbitError>;

    /// The `<crew>@<effort>` a `<crew>@auto` member (`crew`, its
    /// `[crews.<name>]` entry) runs at for `subject`: its bands' choice, the
    /// exploration share's, or the subject's forced effort.
    fn auto_effort_crew_choice(&self, crew: &Crew, subject: &AutoEffortSubject)
    -> AutoEffortChoice;

    /// Reproducible tickets for a crew draw that must come out the same
    /// when it is retried, seeded by `seed`.
    fn seeded_crew_draw_tickets(
        &self,
        seed: String,
    ) -> Box<dyn FnMut() -> Result<u64, OrbitError> + 'static>;

    /// The enabled members of `complexity`'s captured pool, with the pool's
    /// provenance; `None` when the pool is unset or empty.
    fn complexity_pool_members(
        &self,
        complexity: Option<TaskComplexity>,
        pools: &Self::CrewPools,
    ) -> Result<Option<(Vec<CrewCandidate>, String)>, OrbitError>;

    /// `task`'s candidates before any provider failure hold: its validated
    /// pool assignment or explicit pin, else its complexity pool, else the
    /// default chain, with their provenance.
    fn crew_candidates_before_holds(
        &self,
        task: &Task,
        pools: &Self::CrewPools,
    ) -> Result<(Vec<CrewCandidate>, String), OrbitError>;

    /// The provenance `task`'s crew was assigned with: its recorded
    /// `crew_source`, else the latest assignment history entry naming its
    /// current crew; `None` for a task with no crew or no such evidence.
    fn recorded_crew_source(&self, task: &Task) -> Result<Option<CrewSource>, OrbitError>;

    /// `task` on a member of its pool the executor declaring `crews` and
    /// running on `os` can run, when its own crew cannot run there; `None`
    /// when it keeps its crew. The redraw a pull claim makes, with `seed`
    /// fixing the draw.
    fn executor_pool_redraw(
        &self,
        task: &Task,
        crews: &orbit_store::contract::AdmissionCrewCapability,
        os: Option<HostOs>,
        seed: &str,
    ) -> Result<Option<Task>, OrbitError>;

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

    /// The run `task`'s candidate-preserving next step resumes: its newest
    /// delivery, stopped `held` on a read-only forge observation, an exact
    /// owner-local single-task execution of `task` with no discard since it
    /// started. Reads local records only; `None` when any prerequisite is
    /// unproven.
    fn held_forge_observation_resume(&self, task: &Task) -> Result<Option<String>, OrbitError>;

    /// The validation gates this process holds a candidate to: a claimed
    /// leaf's captured owner gates, else this host's configuration.
    fn candidate_validation_gates(&self) -> HostValidationGates;

    /// Whether a task with `tags` would ship through the PR pipeline in
    /// `mode` while `forge` finds no forge remote for this checkout.
    fn pr_route_lacks_forge(&self, forge: &Self::PrForge, tags: &[String], mode: ShipMode) -> bool;

    /// Submit the catalog routine `job_name` with `input`, stamped with this
    /// workspace's `.orbit` directory so its worker verifies where it runs.
    /// A `retry_key` resolves an earlier run of the same key instead of
    /// admitting another. Returns the run ID.
    fn submit_routine_run(
        &self,
        job_name: &str,
        input: Value,
        actor: &str,
        retry_key: Option<RetryKey<'_>>,
        trigger: JobRunTrigger,
    ) -> Result<String, OrbitError>;

    /// The run `run_id` as recorded, without stale-run reconciliation.
    fn observed_job_run(&self, run_id: &str) -> Result<JobRun, OrbitError>;

    /// Whether `run` is running under a recorded owner process whose
    /// identity is verified to still be executing it.
    fn run_owner_verified(&self, run: &JobRun) -> bool;

    /// Whether `run`'s recorded owner process is conclusively gone, asked
    /// independently of the run's persisted state.
    fn run_owner_stopped(&self, run: &JobRun) -> bool;

    /// The run `run_id` as stored, without reconciliation or liveness checks.
    fn stored_job_run(&self, run_id: &str) -> Result<Option<JobRun>, OrbitError>;

    /// The persisted pipeline state of `run_id`, as stored.
    fn stored_run_state(&self, run_id: &str) -> Result<Option<PipelineState>, OrbitError>;

    /// Whether a recorded run contributes a delivery's enforced review mode,
    /// excluding coordinator, pilot and after-landing review work.
    fn is_forecast_delivery_run(&self, run: &JobRun) -> bool;

    /// The built-in delivery route pending `task` would take; custom routes
    /// return `None` because their review steps are not known here.
    fn forecast_task_delivery_mode(&self, task: &Task) -> Result<Option<ShipMode>, OrbitError>;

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

    /// The default crew for an inspection-requiring activity at `tier` when
    /// no pool from that tier upward can inspect.
    fn inspection_default_crew(&self, tier: TaskComplexity) -> Result<Crew, OrbitError>;

    /// The first pool from `tier` upward whose enabled members can inspect.
    fn inspection_pool(&self, tier: TaskComplexity) -> Result<Option<InspectionPool>, OrbitError>;

    /// Redraw `task`'s crew for a new `complexity`, returning the history
    /// entry to commit with the redrawn crew. Call under the task write lock;
    /// active or reserved deliveries keep their execution crew and provenance.
    fn rerated_crew(
        &self,
        task: &mut Task,
        complexity: Option<TaskComplexity>,
    ) -> Result<Option<TaskHistoryEntry>, OrbitError>;

    /// The crew pools captured for `input`'s run, or freshly captured pools.
    fn crew_pools_for_input(&self, input: &Value) -> Result<Self::CrewPools, OrbitError>;

    /// Draw one crew from `candidates` under `source` with `random` tickets.
    fn crew_pool_draw(
        &self,
        candidates: Vec<CrewCandidate>,
        source: &str,
        random: &mut dyn FnMut() -> Result<u64, OrbitError>,
    ) -> Result<CrewPoolDraw, OrbitError>;

    /// The enabled members of the purpose or type pool `task` was assigned
    /// from (`purpose:<purpose>` or `type:<type>/<tier>`).
    fn assigned_pool_candidates(
        &self,
        task: &Task,
    ) -> Result<Option<(Vec<CrewCandidate>, String)>, OrbitError>;

    /// What a delivery run committed and landed for `task_id`.
    fn delivery_observation(
        &self,
        task_id: &str,
        run_id: Option<&str>,
    ) -> Result<RunDeliveryObservation, OrbitError>;

    /// Apply a human's answer `answer_id` to the script-grant decision
    /// `request`.
    fn answer_script_grant_decision(
        &self,
        request: &DecisionRequest,
        answer_id: &str,
        actor_label: &str,
        via: &str,
    ) -> Result<(), OrbitError>;

    /// Reserve the task locks requested by the task tool after stale-owner reconciliation.
    fn reserve_task_locks(
        &self,
        input: Value,
        agent: Option<String>,
        model: Option<String>,
        reservation_owner: Option<ReservationOwnerContext>,
    ) -> Result<Value, OrbitError>;

    /// Resume a delivery through the operator or resident task tool.
    fn resume_delivery(
        &self,
        caller: ToolCaller<'_>,
        input: &OperationInput,
        resident_action_key: Option<&str>,
        managed_agent: bool,
    ) -> Result<(Value, Option<String>), OrbitError>;

    /// Check an explicit pilot request before saving its task edit.
    fn explicit_pilot_preflight(&self, task_id: &str) -> Result<(), TaskPilotSubmitError>;

    /// Whether a decision option may request a task-pilot for `task_id`;
    /// the refusal or failure is returned as its display text.
    fn decision_pilot_preflight(&self, task_id: &str) -> Result<(), String>;

    /// Submit an explicit task-pilot run for `task_id` with the requested mode.
    fn request_explicit_task_pilot(
        &self,
        task_id: &str,
        actor: Option<&str>,
        trigger: JobRunTrigger,
        mode: PilotRequestMode,
    ) -> Result<TaskPilotSubmission, TaskPilotSubmitError>;

    /// The authenticated publication identity of the exact native run
    /// `task` names.
    fn native_publication_identity(
        &self,
        task: &Task,
    ) -> Result<NativePublicationIdentity, OrbitError>;

    /// Whether `task_id`'s newest delivery run authorised completion and ended
    /// where a fresh forge read may finish it.
    fn delivery_completion(&self, task_id: &str) -> Result<DeliveryCompletion, OrbitError>;

    /// The stopped completion run's authenticated publication, if it has an
    /// inline PR checkpoint. A checkpoint that cannot be verified is an error.
    fn stopped_publication_identity(
        &self,
        task: &Task,
    ) -> Result<Option<NativePublicationIdentity>, OrbitError>;

    /// The PR a final-recovery requeue preserved from the task's bound owner run.
    fn preserved_owner_settlement_pr(&self, task: &Task) -> Result<Option<u64>, OrbitError>;

    /// The stopped owner run's stored publication revision, if no delivery superseded it.
    fn current_publication_run_digest(
        &self,
        task: &Task,
    ) -> Result<Option<blake3::Hash>, OrbitError>;

    /// The enabled members of `purpose`'s `workflow.purpose_crews` pool,
    /// with the draw's source. With `inspection`, only members whose provider
    /// inspects source natively and that hold a ticket are kept. `None` when
    /// no such member remains, so the fallback route applies.
    fn purpose_pool_members(
        &self,
        purpose: CrewPurpose,
        inspection: bool,
    ) -> Result<Option<(Vec<CrewCandidate>, String)>, OrbitError>;

    /// Resume the failed run `source_run_id` as `actor`, returning the new
    /// run's ID.
    fn resume_failed_run(
        &self,
        source_run_id: &str,
        actor: Option<&str>,
        claim_token: Option<&str>,
    ) -> Result<String, OrbitError>;

    /// The task-pilot run still pending or running for `task_id`, if any.
    fn live_pilot_run(&self, task_id: &str) -> Result<Option<String>, OrbitError>;

    /// A claimed leaf's candidates for `task` before any provider failure
    /// hold, drawn from the owner's captured `pools`, with their provenance.
    fn claimed_leaf_candidates_before_holds(
        &self,
        task: &Task,
        pools: &Self::CrewPools,
    ) -> Result<(Vec<CrewCandidate>, String), OrbitError>;

    /// The persisted pipeline states of `run_ids` in one exact read: an
    /// unreadable state fails the whole read.
    fn stored_run_states_exact(
        &self,
        run_ids: &[String],
    ) -> Result<HashMap<String, Option<PipelineState>>, OrbitError>;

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
    fn task_row_delivery_attention(&self, row: &TaskRow) -> Result<Option<Value>, OrbitError>;

    /// The host-OS wait `task` meets on this host under `limits`, judged
    /// over the same candidates `pools` give the draw; `None` when it can
    /// start here.
    fn host_os_wait_for_task(
        &self,
        task: &Task,
        pools: &Self::CrewPools,
        limits: &BTreeMap<String, ExecutorOsLimit>,
    ) -> Option<String>;
}
