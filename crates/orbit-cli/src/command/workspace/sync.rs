use clap::Args;
use orbit_cmd::registry_runtime::RegisteredRuntimeFactory;
use orbit_common::OrbitError;
use orbit_common::process::shell::quote_posix_arg_if_needed;
use orbit_core::app::workspace::{
    self, ManagedArtifactOutcome, ManagedArtifactScope, WorkspaceManagedArtifactSyncReport,
    WorkspaceSyncMode,
};
use orbit_registry::workspace_registry;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use super::sync_all;
use crate::command::{CommandOut, Payload};
use crate::entry::resolved::Resolved;

#[derive(Args)]
pub struct WorkspaceSyncArgs {
    /// Inspect and report pending convergence without writing anything
    #[arg(long)]
    pub check: bool,

    /// Converge every workspace registered on this host, skipping any a live run holds
    #[arg(long)]
    pub all: bool,
}

impl WorkspaceSyncArgs {
    pub fn execute_without_runtime(
        self,
        env: &orbit_common::Env,
        root_override: Option<&Path>,
        workspace_selector: Option<&str>,
        resolved: &Resolved,
    ) -> CommandOut {
        let mode = if self.check {
            WorkspaceSyncMode::Check
        } else {
            WorkspaceSyncMode::Apply
        };
        if self.all {
            if workspace_selector.is_some() {
                return Err(OrbitError::InvalidInput(
                    "`--all` syncs every registered workspace and cannot be combined with `--workspace`; drop one of them".to_string(),
                ));
            }
            return sync_all::execute_sync_all(mode, resolved);
        }
        let report = if let Some(selector) = workspace_selector {
            let global_root = resolved.generation_root()?;
            let selected =
                RegisteredRuntimeFactory::resolve_workspace_selector(env, global_root, selector)?;
            workspace::sync_registered_workspace_checkout(
                global_root,
                &selected.workspace,
                &selected.checkout,
                mode,
            )?
        } else {
            let cwd = std::env::current_dir().map_err(|error| OrbitError::Io(error.to_string()))?;
            let roots =
                RegisteredRuntimeFactory::try_resolve_initialized_roots(env, &cwd, root_override)?
                    .ok_or_else(workspace_init_required)?;
            let bootstrap_roots = RegisteredRuntimeFactory::resolve_bootstrap_roots_for_cwd(
                env,
                &cwd,
                root_override,
            )?;
            let global_root = bootstrap_roots.global_root;
            let registry = workspace_registry::load_registry_from(
                &workspace_registry::registry_path_for(&global_root),
            )?;
            let checkout = registry
                .checkouts
                .iter()
                .filter(|checkout| {
                    checkout.orbit_dir == roots.shared_root && cwd.starts_with(&checkout.repo_root)
                })
                .max_by_key(|checkout| checkout.repo_root.components().count())
                .ok_or_else(workspace_init_required)?;
            let workspace =
                workspace_registry::find_workspace_by_id(&registry, &checkout.workspace_id)
                    .ok_or_else(workspace_init_required)?;
            workspace::sync_registered_workspace_checkout(&global_root, workspace, checkout, mode)?
        };
        let exit_code = if self.check && report.has_pending_changes() {
            3
        } else {
            0
        };
        let doc = serde_json::to_value(&report)
            .map_err(|error| OrbitError::Execution(format!("serialize workspace sync: {error}")))?;
        Ok(
            Payload::detail(doc, format_report(&report, workspace_selector))
                .with_exit_code(exit_code)
                .into(),
        )
    }
}

fn workspace_init_required() -> OrbitError {
    OrbitError::WorkspaceError(
        "current directory is not an initialized and registered Orbit workspace; run `orbit workspace init` first".to_string(),
    )
}

/// The command that reruns this sync on the same checkout. A selected sync keeps
/// `--workspace`, since a bare rerun would act on the current directory instead.
fn rerun_command(workspace_selector: Option<&str>) -> String {
    match workspace_selector {
        Some(selector) => format!(
            "orbit --workspace {} workspace sync",
            quote_posix_arg_if_needed(selector)
        ),
        None => "orbit workspace sync".to_string(),
    }
}

fn format_report(
    report: &WorkspaceManagedArtifactSyncReport,
    workspace_selector: Option<&str>,
) -> String {
    let rerun = rerun_command(workspace_selector);
    let mut counts: BTreeMap<(&str, &str, &str), usize> = BTreeMap::new();
    for action in &report.actions {
        *counts
            .entry((
                scope_name(action.scope),
                action.kind.as_str(),
                action.outcome.as_str(),
            ))
            .or_default() += 1;
    }
    let mut output = if report.check {
        "workspace managed-artifact sync check\n".to_string()
    } else {
        "workspace managed-artifact sync\n".to_string()
    };
    for ((scope, kind, outcome), count) in counts {
        let _ = writeln!(output, "  {scope} {kind}: {outcome}={count}");
    }
    for action in report.actions.iter().filter(|action| {
        matches!(
            action.outcome,
            ManagedArtifactOutcome::Preserved | ManagedArtifactOutcome::BindingDrift
        )
    }) {
        let _ = writeln!(
            output,
            "  {} {} {}: {}{}",
            scope_name(action.scope),
            action.kind,
            action.outcome.as_str(),
            action.path.display(),
            action
                .detail
                .as_deref()
                .map(|detail| format!(" — {detail}"))
                .unwrap_or_default()
        );
    }
    for warning in &report.warnings {
        let _ = writeln!(output, "  warning: {warning}");
    }
    if report.check && report.has_pending_changes() {
        let _ = writeln!(
            output,
            "pending managed-artifact changes; run `{rerun}` to apply them"
        );
    } else if !report.warnings.is_empty() {
        let _ = writeln!(
            output,
            "managed artifacts not fully converged; resolve the warnings above, then rerun `{rerun}`"
        );
    } else if report.has_pending_changes() {
        output.push_str("managed artifacts converged\n");
    } else {
        output.push_str("already converged\n");
    }
    output
}

fn scope_name(scope: ManagedArtifactScope) -> &'static str {
    match scope {
        ManagedArtifactScope::HostGlobal => "host-global",
        ManagedArtifactScope::WorkspaceLocal => "workspace-local",
    }
}
