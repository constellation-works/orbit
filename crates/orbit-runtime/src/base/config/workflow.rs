//! Workflow, validation, and operation configuration.

use crate::RuntimeKernel;
use crate::base::Base;

impl Base {
    pub fn pr_config(&self) -> &orbit_engine::PrConfig {
        self.settings().pr_config()
    }

    /// Config-only `[workflow] base_branch` fallback (default `"main"`).
    /// Delivery defaults must use [`Self::workspace_base_branch`], which
    /// prefers the registered workspace base branch when a binding exists.
    pub fn workflow_base_branch(&self) -> &str {
        self.settings().workflow_base_branch()
    }

    /// Commands every delivered candidate must pass on its exact commit
    /// (`[workflow] required_validation_commands`): the owner's own delivery
    /// runs them, and an owner accepts a distributed claim's handoff only with
    /// a passing log for each. Empty means no required check on any path: no
    /// command runs and a handoff carries no validation logs.
    pub fn workflow_required_validation_commands(&self) -> &[String] {
        self.settings().workflow_required_validation_commands()
    }

    /// Commands before-PR review settlement may rerun on the host to confirm
    /// a reviewer's red-base claim (`[review] baseline_commands`), beside
    /// the required validation commands [ORB-14434]. A review admission
    /// captures them, and a failure of one is never a diagnostic [ORB-14684].
    pub fn review_baseline_commands(&self) -> &[String] {
        self.settings().review_baseline_commands()
    }

    /// `[workflow.validation_env]` as admitted [ORB-13987].
    pub fn validation_env_policy(&self) -> &orbit_exec::ValidationEnvPolicy {
        self.settings().validation_env()
    }

    /// The environment owner-side repository tooling runs in: the allowlisted
    /// agent environment with PATH and toolchain locators resolved from the
    /// owner user's login shell (cached per process) and
    /// `workflow.validation_env.path`, never from whatever launched this
    /// process [ORB-13987].
    /// Required validation commands and `local_shell` steps receive
    /// `PYTHONDONTWRITEBYTECODE=1` when it is unset or empty; a nonempty value
    /// in the allowlisted child environment is preserved.
    pub fn validation_environment(&self) -> orbit_exec::ValidationEnvironment {
        let base = self.execution_env_policy().agent_subprocess_env(&[]);
        let shell = orbit_exec::LoginShell::for_current_user(&base);
        orbit_exec::ValidationEnvironment::resolve(
            self.execution_env_policy().process_env(),
            base,
            self.validation_env_policy(),
            &shell,
        )
    }

    /// The environment `proc.spawn` runs a command with: the
    /// `[execution.env]` allowlist plus `extras`, with
    /// `workflow.validation_env.path` ahead of PATH, so a reviewer resolves
    /// the interpreter and tools required validation uses [ORB-15204]. Inside
    /// an agent session the inherited PATH already carries
    /// [`Self::agent_session_environment`]'s entries, so no login shell is
    /// probed per call. This command environment defaults
    /// `PYTHONDONTWRITEBYTECODE` to `1` when unset or empty and preserves a
    /// nonempty value from the allowlisted environment or `extras`.
    pub fn agent_environment(&self, extras: &[&str]) -> Vec<(String, String)> {
        self.validation_env_policy()
            .agent_environment(self.execution_env_policy().agent_subprocess_env(extras))
    }

    /// The environment an agent session starts with, in every lane
    /// (implementer, before-PR and before-landing reviewer): the provider CLI
    /// and the commands its shell runs. It is the `proc.spawn` environment
    /// (`workflow.validation_env.path` first) with every entry of
    /// [`Self::validation_environment`]'s PATH that it lacks appended, so a
    /// session finds each tool required validation finds without a
    /// hand-built PATH wrapper [ORB-15293]. Like its `proc.spawn` command
    /// environment, the session defaults `PYTHONDONTWRITEBYTECODE` to `1`
    /// when unset or empty and keeps a nonempty supplied value.
    pub fn agent_session_environment(&self, extras: &[&str]) -> Vec<(String, String)> {
        self.validation_environment()
            .extend_agent_environment(self.agent_environment(extras))
    }

    /// The `execution.env.pass` names this workspace's agents may receive.
    pub fn env_pass_names(&self) -> Vec<String> {
        self.execution_env_policy().pass_names().to_vec()
    }

    /// `[workflow] distributed_completion`: `review` or `done`.
    pub fn workflow_distributed_completion(&self) -> &str {
        self.settings().workflow_distributed_completion()
    }

    /// `[workflow.task_pilot_freshness]`, before any routine override.
    pub fn task_pilot_freshness(
        &self,
    ) -> &orbit_types::workflow::automation::members::PreparationFreshness {
        self.settings().task_pilot_freshness()
    }

    /// The branch this workspace integrates into: the registered workspace
    /// base branch when a registry binding exists, else `[workflow]
    /// base_branch`. Delivery automation defaults are seeded against it.
    pub fn workspace_base_branch(&self) -> &str {
        self.workspace_runtime_binding()
            .and_then(|binding| binding.base_branch.as_deref())
            .unwrap_or_else(|| self.workflow_base_branch())
    }

    /// `workflow.unlocked_context_paths` as admitted: the declared context
    /// a task's lock surface leaves out.
    pub fn unlocked_context_paths(&self) -> &crate::base::config::unlocked::UnlockedContextPaths {
        self.settings().unlocked_context_paths()
    }

    /// `workflow.lock_modes` as admitted: the paths where a footprint
    /// overlap is shared rather than blocking.
    pub fn footprint_lock_modes(&self) -> &orbit_common::fs::lock_mode::FootprintLockModes {
        self.settings().footprint_lock_modes()
    }

    /// `workflow.light_delivery_paths`: the paths a candidate may change
    /// and keep its `skip-review` or `skip-validation` tag [ORB-16855].
    pub fn workflow_light_delivery_paths(&self) -> &[String] {
        self.settings().light_delivery_paths()
    }

    /// `workflow.test_paths` as a compiled filter: the landed-diff paths
    /// counted as tests.
    pub fn diff_test_paths(&self) -> &orbit_common::fs::path_filter::PathFilter {
        self.settings().diff_test_paths()
    }

    /// `workflow.non_code_paths` as a compiled filter: the landed-diff paths
    /// that are not tests and count as other rather than code.
    pub fn diff_non_code_paths(&self) -> &orbit_common::fs::path_filter::PathFilter {
        self.settings().diff_non_code_paths()
    }

    /// `workflow.non_reviewable_paths` as a compiled filter: paths left out
    /// of the reviewable-lines denominator. Docs and config stay reviewable
    /// until a workspace lists them.
    pub fn diff_non_reviewable_paths(&self) -> &orbit_common::fs::path_filter::PathFilter {
        self.settings().diff_non_reviewable_paths()
    }

    /// `[workflow.tag_instructions]` as admitted.
    pub fn tag_instruction_settings(&self) -> &orbit_config::TagInstructionSettings {
        self.settings().tag_instructions()
    }

    /// `[workflow.pilot_notes]` as admitted.
    pub fn pilot_note_settings(&self) -> &orbit_config::PilotNoteSettings {
        self.settings().pilot_notes()
    }

    /// Additional host capability requirements keyed by normalized task tag.
    pub fn tag_label_requirements(&self) -> &orbit_types::task::TagLabelRequirements {
        self.settings().tag_label_requirements()
    }

    /// The mapped review-skip profiles by tag, for capture in a claim's
    /// validation gates.
    pub fn review_skip_profiles(
        &self,
    ) -> std::collections::BTreeMap<String, orbit_types::task::ReviewSkipProfile> {
        self.settings().review_skip_tags().as_map()
    }

    /// `workflow.regression_layers` as admitted: the ordered path layers
    /// codebase regression analytics classify a fix by.
    pub fn regression_layers(&self) -> &[orbit_config::RegressionLayerDefinition] {
        self.settings().regression_layers()
    }

    /// The resolved `[operation]` review preferences (layered over the
    /// built-in no-review defaults) with per-field provenance [ORB-11333].
    pub fn operation_policy(&self) -> &orbit_config::OperationPolicy {
        self.settings().operation()
    }

    /// `[consensus]` as admitted: the operator's overrides of the resident
    /// consensus lists and their load warnings.
    pub fn consensus_settings(&self) -> &orbit_config::ConsensusSettings {
        self.settings().consensus()
    }

    /// `workflow.task_types` as admitted: the ordered task types type pools
    /// route by and the implementer scorecard's by-type lens.
    pub fn task_types(&self) -> &[orbit_config::TaskTypeDefinition] {
        self.settings().task_types()
    }

    /// How long a warn notice stands before a `notice_standing` routine
    /// observes it, in seconds. `None` is `off` and observes nothing.
    /// Unset configuration is 3600 seconds (60 minutes).
    pub fn decision_channel_notice_after(&self) -> Option<u64> {
        self.settings().decision_channel_notice_after()
    }

    /// `[workflow.review_skip_tags]` as admitted.
    pub fn review_skip_settings(&self) -> &orbit_config::ReviewSkipSettings {
        self.settings().review_skip_tags()
    }

    /// The operator-added `execution.env.pass` names this runtime has no
    /// non-empty child-environment value for [ORB-14777], including clock
    /// credentials supplied as runtime defaults. Names only, never values.
    /// Agents this runtime starts, directly or through a detached worker,
    /// do not receive them.
    pub fn unset_env_pass_names(&self) -> Vec<String> {
        self.execution_env_policy().unset_pass_names()
    }

    /// `experiments.*` as admitted: whether experiments may start, how many
    /// may run at once, and the config keys an arm may override.
    pub fn experiment_settings(&self) -> &orbit_config::ExperimentSettings {
        self.settings().experiments()
    }

    /// The warning for [`Self::unset_env_pass_names`], for drain/ship starts
    /// and `orbit doctor`. `None` when every pass-listed variable is set.
    pub fn unset_env_pass_warning(&self) -> Option<String> {
        let unset = self.unset_env_pass_names();
        (!unset.is_empty()).then(|| unset_env_pass_message(&unset))
    }

    /// [`Self::agent_session_environment`] for an agent of a crew with
    /// `[crews.<name>] env` entries: the crew's names carry their sources'
    /// values (runtime defaults such as `clock.env` included) and win over
    /// `pass`, and a crew that sets one Claude credential has the other
    /// removed. Unset sources leave their names absent. A nonempty crew value
    /// for `PYTHONDONTWRITEBYTECODE` is preserved; otherwise Orbit supplies
    /// `1` for agent commands and the provider session.
    pub fn crew_agent_session_environment(
        &self,
        crew_env: &[orbit_types::identity::CrewEnvVar],
        extras: &[&str],
    ) -> Vec<(String, String)> {
        let base = self
            .execution_env_policy()
            .crew_agent_subprocess_env(crew_env, extras);
        self.validation_environment()
            .extend_agent_environment(self.validation_env_policy().agent_environment(base))
    }

    /// Effective host resource throttle policy for this runtime.
    pub fn resource_throttle_settings(&self) -> &orbit_config::ResourceThrottleSettings {
        self.settings().resource_throttle()
    }

    /// Whether this runtime accepts path lease operations at all; `false`
    /// outside lease machinery tests [ORB-22808].
    pub fn leases_enabled(&self) -> bool {
        self.lease_policy().enabled()
    }

    /// Why required validation may not find the user's toolchain on this
    /// host, for drain submission and `orbit doctor` [ORB-13987]. `None` when
    /// no required commands are configured or the environment resolved
    /// cleanly.
    pub fn validation_env_preflight_warning(&self) -> Option<String> {
        if self.workflow_required_validation_commands().is_empty() {
            return None;
        }
        self.validation_environment().preflight_warning()
    }

    /// The note a drain submission shows when this host declares no required
    /// validation commands, so "no check" reads as a configured choice rather
    /// than a silent gap. `None` when commands are configured.
    pub fn required_validation_note(&self) -> Option<String> {
        self.workflow_required_validation_commands()
            .is_empty()
            .then(|| {
                "no `workflow.required_validation_commands` configured; delivered candidates \
                 run no required validation here"
                    .to_string()
            })
    }

    /// `completion.hold`: the admitted rules that keep a
    /// completion-authorized run's task in `review`, in configured order.
    pub fn completion_hold_rules(&self) -> &[orbit_types::workflow::CompletionHoldRule] {
        self.settings().completion_hold()
    }

    /// Hours a final-recovery wait may stand before requesting a decision.
    pub fn final_recovery_wait_hours(&self) -> u32 {
        self.settings().final_recovery_wait_hours()
    }

    /// Legacy issue-directory mapping for workspace-local corpus audits.
    pub fn legacy_pilot_corpus_mapping(&self) -> &std::collections::BTreeMap<String, String> {
        self.settings().legacy_pilot_corpus_mapping()
    }

    /// The names a runtime default such as `clock.env` may supply: the
    /// `execution.env.pass` names and every crew's `env` sources.
    pub fn child_env_default_names(&self) -> Vec<String> {
        self.execution_env_policy().default_names()
    }
}

impl RuntimeKernel {
    pub fn resource_throttle_settings(&self) -> &orbit_config::ResourceThrottleSettings {
        self.base().resource_throttle_settings()
    }

    pub fn pr_config(&self) -> &orbit_engine::PrConfig {
        self.base().pr_config()
    }

    pub fn workflow_base_branch(&self) -> &str {
        self.base().workflow_base_branch()
    }

    pub fn workflow_required_validation_commands(&self) -> &[String] {
        self.base().workflow_required_validation_commands()
    }

    pub fn review_baseline_commands(&self) -> &[String] {
        self.base().review_baseline_commands()
    }

    pub fn required_validation_note(&self) -> Option<String> {
        self.base().required_validation_note()
    }

    pub fn validation_env_policy(&self) -> &orbit_exec::ValidationEnvPolicy {
        self.base().validation_env_policy()
    }

    pub fn validation_environment(&self) -> orbit_exec::ValidationEnvironment {
        self.base().validation_environment()
    }

    pub fn agent_environment(&self, extras: &[&str]) -> Vec<(String, String)> {
        self.base().agent_environment(extras)
    }

    pub fn agent_session_environment(&self, extras: &[&str]) -> Vec<(String, String)> {
        self.base().agent_session_environment(extras)
    }

    pub fn crew_agent_session_environment(
        &self,
        crew_env: &[orbit_types::identity::CrewEnvVar],
        extras: &[&str],
    ) -> Vec<(String, String)> {
        self.base().crew_agent_session_environment(crew_env, extras)
    }

    pub fn validation_env_preflight_warning(&self) -> Option<String> {
        self.base().validation_env_preflight_warning()
    }

    pub fn unset_env_pass_names(&self) -> Vec<String> {
        self.base().unset_env_pass_names()
    }

    pub fn env_pass_names(&self) -> Vec<String> {
        self.base().env_pass_names()
    }

    pub fn child_env_default_names(&self) -> Vec<String> {
        self.base().child_env_default_names()
    }

    pub fn unset_env_pass_warning(&self) -> Option<String> {
        self.base().unset_env_pass_warning()
    }

    pub fn final_recovery_wait_hours(&self) -> u32 {
        self.base().final_recovery_wait_hours()
    }

    pub fn workflow_distributed_completion(&self) -> &str {
        self.base().workflow_distributed_completion()
    }

    pub fn task_pilot_freshness(
        &self,
    ) -> &orbit_types::workflow::automation::members::PreparationFreshness {
        self.base().task_pilot_freshness()
    }

    pub fn workspace_base_branch(&self) -> &str {
        self.base().workspace_base_branch()
    }

    pub fn unlocked_context_paths(&self) -> &crate::base::config::unlocked::UnlockedContextPaths {
        self.base().unlocked_context_paths()
    }

    pub fn leases_enabled(&self) -> bool {
        self.base().leases_enabled()
    }

    pub fn footprint_lock_modes(&self) -> &orbit_common::fs::lock_mode::FootprintLockModes {
        self.base().footprint_lock_modes()
    }

    pub fn workflow_light_delivery_paths(&self) -> &[String] {
        self.base().workflow_light_delivery_paths()
    }

    pub fn completion_hold_rules(&self) -> &[orbit_types::workflow::CompletionHoldRule] {
        self.base().completion_hold_rules()
    }

    pub fn diff_test_paths(&self) -> &orbit_common::fs::path_filter::PathFilter {
        self.base().diff_test_paths()
    }

    pub fn diff_non_code_paths(&self) -> &orbit_common::fs::path_filter::PathFilter {
        self.base().diff_non_code_paths()
    }

    pub fn diff_non_reviewable_paths(&self) -> &orbit_common::fs::path_filter::PathFilter {
        self.base().diff_non_reviewable_paths()
    }

    pub fn tag_instruction_settings(&self) -> &orbit_config::TagInstructionSettings {
        self.base().tag_instruction_settings()
    }

    pub fn legacy_pilot_corpus_mapping(&self) -> &std::collections::BTreeMap<String, String> {
        self.base().legacy_pilot_corpus_mapping()
    }

    pub fn pilot_note_settings(&self) -> &orbit_config::PilotNoteSettings {
        self.base().pilot_note_settings()
    }

    pub fn tag_label_requirements(&self) -> &orbit_types::task::TagLabelRequirements {
        self.base().tag_label_requirements()
    }

    pub fn review_skip_settings(&self) -> &orbit_config::ReviewSkipSettings {
        self.base().review_skip_settings()
    }

    pub fn consensus_settings(&self) -> &orbit_config::ConsensusSettings {
        self.base().consensus_settings()
    }

    pub fn review_skip_profiles(
        &self,
    ) -> std::collections::BTreeMap<String, orbit_types::task::ReviewSkipProfile> {
        self.base().review_skip_profiles()
    }

    pub fn task_types(&self) -> &[orbit_config::TaskTypeDefinition] {
        self.base().task_types()
    }

    pub fn regression_layers(&self) -> &[orbit_config::RegressionLayerDefinition] {
        self.base().regression_layers()
    }

    pub fn operation_policy(&self) -> &orbit_config::OperationPolicy {
        self.base().operation_policy()
    }

    pub fn decision_channel_enabled(&self) -> bool {
        self.base().decision_channel_enabled()
    }

    pub fn decision_channel_notice_after(&self) -> Option<u64> {
        self.base().decision_channel_notice_after()
    }

    pub fn experiment_settings(&self) -> &orbit_config::ExperimentSettings {
        self.base().experiment_settings()
    }
}

impl Base {
    /// The lease policy this runtime opened with: whether path leases are
    /// accepted and the per-class guards a request is held to.
    pub(crate) fn lease_policy(&self) -> &crate::base::config::lease_policy::LeasePolicy {
        self.settings().lease_policy()
    }

    /// Whether `[decision_channel] enabled` raises decision requests for
    /// work held on a human decision (default `false`).
    pub fn decision_channel_enabled(&self) -> bool {
        self.settings().decision_channel_enabled()
    }
}

/// The shared wording for pass-listed variables missing from the launching
/// environment [ORB-14777].
fn unset_env_pass_message(unset: &[String]) -> String {
    format!(
        "`execution.env.pass` names {} unset or empty in this environment, so agents will not \
         receive {}; a provider that needs one falls back to another login. Drains inherit the \
         launching shell's environment: start them from a login shell",
        unset.join(", "),
        if unset.len() == 1 { "it" } else { "them" },
    )
}
