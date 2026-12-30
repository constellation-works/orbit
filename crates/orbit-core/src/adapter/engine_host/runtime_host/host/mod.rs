//! The `RuntimeHost` capability traits implemented for [`EngineHost`], one
//! file per trait.

mod dispatch;
mod environment;
mod lifecycle;
mod private_vcs;
mod recovery;
mod review;

use orbit_engine::RunSettings;
use std::sync::Arc;

use crate::app::run::delivery_pr_config;
use crate::app::run::ensure_run_not_terminal;
use crate::app::task::EngineHostPort;
use crate::runtime::Base;
use crate::runtime::Run;
use crate::runtime::context::ActorKind::Agent;

/// Adapter that implements `orbit-engine`'s host traits over a borrowed
/// [`Run`], holding the run settings resolved when it was built.
#[derive(Clone)]
pub struct EngineHost<'a> {
    runtime: &'a Run,
    run_settings: Arc<RunSettings>,
    /// The executing run this host serves, when bound to a run or inside a
    /// detached pipeline worker. Mutating task and remote VCS operations
    /// refuse once that run turns terminal.
    bound_run_id: Option<String>,
}

impl<'a> EngineHost<'a> {
    /// Wrap `runtime` in the engine-host adapter, resolving its run settings
    /// once.
    ///
    /// Every field is fixed for the adapter's life: each is either a constant
    /// of this build or a value `runtime` already holds (configuration,
    /// paths, the workspace binding and the actor), and `runtime` is borrowed
    /// for as long as the adapter lives.
    pub fn new(runtime: &'a Run) -> Self {
        let settings = runtime.base().settings();
        let run_settings = RunSettings {
            execution: runtime.base().environment().execution().clone(),
            completion_hold_rules: runtime.base().completion_hold_rules().to_vec(),
            workspace_base_branch: runtime.base().workspace_base_branch().to_string(),
            unlocked_path_validation: orbit_engine::UnlockedPathValidation {
                paths: settings.unlocked_context_paths().patterns().to_vec(),
                commands: settings.unlocked_path_validation_commands().to_vec(),
            },
            post_sync_check_commands: settings.post_sync_check_commands().to_vec(),
            generated_paths: settings
                .generated_paths()
                .iter()
                .map(|(path, command)| orbit_engine::GeneratedPath {
                    path: path.clone(),
                    command: command.clone(),
                })
                .collect(),
            host_os: orbit_types::workflow::EvidenceHostOs::current(),
            agent_stall_window: Some(std::time::Duration::from_secs(
                orbit_engine::AGENT_STALL_MINUTES * 60,
            )),
            activity_wall_clock_timeouts: settings.activity_wall_clock_timeouts().clone(),
            requires_claude_worker_credential: cfg!(target_os = "macos"),
            dropped_credentials: runtime
                .base()
                .execution_env_policy()
                .dropped_credentials()
                .cloned(),
            validation_build_output_env: runtime
                .base()
                .validation_env_policy()
                .build_output_env
                .clone(),
            orbit_registry_root: Some(
                runtime
                    .base()
                    .paths()
                    .global_dir
                    .to_string_lossy()
                    .into_owned(),
            ),
            orbit_workspace_selector: runtime
                .base()
                .workspace_runtime_binding()
                .map(|binding| binding.logical_workspace_id.trim())
                .filter(|selector| !selector.is_empty())
                .map(ToOwned::to_owned),
            repo_root: Some(
                runtime
                    .base()
                    .paths()
                    .repo_root
                    .to_string_lossy()
                    .into_owned(),
            ),
            worktree_reclaim_patterns: settings.worktree_reclaim().to_vec(),
            worktree_parked_reclaim_after_hours: Some(
                settings.worktree_parked_reclaim_after_hours(),
            ),
            data_root: runtime.base().data_root_path().to_path_buf(),
            actor_model_identity: actor_model_identity(runtime.base()),
            pr_config: delivery_pr_config(runtime),
        };
        Self {
            runtime,
            run_settings: Arc::new(run_settings),
            bound_run_id: None,
        }
    }

    /// Bind this adapter to `run_id`, so mutating host calls refuse once that
    /// run turns terminal.
    pub fn with_run_id(mut self, run_id: impl Into<String>) -> Self {
        self.bound_run_id = Some(run_id.into());
        self
    }

    pub(super) fn bound_run_id(&self) -> Option<&str> {
        self.bound_run_id.as_deref()
    }

    pub(super) fn ensure_bound_run_not_terminal(&self) -> Result<(), orbit_common::OrbitError> {
        let Some(run_id) = self.bound_run_id.as_deref() else {
            return Ok(());
        };
        ensure_run_not_terminal(self.runtime.stored().stores().jobs(), run_id)
    }
}

impl EngineHostPort for Run {
    type Host<'a> = EngineHost<'a>;

    fn engine_host(&self) -> EngineHost<'_> {
        EngineHost::new(self)
    }

    fn engine_host_for_run(&self, run_id: &str) -> EngineHost<'_> {
        EngineHost::new(self).with_run_id(run_id)
    }
}

/// The model label an agent actor writes under, or `None` for any other actor.
pub(super) fn actor_model_identity(runtime: &Base) -> Option<String> {
    matches!(runtime.actor().kind, Agent)
        .then(|| runtime.actor_label().trim())
        .filter(|label| !label.is_empty())
        .map(ToOwned::to_owned)
}
