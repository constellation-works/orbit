//! Open the task partition and shared persistence for one admitted role.

use orbit_common::OrbitError;
use orbit_store::maintenance::task_registry::{
    BindWorkspaceParams, RegisterWorkspaceParams, TaskRegistryStore, WorkspaceConfig,
    read_workspace_config_optional, task_registry_path, write_workspace_config,
};
use orbit_store::{CoordinatedWorkspaceBackends, Store};
use orbit_types::workspace::WorkspacePaths;
use std::path::{Path, PathBuf};

use super::stores::OrbitStores;
use crate::base::binding::{
    UNBOUND_DATA_DIR_PARTITION_ID, is_explicit_data_dir, selected_explicit_root_workspace_id,
};
use crate::stored::job_runs::JobRuns;
use crate::{Base, OrbitRuntimeRoots, Stored, WorkspaceRuntimeBinding};

/// How much state a runtime may write while it is being composed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StateAccess {
    /// An ordinary command: initializes whatever state it needs.
    Write,
    /// An observation-only command admitted to its own generation. Incidental
    /// persistence is best-effort, and it never initializes a task partition
    /// only to read it.
    ReadOnly,
    /// A read-only join of a foreign generation: no operational state writes.
    /// Tool dispatch may append audit telemetry through its separate,
    /// migration-free connection without widening these state handles.
    WriteFree,
}

impl Stored {
    pub fn open(
        base: Base,
        store: Store,
        access: StateAccess,
        task_prefix: Option<&str>,
        layout_report: orbit_store::migrate::layout::LayoutUpgradeReport,
    ) -> Result<Self, OrbitError> {
        let write_free = access == StateAccess::WriteFree;
        let paths = base.paths();
        let persistence = base.persistence();
        let global_root = &paths.global_dir;
        let binding = base.workspace_runtime_binding();
        let store = store.with_footprint_lock_modes(base.footprint_lock_modes().clone());
        let coordinated = build_v2_task_backends(
            global_root,
            paths,
            binding,
            store.clone(),
            access,
            task_prefix,
        )?;
        let task_backends = coordinated.task;
        let task_reservation_store = coordinated.reservation;
        let configured = read_workspace_config_optional(&paths.orbit_dir)?;
        let workspace_id =
            selected_explicit_root_workspace_id(global_root, &paths.orbit_dir, binding)
                .map(str::to_owned)
                .or_else(|| {
                    configured
                        .as_ref()
                        .map(|config| config.workspace_id.clone())
                })
                .unwrap_or_else(|| UNBOUND_DATA_DIR_PARTITION_ID.to_string());

        let lexical_index =
            super::stores::SearchIndex::new(persistence.semantic_db.clone(), write_free);
        let job_runs = JobRuns::shared(store.clone(), workspace_id);

        // Executors and policies are global-only. Jobs always persist run state
        // under the workspace state directory.
        let executor_def_store =
            orbit_store::FileStore::global_executor_def_store(persistence.executor_dir.clone());
        let global_policy_store =
            orbit_store::FileStore::global_policy_def_store(persistence.policy_dir.clone());
        let workspace_policy_store =
            orbit_store::FileStore::workspace_policy_def_store(paths.policies_dir.clone());
        let policy_def_store = orbit_store::FileStore::layered_policy_def_store(
            workspace_policy_store,
            global_policy_store,
        );

        let stores = OrbitStores::new(
            task_backends,
            lexical_index,
            global_root.to_path_buf(),
            task_reservation_store,
            job_runs,
            super::stores::DefStores {
                executor: executor_def_store,
                policy: policy_def_store,
            },
            store,
        );
        let mut stored = Self::new(base, stores, layout_report);
        stored.write_free = write_free;
        Ok(stored)
    }

    /// Resolve a previously registered explicit data root during composition.
    pub fn workspace_paths(
        roots: &OrbitRuntimeRoots,
        binding: Option<&WorkspaceRuntimeBinding>,
        write_free: bool,
    ) -> Result<WorkspacePaths, OrbitError> {
        let global_root = &roots.global_root;
        let workspace_root = &roots.shared_root;
        let local_root = &roots.local_root;
        // workspace_root IS the .orbit dir. A cwd checkout binding is authoritative.
        // Without one, an explicit data dir must not mint parent(orbit-dir) as a
        // synthetic repository: that root is not the workspace tasks are stored in,
        // so every consumer of `repo_root` (including the context-selector guard)
        // would validate against the wrong tree. Recover the stored checkout, and
        // if none exists keep paths inside the data dir itself.
        let repo_root = repo_root_for_runtime(global_root, workspace_root, binding, write_free)?;
        let paths = WorkspacePaths::new_with_local(
            repo_root,
            workspace_root.to_path_buf(),
            local_root.to_path_buf(),
            global_root.to_path_buf(),
        );

        Ok(paths)
    }
}

/// Resolve the task-store partition this runtime reads and writes task
/// bundles in.
///
/// The partition id is the task registry's own namespace
/// (`workspace_bindings.workspace_id`, the directory name under
/// `tasks/workspaces/`), not the workspace-registry `ws_*` id: a checkout
/// bound before `workspace init` supplied an id keeps a minted
/// `<slug>-<hash>` partition, and an unselected `--root` data directory lands
/// in [`UNBOUND_DATA_DIR_PARTITION_ID`]. An unbound write-free read from an
/// unregistered checkout is refused rather than opening the shared unbound
/// id [ORB-19676]. Only `binding.logical_workspace_id` names a
/// workspace-registry row.
fn build_v2_task_backends(
    global_root: &Path,
    paths: &WorkspacePaths,
    runtime_binding: Option<&WorkspaceRuntimeBinding>,
    store: Store,
    access: StateAccess,
    task_prefix: Option<&str>,
) -> Result<CoordinatedWorkspaceBackends, OrbitError> {
    let write_free = access == StateAccess::WriteFree;
    let registry = if write_free {
        TaskRegistryStore::open_read_only(&task_registry_path(global_root))?
    } else {
        TaskRegistryStore::open(&task_registry_path(global_root))?
    };
    // Composition hands in the machine's task prefix. Apply it on this handle
    // instead of opening the registry only to project the prefix. Read-only
    // and write-free opens do not project one: a read must not adopt a prefix,
    // and a foreign-generation join has no writable registry handle.
    if access == StateAccess::Write
        && let Some(task_prefix) = task_prefix
    {
        registry.set_task_prefix(task_prefix)?;
    }
    let config = read_workspace_config_optional(&paths.orbit_dir)?;
    // Several registered repositories may intentionally share one explicit
    // Orbit root. That root has only one compatibility config.yaml and cannot
    // represent every selected workspace. Workspace init has already created
    // each logical task-registry partition, so route directly by the selected
    // registry identity and omit a checkout-local projection that would itself
    // be shared by every repository.
    if is_explicit_data_dir(global_root, &paths.orbit_dir)
        && let Some(binding) = runtime_binding
    {
        if !write_free {
            ensure_explicit_root_task_binding(&registry, paths, binding)?;
        }
        return compose_task_backends(
            registry,
            binding.logical_workspace_id.clone(),
            store,
            access,
        );
    }
    let partition_id_hint = runtime_binding.map(|binding| binding.task_partition_id.as_str());
    // An explicit `--root` data directory is not a checkout. Binding
    // `parent(data-dir)` as `repo_root` mints a synthetic workspace (e.g.
    // `tmp-XXXXXX` for `/tmp`) that later `workspace init --force` cannot
    // reclaim. Skip that mint unless a selected checkout supplied a hint.
    if partition_id_hint.is_none() && is_explicit_data_dir(global_root, &paths.orbit_dir) {
        let partition_id = config
            .as_ref()
            .map(|config| config.workspace_id.clone())
            .unwrap_or_else(|| UNBOUND_DATA_DIR_PARTITION_ID.to_string());
        return compose_task_backends(registry, partition_id, store, access);
    }
    let configured_partition_id = config.as_ref().map(|config| config.workspace_id.as_str());
    if let (Some(hint), Some(configured)) = (partition_id_hint, configured_partition_id)
        && configured != hint
    {
        return Err(OrbitError::WorkspaceError(format!(
            "workspace binding id '{hint}' does not match configured workspace id '{configured}'"
        )));
    }
    // A checkout whose `config.yaml` identity drifted from the registry row for
    // its orbit dir still keeps its task state under the bound id. Adopt that
    // row instead of asking `bind_workspace` for the drifted id, which fails
    // closed and takes every command in the checkout down (ORB-10985). The
    // config write below reconciles the checkout identity back onto it.
    let partition_id = match registry.find_checkout_by_orbit_dir(&paths.orbit_dir)? {
        Some(bound) => {
            if configured_partition_id.is_some_and(|configured| configured != bound.partition_id) {
                tracing::warn!(
                    target: "orbit.core.bootstrap",
                    orbit_dir = %paths.orbit_dir.display(),
                    bound_partition_id = %bound.partition_id,
                    configured_partition_id = configured_partition_id,
                    "checkout identity diverged from its task-registry binding; adopting the bound partition"
                );
            }
            Some(bound.partition_id)
        }
        None => match configured_partition_id.or(partition_id_hint) {
            Some(id) => Some(id.to_string()),
            None if write_free => None,
            None => rebind_candidate_partition_id(&registry, paths)?,
        },
    };
    if write_free {
        // Host-scoped reads open through the explicit `--root` branch above
        // and never reach this fallback. A task-scoped read from an
        // unregistered checkout has no partition and must not observe the
        // shared unbound data-dir id that an unrelated explicit `--root`
        // data directory writes to, so refuse with the registration hint
        // instead of opening it [ORB-19676].
        let Some(partition_id) = partition_id else {
            return Err(OrbitError::WorkspaceError(format!(
                "current directory is not inside a registered workspace ({}); run `orbit workspace init` first or pass `--workspace <name>` or `--root <path/to/.orbit>`",
                paths.repo_root.display()
            )));
        };
        return compose_task_backends(registry, partition_id, store, access);
    }
    let binding = registry.bind_workspace(BindWorkspaceParams {
        partition_id,
        slug: workspace_slug(&paths.repo_root),
        repo_root: paths.repo_root.clone(),
        workspace_path: paths.repo_root.clone(),
        orbit_dir: paths.orbit_dir.clone(),
        repo_fingerprint: None,
    })?;
    if !write_free
        && config
            .as_ref()
            .is_none_or(|config| config.workspace_id != binding.partition_id)
        && let Err(error) = write_workspace_config(
            &paths.orbit_dir,
            &WorkspaceConfig {
                schema_version: 1,
                workspace_id: binding.partition_id.clone(),
            },
        )
    {
        // Reads must still work from a read-only mount; the identity file is
        // reconciled the next time the checkout is writable.
        if error.is_readonly_or_access_failure() {
            tracing::warn!(
                target: "orbit.core.bootstrap",
                orbit_dir = %paths.orbit_dir.display(),
                error = %error,
                "skipped incidental workspace-identity reconciliation"
            );
        } else {
            return Err(error);
        }
    }

    compose_task_backends(registry, binding.partition_id, store, access)
}

fn compose_task_backends(
    registry: TaskRegistryStore,
    workspace_id: String,
    store: Store,
    access: StateAccess,
) -> Result<CoordinatedWorkspaceBackends, OrbitError> {
    if access == StateAccess::WriteFree {
        return orbit_store::CoordinatedWorkspaceBackends::workspace_observational_backends(
            registry,
            workspace_id,
            store,
        );
    }
    // Opening the commit boundary initializes the partition: its directory,
    // lock file and journal marker. A read must not mint a partition, and an
    // absent one has no bundles and no pending commit to settle, so the
    // observation handle reads exactly the same (empty) state.
    let partition_dir = registry.workspace_partition_dir(&workspace_id)?;
    let partition_exists = partition_dir.try_exists()?;
    if access == StateAccess::ReadOnly && !partition_exists {
        return orbit_store::CoordinatedWorkspaceBackends::workspace_observational_backends(
            registry,
            workspace_id,
            store,
        );
    }
    match orbit_store::CoordinatedWorkspaceBackends::workspace_coordinated_backends(
        registry.clone(),
        workspace_id.clone(),
        store.clone(),
    ) {
        Ok(backends) => Ok(backends),
        // A partition on storage this process cannot write: the
        // setup writes are incidental, and the storage itself refuses any
        // real write, naming its path. Reads stay available, as they were
        // before the boundary existed. CLI tool dispatch can open a writable
        // runtime even for a read, so an absent partition must also open as
        // empty. A real mutation still fails when it tries to write there.
        Err(error) if error.is_readonly_or_access_failure() => {
            tracing::warn!(
                target: "orbit.core.bootstrap",
                partition_dir = %partition_dir.display(),
                error = %error,
                "skipped incidental task-partition coordination setup; opening it observationally"
            );
            orbit_store::CoordinatedWorkspaceBackends::workspace_observational_backends(
                registry,
                workspace_id,
                store,
            )
        }
        Err(error) => Err(error),
    }
}

/// Recreate the selected checkout's task-registry binding after its index was
/// lost. An explicit root has no checkout-local bootstrap path, so the
/// registry binding supplied by the workspace catalog is the authoritative
/// identity to restore.
fn ensure_explicit_root_task_binding(
    registry: &TaskRegistryStore,
    paths: &WorkspacePaths,
    binding: &WorkspaceRuntimeBinding,
) -> Result<(), OrbitError> {
    if registry
        .find_workspace_binding(&binding.logical_workspace_id)?
        .is_some()
    {
        return Ok(());
    }
    // Like `workspace init`, a follow-on workspace sharing this root restores
    // only its logical partition: the root's one orbit-dir row already belongs
    // to the first checkout restored after the registry was lost.
    if registry
        .find_checkout_by_orbit_dir(&paths.orbit_dir)?
        .is_some()
    {
        registry.register_workspace(RegisterWorkspaceParams {
            partition_id: binding.logical_workspace_id.clone(),
            slug: workspace_slug(&binding.repo_root),
            repo_fingerprint: None,
        })?;
        return Ok(());
    }

    registry.bind_workspace(BindWorkspaceParams {
        partition_id: Some(binding.logical_workspace_id.clone()),
        slug: workspace_slug(&binding.repo_root),
        repo_root: binding.repo_root.clone(),
        workspace_path: binding.repo_root.clone(),
        orbit_dir: paths.orbit_dir.clone(),
        repo_fingerprint: None,
    })?;
    Ok(())
}

fn rebind_candidate_partition_id(
    registry: &TaskRegistryStore,
    paths: &WorkspacePaths,
) -> Result<Option<String>, OrbitError> {
    let candidates =
        registry.find_rebind_candidates(&paths.repo_root, &paths.repo_root, &paths.orbit_dir)?;
    match candidates.as_slice() {
        [] => Ok(None),
        [candidate] => Ok(Some(candidate.partition_id.clone())),
        _ => Err(OrbitError::WorkspaceError(format!(
            "workspace config is missing and multiple task artifact bindings match '{}'; restore .orbit/config.yaml or choose a workspace binding",
            paths.orbit_dir.display()
        ))),
    }
}

/// Resolve `paths.repo_root` for this runtime open.
///
/// Repo-local `.orbit` directories still fall back to their parent. Explicit
/// `--root` data directories do not: `parent(data-dir)` is not a checkout.
fn repo_root_for_runtime(
    global_root: &Path,
    workspace_root: &Path,
    binding: Option<&WorkspaceRuntimeBinding>,
    write_free: bool,
) -> Result<PathBuf, OrbitError> {
    if let Some(binding) = binding {
        return Ok(binding.repo_root.clone());
    }
    if is_explicit_data_dir(global_root, workspace_root) {
        if let Some(repo_root) = stored_checkout_repo_root(global_root, workspace_root, write_free)?
        {
            return Ok(repo_root);
        }
        return Ok(workspace_root.to_path_buf());
    }
    Ok(workspace_root
        .parent()
        .unwrap_or(workspace_root)
        .to_path_buf())
}

/// Checkout `repo_root` for the workspace this explicit data dir already
/// stores tasks in (`config.yaml`), when a machine-local checkout exists.
fn stored_checkout_repo_root(
    global_root: &Path,
    workspace_root: &Path,
    write_free: bool,
) -> Result<Option<PathBuf>, OrbitError> {
    let Some(config) = read_workspace_config_optional(workspace_root)? else {
        return Ok(None);
    };
    let registry = if write_free {
        TaskRegistryStore::open_read_only(&task_registry_path(global_root))?
    } else {
        TaskRegistryStore::open(&task_registry_path(global_root))?
    };
    if let Some(checkout) = registry.find_workspace_checkout(&config.workspace_id)? {
        return Ok(Some(checkout.repo_root));
    }
    Ok(registry
        .find_checkout_by_orbit_dir(workspace_root)?
        .map(|checkout| checkout.repo_root))
}

fn workspace_slug(repo_root: &Path) -> String {
    repo_root
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("workspace")
        .to_string()
}
