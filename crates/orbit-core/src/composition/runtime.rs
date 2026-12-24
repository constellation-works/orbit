//! Runtime composition: root resolution, runtime construction and configuration
//! initialization for [`Run`].

use orbit_common::fs::generation::{
    Access, GenerationGuard, ParticipantRequest, ParticipantRole, process_handover,
    process_participation,
};
use orbit_common::{EnvSnapshot, OrbitError};
use orbit_config::{ConfigRoots, ResolvedConfig};
use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
use orbit_store::migrate::{compiled_compatibility, layout};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::Opening;
use crate::app::workspace::validate_roots;
use crate::bootstrap::global_defaults::global_defaults_are_current;
use crate::bootstrap::init;
use crate::bootstrap::installed_binary::verify_installed_binary_keeps_state;
use crate::bootstrap::policy::seed_default_policies;
use crate::bootstrap::task_migration::apply_configured_id_start;
use crate::bootstrap::workspace_authority::{
    AUTHORITY_RECORD, admit_workspace_layout_authority,
    verify_workspace_layout_authority as verify_bootstrap_workspace_layout_authority,
};
use crate::runtime::StoreHost;
#[cfg(target_os = "macos")]
use crate::runtime::run_input::managed_dispatch_context_from_env;
use crate::runtime::run_input::managed_run_context_from_env;
use crate::runtime::{
    Base, OrbitRuntimeRoots, ResolvedOrbitRoots, Run, RuntimeConfigLoader, StateAccess, Stored,
    WorkspaceRootHint, WorkspaceRuntimeBinding, resolve_bootstrap_roots_with_hint,
    resolve_global_root, resolve_initialize_roots, resolve_initialize_roots_with_hint,
};
use crate::unit::authority_ledger::AUTHORITY_LEDGER;

/// Directories that binaries from before layout versioning kept workspace state
/// in, relative to the data directory, and later ones moved or dropped. No
/// setup step creates them, so anything in one is old state.
///
/// Records that repositories commit, such as `adrs` and `learnings`, are not
/// here: a fresh clone has them without orbit ever having run on it.
const OLDER_STATE_DIRS: [&str; 8] = [
    "audit",
    "diagnostics",
    "graph",
    "jobs/runs",
    "knowledge",
    "runs",
    "scoreboard",
    "worktrees",
];

/// Whose workspace layout an open answers for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LayoutScope {
    /// The workspace under the shared root: an open that is not write-free
    /// admits and applies its pending layout upgrades.
    Workspace,
    /// No workspace: a host read that selected no checkout names the global
    /// root as its shared root, which layout upgrades are not meant for.
    Host,
}

pub fn initialize(env: &EnvSnapshot) -> Result<Run, OrbitError> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let roots = resolve_roots_for_cwd(env, &cwd, None)?;
    initialize_from_resolved_roots(env, roots, None)
}

pub fn initialize_from_resolved_roots(
    env: &EnvSnapshot,
    roots: OrbitRuntimeRoots,
    binding: Option<WorkspaceRuntimeBinding>,
) -> Result<Run, OrbitError> {
    Opening::initialize(env, roots, binding, None)?.into_run()
}

/// Whether another process owns the stores under `global_root`: the host of
/// the agent's run this process runs inside, or the host that spawned the
/// confined plugin backend it descends from ([`StoreHost`]).
pub(crate) fn host_owns_stores(env: &EnvSnapshot, global_root: &Path) -> bool {
    StoreHost::of(env, global_root).is_some()
}

/// Refuse a workspace layout upgrade that `global_root`'s generation authority
/// does not protect, or a layout or store schema migration the installed orbit
/// could not keep using, without writing anything.
///
/// Command surfaces call this before their own incidental writes; runtime
/// composition repeats it before bootstrap and records the authority.
pub fn verify_workspace_layout_authority(
    env: &EnvSnapshot,
    global_root: &Path,
    shared_root: &Path,
) -> Result<(), OrbitError> {
    verify_bootstrap_workspace_layout_authority(
        env,
        global_root,
        shared_root,
        super::store_opener(),
    )
}

/// Initialize defaults before a write-capable command.
pub(super) fn bootstrap(env: &EnvSnapshot, roots: &OrbitRuntimeRoots) -> Result<(), OrbitError> {
    validate_roots(&[&roots.global_root, &roots.shared_root, &roots.local_root])?;
    // Another process owns these roots, beside a run's broker or below a
    // confined plugin backend: nothing here initializes or migrates them,
    // and the open below is write-free.
    if host_owns_stores(env, &roots.global_root) {
        return Ok(());
    }
    // Library consumers must also refuse before bootstrap can migrate or
    // reconcile resources under a participating persistent CLI/MCP client.
    let generation = pin_executable_generation(env, &roots.global_root, false)?;
    if !generation.joined_foreign_generation() {
        // The workspace's clients may participate in another authority:
        // refuse before bootstrap writes under them [ORB-20244].
        verify_workspace_layout_authority(env, &roots.global_root, &roots.shared_root)?;
    }
    init::ensure_orbit_root_initialized(env, &roots.global_root, &roots.shared_root)?;
    Ok(())
}

pub fn resolve_roots_for_cwd(
    env: &EnvSnapshot,
    cwd: &Path,
    root_override: Option<&Path>,
) -> Result<OrbitRuntimeRoots, OrbitError> {
    roots_from_resolved(
        env,
        resolve_initialize_roots(env, cwd, root_override)?,
        has_explicit_root_override(root_override, env),
    )
}

pub fn resolve_roots_for_cwd_with_hint(
    env: &EnvSnapshot,
    cwd: &Path,
    root_override: Option<&Path>,
    hint: Option<&WorkspaceRootHint>,
) -> Result<OrbitRuntimeRoots, OrbitError> {
    roots_from_resolved(
        env,
        resolve_initialize_roots_with_hint(env, cwd, root_override, hint)?,
        has_explicit_root_override(root_override, env),
    )
}

pub fn resolve_bootstrap_roots_for_cwd_with_hint(
    env: &EnvSnapshot,
    cwd: &Path,
    root_override: Option<&Path>,
    hint: Option<&WorkspaceRootHint>,
) -> Result<OrbitRuntimeRoots, OrbitError> {
    roots_from_resolved(
        env,
        resolve_bootstrap_roots_with_hint(env, cwd, root_override, hint)?,
        has_explicit_root_override(root_override, env),
    )
}

pub fn from_resolved_roots(
    env: &EnvSnapshot,
    global_root: &Path,
    shared_root: &Path,
    local_root: &Path,
) -> Result<Run, OrbitError> {
    let roots = OrbitRuntimeRoots {
        global_root: global_root.to_path_buf(),
        shared_root: shared_root.to_path_buf(),
        local_root: local_root.to_path_buf(),
    };
    Opening::unbound(env, &roots, None)?.into_run()
}

/// Join `root`'s generation before bootstrap, in the role and with the
/// handover capability this process already joined with (a plain command
/// otherwise). See [`pin_executable_generation_as`].
pub fn pin_executable_generation(
    env: &EnvSnapshot,
    root: &Path,
    read_only: bool,
) -> Result<GenerationGuard, OrbitError> {
    let role = process_participation().map_or(ParticipantRole::Command, |(_, role)| role);
    pin_executable_generation_as(env, root, read_only, role, process_handover())
}

/// Join `root`'s generation before bootstrap under
/// `compatibility-generation-v2`: any build whose store schema, workspace
/// layout and feature schemas are compatible with the live participants is
/// admitted, whatever its executable digest. A read-only caller that meets a
/// v1-owned generation still joins it when the compiled store schema equals
/// the store's current schema.
///
/// `handover` is the resume capability this process hands over with when a
/// candidate is renamed over its executable, if it can; an updater admitting
/// that candidate then admits beside it.
pub fn pin_executable_generation_as(
    env: &EnvSnapshot,
    root: &Path,
    read_only: bool,
    role: ParticipantRole,
    handover: Option<&str>,
) -> Result<GenerationGuard, OrbitError> {
    let access = if read_only {
        Access::ReadOnly
    } else {
        Access::Write
    };
    GenerationGuard::for_process(
        env,
        root,
        ParticipantRequest {
            identity: &compiled_compatibility(),
            role,
            handover,
            access,
            in_activity: managed_run_context_from_env(env),
        },
        || super::open_store_read_only(&root.join("orbit.db"))?.schema_version(),
    )
}

pub(super) fn prepare(
    env: &EnvSnapshot,
    roots: &OrbitRuntimeRoots,
    binding: Option<WorkspaceRuntimeBinding>,
    access: StateAccess,
    task_prefix: Option<&str>,
    scope: LayoutScope,
) -> Result<Opening, OrbitError> {
    let global_root = &roots.global_root;
    let shared_root = &roots.shared_root;
    validate_roots(&[global_root, shared_root, &roots.local_root])?;
    // Where another process owns the stores every open is write-free,
    // whatever the command asked for: that host records this process's calls
    // from its reports. A command aimed at a root proven apart from a run's
    // reaches here without the broker's address.
    let access = if host_owns_stores(env, global_root) {
        StateAccess::WriteFree
    } else {
        access
    };
    let generation = pin_executable_generation(env, global_root, access != StateAccess::Write)?;
    let access = if generation.joined_foreign_generation() {
        StateAccess::WriteFree
    } else {
        access
    };
    let write_free = access == StateAccess::WriteFree;
    let authority = match scope {
        _ if write_free => None,
        LayoutScope::Workspace => Some(admit_workspace_layout_authority(
            env,
            global_root,
            shared_root,
            super::store_opener(),
        )?),
        LayoutScope::Host => {
            // The host store can still migrate on this open.
            verify_installed_binary_keeps_state(env, global_root, None, super::store_opener())?;
            None
        }
    };
    // A host read selects no workspace, so it neither reads nor refuses the
    // layout stamp under `shared_root` (the global root).
    let layout_report = match scope {
        LayoutScope::Workspace => observe_or_upgrade_layout(shared_root, write_free)?,
        LayoutScope::Host => orbit_store::migrate::layout::LayoutUpgradeReport::default(),
    };
    // The admission recorded the authority before the layout changed and
    // fenced other first adoptions until now.
    drop(authority);
    let runtime_config = if write_free {
        ResolvedConfig::load(env, &ConfigRoots::new(global_root, shared_root))?
    } else {
        prepare_resolved_config(env, global_root, shared_root)?
    };
    let config_loader = runtime_config_loader(env.clone(), global_root, shared_root);

    if access == StateAccess::Write {
        init::refresh_workspace_catalog_copies_on_open(global_root, shared_root);
    }
    // Explicit data directories can need a registry lookup. Resolve the checkout
    // and authenticated process binding before handing plain values to Base.
    let paths = Stored::workspace_paths(roots, binding.as_ref(), write_free)?;
    let worker = Run::current_worker_invocation(env, global_root)?;
    let base = Base::open(
        paths,
        env,
        binding,
        &runtime_config,
        config_loader,
        worker,
        None,
    )?;
    Ok(Opening::new(
        base,
        access,
        layout_report,
        task_prefix,
        runtime_config.tasks_id_start,
    ))
}

pub(super) fn runtime_config_loader(
    env: EnvSnapshot,
    global_root: &Path,
    shared_root: &Path,
) -> RuntimeConfigLoader {
    let global_root = global_root.to_path_buf();
    let shared_root = shared_root.to_path_buf();
    Arc::new(move || ResolvedConfig::load(&env, &ConfigRoots::new(&global_root, &shared_root)))
}

/// The warning for the first migration an existing installation still owes:
/// the workspace layout, the task registry, then the host store. State that
/// was never created owes none, and a state that cannot be probed is left for
/// the open itself to report.
pub(super) fn pending_migration(roots: &OrbitRuntimeRoots) -> Option<String> {
    let shared_root = &roots.shared_root;
    let compiled = compiled_compatibility();
    // Look for used state before the stamp. A concurrent first open stamps the
    // layout before it stores anything else, so the opposite order could take
    // its new state for an unversioned workspace.
    let used = holds_used_state(shared_root);
    if (used || layout::layout_ever_stamped(shared_root))
        && layout::current_layout_version(shared_root)
            .is_ok_and(|current| current < layout::SUPPORTED_LAYOUT_VERSION)
    {
        return Some(pending_warning("workspace layout"));
    }
    let registry = task_registry_path(&roots.global_root);
    if registry.exists()
        && TaskRegistryStore::open_read_only(&registry).map_or_else(
            |error| error.owes_writable_store_open(),
            |registry| registry.owes_migration(),
        )
    {
        return Some(pending_warning("task registry"));
    }
    let store = roots.global_root.join("orbit.db");
    if store.exists()
        && super::open_store_read_only(&store)
            .and_then(|store| store.schema_version())
            .is_ok_and(|version| version < compiled.store_schema.version)
    {
        return Some(pending_warning("host store"));
    }
    None
}

/// Whether an orbit binary has stored workspace state under `shared_root`, so
/// a missing layout stamp means a workspace from before layout versioning and
/// not a root that was never used.
///
/// `orbit workspace init` does not stamp the layout. What it leaves in a root
/// that was never opened does not count: empty directories, and in the three
/// directories it fills, locks and the names excluded below. A directory that
/// cannot be read counts as used, so the report then writes nothing.
fn holds_used_state(shared_root: &Path) -> bool {
    let holds = |dir: &str, counts: fn(&str) -> bool| holds_entry(&shared_root.join(dir), counts);
    // Logs and the generation authority can precede the first stamp.
    let state = holds("state", |name| {
        !is_lock_or_hidden(name)
            && name != "logs"
            && ![AUTHORITY_RECORD, AUTHORITY_LEDGER].contains(&format!("state/{name}").as_str())
    });
    // An explicit root keeps the task registry beside its tasks.
    let tasks = holds("tasks", |name| {
        !is_lock_or_hidden(name) && !name.starts_with("index.sqlite")
    });
    let frictions = holds("frictions", |name| {
        !is_lock_or_hidden(name) && name != "tags.yaml"
    });
    state || tasks || frictions || OLDER_STATE_DIRS.iter().any(|dir| holds(dir, |_| true))
}

fn is_lock_or_hidden(name: &str) -> bool {
    name.starts_with('.') || name.ends_with(".lock")
}

/// Whether `dir` has an entry `counts` accepts that is not an empty directory.
fn holds_entry(dir: &Path, counts: fn(&str) -> bool) -> bool {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => return error.kind() != std::io::ErrorKind::NotFound,
    };
    entries.into_iter().any(|entry| {
        let Ok(entry) = entry else { return true };
        counts(&entry.file_name().to_string_lossy())
            && (!entry.file_type().is_ok_and(|kind| kind.is_dir())
                || holds_entry(&entry.path(), |_| true))
    })
}

fn pending_warning(subject: &str) -> String {
    format!(
        "a {subject} migration is pending and this report left it unapplied; \
         run `orbit migrate --confirm` to apply it"
    )
}

fn observe_or_upgrade_layout(
    shared_root: &Path,
    write_free: bool,
) -> Result<orbit_store::migrate::layout::LayoutUpgradeReport, OrbitError> {
    if write_free {
        let current = orbit_store::migrate::layout::current_layout_version(shared_root)?;
        if current < orbit_store::migrate::layout::SUPPORTED_LAYOUT_VERSION {
            return Ok(orbit_store::migrate::layout::LayoutUpgradeReport {
                from_version: current,
                to_version: current,
                applied: Vec::new(),
                forward_compatible: None,
            });
        }
    }
    match orbit_store::migrate::layout::upgrade_workspace_layout(shared_root) {
        Ok(report) => Ok(report),
        Err(error) if error.is_readonly_or_access_failure() => {
            tracing::warn!(
                target: "orbit.core.bootstrap",
                root = %shared_root.display(),
                error = %error,
                "skipped incidental workspace layout persistence"
            );
            Ok(orbit_store::migrate::layout::LayoutUpgradeReport::default())
        }
        Err(error) => Err(error),
    }
}

pub(super) fn apply_id_start(global_root: &Path, start: Option<u32>) -> Result<(), OrbitError> {
    if let Some(start) = start
        && let Err(error) = apply_configured_id_start(global_root, start)
    {
        if error.is_readonly_or_access_failure() {
            tracing::warn!(
                target: "orbit.core.bootstrap",
                root = %global_root.display(),
                error = %error,
                "skipped incidental task allocator bootstrap persistence"
            );
        } else {
            return Err(error);
        }
    }
    Ok(())
}

pub(super) fn prepare_resolved_config(
    env: &EnvSnapshot,
    global_root: &Path,
    workspace_root: &Path,
) -> Result<ResolvedConfig, OrbitError> {
    let resolved = ResolvedConfig::load(env, &ConfigRoots::new(global_root, workspace_root))?;
    // Not every runtime open bootstraps its global root: opening a registered
    // checkout or an observation-only runtime goes straight to composition, so
    // the shipped default policy is seeded here. `policy_dir` is derived from
    // the global root and cannot be relocated by config, so the same stamp that
    // lets bootstrap skip reconciliation settles this seed too — a root already
    // reconciled by this binary carries the policy.
    if !global_defaults_are_current(global_root) {
        let global_policy_store = orbit_store::FileStore::global_policy_def_store(
            resolved.persistence.policy_dir.clone(),
        );
        if let Err(error) = seed_default_policies(&global_policy_store, false) {
            if error.is_readonly_or_access_failure() {
                tracing::warn!(
                    target: "orbit.core.bootstrap",
                    root = %global_root.display(),
                    error = %error,
                    "skipped incidental default-policy persistence"
                );
            } else {
                return Err(error);
            }
        }
    }
    Ok(resolved)
}

fn roots_from_resolved(
    env: &EnvSnapshot,
    resolved: ResolvedOrbitRoots,
    pin_global_to_shared: bool,
) -> Result<OrbitRuntimeRoots, OrbitError> {
    let global_root = if pin_global_to_shared {
        resolved.shared_root.clone()
    } else {
        resolve_global_root(env)?
    };
    Ok(OrbitRuntimeRoots {
        global_root,
        shared_root: resolved.shared_root,
        local_root: resolved.local_root,
    })
}

fn has_explicit_root_override(root_override: Option<&Path>, env: &EnvSnapshot) -> bool {
    if root_override.is_some() {
        return true;
    }
    let env_override = env
        .orbit_root()
        .and_then(OsStr::to_str)
        .is_some_and(|value| !value.trim().is_empty());
    #[cfg(target_os = "macos")]
    if env_override
        && managed_dispatch_context_from_env(env)
        && env
            .orbit_registry_root()
            .and_then(OsStr::to_str)
            .is_some_and(|value| !value.trim().is_empty())
    {
        // The sandbox may not create a generation record under the selected
        // workspace `.orbit`. Keep global stores and their generation pin on
        // the host registry while ORBIT_ROOT selects shared/local state.
        return false;
    }
    env_override
}
