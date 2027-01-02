//! Explicit convergence of managed definitions for registered workspaces.

use orbit_common::OrbitError;
use orbit_common::fs::io::with_exclusive_file_lock;
use orbit_common::protocol::yaml::parse_auto_task_yaml;
use orbit_registry::{MachineIdentityState, inspect_machine_identity, workspace_registry};
use orbit_runtime::is_initialized_orbit_root;
use orbit_types::workspace::{Workspace, WorkspaceCheckout};
use serde::Serialize;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::{gitignore, live_run};
use crate::app::auto_task::migrate_settings_only_forks;
use crate::app::auto_task::release_demoted_auto_tasks;
use crate::app::auto_task::retire_replaced_auto_tasks;
use crate::app::auto_task::{
    DEFAULT_AUTO_TASK_FILES, ENABLED_BY_DEFAULT_AUTO_TASKS, auto_tasks_dir, cursor_state_path,
    render_default_auto_task,
};
use crate::app::routine::RoutineSeedIdentity;
use crate::app::routine::reconcile_default_routines_for_policy;
use crate::app::routine::routines_lock_target;
use crate::app::routine::seeded_defaults;
use crate::app::run::DEFAULT_JOB_FILES;
use crate::app::skill::{DEFAULT_SKILL_FILES, inject_skill_template_tokens};
use crate::migrate::tool_name::heal_workspace_sync_auto_task_catalog;
use crate::runtime::assets::DEFAULT_ACTIVITY_FILES;
use crate::unit::managed_asset::{
    ManagedAssetAction, ManagedAssetCatalog, ManagedAssetLayout, ManagedAssetOutcome,
    ManagedAssetReconcileMode, ManagedAssetReconciliation, reconcile_managed_assets_in_mode,
    reconcile_managed_assets_left_out,
};
use crate::unit::seeding_policy::workspace_seeding_policies;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagedArtifactScope {
    HostGlobal,
    WorkspaceLocal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagedArtifactOutcome {
    Created,
    Refreshed,
    Retired,
    Migrated,
    Preserved,
    BindingDrift,
    Unchanged,
}

impl ManagedArtifactOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Refreshed => "refreshed",
            Self::Retired => "retired",
            Self::Migrated => "migrated",
            Self::Preserved => "preserved",
            Self::BindingDrift => "binding_drift",
            Self::Unchanged => "unchanged",
        }
    }

    pub fn requires_write(self) -> bool {
        matches!(
            self,
            Self::Created | Self::Refreshed | Self::Retired | Self::Migrated
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ManagedArtifactSyncAction {
    pub scope: ManagedArtifactScope,
    pub kind: String,
    pub name: String,
    pub path: PathBuf,
    pub outcome: ManagedArtifactOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WorkspaceManagedArtifactSyncReport {
    pub check: bool,
    pub actions: Vec<ManagedArtifactSyncAction>,
    /// Operator warnings no action's `detail` already carries: a manifest
    /// write skipped on a read-only or permission-denied catalog, or
    /// untracked legacy YAML preserved in place.
    pub warnings: Vec<String>,
}

impl WorkspaceManagedArtifactSyncReport {
    pub fn has_pending_changes(&self) -> bool {
        self.actions
            .iter()
            .any(|action| action.outcome.requires_write())
    }

    pub fn count(&self, outcome: ManagedArtifactOutcome) -> usize {
        self.actions
            .iter()
            .filter(|action| action.outcome == outcome)
            .count()
    }
}

/// Whether workspace sync previews or applies convergence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkspaceSyncMode {
    /// Report pending managed-artifact changes.
    Check,
    /// Rewrite the managed definitions and checkout ignore block.
    Apply,
}

/// A host-wide sync could not start, before any checkout was processed.
#[derive(Debug, thiserror::Error)]
pub enum WorkspaceConvergenceError {
    /// The host registry could not be loaded.
    #[error(transparent)]
    Registry(OrbitError),
    /// The machine identity could not be read.
    #[error(transparent)]
    Identity(OrbitError),
    /// The host has no initialized machine identity.
    #[error(
        "cannot sync workspace managed artifacts without an initialized host identity; run `orbit init`, then `orbit workspace init`"
    )]
    MissingIdentity,
}

impl From<WorkspaceConvergenceError> for OrbitError {
    fn from(error: WorkspaceConvergenceError) -> Self {
        match error {
            WorkspaceConvergenceError::Registry(error)
            | WorkspaceConvergenceError::Identity(error) => error,
            WorkspaceConvergenceError::MissingIdentity => Self::WorkspaceError(error.to_string()),
        }
    }
}

/// Convergence result for one registered checkout.
#[derive(Debug)]
pub struct WorkspaceConvergenceRecord {
    /// The registered display name used to bind routines.
    pub workspace_name: String,
    /// The logical workspace identifier.
    pub workspace_id: String,
    /// The registered checkout path.
    pub repo_root: PathBuf,
    /// The result of applying or inspecting convergence.
    pub outcome: WorkspaceConvergenceOutcome,
}

/// What convergence did or found at a registered checkout.
#[derive(Debug)]
pub enum WorkspaceConvergenceOutcome {
    /// Managed-artifact changes were applied.
    Synced(WorkspaceManagedArtifactSyncReport),
    /// A check found managed-artifact changes to apply.
    Pending(WorkspaceManagedArtifactSyncReport),
    /// No managed-artifact changes were needed.
    AlreadyCurrent(WorkspaceManagedArtifactSyncReport),
    /// The checkout was passed over before reconciliation.
    Skipped {
        /// The reason displayed by workspace sync.
        reason: String,
        /// Allows doctor to distinguish ineligible checkouts from missing data.
        has_data_directory: bool,
    },
    /// The checkout could not be inspected or synced.
    Failed(OrbitError),
}

/// Inspect or converge the managed artifacts of the host's registered checkouts.
/// A data root is claimed only after a checkout successfully inspects or syncs
/// it, since a different checkout may have a different routine binding.
/// Each checkout reconciles independently so failures leave other roots eligible.
pub fn converge_host_workspaces(
    global_root: &Path,
    mode: WorkspaceSyncMode,
) -> Result<Vec<WorkspaceConvergenceRecord>, WorkspaceConvergenceError> {
    let registry =
        workspace_registry::load_registry_from(&workspace_registry::registry_path_for(global_root))
            .map_err(WorkspaceConvergenceError::Registry)?;
    let machine_id = workspace_sync_machine_id(global_root)?;
    let mut records = Vec::with_capacity(registry.checkouts.len());
    let mut claimed_roots: BTreeMap<&Path, &str> = BTreeMap::new();
    for checkout in &registry.checkouts {
        // The strict registry loader has already validated the reference.
        let workspace = workspace_registry::find_workspace_by_id(&registry, &checkout.workspace_id)
            .ok_or_else(|| {
                WorkspaceConvergenceError::Registry(OrbitError::WorkspaceError(format!(
                    "registry has no workspace record for checkout '{}'",
                    checkout.repo_root.display()
                )))
            })?;
        let outcome = if let Some(first) = claimed_roots.get(checkout.orbit_dir.as_path()) {
            WorkspaceConvergenceOutcome::Skipped {
                reason: format!("shares its data root with workspace `{first}`"),
                has_data_directory: true,
            }
        } else {
            let outcome = converge_host_workspace_checkout(
                global_root,
                &machine_id,
                workspace,
                checkout,
                mode,
            );
            if matches!(
                outcome,
                WorkspaceConvergenceOutcome::Synced(_)
                    | WorkspaceConvergenceOutcome::Pending(_)
                    | WorkspaceConvergenceOutcome::AlreadyCurrent(_)
            ) {
                claimed_roots.insert(&checkout.orbit_dir, &workspace.name);
            }
            outcome
        };
        records.push(WorkspaceConvergenceRecord {
            workspace_name: workspace.name.clone(),
            workspace_id: checkout.workspace_id.clone(),
            repo_root: checkout.repo_root.clone(),
            outcome,
        });
    }
    Ok(records)
}

/// Converge one selected checkout without the host-wide eligibility guards.
///
/// A selected checkout whose data directory is missing or uninitialized is
/// refused, never skipped or bootstrapped: convergence only rewrites an
/// initialized workspace, and the refusal happens before any write.
pub fn sync_registered_workspace_checkout(
    global_root: &Path,
    workspace: &Workspace,
    checkout: &WorkspaceCheckout,
    mode: WorkspaceSyncMode,
) -> Result<WorkspaceManagedArtifactSyncReport, OrbitError> {
    if !is_initialized_orbit_root(&checkout.orbit_dir) {
        return Err(OrbitError::WorkspaceError(format!(
            "workspace `{}` has no initialized Orbit data directory at {}; run `orbit workspace init` in {} first",
            workspace.name,
            checkout.orbit_dir.display(),
            checkout.repo_root.display()
        )));
    }
    let machine_id = workspace_sync_machine_id(global_root)?;
    converge_checkout(global_root, &machine_id, workspace, checkout, mode)
}

fn workspace_sync_machine_id(global_root: &Path) -> Result<String, WorkspaceConvergenceError> {
    match inspect_machine_identity(global_root).map_err(WorkspaceConvergenceError::Identity)? {
        MachineIdentityState::Present(identity) => Ok(identity.id),
        MachineIdentityState::Absent => Err(WorkspaceConvergenceError::MissingIdentity),
    }
}

fn converge_host_workspace_checkout(
    global_root: &Path,
    machine_id: &str,
    workspace: &Workspace,
    checkout: &WorkspaceCheckout,
    mode: WorkspaceSyncMode,
) -> WorkspaceConvergenceOutcome {
    let has_data_directory = checkout.orbit_dir.is_dir();
    if let Some(reason) = unsyncable_checkout(checkout, has_data_directory) {
        return WorkspaceConvergenceOutcome::Skipped {
            reason,
            has_data_directory,
        };
    }
    // A check can read mid-run. A sync must leave the managed definitions
    // a drain or run is executing untouched.
    if mode == WorkspaceSyncMode::Apply {
        match live_run::workspace_live_run_ids(
            super::store_opener(),
            global_root,
            &checkout.orbit_dir,
        ) {
            Ok(run_ids) if !run_ids.is_empty() => {
                return WorkspaceConvergenceOutcome::Skipped {
                    reason: live_runs_reason(&run_ids),
                    has_data_directory,
                };
            }
            Ok(_) => {}
            Err(error) => return WorkspaceConvergenceOutcome::Failed(error),
        }
    }
    match converge_checkout(global_root, machine_id, workspace, checkout, mode) {
        Ok(report) if !report.has_pending_changes() => {
            WorkspaceConvergenceOutcome::AlreadyCurrent(report)
        }
        Ok(report) if mode == WorkspaceSyncMode::Check => {
            WorkspaceConvergenceOutcome::Pending(report)
        }
        Ok(report) => WorkspaceConvergenceOutcome::Synced(report),
        Err(error) => WorkspaceConvergenceOutcome::Failed(error),
    }
}

fn unsyncable_checkout(checkout: &WorkspaceCheckout, has_data_directory: bool) -> Option<String> {
    if !checkout.repo_root.is_dir() {
        return Some(format!(
            "checkout path is missing: {}",
            checkout.repo_root.display()
        ));
    }
    if !gitignore::is_git_repo_root(&checkout.repo_root) {
        return Some(format!(
            "not a git checkout: {}",
            checkout.repo_root.display()
        ));
    }
    if !has_data_directory {
        return Some(format!(
            "Orbit data directory is missing: {}",
            checkout.orbit_dir.display()
        ));
    }
    None
}

fn live_runs_reason(run_ids: &[String]) -> String {
    const LIVE_RUNS_NAMED: usize = 3;
    let named = run_ids
        .iter()
        .take(LIVE_RUNS_NAMED)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    let more = run_ids.len().saturating_sub(LIVE_RUNS_NAMED);
    let more = if more > 0 {
        format!(" and {more} more")
    } else {
        String::new()
    };
    format!("a live drain or run holds the workspace ({named}{more}); sync again once it ends")
}

fn converge_checkout(
    global_root: &Path,
    machine_id: &str,
    workspace: &Workspace,
    checkout: &WorkspaceCheckout,
    mode: WorkspaceSyncMode,
) -> Result<WorkspaceManagedArtifactSyncReport, OrbitError> {
    // Bind routines to the registered workspace name, host and base branch.
    let routine_identity =
        RoutineSeedIdentity::new(&workspace.name, machine_id, &workspace.base_branch)?;
    if mode == WorkspaceSyncMode::Apply {
        // Rewrite the managed block in place without changing the Git index.
        gitignore::ensure_orbit_gitignore_entry(&checkout.repo_root, &checkout.orbit_dir)?;
    }
    reconcile_workspace_managed_artifacts(
        global_root,
        &checkout.orbit_dir,
        Some(&routine_identity),
        &workspace.base_branch,
        mode == WorkspaceSyncMode::Check,
    )
}

/// Reconcile the host-global and workspace-local managed definitions used by
/// one already-initialized workspace. This use case deliberately knows
/// nothing about workspace registration, identity, role, or scheduler cursor
/// contents, so callers cannot accidentally turn convergence into bootstrap:
/// the caller supplies the registered `base_branch` the delivery defaults are
/// rendered against, exactly as it supplies the routine identity. The one
/// config it reads is the workspace seeding policy (`seeding.routines`,
/// `seeding.auto_tasks`), so no seeding path can bypass it.
pub fn reconcile_workspace_managed_artifacts(
    global_root: &Path,
    workspace_orbit_root: &Path,
    routine_identity: Option<&RoutineSeedIdentity>,
    base_branch: &str,
    check: bool,
) -> Result<WorkspaceManagedArtifactSyncReport, OrbitError> {
    let mode = if check {
        ManagedAssetReconcileMode::Check
    } else {
        ManagedAssetReconcileMode::Apply
    };
    reconcile_managed_artifacts(
        global_root,
        workspace_orbit_root,
        routine_identity,
        base_branch,
        mode,
        true,
    )
}

/// Create the shipped workspace-local defaults (routines and auto-tasks) that
/// are absent from one workspace, and nothing else.
///
/// Host-level `orbit init` calls this for every registered workspace after it
/// has converged the host-global catalogs, so a release that ships a new
/// workspace default reaches each workspace without a manual sync. It is
/// create-only: a definition that exists — edited or user-authored — keeps its
/// bytes and recorded provenance, and nothing is retired. A created routine
/// takes the `enabled` value it ships with.
pub fn seed_absent_workspace_managed_artifacts(
    global_root: &Path,
    workspace_orbit_root: &Path,
    routine_identity: &RoutineSeedIdentity,
    base_branch: &str,
) -> Result<WorkspaceManagedArtifactSyncReport, OrbitError> {
    reconcile_managed_artifacts(
        global_root,
        workspace_orbit_root,
        Some(routine_identity),
        base_branch,
        ManagedAssetReconcileMode::CreateAbsent,
        false,
    )
}

/// Older workspace initialization seeded activities and jobs locally. Refresh
/// their existing managed copies and retire dropped copies by provenance,
/// without materializing a second catalog. Also used on every runtime open
/// independently of the host-global defaults stamp.
pub(crate) fn reconcile_workspace_catalog_copies(
    global_root: &Path,
    workspace_orbit_root: &Path,
    check: bool,
) -> Result<WorkspaceManagedArtifactSyncReport, OrbitError> {
    let mut report = WorkspaceManagedArtifactSyncReport {
        check,
        ..Default::default()
    };
    if global_root == workspace_orbit_root
        || matches!(
            (global_root.canonicalize(), workspace_orbit_root.canonicalize()),
            (Ok(global), Ok(workspace)) if global == workspace
        )
    {
        return Ok(report);
    }
    for (kind, directory, files) in [
        ("activity", "activities", DEFAULT_ACTIVITY_FILES),
        ("job", "jobs", DEFAULT_JOB_FILES),
    ] {
        let copies = reconcile_managed_assets_in_mode(
            &workspace_orbit_root.join("resources").join(directory),
            kind,
            ManagedAssetLayout::YamlStem,
            files,
            false,
            ManagedAssetReconcileMode::RefreshExisting { check },
            |_, content| Ok(Cow::Borrowed(content)),
        )?;
        append_actions(
            &mut report,
            ManagedArtifactScope::WorkspaceLocal,
            kind,
            copies,
        );
    }
    Ok(report)
}

fn reconcile_managed_artifacts(
    global_root: &Path,
    workspace_orbit_root: &Path,
    routine_identity: Option<&RoutineSeedIdentity>,
    base_branch: &str,
    mode: ManagedAssetReconcileMode,
    host_global: bool,
) -> Result<WorkspaceManagedArtifactSyncReport, OrbitError> {
    super::product_profile::validate_roots(&[global_root, workspace_orbit_root])?;
    let policies = workspace_seeding_policies(global_root, workspace_orbit_root)?;
    let mut report = WorkspaceManagedArtifactSyncReport {
        check: mode == ManagedAssetReconcileMode::Check,
        actions: Vec::new(),
        warnings: Vec::new(),
    };

    if host_global {
        let skills = reconcile_managed_assets_in_mode(
            &global_root.join("skills"),
            "skill",
            ManagedAssetLayout::RelativePath,
            DEFAULT_SKILL_FILES,
            false,
            mode,
            |_, content| {
                Ok(Cow::Owned(inject_skill_template_tokens(
                    content,
                    global_root,
                )))
            },
        )?;
        append_actions(
            &mut report,
            ManagedArtifactScope::HostGlobal,
            "skill",
            skills,
        );

        let activities = reconcile_managed_assets_in_mode(
            &global_root.join("resources/activities"),
            "activity",
            ManagedAssetLayout::YamlStem,
            DEFAULT_ACTIVITY_FILES,
            false,
            mode,
            |_, content| Ok(Cow::Borrowed(content)),
        )?;
        append_actions(
            &mut report,
            ManagedArtifactScope::HostGlobal,
            "activity",
            activities,
        );

        let jobs = reconcile_managed_assets_in_mode(
            &global_root.join("resources/jobs"),
            "job",
            ManagedAssetLayout::YamlStem,
            DEFAULT_JOB_FILES,
            false,
            mode,
            |_, content| Ok(Cow::Borrowed(content)),
        )?;
        append_actions(&mut report, ManagedArtifactScope::HostGlobal, "job", jobs);

        let copies = reconcile_workspace_catalog_copies(
            global_root,
            workspace_orbit_root,
            mode == ManagedAssetReconcileMode::Check,
        )?;
        report.actions.extend(copies.actions);
        report.warnings.extend(copies.warnings);
    }

    // A fork that differs from its bundled body only in operator settings is
    // moved into the settings table first, so reconciliation below finds the
    // restored body managed instead of preserving the fork [ORB-14909].
    let auto_tasks_root = auto_tasks_dir(workspace_orbit_root);
    let seeded_auto_tasks = seeded_defaults(DEFAULT_AUTO_TASK_FILES, &policies.auto_tasks);
    let left_out_auto_tasks: BTreeSet<&str> = DEFAULT_AUTO_TASK_FILES
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| !policies.auto_tasks.includes(name))
        .collect();
    let reconcile_auto_tasks = || {
        // A seeded copy of a default a routine replaced is retired first, by
        // its retired template's provenance, so a settings-only fork of it is
        // not preserved as a local edit below.
        let replaced = retire_replaced_auto_tasks(
            &auto_tasks_root,
            &workspace_orbit_root.join("routines"),
            base_branch,
            mode,
        )?;
        // A demoted default's copy is kept: forgetting its provenance first
        // stops reconciliation below from retiring it as a dropped default.
        let released = release_demoted_auto_tasks(&auto_tasks_root, mode)?;
        // Pre-family tool names are rewritten before forks are classified,
        // and a managed file keeps its provenance, so the rename is never a
        // fork [ORB-23552].
        let renamed_tools = if mode.creates_only() {
            Vec::new()
        } else {
            heal_workspace_sync_auto_task_catalog(workspace_orbit_root, mode.writes())?
        };
        let migrated = if mode.creates_only() {
            Vec::new()
        } else {
            migrate_settings_only_forks(&auto_tasks_root, base_branch, mode)?
        };
        let mut auto_tasks = reconcile_managed_assets_left_out(
            ManagedAssetCatalog {
                dir: &auto_tasks_root,
                asset_kind: "auto_task",
                layout: ManagedAssetLayout::YamlStem,
            },
            &seeded_auto_tasks,
            &left_out_auto_tasks,
            false,
            mode,
            |name, content| {
                // Validate what lands on disk: the delivery defaults only become a
                // loadable definition once their branch placeholder is rendered.
                let rendered = render_default_auto_task(content, base_branch);
                let definition = parse_auto_task_yaml(&rendered).map_err(|error| {
                    OrbitError::InvalidInput(format!(
                        "default auto-task `{name}` failed validation: {error}"
                    ))
                })?;
                let ships_enabled = ENABLED_BY_DEFAULT_AUTO_TASKS.contains(&name);
                if definition.name != name || definition.enabled != ships_enabled {
                    let state = if ships_enabled { "enabled" } else { "disabled" };
                    return Err(OrbitError::InvalidInput(format!(
                        "default auto-task `{name}` must have the matching name and ship {state}"
                    )));
                }
                Ok(rendered)
            },
        )?;
        // One row per migrated, replaced or released definition: in `Check` mode
        // reconciliation still sees the file and would also report it.
        let (superseded, mut kept): (Vec<_>, Vec<_>) = std::mem::take(&mut auto_tasks.actions)
            .into_iter()
            .partition(|action| {
                migrated
                    .iter()
                    .chain(&replaced.actions)
                    .chain(&released.actions)
                    .any(|handled| handled.name == action.name)
            });
        auto_tasks.warnings.retain(|warning| {
            !superseded
                .iter()
                .any(|action| action.detail.as_ref() == Some(warning))
        });
        let reported_names = kept
            .iter()
            .chain(&migrated)
            .chain(&replaced.actions)
            .chain(&released.actions)
            .map(|action| action.name.clone())
            .collect::<BTreeSet<_>>();
        kept.extend(migrated);
        kept.extend(replaced.actions);
        kept.extend(released.actions);
        kept.extend(
            renamed_tools
                .into_iter()
                .filter(|rewrite| !reported_names.contains(&rewrite.name))
                .map(|rewrite| {
                    let detail = Some(rewrite.describe());
                    ManagedAssetAction {
                        name: rewrite.name,
                        path: rewrite.path,
                        outcome: ManagedAssetOutcome::Migrated,
                        detail,
                    }
                }),
        );
        auto_tasks.actions = kept;
        auto_tasks.warnings.extend(replaced.warnings);
        auto_tasks.warnings.extend(released.warnings);
        Ok::<_, OrbitError>(auto_tasks)
    };
    let auto_tasks = if mode.writes() {
        // Keep migration and the entire manifest read/materialize/write
        // transaction under CRUD's cursor sidecar. Releasing it after
        // migration lets reconciliation erase a delete's opt-out [ORB-15609].
        // Create-only seeding writes the same manifest and needs exclusion too.
        let state_path = cursor_state_path(&workspace_orbit_root.join("state"));
        with_exclusive_file_lock(&state_path, "auto-task cursor", reconcile_auto_tasks)?
    } else {
        reconcile_auto_tasks()?
    };
    append_actions(
        &mut report,
        ManagedArtifactScope::WorkspaceLocal,
        "auto_task",
        auto_tasks,
    );

    if let Some(routine_identity) = routine_identity {
        let routines_dir = routines_lock_target(workspace_orbit_root);
        let reconcile_routines = || {
            reconcile_default_routines_for_policy(
                &routines_dir,
                routine_identity,
                false,
                mode,
                &policies.routines,
            )
        };
        let routines = if mode.writes() {
            // Serialize routine reconciliation with guarded definition edits
            // (toggle, trigger edit) on the workspace's advisory routines lock.
            with_exclusive_file_lock(&routines_dir, "routines", reconcile_routines)?
        } else {
            reconcile_routines()?
        };
        append_actions(
            &mut report,
            ManagedArtifactScope::WorkspaceLocal,
            "routine",
            routines,
        );
    }

    report.actions.sort_by(|left, right| {
        (
            scope_order(left.scope),
            left.kind.as_str(),
            left.path.as_path(),
            left.outcome.as_str(),
        )
            .cmp(&(
                scope_order(right.scope),
                right.kind.as_str(),
                right.path.as_path(),
                right.outcome.as_str(),
            ))
    });
    Ok(report)
}

fn append_actions(
    report: &mut WorkspaceManagedArtifactSyncReport,
    scope: ManagedArtifactScope,
    kind: &str,
    reconciliation: ManagedAssetReconciliation,
) {
    // Most warnings also describe a preserved action and already reach the
    // report as its detail; keep the rest, which have no action to ride on.
    report
        .warnings
        .extend(reconciliation.warnings.into_iter().filter(|warning| {
            !reconciliation
                .actions
                .iter()
                .any(|action| action.detail.as_ref() == Some(warning))
        }));
    report.actions.extend(
        reconciliation
            .actions
            .into_iter()
            .map(|action| map_action(scope, kind, action)),
    );
}

fn map_action(
    scope: ManagedArtifactScope,
    kind: &str,
    action: ManagedAssetAction,
) -> ManagedArtifactSyncAction {
    ManagedArtifactSyncAction {
        scope,
        kind: kind.to_string(),
        name: action.name,
        path: action.path,
        outcome: match action.outcome {
            ManagedAssetOutcome::Created => ManagedArtifactOutcome::Created,
            ManagedAssetOutcome::Refreshed => ManagedArtifactOutcome::Refreshed,
            ManagedAssetOutcome::Retired => ManagedArtifactOutcome::Retired,
            ManagedAssetOutcome::Migrated => ManagedArtifactOutcome::Migrated,
            ManagedAssetOutcome::Preserved => ManagedArtifactOutcome::Preserved,
            ManagedAssetOutcome::BindingDrift => ManagedArtifactOutcome::BindingDrift,
            ManagedAssetOutcome::Unchanged => ManagedArtifactOutcome::Unchanged,
        },
        detail: action.detail,
    }
}

fn scope_order(scope: ManagedArtifactScope) -> u8 {
    match scope {
        ManagedArtifactScope::HostGlobal => 0,
        ManagedArtifactScope::WorkspaceLocal => 1,
    }
}
