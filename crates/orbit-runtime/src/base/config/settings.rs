use orbit_common::fs::unlocked_path::UnlockedContextPaths;
use orbit_config::PersistenceConfig;
use orbit_engine::PrConfig;
use orbit_types::identity::Crew;

use crate::base::actor::ActorIdentity;

/// Minutes before a scheduled shutdown when new unattended admissions hold:
/// long enough for work admitted now to finish, short enough that a reboot
/// scheduled for tomorrow does not idle the host all day.
///
/// The former `machine.host_shutdown_hold_minutes` default, fixed when the key was removed [ORB-22808].
pub const HOST_SHUTDOWN_HOLD_MINUTES: u32 = 180;

/// Host identity, persistence, machine throttling and worktree-reclaim settings.
#[derive(Clone)]
pub(crate) struct HostRuntimeSettings {
    pub(crate) persistence: PersistenceConfig,
    pub(crate) actor: ActorIdentity,
    /// Existing machine identity's task namespace; ORB for legacy runtimes.
    pub(crate) machine_task_prefix: String,
    /// Admitted `machine.labels`: the capability labels this host carries,
    /// beside its OS as an implicit label.
    pub(crate) machine_labels: Vec<String>,
    pub(crate) resource_throttle: orbit_config::ResourceThrottleSettings,
    /// Initial global `[machine.auto_concurrency]` policy, used as the
    /// admission cache's last-known-good fallback before its first refresh.
    pub(crate) auto_concurrency: orbit_config::AutoConcurrencySettings,
    /// Global `machine.worker_*` limits for detached workers [ORB-12903].
    pub(crate) worker_containment: orbit_config::WorkerContainmentSettings,
    pub(crate) worktree_reclaim: Vec<String>,
    pub(crate) worktree_reclaim_below_free_mib: Option<u64>,
}

/// Admitted crew registries, routing pools, auto-effort bands and provider limits.
#[derive(Clone)]
pub(crate) struct CrewRuntimeSettings {
    pub(crate) crews: std::collections::BTreeMap<String, Crew>,
    /// Operator crews (`[crews.<name>] kind = "human"`), apart from `crews`.
    pub(crate) human_crews: std::collections::BTreeMap<String, orbit_types::identity::HumanCrew>,
    pub(crate) default_crew: Option<String>,
    pub(crate) complexity_crews: orbit_config::ComplexityCrewPools,
    /// Admitted `workflow.purpose_crews.final_recovery`; empty disables final recovery.
    pub(crate) final_recovery_crews: Vec<String>,
    /// Admitted `workflow.purpose_crews.<purpose>` pools; empty is unset.
    pub(crate) purpose_crews: orbit_config::PurposeCrewPools,
    /// Admitted `workflow.type_complexity_crews.<type>.<tier>` pools.
    pub(crate) type_complexity_crews: orbit_config::TypeComplexityCrewPools,
    /// Admitted `workflow.auto_effort.*`: the bands `<crew>@auto` pool
    /// members resolve through, and the exploration share.
    pub(crate) auto_effort: orbit_config::AutoEffortPolicy,
    /// Initial `workflow.provider_limit_*` policy for the admission cache's
    /// last-known-good fallback before its first refresh.
    pub(crate) provider_limit: orbit_config::ProviderLimitPolicy,
}

/// Workflow, validation, steering, review and task-classification settings.
#[derive(Clone)]
pub(crate) struct WorkflowRuntimeSettings {
    /// Config-only `[workflow] base_branch` fallback (default `"main"`).
    pub(crate) workflow_base_branch: String,
    /// Commands this owner requires a distributed execution claim to pass on
    /// its exact candidate before the delivery handoff is accepted
    /// (`[workflow] required_validation_commands`, default empty).
    pub(crate) workflow_required_validation_commands: Vec<String>,
    /// Commands review settlement may rerun to confirm a red-base claim
    /// (`[review] baseline_commands`, default empty) [ORB-14434].
    pub(crate) review_baseline_commands: Vec<String>,
    /// `[workflow.validation_env]`: how required validation and `local_shell`
    /// resolve PATH and toolchain locators [ORB-13987].
    pub(crate) validation_env: orbit_exec::ValidationEnvPolicy,
    /// How far this owner takes an accepted distributed handoff: `review` or
    /// `done` (`[workflow] distributed_completion`, default `review`).
    pub(crate) workflow_distributed_completion: String,
    /// `[workflow.task_pilot_freshness]`: the global layer a task-pilot
    /// routine's `trigger.state.freshness` overrides [ORB-13638].
    pub(crate) task_pilot_freshness:
        orbit_types::workflow::automation::members::PreparationFreshness,
    /// Resolved `[operation]` review preferences with provenance [ORB-11333].
    pub(crate) operation: orbit_config::OperationPolicy,
    /// `[workflow.mid_run_steering]`: whether task-context prompts record
    /// the run's steering watermark (default off).
    pub(crate) mid_run_steering: orbit_config::MidRunSteeringSettings,
    /// `[workflow.tag_instructions]`: the files that replace or disable
    /// Orbit's shipped per-tag instructions.
    pub(crate) tag_instructions: orbit_config::TagInstructionSettings,
    /// `[workflow.pilot_notes]`: repository instruction files mapped for the
    /// `task_pilot` prompt.
    pub(crate) pilot_notes: orbit_config::PilotNoteSettings,
    /// `[workflow.review_skip_tags]`: mapped tags whose candidates may
    /// skip agent review under their own paths and guard.
    pub(crate) review_skip_tags: orbit_config::ReviewSkipSettings,
    /// `workflow.approval_hold_tags`: normalized tags whose proposals no
    /// automatic promotion authority approves.
    pub(crate) approval_hold_tags: Vec<String>,
    /// Additional host labels required by the workspace's task tags.
    pub(crate) tag_label_requirements: orbit_types::task::TagLabelRequirements,
    /// `workflow.activity_timeouts`: exact activity name to wall-clock seconds.
    pub(crate) activity_timeouts: std::collections::BTreeMap<String, u64>,
    /// `workflow.task_types`: the ordered task types type pools route by
    /// and the implementer scorecard's by-type lens.
    pub(crate) task_types: Vec<orbit_config::TaskTypeDefinition>,
    /// `workflow.regression_layers`: the ordered path layers codebase
    /// regression analytics classify a fix by.
    pub(crate) regression_layers: Vec<orbit_config::RegressionLayerDefinition>,
}

/// PR, completion-hold, decision-channel and experiment settings.
#[derive(Clone)]
pub(crate) struct DeliveryRuntimeSettings {
    pub(crate) pr_config: PrConfig,
    /// Config-owned `[pr]` settings; the PR closure on a task's terminal
    /// decision reads `delivery_authors` from here.
    pub(crate) pr_settings: orbit_config::PrSettings,
    /// `workflow.light_delivery_paths`: the paths a `skip-review` or
    /// `skip-validation` candidate may change [ORB-16855].
    pub(crate) light_delivery_paths: Vec<String>,
    /// `completion.hold`: the admitted rules that keep a completion-authorized
    /// run's task in `review`.
    pub(crate) completion_hold: Vec<orbit_types::workflow::CompletionHoldRule>,
    /// `[decision_channel] enabled`: raise decision requests for held work.
    pub(crate) decision_channel_enabled: bool,
    /// Consecutive cycle deferrals of an eligible partial shortfall before posting one warn.
    pub(crate) resident_shortfall_deferral_warn_cycles: u32,
    /// `experiments.*`: the workspace's experiment policy.
    pub(crate) experiments: orbit_config::ExperimentSettings,
}

/// Workspace path filters, unlocked context and generated paths.
#[derive(Clone)]
pub(crate) struct PathPolicySettings {
    /// `workflow.unlocked_context_paths` and the generated paths: declared
    /// context that takes no context lock.
    pub(crate) unlocked_context_paths: UnlockedContextPaths,
    /// `workflow.unlocked_path_validation_commands`: what a candidate that
    /// changed only unlocked paths since its run's last full validation runs.
    pub(crate) unlocked_path_validation_commands: Vec<String>,
    /// `workflow.post_sync_check_commands`: build checks run before required
    /// validation once base synchronization changed the candidate.
    pub(crate) post_sync_check_commands: Vec<String>,
    /// `workflow.generated_paths`: path glob to regenerate command.
    pub(crate) generated_paths: std::collections::BTreeMap<String, String>,
    /// `workflow.test_paths` and `workflow.non_code_paths` as compiled
    /// filters: how a landed diff's paths split into tests, other and code.
    /// `workflow.non_reviewable_paths` drops paths from the reviewable-lines
    /// denominator without changing that class split.
    pub(crate) diff_test_paths: orbit_common::fs::path_filter::PathFilter,
    pub(crate) diff_non_code_paths: orbit_common::fs::path_filter::PathFilter,
    pub(crate) diff_non_reviewable_paths: orbit_common::fs::path_filter::PathFilter,
}

#[derive(Clone)]
pub struct OrbitRuntimeSettings {
    pub(crate) host: HostRuntimeSettings,
    crews: CrewRuntimeSettings,
    workflow: WorkflowRuntimeSettings,
    delivery: DeliveryRuntimeSettings,
    path_policy: PathPolicySettings,
    /// How close a scheduled shutdown must be before unattended admission
    /// holds: [`HOST_SHUTDOWN_HOLD_MINUTES`] unless a
    /// fixture overrides it.
    host_shutdown_hold_minutes: u32,
    /// How long a task stays parked before worktree GC may remove its
    /// worktree: [`orbit_engine::WORKTREE_PARKED_RECLAIM_AFTER_HOURS`] unless
    /// a fixture overrides it.
    worktree_parked_reclaim_after_hours: u64,
    /// The auto-concurrency starvation guard's wait and stuck-pass count:
    /// [`orbit_config::AUTO_CONCURRENCY_HEAD_MAX_WAIT_MINUTES`] and
    /// [`orbit_config::AUTO_CONCURRENCY_HEAD_STUCK_PASSES`] unless a fixture
    /// overrides them.
    auto_concurrency_head_guard: (u32, u32),
}

impl OrbitRuntimeSettings {
    pub(crate) fn new(
        host: HostRuntimeSettings,
        crews: CrewRuntimeSettings,
        workflow: WorkflowRuntimeSettings,
        delivery: DeliveryRuntimeSettings,
        path_policy: PathPolicySettings,
    ) -> Self {
        Self {
            host,
            crews,
            workflow,
            delivery,
            path_policy,
            host_shutdown_hold_minutes: HOST_SHUTDOWN_HOLD_MINUTES,
            worktree_parked_reclaim_after_hours: orbit_engine::WORKTREE_PARKED_RECLAIM_AFTER_HOURS,
            auto_concurrency_head_guard: (
                orbit_config::AUTO_CONCURRENCY_HEAD_MAX_WAIT_MINUTES,
                orbit_config::AUTO_CONCURRENCY_HEAD_STUCK_PASSES,
            ),
        }
    }

    /// All configured per-activity CLI wall-clock budget overrides, in seconds.
    pub fn activity_wall_clock_timeouts(&self) -> &std::collections::BTreeMap<String, u64> {
        &self.workflow.activity_timeouts
    }

    pub fn post_sync_check_commands(&self) -> &[String] {
        &self.path_policy.post_sync_check_commands
    }

    pub(crate) fn tag_label_requirements(&self) -> &orbit_types::task::TagLabelRequirements {
        &self.workflow.tag_label_requirements
    }

    pub(crate) fn machine_labels(&self) -> &[String] {
        &self.host.machine_labels
    }

    pub(crate) fn pilot_notes(&self) -> &orbit_config::PilotNoteSettings {
        &self.workflow.pilot_notes
    }

    /// Consecutive cycle deferrals of an eligible partial shortfall before posting one warn.
    pub fn resident_shortfall_deferral_warn_cycles(&self) -> u32 {
        self.delivery.resident_shortfall_deferral_warn_cycles
    }

    pub(crate) fn decision_channel_enabled(&self) -> bool {
        self.delivery.decision_channel_enabled
    }

    pub(crate) fn experiments(&self) -> &orbit_config::ExperimentSettings {
        &self.delivery.experiments
    }

    pub(crate) fn task_types(&self) -> &[orbit_config::TaskTypeDefinition] {
        &self.workflow.task_types
    }

    pub(crate) fn regression_layers(&self) -> &[orbit_config::RegressionLayerDefinition] {
        &self.workflow.regression_layers
    }

    pub(crate) fn mid_run_steering(&self) -> orbit_config::MidRunSteeringSettings {
        self.workflow.mid_run_steering
    }

    pub(crate) fn tag_instructions(&self) -> &orbit_config::TagInstructionSettings {
        &self.workflow.tag_instructions
    }

    pub(crate) fn review_skip_tags(&self) -> &orbit_config::ReviewSkipSettings {
        &self.workflow.review_skip_tags
    }

    pub fn unlocked_context_paths(&self) -> &UnlockedContextPaths {
        &self.path_policy.unlocked_context_paths
    }

    pub fn unlocked_path_validation_commands(&self) -> &[String] {
        &self.path_policy.unlocked_path_validation_commands
    }

    /// Workspace override for the exact activity's wall-clock budget, in seconds.
    pub fn activity_wall_clock_timeout_seconds(&self, activity_name: &str) -> Option<u64> {
        self.workflow.activity_timeouts.get(activity_name).copied()
    }

    pub fn generated_paths(&self) -> &std::collections::BTreeMap<String, String> {
        &self.path_policy.generated_paths
    }

    pub(crate) fn approval_hold_tags(&self) -> &[String] {
        &self.workflow.approval_hold_tags
    }

    pub(crate) fn light_delivery_paths(&self) -> &[String] {
        &self.delivery.light_delivery_paths
    }

    pub(crate) fn completion_hold(&self) -> &[orbit_types::workflow::CompletionHoldRule] {
        &self.delivery.completion_hold
    }

    pub(crate) fn diff_test_paths(&self) -> &orbit_common::fs::path_filter::PathFilter {
        &self.path_policy.diff_test_paths
    }

    pub(crate) fn diff_non_code_paths(&self) -> &orbit_common::fs::path_filter::PathFilter {
        &self.path_policy.diff_non_code_paths
    }

    pub(crate) fn diff_non_reviewable_paths(&self) -> &orbit_common::fs::path_filter::PathFilter {
        &self.path_policy.diff_non_reviewable_paths
    }

    pub(crate) fn host_shutdown_hold_minutes(&self) -> u32 {
        self.host_shutdown_hold_minutes
    }

    pub fn worktree_reclaim(&self) -> &[String] {
        &self.host.worktree_reclaim
    }

    pub fn worktree_reclaim_below_free_mib(&self) -> Option<u64> {
        self.host.worktree_reclaim_below_free_mib
    }

    pub fn worktree_parked_reclaim_after_hours(&self) -> u64 {
        self.worktree_parked_reclaim_after_hours
    }

    /// The starvation guard's `(max wait minutes, stuck passes)`.
    pub fn auto_concurrency_head_guard(&self) -> (u32, u32) {
        self.auto_concurrency_head_guard
    }

    pub(crate) fn operation(&self) -> &orbit_config::OperationPolicy {
        &self.workflow.operation
    }

    pub fn worker_containment(&self) -> &orbit_config::WorkerContainmentSettings {
        &self.host.worker_containment
    }

    pub fn machine_task_prefix(&self) -> &str {
        &self.host.machine_task_prefix
    }

    pub(crate) fn pr_config(&self) -> &PrConfig {
        &self.delivery.pr_config
    }

    pub fn pr_settings(&self) -> &orbit_config::PrSettings {
        &self.delivery.pr_settings
    }

    pub(crate) fn workflow_base_branch(&self) -> &str {
        &self.workflow.workflow_base_branch
    }

    pub fn resource_throttle(&self) -> &orbit_config::ResourceThrottleSettings {
        &self.host.resource_throttle
    }

    pub(crate) fn auto_concurrency(&self) -> &orbit_config::AutoConcurrencySettings {
        &self.host.auto_concurrency
    }

    pub(crate) fn workflow_required_validation_commands(&self) -> &[String] {
        &self.workflow.workflow_required_validation_commands
    }

    pub(crate) fn review_baseline_commands(&self) -> &[String] {
        &self.workflow.review_baseline_commands
    }

    pub fn validation_env(&self) -> &orbit_exec::ValidationEnvPolicy {
        &self.workflow.validation_env
    }

    pub(crate) fn workflow_distributed_completion(&self) -> &str {
        &self.workflow.workflow_distributed_completion
    }

    pub(crate) fn task_pilot_freshness(
        &self,
    ) -> &orbit_types::workflow::automation::members::PreparationFreshness {
        &self.workflow.task_pilot_freshness
    }

    pub fn crews(&self) -> &std::collections::BTreeMap<String, Crew> {
        &self.crews.crews
    }

    /// Operator crews, which no dispatch, pool or redraw ever selects.
    pub fn human_crews(
        &self,
    ) -> &std::collections::BTreeMap<String, orbit_types::identity::HumanCrew> {
        &self.crews.human_crews
    }

    pub fn complexity_crews(&self) -> &orbit_config::ComplexityCrewPools {
        &self.crews.complexity_crews
    }

    pub fn final_recovery_crews(&self) -> &[String] {
        &self.crews.final_recovery_crews
    }

    pub fn purpose_crews(&self) -> &orbit_config::PurposeCrewPools {
        &self.crews.purpose_crews
    }

    pub fn type_complexity_crews(&self) -> &orbit_config::TypeComplexityCrewPools {
        &self.crews.type_complexity_crews
    }

    /// The admitted `workflow.auto_effort.*` policy.
    pub fn auto_effort(&self) -> &orbit_config::AutoEffortPolicy {
        &self.crews.auto_effort
    }

    pub(crate) fn provider_limit(&self) -> &orbit_config::ProviderLimitPolicy {
        &self.crews.provider_limit
    }

    pub fn default_crew(&self) -> Option<&str> {
        self.crews.default_crew.as_deref()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_machine_labels(&mut self, labels: Vec<String>) {
        self.host.machine_labels = labels;
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_host_shutdown_hold_minutes(&mut self, minutes: u32) {
        self.host_shutdown_hold_minutes = minutes;
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_worktree_parked_reclaim_after_hours(&mut self, hours: u64) {
        self.worktree_parked_reclaim_after_hours = hours;
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_auto_concurrency_head_guard(&mut self, guard: (u32, u32)) {
        self.auto_concurrency_head_guard = guard;
    }
}
