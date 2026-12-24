use orbit_common::OrbitError;
use orbit_common::fs::io::{atomic_write_text, with_exclusive_file_lock};
use orbit_types::workspace::WorkspaceRegistry;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::{
    WorkspaceRegistryMachineContext, parse_workspace_registry, validate_workspace_registry,
};
use crate::{MachineIdentityState, inspect_machine_identity};

pub use orbit_common::fs::path::global_orbit_dir;

const REGISTRY_FILE_NAME: &str = "workspaces.json";

/// A validated registry snapshot that has not performed any maintenance write.
#[derive(Debug)]
pub struct ReadOnlyRegistryLoad {
    pub registry: WorkspaceRegistry,
    pub migration_required: bool,
}

/// Maintenance policy for a filesystem-validated workspace registry load.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkspaceValidationMode {
    /// Validate only in memory; create no lock and persist no migrations.
    ReadOnly,
    /// Keep checkout status in memory, but persist schema migrations as the
    /// ordinary registry loader does.
    InMemory,
    /// Persist migrations and changed checkout statuses under the registry lock.
    Persist,
    /// Persist migrations, but ignore a failed checkout-status save. Load,
    /// migration, and lock failures still propagate to the caller.
    BestEffort,
}

/// A parsed registry together with the validated path it was read from, so a
/// migrating caller writes back to exactly the file it read. The path is
/// `None` only when the global root does not exist yet, which also means no
/// migration can be pending.
struct RegistrySnapshot {
    load: ReadOnlyRegistryLoad,
    path: Option<PathBuf>,
}

impl From<&MachineIdentityState> for WorkspaceRegistryMachineContext {
    /// Only a complete identity contributes validation facts; an uninitialized
    /// machine validates as a standalone installation.
    fn from(identity: &MachineIdentityState) -> Self {
        Self {
            machine_id: identity.id().map(ToOwned::to_owned),
        }
    }
}

/// Load a registry and validate local checkout status against the filesystem.
///
/// Missing checkout roots mark active workspaces invalid; restored roots
/// reactivate invalid workspaces. Checkoutless records keep their catalog
/// status. Persistent modes avoid locking an unchanged snapshot, and re-read
/// under the lock before saving so concurrent registrations are preserved.
pub fn load_validated_registry_from(
    path: &Path,
    mode: WorkspaceValidationMode,
) -> Result<WorkspaceRegistry, OrbitError> {
    load_validated_registry_with_context(path, mode, registry_machine_context)
}

/// [`load_validated_registry_from`] with an already-classified machine identity,
/// avoiding another global-config read during selector resolution.
pub fn load_validated_registry_from_with_machine(
    path: &Path,
    mode: WorkspaceValidationMode,
    identity: &MachineIdentityState,
) -> Result<WorkspaceRegistry, OrbitError> {
    load_validated_registry_with_context(path, mode, |_| Ok(identity.into()))
}

fn load_validated_registry_with_context(
    path: &Path,
    mode: WorkspaceValidationMode,
    context_for: impl Fn(&Path) -> Result<WorkspaceRegistryMachineContext, OrbitError>,
) -> Result<WorkspaceRegistry, OrbitError> {
    if mode == WorkspaceValidationMode::InMemory {
        let mut registry =
            load_registry_from_with_context_and_writer(path, context_for, write_registry)?;
        super::validate_workspaces(&mut registry);
        return Ok(registry);
    }

    let loaded = read_registry_snapshot(path, &context_for)?.load;
    let migration_required = loaded.migration_required;
    let mut registry = loaded.registry;
    let changed = super::validate_workspaces(&mut registry);
    if mode == WorkspaceValidationMode::ReadOnly || (!migration_required && !changed) {
        return Ok(registry);
    }

    match with_registry_lock(path, || {
        let mut registry =
            load_registry_from_with_context_and_writer(path, context_for, write_registry)?;
        if super::validate_workspaces(&mut registry) {
            let saved = save_registry_to(&registry, path);
            if mode != WorkspaceValidationMode::BestEffort {
                saved?;
            }
        }
        Ok(registry)
    }) {
        Ok(registry) => Ok(registry),
        // BestEffort selector resolution must survive a read-only global root:
        // when only checkout liveness changed (no migration), the in-memory
        // registry is already valid, so a lock that cannot be created on
        // EROFS/EACCES falls back to it. Persist and pending migrations stay
        // fail-closed, and writable registries still take the lock above.
        Err(error)
            if mode == WorkspaceValidationMode::BestEffort
                && !migration_required
                && error.is_readonly_or_access_failure() =>
        {
            Ok(registry)
        }
        Err(error) => Err(error),
    }
}

/// Return the path to the machine-global workspace registry resolved from `env`.
pub fn registry_path(env: &orbit_common::EnvSnapshot) -> Result<PathBuf, OrbitError> {
    Ok(registry_path_for(&global_orbit_dir(env)?))
}

/// Return the workspace registry path under an already-resolved global root.
pub fn registry_path_for(global_root: &Path) -> PathBuf {
    global_root.join(REGISTRY_FILE_NAME)
}

/// Return the mtime and length of a registry after validating its selected
/// root and fixed file name. A missing root, missing registry, invalid path, or
/// symlinked registry has no fingerprint.
pub fn registry_file_fingerprint(path: &Path) -> Option<(SystemTime, u64)> {
    let path = validated_registry_path_if_root_exists(path).ok()??;
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.modified().ok()?, metadata.len()))
}

/// Load the machine-global workspace registry resolved from `env`.
pub fn load_registry(env: &orbit_common::EnvSnapshot) -> Result<WorkspaceRegistry, OrbitError> {
    load_registry_from(&registry_path(env)?)
}

/// Run `op` while holding the exclusive lock for the registry at `path`.
///
/// `load_registry_from` protects its maintenance writes and `save_registry_to`
/// is atomic on its own, but a caller that loads, edits, and saves is not:
/// two such callers (the
/// scheduled sweep validating checkouts, `orbit workspace init` registering a
/// new one) interleave, and the second save silently drops the first one's
/// edit. Wrap the whole read-modify-write in this. The owning runtime must
/// initialize the selected global root before taking this lock; lock acquisition
/// never creates a directory from its path argument.
pub fn with_registry_lock<T>(
    path: &Path,
    op: impl FnOnce() -> Result<T, OrbitError>,
) -> Result<T, OrbitError> {
    let path = validated_registry_path(path)?;
    with_exclusive_file_lock(&path, "workspace registry", op)
}

/// Load, migrate, and validate a registry from an explicit path.
///
/// Migration re-reads and persists under [`with_registry_lock`], preserving
/// concurrent registrations. Already-current registries need no lock. The lock
/// is re-entrant, so callers can hold it across a larger read-modify-write.
pub fn load_registry_from(path: &Path) -> Result<WorkspaceRegistry, OrbitError> {
    load_registry_from_with_writer(path, write_registry)
}

/// [`load_registry_from`] for a caller that already classified this machine's
/// identity. A runtime open needs that classification for itself, so threading
/// it here resolves the global config once per invocation instead of once more
/// per registry load [DANI-10371].
pub fn load_registry_from_with_machine(
    path: &Path,
    identity: &MachineIdentityState,
) -> Result<WorkspaceRegistry, OrbitError> {
    load_registry_from_with_context_and_writer(path, |_| Ok(identity.into()), write_registry)
}

/// Load and validate a registry without creating a lock or persisting migrations.
///
/// Callers that only inspect current registry data can use the returned snapshot
/// directly. A caller that sees `migration_required` must re-read and migrate
/// while holding [`with_registry_lock`] before it performs maintenance.
pub fn load_registry_from_read_only(path: &Path) -> Result<ReadOnlyRegistryLoad, OrbitError> {
    Ok(read_registry_snapshot(path, registry_machine_context)?.load)
}

pub(crate) fn load_registry_from_with_writer(
    path: &Path,
    writer: impl FnOnce(&WorkspaceRegistry, &Path) -> Result<(), OrbitError>,
) -> Result<WorkspaceRegistry, OrbitError> {
    load_registry_from_with_context_and_writer(path, registry_machine_context, writer)
}

// Shared context-aware persistence boundary. Crate visibility supports fault
// injection and deterministic interleaving between reading bytes and resolving
// their machine context, without altering the public loader contract.
pub(crate) fn load_registry_from_with_context_and_writer(
    path: &Path,
    context_for: impl Fn(&Path) -> Result<WorkspaceRegistryMachineContext, OrbitError>,
    writer: impl FnOnce(&WorkspaceRegistry, &Path) -> Result<(), OrbitError>,
) -> Result<WorkspaceRegistry, OrbitError> {
    let snapshot = read_registry_snapshot(path, &context_for)?;
    if !snapshot.load.migration_required {
        return Ok(snapshot.load.registry);
    }
    with_registry_lock(path, || {
        let current = read_registry_snapshot(path, context_for)?;
        persist_migration(current, writer)
    })
}

/// Validate `path` once, then read and parse the registry under it with the
/// machine facts `context_for` supplies. The context is resolved after the
/// file is read, so a missing or empty registry never resolves an identity.
fn read_registry_snapshot(
    path: &Path,
    context_for: impl FnOnce(&Path) -> Result<WorkspaceRegistryMachineContext, OrbitError>,
) -> Result<RegistrySnapshot, OrbitError> {
    let empty = |path| RegistrySnapshot {
        load: ReadOnlyRegistryLoad {
            registry: WorkspaceRegistry::default(),
            migration_required: false,
        },
        path,
    };
    let Some(path) = validated_registry_path_if_root_exists(path)? else {
        return Ok(empty(None));
    };
    if !path.exists() {
        return Ok(empty(Some(path)));
    }
    let content =
        std::fs::read_to_string(&path).map_err(|error| OrbitError::Io(error.to_string()))?;
    let context = context_for(&path)?;
    let (registry, migration_required) = parse_workspace_registry(&content, &context)?;
    Ok(RegistrySnapshot {
        load: ReadOnlyRegistryLoad {
            registry,
            migration_required,
        },
        path: Some(path),
    })
}

fn persist_migration(
    snapshot: RegistrySnapshot,
    writer: impl FnOnce(&WorkspaceRegistry, &Path) -> Result<(), OrbitError>,
) -> Result<WorkspaceRegistry, OrbitError> {
    if snapshot.load.migration_required
        && let Some(path) = &snapshot.path
    {
        writer(&snapshot.load.registry, path)?;
    }
    Ok(snapshot.load.registry)
}

/// Validate and atomically save a registry to an explicit path.
pub fn save_registry_to(registry: &WorkspaceRegistry, path: &Path) -> Result<(), OrbitError> {
    let path = validated_registry_path(path)?;
    let context = registry_machine_context(&path)?;
    let mut canonical = registry.clone();
    validate_workspace_registry(&mut canonical, &context)?;
    write_registry(&canonical, &path)
}

/// Resolve the registry path before it reaches a filesystem operation.
///
/// Registry callers may select a custom Orbit data root, but the file inside
/// that root is fixed. Canonicalizing the parent also removes `..` components,
/// and inspecting the final component without following it rejects a registry
/// symlink that would redirect reads or writes outside the selected root.
fn validated_registry_path(path: &Path) -> Result<PathBuf, OrbitError> {
    let parent = registry_parent(path)?;
    let canonical_parent = parent
        .canonicalize()
        .map_err(|error| OrbitError::Io(format!("canonicalize {}: {error}", parent.display())))?;
    validated_registry_path_from_canonical_parent(path, canonical_parent)
}

fn validated_registry_path_from_canonical_parent(
    path: &Path,
    canonical_parent: PathBuf,
) -> Result<PathBuf, OrbitError> {
    let canonical_path = canonical_parent.join(REGISTRY_FILE_NAME);
    if !canonical_path.starts_with(&canonical_parent) {
        return Err(OrbitError::WorkspaceError(format!(
            "workspace registry path '{}' resolves outside its selected root",
            path.display()
        )));
    }

    match std::fs::symlink_metadata(&canonical_path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(OrbitError::WorkspaceError(format!(
                "workspace registry path '{}' must not be a symlink",
                path.display()
            )));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(OrbitError::Io(format!(
                "inspect {}: {error}",
                canonical_path.display()
            )));
        }
    }

    Ok(canonical_path)
}

/// Read-side variant of [`validated_registry_path`]: a global root that does
/// not exist yet holds no registry, so loads report an empty registry instead
/// of failing to canonicalize the missing directory. Nothing under a missing
/// root can be a symlink, so the strict check is only skipped when there is
/// nothing to check. Lock and save callers keep the strict path: they must not
/// create the root as a side effect.
fn validated_registry_path_if_root_exists(path: &Path) -> Result<Option<PathBuf>, OrbitError> {
    let parent = registry_parent(path)?;
    let canonical_parent = match parent.canonicalize() {
        Ok(canonical_parent) => canonical_parent,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(OrbitError::Io(format!(
                "canonicalize {}: {error}",
                parent.display()
            )));
        }
    };
    validated_registry_path_from_canonical_parent(path, canonical_parent).map(Some)
}

fn registry_parent(path: &Path) -> Result<&Path, OrbitError> {
    if path.file_name() != Some(OsStr::new(REGISTRY_FILE_NAME)) {
        return Err(OrbitError::WorkspaceError(format!(
            "workspace registry path must name '{REGISTRY_FILE_NAME}': {}",
            path.display()
        )));
    }

    let parent = path.parent().ok_or_else(|| {
        OrbitError::WorkspaceError(format!(
            "workspace registry path '{}' has no parent directory",
            path.display()
        ))
    })?;

    Ok(parent)
}

fn registry_machine_context(path: &Path) -> Result<WorkspaceRegistryMachineContext, OrbitError> {
    let global_root = path.parent().ok_or_else(|| {
        OrbitError::WorkspaceError(format!(
            "registry path '{}' has no parent directory",
            path.display()
        ))
    })?;
    Ok((&inspect_machine_identity(global_root)?).into())
}

fn write_registry(registry: &WorkspaceRegistry, path: &Path) -> Result<(), OrbitError> {
    let content = serde_json::to_string_pretty(registry)
        .map_err(|error| OrbitError::WorkspaceError(format!("serialize registry: {error}")))?;
    atomic_write_text(path, &content).map_err(|error| OrbitError::from_write_io(path, error))
}
