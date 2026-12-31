//! Existing audit cases at exported helper and composed-runtime boundaries.

mod artifact_health;
mod authorization;
mod auto_task_crud;
mod auto_task_scheduler;
pub(super) mod callback;
#[cfg(unix)]
mod cancel_identity;
mod clock_settings;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod codex_side_roots;
mod command_tools;
mod config_path;
mod contention;
mod definition_fixture;
mod dependabot;
mod desktop_authorization;
mod desktop_support;
mod desktop_write;
mod disk_probe;
mod engine_support;
mod final_recovery;
mod handoff;
mod init;
mod isolation;
mod lock_commands;
mod lock_overlap;
mod managed_assets;
mod pilot_approval;
mod pilot_persist;
mod plugin_build;
pub(super) mod plugin_conformance;
mod plugin_fixture;
mod plugin_host;
mod plugin_install;
mod plugin_remove;
mod plugin_secrets;
mod plugin_workspace;
mod recovery_git;
mod resource_fixture;
mod resource_pressure;
mod resource_probe;
mod review_admit;
mod review_correction;
mod review_judgement;
mod review_settle;
mod review_support;
mod run_conflict;
mod run_failure;
mod run_support;
#[cfg(target_os = "macos")]
mod sandbox_git_metadata;
mod sandbox_policy;
mod sandbox_resolve;
mod secret_store;
mod store_support;
mod task_add;
mod task_support;
mod task_tools;
mod tool_support;
mod workflow_tools;
mod workspace_claim;

use orbit_core::app::auto_task::AutoTaskAddParams;
use orbit_types::task::{TaskPriority, TaskType};
use orbit_types::workflow::{AutoTaskSchedule, AutoTaskTemplate, DedupePolicy};

pub(super) use task_support::enter_isolated_child as isolate;

/// Add-params for a definition on an N-minute interval schedule.
pub(crate) fn interval_params(name: &str, every_minutes: u64) -> AutoTaskAddParams {
    AutoTaskAddParams {
        name: name.to_string(),
        description: format!("Auto-task {name}"),
        schedule: AutoTaskSchedule::every_minutes(every_minutes),
        template: template(&format!("Chore for {name}")),
        dedupe: DedupePolicy::SkipIfOpen,
    }
}

/// A minimal, valid template for tests.
pub(super) fn template(title: &str) -> AutoTaskTemplate {
    AutoTaskTemplate {
        title: title.to_string(),
        description: "Recurring chore body.".to_string(),
        acceptance_criteria: vec!["Chore is observable.".to_string()],
        task_type: TaskType::Chore,
        tags: vec![],
        required_tools: Vec::new(),
        context_files: Vec::new(),
        priority: TaskPriority::Medium,
        complexity: None,
        crew: None,
        status: orbit_types::task::TaskStatus::Backlog,
    }
}
