use orbit_common::OrbitError;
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
use crate::bootstrap::global_defaults::{
    global_defaults_are_current, record_global_defaults_reconciled,
};
use crate::bootstrap::policy::seed_default_policies;
use crate::runtime::resolve_global_root;
use crate::unit::executor::seed_default_executors;
use crate::unit::managed_asset::MANAGED_ASSET_MANIFEST_FILE;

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
    pub force: bool,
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

#[derive(Debug, Clone)]
struct InitTarget {
    orbit_root: PathBuf,
    skills_links_roots: Vec<PathBuf>,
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

/// Initialize the global `~/.orbit/` root. Always targets `~/.orbit/`
/// regardless of cwd, unless `--root` override is provided.
pub fn init_global(
    env: &orbit_common::Env,
    root_override: Option<&Path>,
    options: InitOptions,
) -> Result<InitResult, OrbitError> {
    let global_root = match root_override {
        Some(root) => root.to_path_buf(),
        None => resolve_global_root(env)?,
    };
    init_workspace_at_root(
        env,
        &global_root,
        InitOptions {
            global_only: true,
            link_global_skills: true,
            ..options
        },
    )
}

pub fn init_workspace_at_root(
    env: &orbit_common::Env,
    orbit_root: &Path,
    options: InitOptions,
) -> Result<InitResult, OrbitError> {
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
    validate_roots(&[&orbit_root])?;
    if let Some(global_root) = workspace_global_root.as_deref() {
        validate_roots(&[global_root])?;
    }
    if options.force {
        remove_path_if_exists(&orbit_root)?;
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
            // operator-added policy rules and profiles. Passing `options.force`
            // keeps ordinary init on the policy merge path; `--force` still
            // resets both by deleting the root first.
            let refreshed_default_executors =
                seed_default_executors(&executor_store, options.force)?;
            let policy_reconciliation = seed_default_policies(&policy_store, options.force)?;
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
