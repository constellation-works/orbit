use orbit_common::OrbitError;
use orbit_common::fs::generation::{ExclusiveMaintenanceGuard, acquire_exclusive_maintenance};
use orbit_common::fs::io::{create_private_dir_all, remove_path_if_exists};
use orbit_config::{ConfigRoots, ConfigSeed, seed_default_config, seed_workspace_review};
use orbit_store::friction_taxonomy;
use orbit_types::workflow::ShipMode;
use orbit_types::workspace::{DEFAULT_BASE_BRANCH, WorkspacePaths};
use std::fs;
use std::path::{Path, PathBuf};

use crate::app::routine::RoutineSeedIdentity;
use crate::app::run::seed_default_jobs;
use crate::app::skill::{
    default_skill_ids, ensure_skill_links, is_default_skill_tree_for_root, seed_default_skills,
    skill_link_roots,
};
use crate::app::workspace::{
    ManagedArtifactOutcome, WorkspacePreset, claim_root, reconcile_workspace_catalog_copies,
    reconcile_workspace_managed_artifacts, validate_roots,
};
use crate::bootstrap::activity::seed_default_activities;
use crate::bootstrap::defaults_reset::{ResetPlan, plan_defaults_reset};
use crate::bootstrap::global_defaults::{
    global_defaults_are_current, record_global_defaults_reconciled,
    record_global_defaults_reconciled_at,
};
use crate::bootstrap::policy::seed_default_policies;
use crate::runtime::resolve_global_root;
use crate::unit::executor::seed_default_executors;
use crate::unit::managed_asset::MANAGED_ASSET_MANIFEST_FILE;

const GLOBAL_DEFAULT_DIRS: &[&str] = &[
    "resources/activities",
    "resources/jobs",
    "resources/executors",
    "resources/policies",
    "skills",
];

#[cfg(feature = "test-support")]
type RenameFn = Box<dyn FnMut(&Path, &Path) -> std::io::Result<()>>;

#[cfg(feature = "test-support")]
type MkdirFn = Box<dyn FnMut(&Path) -> std::io::Result<()>>;

#[derive(Debug, Clone)]
pub struct InitResult {
    pub refreshed_skill_files: usize,
    pub created_skills_symlink: bool,
    pub created_config: bool,
    pub refreshed_default_activities: usize,
    pub retired_default_activities: usize,
    pub refreshed_default_jobs: usize,
    pub retired_default_jobs: usize,
    pub managed_asset_warnings: Vec<String>,
    pub refreshed_default_executors: usize,
    pub refreshed_default_policies: usize,
    pub refreshed_default_routines: usize,
    pub seeded_default_auto_tasks: usize,
}

#[derive(Debug, Clone, Default)]
pub struct InitOptions {
    /// Reset shipped global defaults (`config.toml` outside `[machine]`,
    /// and the shipped files in `skills/`, `resources/activities/`,
    /// `resources/jobs/`, `resources/executors/`, and `resources/policies/`)
    /// atomically while preserving files an operator added to those
    /// directories, `bin/`, `tasks/`, `hosts.toml`, `workspaces.json`,
    /// `orbit.db`, plugins, and `[machine]` identity. Conflicts with
    /// `wipe_all`.
    pub force: bool,
    /// Destructively replace the entire global Orbit root atomically via a
    /// staged sibling swap. Must be gated by explicit operator confirmation at
    /// the CLI boundary. Conflicts with `force`.
    pub wipe_all: bool,
    /// When true, always overwrite default skill files even if
    /// they already exist.  Explicit `orbit init` sets this; implicit
    /// bootstrap from other commands does not.
    pub refresh_defaults: bool,
    /// When true, seed only the globally scoped resource sets and skip
    /// workspace-local layout concerns like skills, tasks, and state.
    pub global_only: bool,
    /// Explicit global root to seed when preparing a workspace root.
    pub global_root_override: Option<PathBuf>,
    /// Host and registered workspace name to materialize newly seeded
    /// workspace routines against. Higher-level composition owns both halves
    /// of that identity and supplies them explicitly; `None` skips routine
    /// seeding entirely.
    pub routine_seed_identity: Option<RoutineSeedIdentity>,
    /// The registered base branch the seeded delivery auto-tasks observe.
    /// Higher-level composition reads it from the workspace registry; `None`
    /// renders the registry default, which is also what an unregistered
    /// workspace record would carry.
    pub workspace_base_branch: Option<String>,
    /// Effective registered delivery route for explicit workspace init.
    /// `None` leaves workspace review config alone during implicit bootstrap.
    pub workspace_ship_mode: Option<ShipMode>,
    /// When true, create/update skill symlinks beside the selected global root.
    pub link_global_skills: bool,
    /// Explicit inputs for seeding a fresh `config.toml`: which provider
    /// families this host can dispatch to, plus any crew assignments the init
    /// prompt collected. Core never probes the host for these — the CLI init
    /// adapter owns detection and prompting and passes the result down.
    ///
    /// `None` seeds the static template alone, so config loading falls back to
    /// the built-in crew registry. Ignored when config.toml already exists —
    /// init remains idempotent.
    pub config_seed: Option<ConfigSeed>,
    /// A validated preset (`orbit workspace init --preset`) whose seeding
    /// policy and config keys are written into the workspace config before its
    /// defaults are reconciled, so the policy governs this very seed.
    pub workspace_preset: Option<WorkspacePreset>,
}

impl InitOptions {
    /// `force` preserves the operator state that `wipe_all` deletes, so neither
    /// may silently win. Every init entry point calls this before it touches
    /// the root.
    fn reject_conflicting_resets(&self) -> Result<(), OrbitError> {
        if self.force && self.wipe_all {
            return Err(OrbitError::InvalidInput(
                "`force` and `wipe_all` cannot be combined: `force` preserves the operator \
                 state that `wipe_all` deletes"
                    .to_string(),
            ));
        }
        Ok(())
    }
}

/// Live backup handle returned by [`init_global_tx`] for `--force` and
/// `--wipe-all` so callers can keep the previous state (and the root-bound
/// [`ExclusiveMaintenanceGuard`]) live until every post-swap step succeeds.
/// Dropping without [`commit`](Self::commit) or [`rollback`](Self::rollback)
/// preserves the backup on disk before releasing the maintenance locks.
pub struct GlobalResetTx {
    kind: GlobalResetTxKind,
    maintenance_guard: Option<ExclusiveMaintenanceGuard>,
    finished: bool,
}

impl GlobalResetTx {
    /// Discard the backup after every post-swap step succeeded, then release
    /// the maintenance locks. Returns any non-fatal backup cleanup warning.
    pub fn commit(mut self) -> Vec<String> {
        self.finished = true;
        let mut warnings = Vec::new();
        let GlobalResetTxKind::Swapped { backup_dir, .. } = &mut self.kind;
        if let Some(dir) = backup_dir.take() {
            let path = dir.path().to_path_buf();
            if let Err(error) = dir.close() {
                warnings.push(format!(
                    "previous backup at '{}' could not be removed completely: {error}",
                    path.display()
                ));
            }
        }
        drop(self.maintenance_guard.take());
        warnings
    }

    /// Roll back every swapped item using the live backup while holding the
    /// maintenance locks, then release them. On any restoration failure,
    /// preserves the backup on disk and names its path in the returned error
    /// without claiming previous state was restored.
    pub fn rollback(mut self, context: String) -> OrbitError {
        self.finished = true;
        let GlobalResetTxKind::Swapped {
            backup_dir,
            swapped,
        } = &mut self.kind;
        let Some(dir) = backup_dir.take() else {
            drop(self.maintenance_guard.take());
            return OrbitError::Io(format!("{context}; backup was already released"));
        };
        let error = rollback_with_preserved_backup(
            swapped,
            dir,
            context,
            |src, dst| fs::rename(src, dst),
            remove_path_if_exists,
        );
        drop(self.maintenance_guard.take());
        error
    }
}

impl Drop for GlobalResetTx {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let GlobalResetTxKind::Swapped { backup_dir, .. } = &mut self.kind;
        if let Some(dir) = backup_dir.take() {
            let _ = dir.keep();
        }
        drop(self.maintenance_guard.take());
    }
}

struct SwappedItem {
    live: PathBuf,
    backup: PathBuf,
    had_live: bool,
    installed_stage: bool,
}

#[cfg(feature = "test-support")]
pub struct SwapFaults {
    pub rename: RenameFn,
    pub mkdir: MkdirFn,
}

struct SeededGlobalDefaults {
    refreshed_skill_files: usize,
    created_config: bool,
    refreshed_default_activities: usize,
    retired_default_activities: usize,
    refreshed_default_jobs: usize,
    retired_default_jobs: usize,
    managed_asset_warnings: Vec<String>,
    refreshed_default_executors: usize,
    refreshed_default_policies: usize,
}

#[derive(Debug, Clone)]
struct InitTarget {
    orbit_root: PathBuf,
    skills_links_roots: Vec<PathBuf>,
}

enum GlobalResetTxKind {
    Swapped {
        backup_dir: Option<tempfile::TempDir>,
        swapped: Vec<SwappedItem>,
    },
}

/// Ensures both global and workspace roots are bootstrapped.
/// Global root gets config plus all globally scoped resource defaults.
/// Workspace root gets only workspace-local layout and runtime state dirs.
///
/// This runs on every runtime open, so it deliberately supplies no
/// [`InitOptions::config_seed`]: implicit bootstrap has no operator present to
/// detect a host for, and probing `PATH` here would cost every runtime open a
/// filesystem scan. A config seeded this way carries no `[crews]` table, so it
/// resolves to the built-in crew registry until an explicit `orbit init`
/// freezes the host's detected families. [ORB-10885]
///
/// Seeding the global defaults renders, hashes, and re-reads every managed
/// asset, which is worth paying for exactly once per asset set. A warm open
/// therefore skips it entirely once the root carries this binary's stamp; see
/// [`crate::bootstrap::global_defaults`] for what that stamp does and does not
/// claim. The workspace side stays unconditional: it only creates directories
/// and reaps skill trees that older releases seeded into a workspace root.
pub(crate) fn ensure_orbit_root_initialized(
    env: &orbit_common::Env,
    global_root: &Path,
    workspace_root: &Path,
) -> Result<(), OrbitError> {
    validate_roots(&[global_root, workspace_root])?;
    if !global_defaults_are_current(global_root) {
        let global_init = init_workspace_at_root(
            env,
            global_root,
            InitOptions {
                global_only: true,
                ..Default::default()
            },
        );
        ignore_denied_implicit_bootstrap_write("global defaults", global_root, global_init)?;
    }

    let workspace_layout = prepare_workspace_root_layout(workspace_root, global_root);
    ignore_denied_implicit_bootstrap_write("workspace layout", workspace_root, workspace_layout)?;
    Ok(())
}

/// Refresh legacy catalog copies even when a registered checkout opens
/// directly through composition, bypassing implicit global initialization.
pub(crate) fn refresh_workspace_catalog_copies_on_open(global_root: &Path, workspace_root: &Path) {
    let copies = reconcile_workspace_catalog_copies(global_root, workspace_root, false);
    match copies {
        Ok(report) => {
            for warning in report.warnings {
                tracing::warn!(target: "orbit.core.bootstrap", "{warning}");
            }
            for action in report.actions {
                if action.outcome == ManagedArtifactOutcome::Refreshed {
                    tracing::info!(
                        target: "orbit.core.bootstrap",
                        path = %action.path.display(),
                        "refreshed stale managed workspace catalog copy from this binary's shipped defaults"
                    );
                }
            }
        }
        Err(error) => {
            // A broken legacy manifest must not make every job unavailable.
            // Doctor diagnoses it; explicit sync returns the repair failure.
            tracing::warn!(
                target: "orbit.core.bootstrap",
                root = %workspace_root.display(),
                error = %error,
                "could not refresh managed workspace catalog copies; stale managed copies may remain; repair the named path or manifest, then run `orbit workspace sync`"
            );
        }
    }
}

fn ignore_denied_implicit_bootstrap_write<T>(
    component: &str,
    root: &Path,
    result: Result<T, OrbitError>,
) -> Result<Option<T>, OrbitError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.is_readonly_or_access_failure() => {
            tracing::warn!(
                target: "orbit.core.bootstrap",
                component,
                root = %root.display(),
                error = %error,
                "skipped incidental runtime bootstrap persistence"
            );
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Initialize the global `~/.orbit/` root, committing any reset backup once
/// the call finishes. Callers with additional post-init steps should use
/// [`init_global_tx`] instead so the backup survives until those steps succeed.
pub fn init_global(
    env: &orbit_common::Env,
    root_override: Option<&Path>,
    options: InitOptions,
) -> Result<InitResult, OrbitError> {
    let (mut result, reset_tx) = init_global_tx(env, root_override, options)?;
    if let Some(tx) = reset_tx {
        result.managed_asset_warnings.extend(tx.commit());
    }
    Ok(result)
}

/// Initialize the global `~/.orbit/` root, returning a live [`GlobalResetTx`]
/// when `--force` or `--wipe-all` replaced an existing root so callers can hold
/// the backup through identity, human-crew, and store initialization.
///
/// For `--force` and `--wipe-all`, validates path normalization, symlink
/// safety, and product ownership, creates the root if absent, and acquires
/// exclusive maintenance locks before seeding or swapping. Callers that
/// already hold an [`ExclusiveMaintenanceGuard`] should use
/// [`init_global_tx_locked`] instead.
pub fn init_global_tx(
    env: &orbit_common::Env,
    root_override: Option<&Path>,
    options: InitOptions,
) -> Result<(InitResult, Option<GlobalResetTx>), OrbitError> {
    options.reject_conflicting_resets()?;
    let global_root = match root_override {
        Some(root) => root.to_path_buf(),
        None => resolve_global_root(env)?,
    };
    if options.force || options.wipe_all {
        let (guard, normalized) = ensure_exclusive_maintenance_root(&global_root)?;
        return init_global_tx_inner(env, &normalized, options, guard);
    }
    let options = InitOptions {
        global_only: true,
        link_global_skills: true,
        ..options
    };
    let init_target = resolve_init_target_from_root(&global_root);
    let orbit_root = init_target.orbit_root.clone();
    validate_roots(&[&orbit_root])?;
    init_workspace_at_root(env, &orbit_root, options).map(|result| (result, None))
}

/// Variant of [`init_global_tx`] for callers that already hold the target
/// root's [`ExclusiveMaintenanceGuard`] (such as the CLI across host
/// prerequisite preparation). Verifies the guard is bound to the exact
/// canonical target root and moves it into the returned [`GlobalResetTx`] so
/// locks remain held until [`GlobalResetTx::commit`],
/// [`GlobalResetTx::rollback`], or [`Drop`] completes.
pub fn init_global_tx_locked(
    env: &orbit_common::Env,
    root_override: Option<&Path>,
    options: InitOptions,
    guard: ExclusiveMaintenanceGuard,
) -> Result<(InitResult, Option<GlobalResetTx>), OrbitError> {
    options.reject_conflicting_resets()?;
    let global_root = match root_override {
        Some(root) => root.to_path_buf(),
        None => resolve_global_root(env)?,
    };
    let normalized = prepare_destructive_init_root(&global_root)?;
    let canonical = fs::canonicalize(&normalized).map_err(|error| {
        OrbitError::io_with_context(
            &error,
            format!(
                "cannot reset defaults: canonicalize global Orbit root '{}': {error}",
                normalized.display()
            ),
        )
    })?;
    if canonical != guard.root() {
        return Err(OrbitError::InvalidInput(format!(
            "cannot reset defaults: maintenance guard is bound to '{}' but target root is '{}'",
            guard.root().display(),
            canonical.display()
        )));
    }
    init_global_tx_inner(env, &normalized, options, guard)
}

fn init_global_tx_inner(
    env: &orbit_common::Env,
    orbit_root: &Path,
    options: InitOptions,
    guard: ExclusiveMaintenanceGuard,
) -> Result<(InitResult, Option<GlobalResetTx>), OrbitError> {
    let options = InitOptions {
        global_only: true,
        link_global_skills: true,
        ..options
    };
    let init_target = resolve_init_target_from_root(orbit_root);
    let orbit_root = init_target.orbit_root.clone();
    validate_roots(&[&orbit_root])?;
    if options.wipe_all {
        return wipe_and_seed_global_root(env, &orbit_root, &init_target, &options, guard);
    }
    if options.force {
        return reset_global_defaults_atomically(env, &orbit_root, &init_target, &options, guard);
    }
    init_workspace_at_root(env, &orbit_root, options).map(|result| (result, None))
}

/// Normalize a destructive-init global root (stripping trailing `/` and `/.`),
/// reject symlinks at any component (without following trailing slashes), and
/// validate product ownership (`validate_roots`) before any directory or lock
/// file is created.
pub fn prepare_destructive_init_root(orbit_root: &Path) -> Result<PathBuf, OrbitError> {
    let normalized = normalize_root_path(orbit_root);
    reject_symlink_path_and_ancestors_if_present(orbit_root, &normalized, "global Orbit root")?;
    validate_roots(&[&normalized])?;
    Ok(normalized)
}

/// Validate a destructive-init global root (via
/// [`prepare_destructive_init_root`]), create it with private permissions if
/// absent (re-verifying it is not a symlink), and acquire exclusive maintenance
/// locks over `.generation-admission.lock` and `.generation.lock`.
pub fn ensure_exclusive_maintenance_root(
    orbit_root: &Path,
) -> Result<(ExclusiveMaintenanceGuard, PathBuf), OrbitError> {
    let normalized = prepare_destructive_init_root(orbit_root)?;
    match fs::symlink_metadata(&normalized) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(OrbitError::InvalidInput(format!(
                    "cannot reset defaults: global Orbit root '{}' is a symlink; \
                     refusing to traverse symlinks",
                    normalized.display()
                )));
            }
            if !meta.is_dir() {
                return Err(OrbitError::InvalidInput(format!(
                    "cannot reset defaults: global Orbit root '{}' is not a directory",
                    normalized.display()
                )));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let parent = normalized.parent().ok_or_else(|| {
                OrbitError::InvalidInput(format!(
                    "cannot initialize global Orbit root '{}': path has no parent directory",
                    normalized.display()
                ))
            })?;
            if fs::symlink_metadata(parent).is_err() {
                create_private_dir_all(parent).map_err(OrbitError::from)?;
            }
            preflight_writable_dir(parent, "parent of global Orbit root")?;
            create_private_dir_all(&normalized).map_err(OrbitError::from)?;
            reject_symlink_path(&normalized, "global Orbit root")?;
        }
        Err(error) => {
            return Err(OrbitError::io_with_context(
                &error,
                format!(
                    "cannot reset defaults: inspect global Orbit root '{}': {error}",
                    normalized.display()
                ),
            ));
        }
    }
    let guard = acquire_exclusive_maintenance(&normalized)?;
    Ok((guard, normalized))
}

pub fn init_workspace_at_root(
    env: &orbit_common::Env,
    orbit_root: &Path,
    options: InitOptions,
) -> Result<InitResult, OrbitError> {
    options.reject_conflicting_resets()?;
    let init_target = resolve_init_target_from_root(orbit_root);
    let orbit_root = init_target.orbit_root.clone();

    // The workspace branch needs its global root before laying out the
    // workspace: skill reaping must know which catalog is the live global one.
    let workspace_global_root = if options.global_only {
        None
    } else {
        Some(
            options
                .global_root_override
                .clone()
                .map_or_else(|| resolve_global_root(env), Ok::<PathBuf, OrbitError>)?,
        )
    };
    if options.global_only && (options.wipe_all || options.force) {
        let (guard, normalized) = ensure_exclusive_maintenance_root(&orbit_root)?;
        let init_target = resolve_init_target_from_root(&normalized);
        let (mut result, reset_tx) = if options.wipe_all {
            wipe_and_seed_global_root(env, &normalized, &init_target, &options, guard)?
        } else {
            reset_global_defaults_atomically(env, &normalized, &init_target, &options, guard)?
        };
        if let Some(tx) = reset_tx {
            result.managed_asset_warnings.extend(tx.commit());
        }
        return Ok(result);
    }
    validate_roots(&[&orbit_root])?;
    if let Some(global_root) = workspace_global_root.as_deref() {
        validate_roots(&[global_root])?;
    }
    let claim = claim_root(&orbit_root);
    ignore_denied_implicit_bootstrap_write("product marker", &orbit_root, claim)?;
    let layout = match workspace_global_root.as_deref() {
        None => prepare_global_root_layout(&orbit_root)?,
        Some(global_root) => prepare_workspace_root_layout(&orbit_root, global_root)?,
    };
    let skills_root = if options.global_only {
        global_skills_dir(&orbit_root)
    } else {
        layout.skills_dir.clone()
    };

    let overwrite = options.force || options.refresh_defaults;
    let mut skill_asset_warnings: Vec<String> = Vec::new();
    let mut refreshed_skill_files = if options.global_only {
        let reconciliation = seed_default_skills(&skills_root, &orbit_root, overwrite)?;
        skill_asset_warnings = reconciliation.warnings;
        reconciliation.refreshed
    } else {
        0
    };
    let mut created_config = if options.global_only {
        let config_path = orbit_root.join("config.toml");
        seed_default_config(&config_path, options.config_seed.as_ref())?
    } else {
        false
    };

    let skill_ids = default_skill_ids();
    let mut created_skills_symlink = false;
    // The discovery directories are siblings of this global root. An
    // alternate `--root` links beside that root, never under the caller's HOME.
    if options.global_only && options.link_global_skills {
        for skills_links_root in &init_target.skills_links_roots {
            created_skills_symlink |=
                ensure_skill_links(&skills_root, &skill_ids, skills_links_root, options.force)?;
        }
    }

    let mut refreshed_default_routines = 0usize;
    let mut seeded_default_auto_tasks = 0usize;
    let (
        refreshed_default_activities,
        retired_default_activities,
        refreshed_default_jobs,
        retired_default_jobs,
        managed_asset_warnings,
        refreshed_default_executors,
        refreshed_default_policies,
    ) = match workspace_global_root {
        None => {
            let executor_store =
                orbit_store::FileStore::global_executor_def_store(layout.executors_dir.clone());
            let policy_store =
                orbit_store::FileStore::global_policy_def_store(layout.policies_dir.clone());
            // Skills/activities/jobs refresh on ordinary `orbit init`.
            // Executors and the default policy do not overwrite on
            // `refresh_defaults`: overwriting would restore shipped sandbox
            // settings (wiping an operator `spec.sandbox: off`) or drop
            // operator-added policy rules and profiles. Ordinary init stays on
            // the policy merge path; `--force` resets shipped defaults
            // atomically without deleting operator state.
            let overwrite_defaults = options.force || options.wipe_all;
            let refreshed_default_executors =
                seed_default_executors(&executor_store, overwrite_defaults)?;
            let policy_reconciliation = seed_default_policies(&policy_store, overwrite_defaults)?;
            let activity_reconciliation =
                seed_default_activities(&layout.activities_dir, overwrite)?;
            let job_reconciliation = seed_default_jobs(&layout.jobs_dir, overwrite)?;
            let mut managed_asset_warnings = std::mem::take(&mut skill_asset_warnings);
            managed_asset_warnings.extend(policy_reconciliation.warnings);
            managed_asset_warnings.extend(activity_reconciliation.warnings);
            managed_asset_warnings.extend(job_reconciliation.warnings);
            (
                activity_reconciliation.refreshed,
                activity_reconciliation.retired,
                job_reconciliation.refreshed,
                job_reconciliation.retired,
                managed_asset_warnings,
                refreshed_default_executors,
                policy_reconciliation.refreshed,
            )
        }
        Some(global_root) => {
            let global_result = init_workspace_at_root(
                env,
                &global_root,
                InitOptions {
                    refresh_defaults: options.refresh_defaults,
                    global_only: true,
                    link_global_skills: options.link_global_skills || options.refresh_defaults,
                    config_seed: options.config_seed.clone(),
                    ..Default::default()
                },
            )?;
            refreshed_skill_files = global_result.refreshed_skill_files;
            created_skills_symlink = global_result.created_skills_symlink;
            created_config = global_result.created_config;
            if let Some(ship_mode) = options.workspace_ship_mode {
                seed_workspace_review(
                    env,
                    &ConfigRoots::new(&global_root, &orbit_root),
                    ship_mode,
                )?;
            }
            // After the review seed, which carries the security policy into a
            // first workspace layer; before reconciliation, which reads the
            // seeding policy this writes.
            if let Some(preset) = &options.workspace_preset {
                preset.apply_config(env, &global_root, &orbit_root)?;
            }
            // Routines and auto-tasks are workspace-scoped, so their managed-asset
            // reconciliation happens here rather than in the global branch; fold
            // their warnings in alongside the global (skill/activity/job) ones.
            let mut managed_asset_warnings = global_result.managed_asset_warnings;
            // Routines are workspace-authored (`.orbit/routines/`, no global
            // directory), so defaults seed here rather than in the global branch.
            // Machine identity is owned by higher-level composition and
            // injected; Core never resolves it or falls back to an OS hostname.
            {
                let reconciliation = reconcile_workspace_managed_artifacts(
                    &global_root,
                    &orbit_root,
                    options.routine_seed_identity.as_ref(),
                    options
                        .workspace_base_branch
                        .as_deref()
                        .unwrap_or(DEFAULT_BASE_BRANCH),
                    false,
                )?;
                refreshed_default_routines = reconciliation
                    .actions
                    .iter()
                    .filter(|action| {
                        action.kind == "routine"
                            && matches!(
                                action.outcome,
                                ManagedArtifactOutcome::Created | ManagedArtifactOutcome::Refreshed
                            )
                    })
                    .count();
                seeded_default_auto_tasks = reconciliation
                    .actions
                    .iter()
                    .filter(|action| {
                        action.kind == "auto_task"
                            && matches!(
                                action.outcome,
                                ManagedArtifactOutcome::Created | ManagedArtifactOutcome::Refreshed
                            )
                    })
                    .count();
                managed_asset_warnings.extend(
                    reconciliation
                        .actions
                        .into_iter()
                        .filter(|action| action.outcome == ManagedArtifactOutcome::Preserved)
                        .filter_map(|action| action.detail),
                );
                // The global pass above already reconciled the host-global
                // catalogs, so a skipped manifest write there repeats here.
                for warning in reconciliation.warnings {
                    if !managed_asset_warnings.contains(&warning) {
                        managed_asset_warnings.push(warning);
                    }
                }
            }
            (
                global_result.refreshed_default_activities,
                global_result.retired_default_activities,
                global_result.refreshed_default_jobs,
                global_result.retired_default_jobs,
                managed_asset_warnings,
                global_result.refreshed_default_executors,
                global_result.refreshed_default_policies,
            )
        }
    };

    if !options.global_only {
        friction_taxonomy::ensure_default_tag_taxonomy(&orbit_root.join("frictions"))?;
    }
    // Every globally scoped default has now landed, so later runtime opens may
    // skip the reconciliation pass until this binary's asset set changes. The
    // stamp is bookkeeping, not a default: an immutable global root that needs
    // no writes must still complete init, so a denied write only costs the next
    // open another reconciliation.
    if options.global_only {
        let stamp = record_global_defaults_reconciled(&orbit_root);
        ignore_denied_implicit_bootstrap_write("global defaults stamp", &orbit_root, stamp)?;
    }

    Ok(InitResult {
        refreshed_skill_files,
        created_skills_symlink,
        created_config,
        refreshed_default_activities,
        retired_default_activities,
        refreshed_default_jobs,
        retired_default_jobs,
        managed_asset_warnings,
        refreshed_default_executors,
        refreshed_default_policies,
        refreshed_default_routines,
        seeded_default_auto_tasks,
    })
}

pub(crate) fn global_skills_dir(global_root: &Path) -> PathBuf {
    global_root.join("skills")
}

fn resolve_init_target_from_root(orbit_root: &Path) -> InitTarget {
    let orbit_root = orbit_root.to_path_buf();
    let skills_links_base = orbit_root.parent().unwrap_or(orbit_root.as_path());
    let skills_links_roots = skill_link_roots(skills_links_base);

    InitTarget {
        orbit_root,
        skills_links_roots,
    }
}

fn prepare_workspace_root_layout(
    orbit_root: &Path,
    global_root: &Path,
) -> Result<WorkspacePaths, OrbitError> {
    create_private_dir_all(orbit_root).map_err(OrbitError::from)?;
    let layout = orbit_layout_paths(orbit_root);
    ensure_workspace_dirs(&layout)?;
    remove_workspace_seeded_default_skills(orbit_root, &layout, global_root)?;
    Ok(layout)
}

fn orbit_layout_paths(orbit_root: &Path) -> WorkspacePaths {
    let repo_root = orbit_root.parent().unwrap_or(orbit_root).to_path_buf();
    WorkspacePaths::new(
        repo_root,
        orbit_root.to_path_buf(),
        orbit_root.to_path_buf(),
    )
}

fn prepare_global_root_layout(orbit_root: &Path) -> Result<WorkspacePaths, OrbitError> {
    create_private_dir_all(orbit_root).map_err(OrbitError::from)?;
    let layout = orbit_layout_paths(orbit_root);
    ensure_global_dirs(&layout)?;
    Ok(layout)
}

fn ensure_workspace_dirs(paths: &WorkspacePaths) -> Result<(), OrbitError> {
    for dir in [
        &paths.resources_dir,
        &paths.state_dir,
        &paths.audit_dir,
        &paths.job_runs_dir,
        &paths.logs_dir,
        &paths.worktrees_dir,
    ] {
        create_private_dir_all(dir).map_err(OrbitError::from)?;
    }
    Ok(())
}

/// Reap unchanged skill trees left behind under a workspace root by older
/// versions that seeded them there. A tree with edited or unknown files stays
/// intact so runtime opening cannot discard operator content.
///
/// `global_root` names the root that owns the live catalog. It is normally a
/// different path from `orbit_root`, but a `--root` scratch root makes one
/// directory serve as both, and then `<root>/skills` *is* the global catalog
/// seeded moments earlier in the same runtime open. Reaping it there deleted
/// every shipped skill on the first command after init, so the live catalog is
/// excluded from the candidate list. [ORB-10926]
fn remove_workspace_seeded_default_skills(
    orbit_root: &Path,
    paths: &WorkspacePaths,
    global_root: &Path,
) -> Result<(), OrbitError> {
    let live_catalog = global_skills_dir(global_root);
    for skills_dir in [paths.skills_dir.clone(), orbit_root.join("skills")] {
        let skills_dir = skills_dir.as_path();
        if !skills_dir.exists() || is_same_dir(skills_dir, &live_catalog) {
            continue;
        }

        for skill_id in default_skill_ids() {
            let skill_dir = skills_dir.join(skill_id);
            if is_default_skill_tree_for_root(skill_id, &skill_dir, orbit_root)? {
                remove_path_if_exists(&skill_dir)?;
            }
        }
        // Skills are never seeded into a workspace-only skills directory, so a
        // managed manifest here describes skill trees that were just removed.
        // Drop it once nothing else remains, otherwise it would keep an
        // otherwise-empty legacy workspace skills directory alive forever.
        if directory_holds_only(skills_dir, MANAGED_ASSET_MANIFEST_FILE)? {
            remove_path_if_exists(&skills_dir.join(MANAGED_ASSET_MANIFEST_FILE))?;
        }
        remove_empty_dir(skills_dir)?;
    }
    Ok(())
}

/// Whether two paths name the same existing directory. Falls back to a literal
/// comparison when either side cannot be canonicalized.
fn is_same_dir(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// Whether `dir` contains exactly one entry, named `file_name`.
fn directory_holds_only(dir: &Path, file_name: &str) -> Result<bool, OrbitError> {
    if !dir.is_dir() {
        return Ok(false);
    }
    let mut entries = fs::read_dir(dir).map_err(OrbitError::from)?;
    let Some(first) = entries.next() else {
        return Ok(false);
    };
    let first = first.map_err(OrbitError::from)?;
    Ok(first.file_name() == file_name && entries.next().is_none())
}

fn remove_empty_dir(dir: &Path) -> Result<(), OrbitError> {
    if !dir.is_dir() {
        return Ok(());
    }
    let mut entries = fs::read_dir(dir).map_err(OrbitError::from)?;
    if entries.next().is_none() {
        fs::remove_dir(dir).map_err(OrbitError::from)?;
    }
    Ok(())
}

fn ensure_global_dirs(paths: &WorkspacePaths) -> Result<(), OrbitError> {
    for dir in [
        &paths.resources_dir,
        &paths.activities_dir,
        &paths.jobs_dir,
        &paths.executors_dir,
        &paths.policies_dir,
        &global_skills_dir(&paths.orbit_dir),
    ] {
        create_private_dir_all(dir).map_err(OrbitError::from)?;
    }
    Ok(())
}

/// The task prefix a global root's task store has already minted ids under,
/// with how many, or `None` when nothing has been minted (or there is no task
/// store yet). Read-only: it never creates or migrates the store.
///
/// `orbit init` consults it before creating a machine identity. A machine with
/// no identity mints under the historical `ORB` prefix, and an identity whose
/// prefix contradicts ids already minted makes every later command fail at the
/// allocator, so init must refuse before it writes one.
pub fn allocated_task_prefix(global_root: &Path) -> Result<Option<(String, u32)>, OrbitError> {
    use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};

    let path = task_registry_path(global_root);
    if !path.exists() {
        return Ok(None);
    }
    TaskRegistryStore::open_read_only(&path)?.allocated_task_prefix()
}

/// Atomically reset only shipped defaults in an existing global Orbit root.
///
/// 1. Reject symlinks at `orbit_root`, `resources`, and every ancestor/target
///    component of the default directories; preflight writability and TOML
///    validity of `config.toml` (extracting `[machine]`).
/// 2. Seed all replacement defaults into a private staging directory under
///    `orbit_root`, rendering skill paths against the live `orbit_root`.
/// 3. Plan the swap from the staged files and the live managed-asset records,
///    naming only shipped and retired paths so operator-added files are never
///    moved.
/// 4. Swap each planned path with a backup directory, rolling back every
///    completed rename in reverse order on ANY error and preserving the backup
///    directory on disk if rollback fails.
/// 5. Update client skill links only after the swap succeeds.
fn reset_global_defaults_atomically(
    env: &orbit_common::Env,
    orbit_root: &Path,
    init_target: &InitTarget,
    options: &InitOptions,
    maintenance_guard: ExclusiveMaintenanceGuard,
) -> Result<(InitResult, Option<GlobalResetTx>), OrbitError> {
    let _ = env;
    reject_symlink_path(orbit_root, "global Orbit root")?;
    preflight_writable_dir(orbit_root, "global Orbit root")?;

    for rel in GLOBAL_DEFAULT_DIRS
        .iter()
        .chain(&["resources/.orbit-global-defaults.json", "config.toml"])
    {
        reject_symlink_ancestors_under(orbit_root, rel)?;
    }
    let resources_dir = orbit_root.join("resources");
    if fs::symlink_metadata(&resources_dir).is_ok() {
        preflight_writable_dir(&resources_dir, "resources directory")?;
    }
    for rel in GLOBAL_DEFAULT_DIRS {
        let target = orbit_root.join(rel);
        if fs::symlink_metadata(&target).is_ok() {
            preflight_writable_tree(&target)?;
        }
    }
    let config_path = orbit_root.join("config.toml");
    let preserved_machine = preflight_and_extract_machine_table(&config_path)?;

    let stage_dir = create_private_tempdir_in(orbit_root, ".reset-stage-")?;
    let backup_dir = create_private_tempdir_in(orbit_root, ".reset-backup-")?;
    let mut seeded = seed_global_defaults_into(
        stage_dir.path(),
        orbit_root,
        options.config_seed.as_ref(),
        preserved_machine.as_deref(),
        true,
    )?;
    record_global_defaults_reconciled_at(stage_dir.path(), orbit_root)?;

    let plan = plan_defaults_reset(orbit_root, stage_dir.path())?;
    let (backup_dir, swapped) =
        swap_paths_with_rollback_keep_backup(orbit_root, stage_dir.path(), backup_dir, &plan)?;
    seeded.retired_default_activities = plan.retired_activities;
    seeded.retired_default_jobs = plan.retired_jobs;
    seeded.managed_asset_warnings.extend(plan.warnings);

    let reset_tx = GlobalResetTx {
        kind: GlobalResetTxKind::Swapped {
            backup_dir: Some(backup_dir),
            swapped,
        },
        maintenance_guard: Some(maintenance_guard),
        finished: false,
    };
    let post_swap: Result<bool, OrbitError> = (|| {
        let claim = claim_root(orbit_root);
        ignore_denied_implicit_bootstrap_write("product marker", orbit_root, claim)?;
        let mut created_skills_symlink = false;
        if options.link_global_skills {
            let skill_ids = default_skill_ids();
            let skills_root = global_skills_dir(orbit_root);
            for skills_links_root in &init_target.skills_links_roots {
                created_skills_symlink |=
                    ensure_skill_links(&skills_root, &skill_ids, skills_links_root, true)?;
            }
        }
        Ok(created_skills_symlink)
    })();
    let created_skills_symlink = match post_swap {
        Ok(created) => created,
        Err(error) => {
            return Err(reset_tx.rollback(format!(
                "post-swap step during `orbit init --force` failed: {error}"
            )));
        }
    };

    Ok((
        InitResult {
            refreshed_skill_files: seeded.refreshed_skill_files,
            created_skills_symlink,
            created_config: seeded.created_config,
            refreshed_default_activities: seeded.refreshed_default_activities,
            retired_default_activities: seeded.retired_default_activities,
            refreshed_default_jobs: seeded.refreshed_default_jobs,
            retired_default_jobs: seeded.retired_default_jobs,
            managed_asset_warnings: seeded.managed_asset_warnings,
            refreshed_default_executors: seeded.refreshed_default_executors,
            refreshed_default_policies: seeded.refreshed_default_policies,
            refreshed_default_routines: 0,
            seeded_default_auto_tasks: 0,
        },
        Some(reset_tx),
    ))
}

/// Atomically wipe and re-seed an entire global Orbit root while preserving
/// the `orbit_root` directory inode and any `.generation*` entries in place so
/// OS locks are never split across inodes.
fn wipe_and_seed_global_root(
    env: &orbit_common::Env,
    orbit_root: &Path,
    init_target: &InitTarget,
    options: &InitOptions,
    maintenance_guard: ExclusiveMaintenanceGuard,
) -> Result<(InitResult, Option<GlobalResetTx>), OrbitError> {
    let _ = env;
    let parent = orbit_root.parent().ok_or_else(|| {
        OrbitError::InvalidInput(format!(
            "cannot wipe global Orbit root '{}': path has no parent directory",
            orbit_root.display()
        ))
    })?;
    let root_existed = fs::symlink_metadata(orbit_root).is_ok();
    if root_existed {
        reject_symlink_path(orbit_root, "global Orbit root")?;
        preflight_writable_dir(orbit_root, "global Orbit root")?;
        preflight_writable_dir(parent, "parent of global Orbit root")?;
        // Preflight every non-generation entry under `orbit_root`.
        for entry in fs::read_dir(orbit_root).map_err(|error| {
            OrbitError::io_with_context(
                &error,
                format!(
                    "cannot wipe global Orbit root '{}': read directory: {error}",
                    orbit_root.display()
                ),
            )
        })? {
            let entry = entry.map_err(|error| {
                OrbitError::io_with_context(
                    &error,
                    format!(
                        "cannot wipe global Orbit root '{}': read entry: {error}",
                        orbit_root.display()
                    ),
                )
            })?;
            let name = entry.file_name();
            if is_generation_entry(&name) {
                continue;
            }
            let path = entry.path();
            if !fs::symlink_metadata(&path)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false)
            {
                preflight_writable_tree(&path)?;
            }
        }
    } else {
        create_private_dir_all(parent).map_err(OrbitError::from)?;
        preflight_writable_dir(parent, "parent of global Orbit root")?;
        create_private_dir_all(orbit_root).map_err(OrbitError::from)?;
    }

    let stage_dir = create_private_tempdir_in(parent, ".orbit-wipe-stage-")?;
    let claim = claim_root(stage_dir.path());
    ignore_denied_implicit_bootstrap_write("product marker", stage_dir.path(), claim)?;
    let seeded = seed_global_defaults_into(
        stage_dir.path(),
        orbit_root,
        options.config_seed.as_ref(),
        None,
        true,
    )?;
    record_global_defaults_reconciled_at(stage_dir.path(), orbit_root)?;

    let backup_dir = create_private_tempdir_in(parent, ".orbit-wipe-backup-")?;
    // Move every non-generation entry out of `orbit_root` into `backup_dir`,
    // then move every staged entry from `stage_dir` into `orbit_root`, keeping
    // the `orbit_root` directory and `.generation*` lock inodes intact.
    let mut swapped: Vec<SwappedItem> = Vec::new();
    for entry in fs::read_dir(orbit_root).map_err(|error| {
        OrbitError::io_with_context(
            &error,
            format!(
                "cannot wipe global Orbit root '{}': list existing entries: {error}",
                orbit_root.display()
            ),
        )
    })? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                return Err(rollback_with_preserved_backup(
                    &swapped,
                    backup_dir,
                    format!(
                        "list existing entry in '{}' during `--wipe-all` failed: {error}",
                        orbit_root.display()
                    ),
                    |src, dst| fs::rename(src, dst),
                    remove_path_if_exists,
                ));
            }
        };
        let name = entry.file_name();
        if is_generation_entry(&name) {
            continue;
        }
        let live = orbit_root.join(&name);
        let backup = backup_dir.path().join(&name);
        if let Err(error) = fs::rename(&live, &backup) {
            return Err(rollback_with_preserved_backup(
                &swapped,
                backup_dir,
                format!(
                    "back up '{}' during `--wipe-all` failed: {error}",
                    live.display()
                ),
                |src, dst| fs::rename(src, dst),
                remove_path_if_exists,
            ));
        }
        swapped.push(SwappedItem {
            live,
            backup,
            had_live: true,
            installed_stage: false,
        });
    }
    let stage_entries = match fs::read_dir(stage_dir.path()) {
        Ok(entries) => entries,
        Err(error) => {
            return Err(rollback_with_preserved_backup(
                &swapped,
                backup_dir,
                format!(
                    "list staged entries for '{}' during `--wipe-all` failed: {error}",
                    orbit_root.display()
                ),
                |src, dst| fs::rename(src, dst),
                remove_path_if_exists,
            ));
        }
    };
    for entry in stage_entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                return Err(rollback_with_preserved_backup(
                    &swapped,
                    backup_dir,
                    format!("read staged entry during `--wipe-all` failed: {error}"),
                    |src, dst| fs::rename(src, dst),
                    remove_path_if_exists,
                ));
            }
        };
        let name = entry.file_name();
        let stage = stage_dir.path().join(&name);
        let live = orbit_root.join(&name);
        let backup = backup_dir.path().join(&name);
        if let Err(error) = fs::rename(&stage, &live) {
            return Err(rollback_with_preserved_backup(
                &swapped,
                backup_dir,
                format!(
                    "install staged '{}' during `--wipe-all` failed: {error}",
                    live.display()
                ),
                |src, dst| fs::rename(src, dst),
                remove_path_if_exists,
            ));
        }
        swapped.push(SwappedItem {
            live,
            backup,
            had_live: false,
            installed_stage: true,
        });
    }

    // Keep `backup_dir` alive across every remaining fallible step (skill
    // links and CLI post-init steps), rolling back on error instead of deleting
    // the previous root.
    let reset_tx = GlobalResetTx {
        kind: GlobalResetTxKind::Swapped {
            backup_dir: Some(backup_dir),
            swapped,
        },
        maintenance_guard: Some(maintenance_guard),
        finished: false,
    };
    let links_result: Result<bool, OrbitError> = (|| {
        let mut created_skills_symlink = false;
        if options.link_global_skills {
            let skill_ids = default_skill_ids();
            let skills_root = global_skills_dir(orbit_root);
            for skills_links_root in &init_target.skills_links_roots {
                created_skills_symlink |=
                    ensure_skill_links(&skills_root, &skill_ids, skills_links_root, true)?;
            }
        }
        Ok(created_skills_symlink)
    })();
    let created_skills_symlink = match links_result {
        Ok(created) => created,
        Err(error) => {
            return Err(reset_tx.rollback(format!(
                "link global skills after `--wipe-all` failed: {error}"
            )));
        }
    };

    Ok((
        InitResult {
            refreshed_skill_files: seeded.refreshed_skill_files,
            created_skills_symlink,
            created_config: seeded.created_config,
            refreshed_default_activities: seeded.refreshed_default_activities,
            retired_default_activities: seeded.retired_default_activities,
            refreshed_default_jobs: seeded.refreshed_default_jobs,
            retired_default_jobs: seeded.retired_default_jobs,
            managed_asset_warnings: seeded.managed_asset_warnings,
            refreshed_default_executors: seeded.refreshed_default_executors,
            refreshed_default_policies: seeded.refreshed_default_policies,
            refreshed_default_routines: 0,
            seeded_default_auto_tasks: 0,
        },
        Some(reset_tx),
    ))
}

fn is_generation_entry(name: &std::ffi::OsStr) -> bool {
    name.to_string_lossy().starts_with(".generation")
}

fn seed_global_defaults_into(
    target_root: &Path,
    display_root: &Path,
    config_seed: Option<&ConfigSeed>,
    preserved_machine_section: Option<&str>,
    overwrite: bool,
) -> Result<SeededGlobalDefaults, OrbitError> {
    let layout = prepare_global_root_layout(target_root)?;
    let skills_root = global_skills_dir(target_root);
    let skill_reconciliation = seed_default_skills(&skills_root, display_root, overwrite)?;
    let config_path = target_root.join("config.toml");
    let created_config = seed_default_config(&config_path, config_seed)?;
    if let Some(section) = preserved_machine_section {
        let mut content = fs::read_to_string(&config_path).map_err(|error| {
            OrbitError::io_with_context(
                &error,
                format!("read staged config '{}': {error}", config_path.display()),
            )
        })?;
        if !content.ends_with('\n') {
            content.push('\n');
        }
        content.push('\n');
        content.push_str(section);
        orbit_common::fs::io::atomic_write_text(&config_path, &content).map_err(|error| {
            OrbitError::io_with_context(
                &error,
                format!(
                    "write preserved [machine] section into '{}': {error}",
                    config_path.display()
                ),
            )
        })?;
    }

    let executor_store =
        orbit_store::FileStore::global_executor_def_store(layout.executors_dir.clone());
    let policy_store = orbit_store::FileStore::global_policy_def_store(layout.policies_dir.clone());
    let refreshed_default_executors = seed_default_executors(&executor_store, overwrite)?;
    let policy_reconciliation = seed_default_policies(&policy_store, overwrite)?;
    let activity_reconciliation = seed_default_activities(&layout.activities_dir, overwrite)?;
    let job_reconciliation = seed_default_jobs(&layout.jobs_dir, overwrite)?;
    let mut managed_asset_warnings = skill_reconciliation.warnings;
    managed_asset_warnings.extend(policy_reconciliation.warnings);
    managed_asset_warnings.extend(activity_reconciliation.warnings);
    managed_asset_warnings.extend(job_reconciliation.warnings);
    Ok(SeededGlobalDefaults {
        refreshed_skill_files: skill_reconciliation.refreshed,
        created_config,
        refreshed_default_activities: activity_reconciliation.refreshed,
        retired_default_activities: activity_reconciliation.retired,
        refreshed_default_jobs: job_reconciliation.refreshed,
        retired_default_jobs: job_reconciliation.retired,
        managed_asset_warnings,
        refreshed_default_executors,
        refreshed_default_policies: policy_reconciliation.refreshed,
    })
}

fn create_private_tempdir_in(parent: &Path, prefix: &str) -> Result<tempfile::TempDir, OrbitError> {
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(parent)
        .map_err(|error| {
            OrbitError::io_with_context(
                &error,
                format!(
                    "create staging directory under '{}': {error}",
                    parent.display()
                ),
            )
        })
}

fn preflight_and_extract_machine_table(config_path: &Path) -> Result<Option<String>, OrbitError> {
    if fs::symlink_metadata(config_path).is_err() {
        return Ok(None);
    }
    reject_symlink_path(config_path, "config.toml")?;
    preflight_writable_file(config_path, "config.toml")?;
    let raw = fs::read_to_string(config_path).map_err(|error| {
        OrbitError::io_with_context(
            &error,
            format!(
                "cannot reset defaults: read '{}': {error}",
                config_path.display()
            ),
        )
    })?;
    let parsed: toml::Table = toml::from_str(&raw).map_err(|error| {
        OrbitError::InvalidInput(format!(
            "cannot reset defaults: '{}' is not valid TOML ({error}); repair it before running \
             `orbit init --force`",
            config_path.display()
        ))
    })?;
    let Some(machine) = parsed.get("machine") else {
        return Ok(None);
    };
    let mut wrapper = toml::Table::new();
    wrapper.insert("machine".to_string(), machine.clone());
    let rendered = toml::to_string(&wrapper).map_err(|error| {
        OrbitError::InvalidInput(format!(
            "cannot reset defaults: serialize [machine] table from '{}': {error}",
            config_path.display()
        ))
    })?;
    Ok(Some(rendered))
}

/// Strip trailing `/` and `/.` markers so POSIX `lstat` / `symlink_metadata`
/// inspects the symlink itself instead of dereferencing it through a directory
/// suffix.
fn normalize_root_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir if !normalized.as_os_str().is_empty() => {}
            other => normalized.push(other.as_os_str()),
        }
    }
    if normalized.as_os_str().is_empty() {
        path.to_path_buf()
    } else {
        normalized
    }
}

#[cfg(target_os = "macos")]
fn is_macos_os_symlink(prefix: &Path) -> bool {
    let expected_target = match prefix.as_os_str().as_encoded_bytes() {
        b"/var" => Path::new("private/var"),
        b"/tmp" => Path::new("private/tmp"),
        b"/etc" => Path::new("private/etc"),
        _ => return false,
    };
    fs::read_link(prefix).is_ok_and(|target| target == expected_target)
}

#[cfg(not(target_os = "macos"))]
fn is_macos_os_symlink(_prefix: &Path) -> bool {
    false
}

/// Inspect every ancestor and leaf component along both the raw path (before
/// any `..` collapse) and the normalized path (with trailing `/` and `/.`
/// stripped), rejecting any symlink component that exists.
fn reject_symlink_path_and_ancestors_if_present(
    raw: &Path,
    normalized: &Path,
    label: &str,
) -> Result<(), OrbitError> {
    for candidate in [raw, normalized] {
        let mut current = PathBuf::new();
        for component in candidate.components() {
            match component {
                std::path::Component::CurDir => continue,
                other => current.push(other.as_os_str()),
            }
            if matches!(
                component,
                std::path::Component::RootDir | std::path::Component::Prefix(_)
            ) {
                continue;
            }
            let meta = match fs::symlink_metadata(&current) {
                Ok(meta) => meta,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Err(error) => {
                    return Err(OrbitError::io_with_context(
                        &error,
                        format!(
                            "cannot reset defaults: inspect {label} '{}': {error}",
                            current.display()
                        ),
                    ));
                }
            };
            if meta.file_type().is_symlink() && !is_macos_os_symlink(&current) {
                return Err(OrbitError::InvalidInput(format!(
                    "cannot reset defaults: {label} component '{}' is a symlink; \
                     refusing to traverse symlinks",
                    current.display()
                )));
            }
        }
    }
    Ok(())
}

fn reject_symlink_path(path: &Path, label: &str) -> Result<(), OrbitError> {
    let normalized = normalize_root_path(path);
    let meta = fs::symlink_metadata(&normalized).map_err(|error| {
        OrbitError::io_with_context(
            &error,
            format!(
                "cannot reset defaults: inspect {label} '{}': {error}",
                normalized.display()
            ),
        )
    })?;
    if meta.file_type().is_symlink() {
        return Err(OrbitError::InvalidInput(format!(
            "cannot reset defaults: {label} '{}' is a symlink; refusing to traverse symlinks",
            normalized.display()
        )));
    }
    Ok(())
}

/// Reject any symlink component strictly under `base` along `rel` (both
/// intermediate ancestors and the leaf itself). Missing tail components stop
/// inspection cleanly.
fn reject_symlink_ancestors_under(base: &Path, rel: &str) -> Result<(), OrbitError> {
    let mut current = base.to_path_buf();
    for component in Path::new(rel).components() {
        current.push(component);
        let meta = match fs::symlink_metadata(&current) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(OrbitError::io_with_context(
                    &error,
                    format!(
                        "cannot reset defaults: inspect '{}': {error}",
                        current.display()
                    ),
                ));
            }
        };
        if meta.file_type().is_symlink() {
            return Err(OrbitError::InvalidInput(format!(
                "cannot reset defaults: '{}' is a symlink; refusing to traverse symlinks",
                current.display()
            )));
        }
    }
    Ok(())
}

fn rollback_with_preserved_backup(
    swapped: &[SwappedItem],
    backup_dir: tempfile::TempDir,
    context: String,
    mut rename_fn: impl FnMut(&Path, &Path) -> std::io::Result<()>,
    mut remove_fn: impl FnMut(&Path) -> std::io::Result<()>,
) -> OrbitError {
    let mut rollback_failures = Vec::new();
    for item in swapped.iter().rev() {
        if item.installed_stage
            && let Err(error) = remove_fn(&item.live)
        {
            rollback_failures.push(format!("remove staged '{}': {error}", item.live.display()));
        }
        if item.had_live
            && let Err(error) = rename_fn(&item.backup, &item.live)
        {
            rollback_failures.push(format!(
                "restore '{}' from '{}': {error}",
                item.live.display(),
                item.backup.display()
            ));
        }
    }
    if rollback_failures.is_empty() {
        OrbitError::Io(format!("{context} (previous state restored)"))
    } else {
        let preserved = backup_dir.keep();
        OrbitError::Io(format!(
            "{context}; rollback failed and original data is preserved at '{}' (failures: {})",
            preserved.display(),
            rollback_failures.join("; ")
        ))
    }
}

fn swap_paths_with_rollback_keep_backup(
    orbit_root: &Path,
    stage_root: &Path,
    backup_dir: tempfile::TempDir,
    plan: &ResetPlan,
) -> Result<(tempfile::TempDir, Vec<SwappedItem>), OrbitError> {
    swap_paths_with_rollback_using(
        orbit_root,
        stage_root,
        backup_dir,
        plan,
        |src, dst| fs::rename(src, dst),
        remove_path_if_exists,
        create_private_dir_all,
    )
}

#[cfg(feature = "test-support")]
pub fn swap_paths_with_rollback_for_test(
    orbit_root: &Path,
    stage_root: &Path,
    backup_dir: tempfile::TempDir,
    rel_paths: &[&str],
    faults: SwapFaults,
) -> Result<(), OrbitError> {
    let plan = ResetPlan {
        install: rel_paths.iter().map(PathBuf::from).collect(),
        ..Default::default()
    };
    swap_paths_with_rollback_using(
        orbit_root,
        stage_root,
        backup_dir,
        &plan,
        faults.rename,
        remove_path_if_exists,
        faults.mkdir,
    )
    .map(|_| ())
}

fn swap_paths_with_rollback_using(
    orbit_root: &Path,
    stage_root: &Path,
    backup_dir: tempfile::TempDir,
    plan: &ResetPlan,
    mut rename_fn: impl FnMut(&Path, &Path) -> std::io::Result<()>,
    remove_fn: impl FnMut(&Path) -> std::io::Result<()>,
    mut mkdir_fn: impl FnMut(&Path) -> std::io::Result<()>,
) -> Result<(tempfile::TempDir, Vec<SwappedItem>), OrbitError> {
    let backup_root = backup_dir.path().to_path_buf();
    let mut swapped: Vec<SwappedItem> = Vec::with_capacity(plan.install.len() + plan.remove.len());

    let installs = plan.install.iter().map(|rel| (rel, true));
    let removals = plan.remove.iter().map(|rel| (rel, false));
    for (rel, install) in installs.chain(removals) {
        let live = orbit_root.join(rel);
        let stage = stage_root.join(rel);
        let backup = backup_root.join(rel);
        if let Some(parent) = backup.parent()
            && let Err(error) = mkdir_fn(parent)
        {
            return Err(rollback_with_preserved_backup(
                &swapped,
                backup_dir,
                format!(
                    "create backup directory '{}' during `orbit init --force` failed: {error}",
                    parent.display()
                ),
                rename_fn,
                remove_fn,
            ));
        }
        let had_live = fs::symlink_metadata(&live).is_ok();
        if had_live && let Err(error) = rename_fn(&live, &backup) {
            return Err(rollback_with_preserved_backup(
                &swapped,
                backup_dir,
                format!(
                    "back up '{}' during `orbit init --force` failed: {error}",
                    live.display()
                ),
                rename_fn,
                remove_fn,
            ));
        }
        let mut item = SwappedItem {
            live: live.clone(),
            backup,
            had_live,
            installed_stage: false,
        };
        if install && let Err(error) = rename_fn(&stage, &live) {
            swapped.push(item);
            return Err(rollback_with_preserved_backup(
                &swapped,
                backup_dir,
                format!(
                    "install replacement '{}' during `orbit init --force` failed: {error}",
                    live.display()
                ),
                rename_fn,
                remove_fn,
            ));
        }
        item.installed_stage = install;
        swapped.push(item);
    }
    Ok((backup_dir, swapped))
}

fn preflight_writable_tree(root: &Path) -> Result<(), OrbitError> {
    reject_symlink_path(root, "path")?;
    let meta = fs::symlink_metadata(root).map_err(|error| {
        OrbitError::io_with_context(
            &error,
            format!(
                "cannot reset '{}': inspect metadata: {error}",
                root.display()
            ),
        )
    })?;
    if !meta.is_dir() {
        return preflight_writable_file(root, "file");
    }
    preflight_writable_dir(root, "directory")?;
    let entries = fs::read_dir(root).map_err(|error| {
        OrbitError::io_with_context(
            &error,
            format!("cannot reset '{}': read directory: {error}", root.display()),
        )
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| {
            OrbitError::io_with_context(
                &error,
                format!("cannot reset '{}': read entry: {error}", root.display()),
            )
        })?;
        let path = entry.path();
        let entry_meta = fs::symlink_metadata(&path).map_err(|error| {
            OrbitError::io_with_context(
                &error,
                format!("cannot reset '{}': inspect entry: {error}", path.display()),
            )
        })?;
        if entry_meta.file_type().is_dir() {
            preflight_writable_tree(&path)?;
        }
    }
    Ok(())
}

fn preflight_writable_dir(path: &Path, label: &str) -> Result<(), OrbitError> {
    if !path_access_writable_dir(path) {
        return Err(OrbitError::Io(format!(
            "cannot reset defaults: permission denied on {label} '{}' (no write/execute access); \
             nothing was modified",
            path.display()
        )));
    }
    Ok(())
}

fn preflight_writable_file(path: &Path, label: &str) -> Result<(), OrbitError> {
    if !path_access_writable_file(path) {
        return Err(OrbitError::Io(format!(
            "cannot reset defaults: permission denied on {label} '{}' (not writable); \
             nothing was modified",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(unix)]
fn path_access_writable_dir(path: &Path) -> bool {
    path_unix_access(path, libc::W_OK | libc::X_OK)
}

#[cfg(unix)]
fn path_access_writable_file(path: &Path) -> bool {
    path_unix_access(path, libc::R_OK | libc::W_OK)
}

#[cfg(unix)]
fn path_unix_access(path: &Path, mode: libc::c_int) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c_path` is a NUL-terminated path buffer valid for the call.
    unsafe { libc::access(c_path.as_ptr(), mode) == 0 }
}

#[cfg(not(unix))]
fn path_access_writable_dir(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| !meta.permissions().readonly())
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn path_access_writable_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| !meta.permissions().readonly())
        .unwrap_or(false)
}
