//! Admit the file-backed configuration and process identity before opening state.

use orbit_common::OrbitError;
use orbit_config::ResolvedConfig;
use orbit_engine::PrConfig;
use orbit_policy::PolicyEngine;
use orbit_types::policy::DEFAULT_POLICY_NAME;
use orbit_types::workspace::WorkspacePaths;
use std::path::PathBuf;
use std::sync::Arc;

use super::{Base, RuntimeConfigLoader};
use crate::base::actor::ActorIdentity;
use crate::base::binding::WorkspaceRuntimeBinding;
use crate::base::config::unlocked::UnlockedContextPaths;
use crate::base::config::{
    CrewRuntimeSettings, DeliveryRuntimeSettings, HostRuntimeSettings, OrbitRuntimeSettings,
    PathPolicySettings, WorkflowRuntimeSettings,
};
use crate::base::policy::OrbitPolicyContext;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrbitRuntimeRoots {
    pub global_root: PathBuf,
    pub shared_root: PathBuf,
    pub local_root: PathBuf,
}

impl Base {
    pub fn open(
        paths: WorkspacePaths,
        env: &orbit_common::Env,
        binding: Option<WorkspaceRuntimeBinding>,
        runtime_config: &ResolvedConfig,
        config_loader: RuntimeConfigLoader,
        worker_invocation: Option<orbit_types::tool::WorkerInvocation>,
        temp_dir: Option<tempfile::TempDir>,
    ) -> Result<Self, OrbitError> {
        let cfg = &runtime_config.snapshot;
        let app = if cfg.github_auth == "app"
            || (cfg.machine_github_app_private_key.is_some()
                && cfg.machine_github_app_client_id.is_some()
                && cfg.machine_github_app_installation_id.is_some())
        {
            let missing =
                || OrbitError::InvalidInput("incomplete machine.github.app configuration".into());
            let key = cfg
                .machine_github_app_private_key
                .as_deref()
                .ok_or_else(missing)?;
            let private_key = match key.strip_prefix("~/") {
                Some(rest) => orbit_common::fs::path::home_dir(env)?.join(rest),
                None => PathBuf::from(key),
            };
            Some(orbit_common::env::GithubApp {
                client_id: cfg
                    .machine_github_app_client_id
                    .clone()
                    .ok_or_else(missing)?,
                installation_id: cfg.machine_github_app_installation_id.ok_or_else(missing)?,
                private_key,
                global_dir: paths.global_dir.clone(),
            })
        } else {
            None
        };
        let bound = env.clone().with_github(app, cfg.github_source);
        let env = &if cfg.github_auth == "app" {
            bound
        } else {
            bound.use_personal_github()
        };
        let persistence = &runtime_config.persistence;
        // The host's GitHub quota guard reserves come from the machine config; the
        // guard itself is on only in the `orbit` binary.
        orbit_tools::github_quota::configure_host_policy(
            orbit_tools::github_quota::GithubQuotaPolicy {
                agent_reserve_percent: runtime_config
                    .snapshot
                    .machine_github_quota_agent_reserve_percent,
                background_reserve_percent: runtime_config
                    .snapshot
                    .machine_github_quota_background_reserve_percent,
                delivery_reserve_percent: runtime_config
                    .snapshot
                    .machine_github_quota_delivery_reserve_percent,
                refresh_interval: std::time::Duration::from_secs(u64::from(
                    runtime_config
                        .snapshot
                        .machine_github_quota_refresh_interval_seconds,
                )),
            },
        );

        // Every footprint-overlap check this handle makes (reservations, claims,
        // owner admission) applies the owner's `workflow.lock_modes`.
        let footprint_lock_modes = runtime_config.snapshot.footprint_lock_modes()?;
        let global_policy_store =
            orbit_store::FileStore::global_policy_def_store(persistence.policy_dir.clone());
        let workspace_policy_store =
            orbit_store::FileStore::workspace_policy_def_store(paths.policies_dir.clone());
        let policy_def_store = orbit_store::FileStore::layered_policy_def_store(
            workspace_policy_store,
            global_policy_store,
        );
        let active_policy = policy_def_store
            .read()
            .policy_def()
            .get(DEFAULT_POLICY_NAME)?
            .ok_or_else(|| {
                OrbitError::Execution(format!(
                    "default policy `{DEFAULT_POLICY_NAME}` was not found after seeding"
                ))
            })?;

        let execution_env_policy = runtime_config.execution_env.clone();
        let codex_execution_policy = runtime_config.codex_execution.clone();
        let persistence = runtime_config.persistence.clone();
        let actor = ActorIdentity::from_env(env);
        // Config owns PR settings as plain data; Core is the composition layer
        // that translates them into the execution engine's shape.
        let pr_config = PrConfig {
            task_url_template: runtime_config.pr.task_url_template.clone(),
            close_superseded: orbit_types::workflow::PR_CLOSE_ON_TERMINAL,
            delivery_authors: runtime_config.pr.delivery_authors.clone(),
            ci_infrastructure_signatures: runtime_config.pr.ci_infrastructure_signatures.clone(),
            ci_infrastructure_retry: runtime_config.pr.ci_infrastructure_retry,
            ci_handoff_steps: runtime_config.pr.ci_handoff_steps.clone(),
            conventions: runtime_config.pr.conventions.clone(),
        };
        let workflow_base_branch = runtime_config.workflow_base_branch.clone();
        let workflow_required_validation_commands = runtime_config
            .snapshot
            .workflow_required_validation_commands
            .clone();
        let workflow_distributed_completion = runtime_config
            .snapshot
            .workflow_distributed_completion
            .clone();
        // Config admits the PATH entries and output variables; validation always
        // probes the login shell, prepends PATH entries, and disables incremental
        // compilation for host-bound output [ORB-22808].
        let validation_env = orbit_exec::ValidationEnvPolicy {
            path: runtime_config.snapshot.workflow_validation_env_path.clone(),
            build_output_env: runtime_config
                .snapshot
                .workflow_validation_env_build_output_env
                .clone(),
        };
        let crews = runtime_config.crews.clone();
        let default_crew = runtime_config.default_crew.clone();
        let operation = runtime_config.operation.clone();

        let policy = OrbitPolicyContext::new(
            PolicyEngine::from_def(&active_policy)?,
            execution_env_policy,
            codex_execution_policy,
        );
        let settings = OrbitRuntimeSettings::new(
            HostRuntimeSettings {
                persistence,
                actor,
                machine_task_prefix: runtime_config
                    .snapshot
                    .machine()
                    .task_prefix
                    .unwrap_or_else(|| "ORB".to_string()),
                machine_labels: runtime_config.snapshot.machine_labels.clone(),
                resource_throttle: runtime_config.resource_throttle.clone(),
                auto_concurrency: runtime_config.auto_concurrency.clone(),
                worker_containment: runtime_config.snapshot.worker_containment(),
                script_ceilings: runtime_config.snapshot.script_ceilings(),
                worktree_reclaim: runtime_config.snapshot.worktree_reclaim.clone(),
                worktree_reclaim_below_free_mib: runtime_config
                    .snapshot
                    .worktree_reclaim_below_free_mib,
            },
            CrewRuntimeSettings {
                crews,
                human_crews: runtime_config.human_crews.clone(),
                default_crew,
                complexity_crews: runtime_config.complexity_crews.clone(),
                final_recovery_crews: runtime_config.snapshot.final_recovery_crews().to_vec(),
                purpose_crews: runtime_config.snapshot.purpose_crews(),
                type_complexity_crews: runtime_config.snapshot.type_complexity_crews(),
                auto_effort: runtime_config.snapshot.auto_effort(),
                provider_limit: runtime_config.snapshot.provider_limit_policy(),
            },
            WorkflowRuntimeSettings {
                workflow_base_branch,
                ci_sweep_resolution_runs: runtime_config.snapshot.workflow_ci_sweep_resolution_runs,
                workflow_required_validation_commands,
                review_baseline_commands: runtime_config.snapshot.review_baseline_commands.clone(),
                validation_env,
                workflow_distributed_completion,
                final_recovery_wait_hours: runtime_config
                    .snapshot
                    .workflow_final_recovery_wait_hours,
                task_pilot_freshness: runtime_config.snapshot.task_pilot_freshness(),
                operation,
                mid_run_steering: runtime_config.snapshot.mid_run_steering(),
                tag_instructions: runtime_config.tag_instructions.clone(),
                legacy_pilot_corpus_mapping: runtime_config.legacy_pilot_corpus_mapping.clone(),
                pilot_notes: runtime_config.pilot_notes.clone(),
                review_skip_tags: runtime_config.review_skip_tags.clone(),
                approval_hold_tags: runtime_config.snapshot.workflow_approval_hold_tags.clone(),
                tag_label_requirements: runtime_config
                    .snapshot
                    .workflow_tag_requires_labels
                    .clone(),
                activity_timeouts: runtime_config.snapshot.workflow_activity_timeouts.clone(),
                task_types: runtime_config.snapshot.task_types().to_vec(),
                regression_layers: runtime_config.snapshot.regression_layers().to_vec(),
            },
            DeliveryRuntimeSettings {
                pr_config,
                pr_settings: runtime_config.pr.clone(),
                light_delivery_paths: runtime_config
                    .snapshot
                    .workflow_light_delivery_paths
                    .clone(),
                completion_hold: runtime_config.snapshot.completion_hold.clone(),
                decision_channel_enabled: runtime_config.snapshot.decision_channel_enabled,
                decision_channel_notice_after: runtime_config
                    .snapshot
                    .decision_channel_notice_after,
                resident_shortfall_deferral_warn_cycles: runtime_config
                    .snapshot
                    .resident_shortfall_deferral_warn_cycles,
                experiments: runtime_config.snapshot.experiments(),
            },
            PathPolicySettings {
                unlocked_context_paths: UnlockedContextPaths::new(
                    &runtime_config.snapshot.workflow_unlocked_context_paths,
                )?,
                footprint_lock_modes,
                unlocked_path_validation_commands: runtime_config
                    .snapshot
                    .workflow_unlocked_path_validation_commands
                    .clone(),
                post_sync_check_commands: runtime_config
                    .snapshot
                    .workflow_post_sync_check_commands
                    .clone(),
                generated_paths: runtime_config.snapshot.workflow_generated_paths.clone(),
                diff_test_paths: orbit_common::fs::path_filter::PathFilter::new(
                    "workflow.test_paths",
                    &runtime_config.snapshot.workflow_test_paths,
                )?,
                diff_non_code_paths: orbit_common::fs::path_filter::PathFilter::new(
                    "workflow.non_code_paths",
                    &runtime_config.snapshot.workflow_non_code_paths,
                )?,
                diff_non_reviewable_paths: orbit_common::fs::path_filter::PathFilter::new(
                    "workflow.non_reviewable_paths",
                    &runtime_config.snapshot.workflow_non_reviewable_paths,
                )?,
            },
        );
        let role = super::role::Role::resolve(binding.as_ref(), worker_invocation.map(Arc::new));
        let store_host = super::StoreHost::of(env, &paths.global_dir);
        Ok(Self {
            paths,
            policy,
            settings,
            env: env.clone(),
            environment: Arc::new(super::BaseEnvironment::resolve(env)),
            store_host,
            plugins: Arc::new(runtime_config.plugins.clone()),
            plugin_enablement: Arc::new(runtime_config.plugin_enablement.clone()),
            config_loader,
            event_log: Default::default(),
            host_os: orbit_types::task::HostOs::current(),
            registered_host_oses: Vec::new(),
            workspace_binding: binding.map(Arc::new),
            role,
            workspace_explicitly_selected: false,
            opened_registered_workspace: None,
            unregistered_write_owner: None,
            native_record_session: None,
            workspace_forward_warning: None,
            pending_migration_warning: None,
            composition_snapshot: None,
            ci_failure_time: None,
            caller_working_directory: None,
            #[cfg(any(test, feature = "test-support"))]
            fixture_confinement: None,
            delivery_repository: Arc::default(),
            _temp_dir: temp_dir.map(Arc::new),
        })
    }

    pub(crate) fn is_in_memory(&self) -> bool {
        self._temp_dir.is_some()
    }
}
