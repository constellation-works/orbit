use orbit_config::PersistenceConfig;
use orbit_engine::PrConfig;
use orbit_types::identity::Crew;

use super::super::actor::ActorIdentity;

/// Minutes before a scheduled shutdown when new unattended admissions hold:
/// long enough for work admitted now to finish, short enough that a reboot
/// scheduled for tomorrow does not idle the host all day.
///
/// The former `machine.host_shutdown_hold_minutes` default, fixed when the key was removed [ORB-22808].
pub const HOST_SHUTDOWN_HOLD_MINUTES: u32 = 180;

/// Host identity, persistence, machine throttling and worktree-reclaim settings.
pub(crate) struct HostRuntimeSettings {
    pub(crate) persistence: PersistenceConfig,
    pub(crate) actor: ActorIdentity,
    pub(crate) machine_task_prefix: String,
    pub(crate) machine_labels: Vec<String>,
    pub(crate) resource_throttle: orbit_config::ResourceThrottleSettings,
    pub(crate) auto_concurrency: orbit_config::AutoConcurrencySettings,
    pub(crate) worker_containment: orbit_config::WorkerContainmentSettings,
    pub(crate) worktree_reclaim: Vec<String>,
    pub(crate) worktree_reclaim_below_free_mib: Option<u64>,
}

/// Admitted crew registries, routing pools, auto-effort bands and provider limits.
pub(crate) struct CrewRuntimeSettings {
    pub(crate) crews: std::collections::BTreeMap<String, Crew>,
    pub(crate) human_crews: std::collections::BTreeMap<String, orbit_types::identity::HumanCrew>,
    pub(crate) default_crew: Option<String>,
    pub(crate) complexity_crews: orbit_config::ComplexityCrewPools,
    pub(crate) final_recovery_crews: Vec<String>,
    pub(crate) purpose_crews: orbit_config::PurposeCrewPools,
    pub(crate) type_complexity_crews: orbit_config::TypeComplexityCrewPools,
    pub(crate) auto_effort: orbit_config::AutoEffortPolicy,
    pub(crate) provider_limit: orbit_config::ProviderLimitPolicy,
}

/// Workflow, validation, steering, review and task-classification settings.
pub(crate) struct WorkflowRuntimeSettings {
    pub(crate) workflow_base_branch: String,
    pub(crate) ci_sweep_resolution_runs: u32,
    pub(crate) workflow_required_validation_commands: Vec<String>,
    pub(crate) review_baseline_commands: Vec<String>,
    pub(crate) validation_env: orbit_exec::ValidationEnvPolicy,
    pub(crate) workflow_distributed_completion: String,
    pub(crate) final_recovery_wait_hours: u32,
    pub(crate) task_pilot_freshness:
        orbit_types::workflow::automation::members::PreparationFreshness,
    pub(crate) operation: orbit_config::OperationPolicy,
    pub(crate) mid_run_steering: orbit_config::MidRunSteeringSettings,
    pub(crate) tag_instructions: orbit_config::TagInstructionSettings,
    pub(crate) legacy_pilot_corpus_mapping: std::collections::BTreeMap<String, String>,
    pub(crate) pilot_notes: orbit_config::PilotNoteSettings,
    pub(crate) review_skip_tags: orbit_config::ReviewSkipSettings,
    pub(crate) consensus: orbit_config::ConsensusSettings,
    pub(crate) tag_label_requirements: orbit_types::task::TagLabelRequirements,
    pub(crate) activity_timeouts: std::collections::BTreeMap<String, u64>,
    pub(crate) task_types: Vec<orbit_config::TaskTypeDefinition>,
    pub(crate) regression_layers: Vec<orbit_config::RegressionLayerDefinition>,
}

/// PR, completion-hold, decision-channel and experiment settings.
pub(crate) struct DeliveryRuntimeSettings {
    pub(crate) pr_config: PrConfig,
    pub(crate) pr_settings: orbit_config::PrSettings,
    pub(crate) light_delivery_paths: Vec<String>,
    pub(crate) completion_hold: Vec<orbit_types::workflow::CompletionHoldRule>,
    pub(crate) decision_channel_enabled: bool,
    /// `None` is `off`: a standing-notice routine observes nothing.
    pub(crate) decision_channel_notice_after: Option<u64>,
    pub(crate) resident_shortfall_deferral_warn_cycles: u32,
    pub(crate) experiments: orbit_config::ExperimentSettings,
}

/// Workspace path filters, context-lock modes, generated paths and lease policy.
pub(crate) struct PathPolicySettings {
    pub(crate) unlocked_context_paths: crate::base::config::unlocked::UnlockedContextPaths,
    pub(crate) footprint_lock_modes: orbit_common::fs::lock_mode::FootprintLockModes,
    pub(crate) unlocked_path_validation_commands: Vec<String>,
    pub(crate) post_sync_check_commands: Vec<String>,
    pub(crate) generated_paths: std::collections::BTreeMap<String, String>,
    pub(crate) diff_test_paths: orbit_common::fs::path_filter::PathFilter,
    pub(crate) diff_non_code_paths: orbit_common::fs::path_filter::PathFilter,
    pub(crate) diff_non_reviewable_paths: orbit_common::fs::path_filter::PathFilter,
    pub(crate) lease_policy: crate::base::config::lease_policy::LeasePolicy,
}

#[derive(Clone)]
pub struct OrbitRuntimeSettings {
    pub(crate) persistence: PersistenceConfig,
    pub(crate) actor: ActorIdentity,
    pr_config: PrConfig,
    /// Config-owned `[pr]` settings; the PR closure on a task's terminal
    /// decision reads `delivery_authors` from here.
    pr_settings: orbit_config::PrSettings,
    /// Config-only `[workflow] base_branch` fallback (default `"main"`).
    workflow_base_branch: String,
    ci_sweep_resolution_runs: u32,
    resource_throttle: orbit_config::ResourceThrottleSettings,
    /// Initial global `[machine.auto_concurrency]` policy, used as the
    /// admission cache's last-known-good fallback before its first refresh.
    auto_concurrency: orbit_config::AutoConcurrencySettings,
    /// Commands this owner requires a distributed execution claim to pass on
    /// its exact candidate before the delivery handoff is accepted
    /// (`[workflow] required_validation_commands`, default empty).
    workflow_required_validation_commands: Vec<String>,
    /// Commands review settlement may rerun to confirm a red-base claim
    /// (`[review] baseline_commands`, default empty) [ORB-14434].
    review_baseline_commands: Vec<String>,
    /// `[workflow.validation_env]`: how required validation and `local_shell`
    /// resolve PATH and toolchain locators [ORB-13987].
    validation_env: orbit_exec::ValidationEnvPolicy,
    /// How far this owner takes an accepted distributed handoff: `review` or
    /// `done` (`[workflow] distributed_completion`, default `review`).
    workflow_distributed_completion: String,
    final_recovery_wait_hours: u32,
    /// `[workflow.task_pilot_freshness]`: the global layer a task-pilot
    /// routine's `trigger.state.freshness` overrides [ORB-13638].
    task_pilot_freshness: orbit_types::workflow::automation::members::PreparationFreshness,
    crews: std::collections::BTreeMap<String, Crew>,
    /// Operator crews (`[crews.<name>] kind = "human"`), apart from `crews`.
    human_crews: std::collections::BTreeMap<String, orbit_types::identity::HumanCrew>,
    default_crew: Option<String>,
    complexity_crews: orbit_config::ComplexityCrewPools,
    /// Admitted `workflow.purpose_crews.final_recovery`; empty disables final recovery.
    final_recovery_crews: Vec<String>,
    /// Admitted `workflow.purpose_crews.<purpose>` pools; empty is unset.
    purpose_crews: orbit_config::PurposeCrewPools,
    /// Admitted `workflow.type_complexity_crews.<type>.<tier>` pools.
    type_complexity_crews: orbit_config::TypeComplexityCrewPools,
    /// Admitted `workflow.auto_effort.*`: the bands `<crew>@auto` pool
    /// members resolve through, and the exploration share.
    auto_effort: orbit_config::AutoEffortPolicy,
    /// Initial `workflow.provider_limit_*` policy for the admission cache's
    /// last-known-good fallback before its first refresh.
    provider_limit: orbit_config::ProviderLimitPolicy,
    /// Resolved `[operation]` review preferences with provenance [ORB-11333].
    operation: orbit_config::OperationPolicy,
    /// Global `machine.worker_*` limits for detached workers [ORB-12903].
    worker_containment: orbit_config::WorkerContainmentSettings,
    /// Existing machine identity's task namespace; ORB for legacy runtimes.
    machine_task_prefix: String,
    /// How close a scheduled shutdown must be before unattended admission
    /// holds: [`HOST_SHUTDOWN_HOLD_MINUTES`] unless a
    /// fixture overrides it.
    host_shutdown_hold_minutes: u32,
    worktree_reclaim: Vec<String>,
    worktree_reclaim_below_free_mib: Option<u64>,
    /// How long a task stays parked before worktree GC may remove its
    /// worktree: [`orbit_engine::WORKTREE_PARKED_RECLAIM_AFTER_HOURS`] unless
    /// a fixture overrides it.
    worktree_parked_reclaim_after_hours: u64,
    /// The auto-concurrency starvation guard's wait and stuck-pass count:
    /// [`orbit_config::AUTO_CONCURRENCY_HEAD_MAX_WAIT_MINUTES`] and
    /// [`orbit_config::AUTO_CONCURRENCY_HEAD_STUCK_PASSES`] unless a fixture
    /// overrides them.
    auto_concurrency_head_guard: (u32, u32),
    /// `[workflow.mid_run_steering]`: whether task-context prompts record
    /// the run's steering watermark (default off).
    mid_run_steering: orbit_config::MidRunSteeringSettings,
    /// `[workflow.tag_instructions]`: the files that replace or disable
    /// Orbit's shipped per-tag instructions.
    tag_instructions: orbit_config::TagInstructionSettings,
    legacy_pilot_corpus_mapping: std::collections::BTreeMap<String, String>,
    /// `[workflow.pilot_notes]`: repository instruction files mapped for the
    /// `task_pilot` prompt.
    pilot_notes: orbit_config::PilotNoteSettings,
    /// `[workflow.review_skip_tags]`: mapped tags whose candidates may
    /// skip agent review under their own paths and guard.
    review_skip_tags: orbit_config::ReviewSkipSettings,
    /// `[consensus]`: the operator's overrides of the resident consensus
    /// lists.
    consensus: orbit_config::ConsensusSettings,
    /// Additional host labels required by the workspace's task tags.
    tag_label_requirements: orbit_types::task::TagLabelRequirements,
    /// `workflow.unlocked_context_paths`: declared context that takes no
    /// context lock.
    unlocked_context_paths: crate::base::config::unlocked::UnlockedContextPaths,
    /// `workflow.lock_modes`: the paths where a footprint overlap is shared
    /// rather than blocking.
    footprint_lock_modes: orbit_common::fs::lock_mode::FootprintLockModes,
    /// `workflow.unlocked_path_validation_commands`: what a candidate that
    /// changed only unlocked paths since its run's last full validation runs.
    unlocked_path_validation_commands: Vec<String>,
    /// `workflow.post_sync_check_commands`: build checks run before required
    /// validation once base synchronization changed the candidate.
    post_sync_check_commands: Vec<String>,
    /// `workflow.generated_paths`: path glob to regenerate command.
    generated_paths: std::collections::BTreeMap<String, String>,
    /// `workflow.activity_timeouts`: exact activity name to wall-clock seconds.
    activity_timeouts: std::collections::BTreeMap<String, u64>,
    /// `workflow.light_delivery_paths`: the paths a `skip-review` or
    /// `skip-validation` candidate may change [ORB-16855].
    light_delivery_paths: Vec<String>,
    /// `completion.hold`: the admitted rules that keep a completion-authorized
    /// run's task in `review`.
    completion_hold: Vec<orbit_types::workflow::CompletionHoldRule>,
    /// `workflow.test_paths` and `workflow.non_code_paths` as compiled
    /// filters: how a landed diff's paths split into tests, other and code.
    /// `workflow.non_reviewable_paths` drops paths from the reviewable-lines
    /// denominator without changing that class split.
    diff_test_paths: orbit_common::fs::path_filter::PathFilter,
    diff_non_code_paths: orbit_common::fs::path_filter::PathFilter,
    diff_non_reviewable_paths: orbit_common::fs::path_filter::PathFilter,
    /// `workflow.task_types`: the ordered task types type pools route by
    /// and the implementer scorecard's by-type lens.
    task_types: Vec<orbit_config::TaskTypeDefinition>,
    /// `workflow.regression_layers`: the ordered path layers codebase
    /// regression analytics classify a fix by.
    regression_layers: Vec<orbit_config::RegressionLayerDefinition>,
    /// `[decision_channel] enabled`: raise decision requests for held work.
    decision_channel_enabled: bool,
    /// `[decision_channel] notice_after` in seconds. `None` is `off`.
    decision_channel_notice_after: Option<u64>,
    /// Consecutive cycle deferrals of an eligible partial shortfall before posting one warn.
    resident_shortfall_deferral_warn_cycles: u32,
    /// The fixed lease policy (path leases disabled) [ORB-22808]: whether
    /// path leases are accepted and the per-class guards a request is held to.
    lease_policy: crate::base::config::lease_policy::LeasePolicy,
    /// `experiments.*`: the workspace's experiment policy.
    experiments: orbit_config::ExperimentSettings,
    /// Admitted `machine.labels`: the capability labels this host carries,
    /// beside its OS as an implicit label.
    machine_labels: Vec<String>,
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
            persistence: host.persistence,
            actor: host.actor,
            pr_config: delivery.pr_config,
            pr_settings: delivery.pr_settings,
            workflow_base_branch: workflow.workflow_base_branch,
            ci_sweep_resolution_runs: workflow.ci_sweep_resolution_runs,
            resource_throttle: host.resource_throttle,
            auto_concurrency: host.auto_concurrency,
            workflow_required_validation_commands: workflow.workflow_required_validation_commands,
            review_baseline_commands: workflow.review_baseline_commands,
            validation_env: workflow.validation_env,
            workflow_distributed_completion: workflow.workflow_distributed_completion,
            final_recovery_wait_hours: workflow.final_recovery_wait_hours,
            task_pilot_freshness: workflow.task_pilot_freshness,
            crews: crews.crews,
            human_crews: crews.human_crews,
            default_crew: crews.default_crew,
            complexity_crews: crews.complexity_crews,
            final_recovery_crews: crews.final_recovery_crews,
            purpose_crews: crews.purpose_crews,
            type_complexity_crews: crews.type_complexity_crews,
            auto_effort: crews.auto_effort,
            provider_limit: crews.provider_limit,
            operation: workflow.operation,
            worker_containment: host.worker_containment,
            machine_task_prefix: host.machine_task_prefix,
            host_shutdown_hold_minutes: HOST_SHUTDOWN_HOLD_MINUTES,
            worktree_reclaim: host.worktree_reclaim,
            worktree_reclaim_below_free_mib: host.worktree_reclaim_below_free_mib,
            worktree_parked_reclaim_after_hours: orbit_engine::WORKTREE_PARKED_RECLAIM_AFTER_HOURS,
            auto_concurrency_head_guard: (
                orbit_config::AUTO_CONCURRENCY_HEAD_MAX_WAIT_MINUTES,
                orbit_config::AUTO_CONCURRENCY_HEAD_STUCK_PASSES,
            ),
            mid_run_steering: workflow.mid_run_steering,
            tag_instructions: workflow.tag_instructions,
            legacy_pilot_corpus_mapping: workflow.legacy_pilot_corpus_mapping,
            pilot_notes: workflow.pilot_notes,
            review_skip_tags: workflow.review_skip_tags,
            consensus: workflow.consensus,
            tag_label_requirements: workflow.tag_label_requirements,
            unlocked_context_paths: path_policy.unlocked_context_paths,
            footprint_lock_modes: path_policy.footprint_lock_modes,
            unlocked_path_validation_commands: path_policy.unlocked_path_validation_commands,
            post_sync_check_commands: path_policy.post_sync_check_commands,
            generated_paths: path_policy.generated_paths,
            activity_timeouts: workflow.activity_timeouts,
            light_delivery_paths: delivery.light_delivery_paths,
            completion_hold: delivery.completion_hold,
            diff_test_paths: path_policy.diff_test_paths,
            diff_non_code_paths: path_policy.diff_non_code_paths,
            diff_non_reviewable_paths: path_policy.diff_non_reviewable_paths,
            task_types: workflow.task_types,
            regression_layers: workflow.regression_layers,
            decision_channel_enabled: delivery.decision_channel_enabled,
            decision_channel_notice_after: delivery.decision_channel_notice_after,
            resident_shortfall_deferral_warn_cycles: delivery
                .resident_shortfall_deferral_warn_cycles,
            lease_policy: path_policy.lease_policy,
            experiments: delivery.experiments,
            machine_labels: host.machine_labels,
        }
    }

    /// Consecutive base workflow runs that must pass each CI-sweep repair job.
    pub fn ci_sweep_resolution_runs(&self) -> u32 {
        self.ci_sweep_resolution_runs
    }

    /// All configured per-activity CLI wall-clock budget overrides, in seconds.
    pub fn activity_wall_clock_timeouts(&self) -> &std::collections::BTreeMap<String, u64> {
        &self.activity_timeouts
    }

    pub fn post_sync_check_commands(&self) -> &[String] {
        &self.post_sync_check_commands
    }

    pub(crate) fn final_recovery_wait_hours(&self) -> u32 {
        self.final_recovery_wait_hours
    }

    pub(crate) fn tag_label_requirements(&self) -> &orbit_types::task::TagLabelRequirements {
        &self.tag_label_requirements
    }

    pub(crate) fn machine_labels(&self) -> &[String] {
        &self.machine_labels
    }

    pub(crate) fn pilot_notes(&self) -> &orbit_config::PilotNoteSettings {
        &self.pilot_notes
    }

    pub(crate) fn legacy_pilot_corpus_mapping(
        &self,
    ) -> &std::collections::BTreeMap<String, String> {
        &self.legacy_pilot_corpus_mapping
    }

    /// Seconds a warn notice stands before it is observed, or `None` for `off`.
    pub(crate) fn decision_channel_notice_after(&self) -> Option<u64> {
        self.decision_channel_notice_after
    }

    /// Consecutive cycle deferrals of an eligible partial shortfall before posting one warn.
    pub fn resident_shortfall_deferral_warn_cycles(&self) -> u32 {
        self.resident_shortfall_deferral_warn_cycles
    }

    pub(crate) fn consensus(&self) -> &orbit_config::ConsensusSettings {
        &self.consensus
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_machine_labels(&mut self, labels: Vec<String>) {
        self.machine_labels = labels;
    }

    pub(crate) fn decision_channel_enabled(&self) -> bool {
        self.decision_channel_enabled
    }

    pub(crate) fn lease_policy(&self) -> &crate::base::config::lease_policy::LeasePolicy {
        &self.lease_policy
    }

    pub(crate) fn experiments(&self) -> &orbit_config::ExperimentSettings {
        &self.experiments
    }

    pub(crate) fn task_types(&self) -> &[orbit_config::TaskTypeDefinition] {
        &self.task_types
    }

    pub(crate) fn regression_layers(&self) -> &[orbit_config::RegressionLayerDefinition] {
        &self.regression_layers
    }

    pub(crate) fn mid_run_steering(&self) -> orbit_config::MidRunSteeringSettings {
        self.mid_run_steering
    }

    pub(crate) fn tag_instructions(&self) -> &orbit_config::TagInstructionSettings {
        &self.tag_instructions
    }

    pub(crate) fn review_skip_tags(&self) -> &orbit_config::ReviewSkipSettings {
        &self.review_skip_tags
    }

    pub fn unlocked_context_paths(&self) -> &crate::base::config::unlocked::UnlockedContextPaths {
        &self.unlocked_context_paths
    }

    pub fn footprint_lock_modes(&self) -> &orbit_common::fs::lock_mode::FootprintLockModes {
        &self.footprint_lock_modes
    }

    pub fn unlocked_path_validation_commands(&self) -> &[String] {
        &self.unlocked_path_validation_commands
    }

    /// Workspace override for the exact activity's wall-clock budget, in seconds.
    pub fn activity_wall_clock_timeout_seconds(&self, activity_name: &str) -> Option<u64> {
        self.activity_timeouts.get(activity_name).copied()
    }

    pub fn generated_paths(&self) -> &std::collections::BTreeMap<String, String> {
        &self.generated_paths
    }

    pub(crate) fn light_delivery_paths(&self) -> &[String] {
        &self.light_delivery_paths
    }

    pub(crate) fn completion_hold(&self) -> &[orbit_types::workflow::CompletionHoldRule] {
        &self.completion_hold
    }

    pub(crate) fn diff_test_paths(&self) -> &orbit_common::fs::path_filter::PathFilter {
        &self.diff_test_paths
    }

    pub(crate) fn diff_non_code_paths(&self) -> &orbit_common::fs::path_filter::PathFilter {
        &self.diff_non_code_paths
    }

    pub(crate) fn diff_non_reviewable_paths(&self) -> &orbit_common::fs::path_filter::PathFilter {
        &self.diff_non_reviewable_paths
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_host_shutdown_hold_minutes(&mut self, minutes: u32) {
        self.host_shutdown_hold_minutes = minutes;
    }

    pub(crate) fn host_shutdown_hold_minutes(&self) -> u32 {
        self.host_shutdown_hold_minutes
    }

    pub fn worktree_reclaim(&self) -> &[String] {
        &self.worktree_reclaim
    }

    pub fn worktree_reclaim_below_free_mib(&self) -> Option<u64> {
        self.worktree_reclaim_below_free_mib
    }

    pub fn worktree_parked_reclaim_after_hours(&self) -> u64 {
        self.worktree_parked_reclaim_after_hours
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_worktree_parked_reclaim_after_hours(&mut self, hours: u64) {
        self.worktree_parked_reclaim_after_hours = hours;
    }

    /// The starvation guard's `(max wait minutes, stuck passes)`.
    pub fn auto_concurrency_head_guard(&self) -> (u32, u32) {
        self.auto_concurrency_head_guard
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_auto_concurrency_head_guard(&mut self, guard: (u32, u32)) {
        self.auto_concurrency_head_guard = guard;
    }

    pub(crate) fn operation(&self) -> &orbit_config::OperationPolicy {
        &self.operation
    }

    pub fn worker_containment(&self) -> &orbit_config::WorkerContainmentSettings {
        &self.worker_containment
    }

    pub fn machine_task_prefix(&self) -> &str {
        &self.machine_task_prefix
    }

    pub(crate) fn pr_config(&self) -> &PrConfig {
        &self.pr_config
    }

    pub fn pr_settings(&self) -> &orbit_config::PrSettings {
        &self.pr_settings
    }

    pub(crate) fn workflow_base_branch(&self) -> &str {
        &self.workflow_base_branch
    }

    pub fn resource_throttle(&self) -> &orbit_config::ResourceThrottleSettings {
        &self.resource_throttle
    }

    pub(crate) fn auto_concurrency(&self) -> &orbit_config::AutoConcurrencySettings {
        &self.auto_concurrency
    }

    pub(crate) fn workflow_required_validation_commands(&self) -> &[String] {
        &self.workflow_required_validation_commands
    }

    pub(crate) fn review_baseline_commands(&self) -> &[String] {
        &self.review_baseline_commands
    }

    pub fn validation_env(&self) -> &orbit_exec::ValidationEnvPolicy {
        &self.validation_env
    }

    pub(crate) fn workflow_distributed_completion(&self) -> &str {
        &self.workflow_distributed_completion
    }

    pub(crate) fn task_pilot_freshness(
        &self,
    ) -> &orbit_types::workflow::automation::members::PreparationFreshness {
        &self.task_pilot_freshness
    }

    pub fn crews(&self) -> &std::collections::BTreeMap<String, Crew> {
        &self.crews
    }

    /// Operator crews, which no dispatch, pool or redraw ever selects.
    pub fn human_crews(
        &self,
    ) -> &std::collections::BTreeMap<String, orbit_types::identity::HumanCrew> {
        &self.human_crews
    }

    pub fn complexity_crews(&self) -> &orbit_config::ComplexityCrewPools {
        &self.complexity_crews
    }

    pub fn final_recovery_crews(&self) -> &[String] {
        &self.final_recovery_crews
    }

    pub fn purpose_crews(&self) -> &orbit_config::PurposeCrewPools {
        &self.purpose_crews
    }

    pub fn type_complexity_crews(&self) -> &orbit_config::TypeComplexityCrewPools {
        &self.type_complexity_crews
    }

    /// The admitted `workflow.auto_effort.*` policy.
    pub fn auto_effort(&self) -> &orbit_config::AutoEffortPolicy {
        &self.auto_effort
    }

    pub(crate) fn provider_limit(&self) -> &orbit_config::ProviderLimitPolicy {
        &self.provider_limit
    }

    pub fn default_crew(&self) -> Option<&str> {
        self.default_crew.as_deref()
    }
}
