//! Task-store partition paths and ownership, shared by `workspace teardown`
//! and `doctor`'s orphan-partition check/fix [ORB-12109].
//!
//! `orbit-store` owns the per-workspace bundle layout
//! (`<global_root>/tasks/workspaces/<partition_id>/`) but knows nothing
//! about the workspace registry; this module is the composition seam that
//! lets a caller resolve or remove one workspace's partition without
//! reaching around `orbit-store` from `orbit-cli`.
//!
//! A partition directory is named for a *task-store partition id*
//! (`workspace_bindings.workspace_id` in `<global_root>/tasks/index.sqlite`),
//! which the task registry mints as `<slug>-<hash>` whenever a checkout binds
//! without an explicit id. That is a different namespace from the
//! *workspace-registry id* (`Workspace.id` in `<global_root>/workspaces.json`,
//! minted as `ws_<slug>`), which this module always spells
//! `catalog_workspace_id`: a legacy `<slug>-<hash>` partition and the
//! synthetic `ws_unbound-data-dir` partition have no catalog row at all, and
//! only a workspace whose `orbit workspace init` bound the catalog id as its
//! partition id spells the two the same. Reading a partition id as a catalog
//! id is what made 18 of 22 live partitions look orphaned [ORB-12109].
//!
//! The task registry and the workspace catalog therefore both contribute
//! claims, using checkout evidence to distinguish live, stale, and unreachable
//! state [ORB-12119]. `workspace remove` drops catalog rows only; it retains
//! the task-registry binding and copies catalog checkout evidence so a
//! leftover partition stays classifiable [ORB-12223].

use orbit_common::OrbitError;
use orbit_registry::workspace_registry;
use orbit_runtime::UNBOUND_DATA_DIR_PARTITION_ID;
use orbit_store::maintenance::task_registry::{
    BindWorkspaceParams, TaskRegistryStore, task_registry_path,
};
use orbit_types::task::is_valid_orb_task_id;
use orbit_types::workspace::WorkspaceCheckout;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub use orbit_store::maintenance::task_registry::task_workspaces_dir;

/// Dot-prefixed, so partition scans treat it as infrastructure, not a bundle.
const RETAINED_NAME_FILE: &str = ".workspace-name";

/// One partition directory that no registry claims, with the amount of task
/// data it still holds.
#[derive(Debug, Clone)]
pub struct UnclaimedPartition {
    /// The partition directory itself.
    pub path: PathBuf,
    /// Task bundles directly inside it — each a directory named for a task id.
    pub task_bundles: usize,
}

/// A populated partition whose bound checkout the filesystem could not answer
/// for — neither present nor confirmed absent.
#[derive(Debug, Clone)]
pub struct UnreachablePartition {
    /// The partition and the task data deleting it would cost.
    pub partition: UnclaimedPartition,
    /// The path that could not be resolved and what the filesystem said.
    pub reason: String,
}

/// What a scan of `<global_root>/tasks/workspaces/` found.
///
/// Unclaimed partitions are split into confirmed-dead checkout bindings, empty
/// residue, populated partitions with no binding, and populated partitions
/// whose checkout could not be reached. Deleting task bundles requires
/// positive evidence from a populated, readable immediate parent: a
/// confirmed-absent checkout [ORB-12143, ORB-14516, ORB-29342]. Anything else
/// populated stays recoverable with `orbit task reindex` [ORB-12131].
#[derive(Debug, Clone)]
pub struct TaskStorePartitions {
    /// Partition directories present on this host.
    pub scanned: usize,
    /// Unclaimed and empty of task bundles: nothing to lose by deleting them.
    pub removable: Vec<UnclaimedPartition>,
    /// Partitions whose task-registry checkout binding points at a repository
    /// root (`repo_root`) confirmed absent beneath a populated, readable
    /// immediate parent. That the checkout is gone is sufficient evidence to
    /// remove the partition, including its bundles.
    pub stale: Vec<UnclaimedPartition>,
    /// Unclaimed but still holding task bundles, which `orbit task reindex`
    /// can rebind from the bundles themselves. Never deleted automatically.
    pub unowned: Vec<UnclaimedPartition>,
    /// Populated partitions whose bound checkout could not be confirmed
    /// absent — an empty or missing mount point, a permission or I/O error, a
    /// dangling parent or checkout entry, or a non-directory parent. Never
    /// deleted automatically: the checkout may still exist on an offline
    /// volume or behind the failure.
    pub unreachable: Vec<UnreachablePartition>,
}

/// Partitions actually deleted by [`remove_unclaimed_task_stores`], split by
/// whether removing them cost any task data — so a caller can report each
/// count honestly instead of collapsing both into one "empty" figure
/// [ORB-12144].
#[derive(Debug, Clone, Default)]
pub struct RemovedTaskStores {
    /// Empty partitions removed — deleting these cost no task data.
    pub empty: Vec<PathBuf>,
    /// Populated partitions removed because their bound checkout was
    /// confirmed gone, each with the task bundles it held.
    pub stale: Vec<UnclaimedPartition>,
}

impl RemovedTaskStores {
    /// Whether the repair removed no partitions at all.
    pub fn is_empty(&self) -> bool {
        self.empty.is_empty() && self.stale.is_empty()
    }

    /// Task bundles destroyed by removing [`Self::stale`] partitions.
    pub fn task_bundles_removed(&self) -> usize {
        self.stale
            .iter()
            .map(|partition| partition.task_bundles)
            .sum()
    }
}

/// A task partition kept by `workspace remove`: the checkout it was bound to
/// and the workspace name it was registered under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetainedCheckout {
    /// Checkout root the partition was bound to.
    pub repo_root: PathBuf,
    /// Workspace name the removed registration carried. `workspace init --name`
    /// must pass it to restore the same workspace when the checkout directory
    /// is named differently.
    pub workspace_name: String,
}

/// Who claims each partition on this host, and why the rest do not.
///
/// Every set is keyed by *partition id*. A catalog workspace contributes a
/// claim only where its id is also a partition id — never the other way round.
struct PartitionClaims {
    /// Registered task workspaces, live workspace catalog ids, and the
    /// synthetic partition every `--root <data-dir>` write lands in.
    claimed: BTreeSet<String>,
    /// Task-registry bindings that carry their own checkout paths. Their
    /// evidence takes precedence over a catalog checkout with the same id.
    checkout_bound: BTreeSet<String>,
    /// Bindings or catalog checkouts that are confirmed absent.
    gone: BTreeSet<String>,
    /// Bindings or catalog checkouts whose filesystem state could not be
    /// answered, mapped to the failure that stopped the answer.
    unreachable: BTreeMap<String, String>,
}

/// What the filesystem can testify about a bound checkout directory.
enum CheckoutEvidence {
    /// The bound checkout root is there: the binding is a live claim.
    Present,
    /// The bound checkout root stats as absent beneath a populated, readable
    /// immediate parent directory that has no entry for it.
    Gone,
    /// Neither answer was available, naming the path and the failure.
    Unreachable(String),
}

/// Path to one workspace's task-store partition under
/// `<global_root>/tasks/workspaces/<partition_id>/`.
pub fn task_store_partition_path(global_root: &Path, partition_id: &str) -> PathBuf {
    task_workspaces_dir(global_root).join(partition_id)
}

/// Classify every task-store partition on this host as claimed, removable,
/// confirmed stale, unowned-but-populated, or unreachable.
///
/// `None` means the directory has never been created (fresh host, no task ever
/// committed) — nothing to diagnose rather than nothing orphaned.
pub fn inspect_task_store_partitions(
    global_root: &Path,
) -> Result<Option<TaskStorePartitions>, OrbitError> {
    let Some(partitions) = task_store_partitions(global_root)? else {
        return Ok(None);
    };
    let claims = partition_claims(global_root)?;
    let scanned = partitions.len();

    let mut removable = Vec::new();
    let mut stale = Vec::new();
    let mut unowned = Vec::new();
    let mut unreachable = Vec::new();
    for path in partitions {
        let Some(id) = partition_id_of(&path).map(str::to_owned) else {
            continue;
        };
        if claims.claimed.contains(&id) {
            continue;
        }

        let task_bundles = count_task_bundles(&path);
        let partition = UnclaimedPartition { path, task_bundles };
        // An empty partition costs nothing to delete, so any binding that is
        // not a live claim reclaims it; only bundles need stronger evidence.
        if partition.task_bundles == 0 {
            removable.push(partition);
        } else if claims.gone.contains(&id) {
            stale.push(partition);
        } else if let Some(reason) = claims.unreachable.get(&id) {
            unreachable.push(UnreachablePartition {
                partition,
                reason: reason.clone(),
            });
        } else {
            unowned.push(partition);
        }
    }

    Ok(Some(TaskStorePartitions {
        scanned,
        removable,
        stale,
        unowned,
        unreachable,
    }))
}

/// Delete every empty unclaimed partition and every partition whose bound
/// checkout is confirmed gone, retiring any registry rows that name it.
///
/// A partition that still holds bundles is deleted only when its checkout is
/// absent beneath a populated, readable immediate parent. An unclaimed
/// populated partition is exactly the state a lost or rebuilt
/// `tasks/index.sqlite` produces for every checkout other than the one the
/// command runs from, and deleting it would destroy task data that
/// `orbit task reindex` can otherwise recover from the bundles [ORB-12131].
/// A populated partition whose checkout stat fails any other way — a
/// permission or I/O error — or whose immediate parent is empty, missing,
/// unreadable, or a dangling symlink (shapes an offline volume or removed
/// mount point can produce) is kept along with its binding for the same
/// reason [ORB-12143, ORB-14516, ORB-29342]. Bindings store no mount
/// identity, so this cannot detect a mount point that exposes other entries
/// after unmounting; restore mounted checkouts before repair.
/// Reclaiming such a partition stays a deliberate manual step, or
/// `orbit workspace teardown` while the checkout still exists.
pub fn remove_unclaimed_task_stores(global_root: &Path) -> Result<RemovedTaskStores, OrbitError> {
    let Some(partitions) = inspect_task_store_partitions(global_root)? else {
        return Ok(RemovedTaskStores::default());
    };
    let tasks = open_task_registry(global_root)?;

    let mut removed = RemovedTaskStores::default();
    for partition in partitions.stale {
        let Some(partition_id) = partition_id_of(&partition.path) else {
            continue;
        };
        if remove_partition(&tasks, global_root, partition_id)? {
            removed.stale.push(partition);
        }
    }
    for partition in partitions.removable {
        let Some(partition_id) = partition_id_of(&partition.path) else {
            continue;
        };
        if remove_partition(&tasks, global_root, partition_id)? {
            removed.empty.push(partition.path);
        }
    }
    Ok(removed)
}

/// Delete the task-store partitions a torn-down checkout leaves behind:
/// the partition its task state is actually bound to, plus a partition named
/// for its workspace-catalog id when one exists and no other checkout is bound
/// to it. Returns the removed partition paths.
///
/// The second case only arises for a checkout whose catalog id and bound
/// partition id coincide, or for a partition left over from before the two id
/// spaces were told apart; a partition another checkout still binds is never
/// this checkout's to delete.
pub fn remove_checkout_task_stores(
    global_root: &Path,
    orbit_dir: &Path,
    catalog_workspace_id: Option<&str>,
) -> Result<Vec<PathBuf>, OrbitError> {
    let tasks = open_task_registry(global_root)?;
    let targets = checkout_task_store_targets(&tasks, orbit_dir, catalog_workspace_id)?;

    let mut removed = Vec::new();
    for partition_id in targets {
        if remove_partition(&tasks, global_root, &partition_id)? {
            removed.push(task_store_partition_path(global_root, &partition_id));
        }
    }
    Ok(removed)
}

/// Existing task-store directories eligible for a checkout's teardown.
///
/// Uses the same ownership decision as [`remove_checkout_task_stores`]: a
/// catalog-id partition bound to another checkout is preserved and omitted
/// from the preview, even when it contains task bundles.
pub fn checkout_task_store_partitions(
    global_root: &Path,
    orbit_dir: &Path,
    catalog_workspace_id: Option<&str>,
) -> Result<Vec<PathBuf>, OrbitError> {
    let tasks = open_task_registry(global_root)?;
    Ok(
        checkout_task_store_targets(&tasks, orbit_dir, catalog_workspace_id)?
            .into_iter()
            .map(|id| task_store_partition_path(global_root, &id))
            .filter(|path| path.is_dir())
            .collect(),
    )
}

fn checkout_task_store_targets(
    tasks: &TaskRegistryStore,
    orbit_dir: &Path,
    catalog_workspace_id: Option<&str>,
) -> Result<Vec<String>, OrbitError> {
    let mut targets: Vec<String> = Vec::new();

    if let Some(bound) = tasks.find_checkout_by_orbit_dir(orbit_dir)? {
        targets.push(bound.partition_id);
    }
    if let Some(catalog_id) = catalog_workspace_id
        && !targets.iter().any(|id| id == catalog_id)
        && !bound_to_another_checkout(tasks, catalog_id, orbit_dir)?
    {
        targets.push(catalog_id.to_string());
    }

    Ok(targets)
}

/// Partition the checkout at `orbit_dir` binds its task state to, when it is
/// bound — the directory a caller must look in to find that checkout's task
/// bundles, whatever the workspace catalog calls the same checkout.
pub fn bound_partition_id(
    global_root: &Path,
    orbit_dir: &Path,
) -> Result<Option<String>, OrbitError> {
    Ok(open_task_registry(global_root)?
        .find_checkout_by_orbit_dir(orbit_dir)?
        .map(|binding| binding.partition_id))
}

/// Whether the task registry still binds `partition_id` as a partition.
pub fn partition_is_bound(global_root: &Path, partition_id: &str) -> Result<bool, OrbitError> {
    Ok(open_task_registry(global_root)?
        .partition_ids()?
        .contains(partition_id))
}

/// The retained partition that `selector` names: its partition id, its
/// workspace name, or the absolute path of its bound checkout. `workspace
/// remove` keeps that binding and the partition directory, so a teardown
/// refused for the removed selector can name the re-register route. `None`
/// when nothing retained matches, or the task registry does not exist yet.
pub fn retained_checkout_for_selector(
    global_root: &Path,
    selector: &str,
) -> Result<Option<RetainedCheckout>, OrbitError> {
    if !task_registry_path(global_root).exists() {
        return Ok(None);
    }
    let tasks = open_task_registry(global_root)?;
    let selector_path = Path::new(selector);
    for partition_id in tasks.partition_ids()? {
        let Some(binding) = tasks.find_workspace_checkout(&partition_id)? else {
            continue;
        };
        let partition = task_store_partition_path(global_root, &partition_id);
        if !partition.is_dir() {
            continue;
        }
        // The registry keeps only the sanitized slug; the display name the
        // removed registration carried is in the partition's sidecar.
        let slug = tasks
            .find_workspace_binding(&partition_id)?
            .map(|workspace| workspace.slug);
        let kept_name = std::fs::read_to_string(partition.join(RETAINED_NAME_FILE))
            .ok()
            .map(|raw| raw.trim().to_string())
            .filter(|name| !name.is_empty());
        let named = partition_id == selector
            || kept_name.as_deref() == Some(selector)
            || slug.as_deref() == Some(selector)
            || (selector_path.is_absolute() && binding.repo_root == selector_path);
        if named {
            return Ok(Some(RetainedCheckout {
                repo_root: binding.repo_root,
                workspace_name: kept_name.or(slug).unwrap_or(partition_id),
            }));
        }
    }
    Ok(None)
}

/// Copy a catalog checkout into the task registry before `workspace remove`
/// drops the catalog rows, and describe any leftover partition directory.
///
/// Catalog removal is not teardown: task bundles stay on disk. The
/// task-registry workspace binding is retained so `partition_claims` can
/// still classify that leftover. Dropping the binding would make a populated
/// partition `unowned`, which the confirmed repair refuses to delete
/// [ORB-12131]. A path-free binding — the shared-root `workspace init` shape —
/// is otherwise treated as an imported-archive claim once the catalog
/// checkout that proved the directory gone is removed [ORB-12223].
///
/// When the catalog `orbit_dir` is already bound to another workspace (the
/// shared external root), evidence is stored under the per-checkout
/// `repo_root` instead of stealing that binding. `checkout_evidence` reads
/// `repo_root`.
///
/// Only a workspace that bound its catalog id as its partition id has a
/// leftover to retain here; a checkout on a legacy `<slug>-<hash>` partition
/// has none under this name and this call does nothing.
pub fn retain_task_store_on_catalog_remove(
    global_root: &Path,
    catalog_workspace_id: &str,
    slug: &str,
    catalog_checkout: Option<&WorkspaceCheckout>,
) -> Result<Option<UnclaimedPartition>, OrbitError> {
    let leftover = leftover_task_partition(global_root, catalog_workspace_id);
    if let Some(partition) = &leftover {
        // The registry sanitizes the slug, so keep the display name beside the
        // bundles for the teardown recovery route to restore.
        let name_path = partition.path.join(RETAINED_NAME_FILE);
        orbit_common::fs::io::atomic_write_text(&name_path, slug)
            .map_err(|error| OrbitError::from_write_io(&name_path, error))?;
        if let Some(checkout) = catalog_checkout {
            ensure_checkout_evidence(global_root, catalog_workspace_id, slug, checkout)?;
        }
    }
    Ok(leftover)
}

fn leftover_task_partition(global_root: &Path, partition_id: &str) -> Option<UnclaimedPartition> {
    let path = task_store_partition_path(global_root, partition_id);
    if !path.is_dir() {
        return None;
    }
    let task_bundles = count_task_bundles(&path);
    Some(UnclaimedPartition { path, task_bundles })
}

fn ensure_checkout_evidence(
    global_root: &Path,
    partition_id: &str,
    slug: &str,
    checkout: &WorkspaceCheckout,
) -> Result<(), OrbitError> {
    let tasks = open_task_registry(global_root)?;
    if tasks.find_workspace_checkout(partition_id)?.is_some() {
        return Ok(());
    }

    let orbit_dir = match tasks.find_checkout_by_orbit_dir(&checkout.orbit_dir)? {
        Some(existing) if existing.partition_id != partition_id => checkout.repo_root.clone(),
        _ => checkout.orbit_dir.clone(),
    };
    tasks.bind_workspace(BindWorkspaceParams {
        partition_id: Some(partition_id.to_string()),
        slug: slug.to_string(),
        repo_root: checkout.repo_root.clone(),
        workspace_path: checkout.repo_root.clone(),
        orbit_dir,
        repo_fingerprint: None,
    })?;
    Ok(())
}

/// Resolve every partition claim, classifying each task-registry binding by
/// what the filesystem says about the checkout it names.
fn partition_claims(global_root: &Path) -> Result<PartitionClaims, OrbitError> {
    let tasks = open_task_registry(global_root)?;
    let mut claims = PartitionClaims {
        claimed: BTreeSet::new(),
        checkout_bound: BTreeSet::new(),
        gone: BTreeSet::new(),
        unreachable: BTreeMap::new(),
    };
    for partition_id in tasks.partition_ids()? {
        let Some(checkout) = tasks.find_workspace_checkout(&partition_id)? else {
            // Imported task archives register their source workspace without a
            // machine-local checkout. That logical registration still owns its
            // partition on this host.
            claims.claimed.insert(partition_id);
            continue;
        };
        claims.checkout_bound.insert(partition_id.clone());
        match checkout_evidence(&checkout.repo_root) {
            CheckoutEvidence::Present => {
                claims.claimed.insert(partition_id);
            }
            CheckoutEvidence::Gone => {
                claims.gone.insert(partition_id);
            }
            CheckoutEvidence::Unreachable(reason) => {
                claims.unreachable.insert(partition_id, reason);
            }
        }
    }
    claims
        .claimed
        .insert(UNBOUND_DATA_DIR_PARTITION_ID.to_string());

    let registry_path = workspace_registry::registry_path_for(global_root);
    if registry_path.exists() {
        let registry = workspace_registry::load_registry_from(&registry_path)?;
        for workspace in registry.workspaces {
            let Some(checkout) = registry
                .checkouts
                .iter()
                .find(|checkout| checkout.workspace_id == workspace.id)
            else {
                // A checkoutless catalog entry is an imported logical
                // workspace. Its partition remains recoverable task state.
                claims.claimed.insert(workspace.id);
                continue;
            };

            // `workspace init` uses the catalog id as its task partition id.
            // Do not let that catalog claim mask stale or unreachable checkout
            // evidence when both id spaces name the same partition.
            record_catalog_checkout_evidence(&mut claims, &workspace.id, checkout);
        }
    }
    Ok(claims)
}

/// Add a catalog checkout's claim when the task registry has only a path-free
/// logical registration for the partition of the same name.
///
/// `catalog_workspace_id` comes from the workspace registry, so it claims a
/// partition only when `workspace init` named that partition after it. It is
/// never evidence about any other partition.
fn record_catalog_checkout_evidence(
    claims: &mut PartitionClaims,
    catalog_workspace_id: &str,
    checkout: &WorkspaceCheckout,
) {
    // A task-registry checkout binding has a more specific identity than the
    // catalog fallback. This matters when legacy or reindexed state names the
    // same partition with different path metadata.
    if claims.checkout_bound.contains(catalog_workspace_id) {
        return;
    }

    match checkout_evidence(&checkout.repo_root) {
        CheckoutEvidence::Present => {
            claims.claimed.insert(catalog_workspace_id.to_string());
            claims.gone.remove(catalog_workspace_id);
            claims.unreachable.remove(catalog_workspace_id);
        }
        CheckoutEvidence::Gone => {
            claims.claimed.remove(catalog_workspace_id);
            claims.gone.insert(catalog_workspace_id.to_string());
            claims.unreachable.remove(catalog_workspace_id);
        }
        CheckoutEvidence::Unreachable(reason) => {
            claims.claimed.remove(catalog_workspace_id);
            claims.gone.remove(catalog_workspace_id);
            claims
                .unreachable
                .insert(catalog_workspace_id.to_string(), reason);
        }
    }
}

/// Classify one bound checkout's repository root.
///
/// `Path::exists()` collapses every stat failure into "absent", which made an
/// unmounted volume or an unsearchable parent directory indistinguishable from
/// a deleted checkout — and the repair deletes task bundles on that evidence
/// [ORB-12143]. Absence must therefore be positively confirmed rather than
/// inferred from a failed stat. The repository root is the per-checkout path;
/// `orbit_dir` may be a shared external root.
fn checkout_evidence(repo_root: &Path) -> CheckoutEvidence {
    match std::fs::metadata(repo_root) {
        Ok(metadata) if metadata.is_dir() => CheckoutEvidence::Present,
        Ok(_) => CheckoutEvidence::Unreachable(format!(
            "{}: checkout root is not a directory",
            repo_root.display()
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => confirm_absence(repo_root),
        Err(error) => CheckoutEvidence::Unreachable(filesystem_failure(repo_root, &error)),
    }
}

/// Confirm absence only beneath a populated, readable immediate parent.
///
/// An empty immediate parent may be the mount directory exposed by an offline
/// volume, and a missing immediate parent may be a vanished mount point (such
/// as an unmounted `/Volumes/<name>` directory), so walking farther up to a
/// higher ancestor cannot prove the checkout was deleted. Both stay
/// unreachable so populated task bundles and their bindings survive until the
/// volume returns [ORB-14516, ORB-29342]. A listed checkout entry (for example
/// a dangling symlink or a concurrent recreation) and any stat or listing
/// failure also prevent destructive repair. Without persisted mount identity,
/// a populated parent is still not proof that a volume is mounted; remount
/// offline volumes before repair.
fn confirm_absence(repo_root: &Path) -> CheckoutEvidence {
    let (Some(parent), Some(name)) = (repo_root.parent(), repo_root.file_name()) else {
        return CheckoutEvidence::Unreachable(format!(
            "{}: no immediate parent directory could confirm it is absent",
            repo_root.display()
        ));
    };
    if let Err(error) = std::fs::symlink_metadata(parent) {
        if error.kind() == std::io::ErrorKind::NotFound {
            return CheckoutEvidence::Unreachable(format!(
                "{}: checkout parent is missing (may be a removed mount point): {error}",
                parent.display()
            ));
        }
        return CheckoutEvidence::Unreachable(filesystem_failure(parent, &error));
    }
    let entries = match std::fs::read_dir(parent) {
        Ok(entries) => entries,
        Err(error) => return CheckoutEvidence::Unreachable(filesystem_failure(parent, &error)),
    };
    let mut populated = false;
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => return CheckoutEvidence::Unreachable(filesystem_failure(parent, &error)),
        };
        if entry.file_name().as_os_str() == name {
            return CheckoutEvidence::Unreachable(format!(
                "{}: checkout entry exists but could not be resolved",
                repo_root.display()
            ));
        }
        populated = true;
    }
    if populated {
        CheckoutEvidence::Gone
    } else {
        CheckoutEvidence::Unreachable(format!(
            "{}: empty checkout parent may be an unmounted volume",
            parent.display()
        ))
    }
}

fn filesystem_failure(path: &Path, error: &std::io::Error) -> String {
    format!("{}: {error}", path.display())
}

/// Open the task registry that names the partitions, rather than creating one
/// as a side effect of asking who owns a directory. An absent registry answers
/// "nothing is claimed" for every partition on the host, so report it instead.
///
/// This only catches a caller that reaches the registry before any runtime has
/// built it. Every `orbit` subcommand bootstraps the global root first, which
/// recreates an empty `tasks/index.sqlite`, so a registry lost since the last
/// command is indistinguishable here from a legitimately empty one; refusing
/// to delete populated partitions is what protects that case
/// ([`remove_unclaimed_task_stores`]) [ORB-12131].
fn open_task_registry(global_root: &Path) -> Result<TaskRegistryStore, OrbitError> {
    let path = task_registry_path(global_root);
    if !path.exists() {
        return Err(OrbitError::Io(format!(
            "task registry {} is missing, so no task-store partition's owner can be resolved",
            path.display()
        )));
    }
    TaskRegistryStore::open(&path)
}

/// Immediate subdirectories of `<global_root>/tasks/workspaces/`, one per
/// partition. `None` when the directory has never been created.
fn task_store_partitions(global_root: &Path) -> Result<Option<Vec<PathBuf>>, OrbitError> {
    let workspaces_dir = task_workspaces_dir(global_root);
    let entries = match std::fs::read_dir(&workspaces_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(OrbitError::Io(format!(
                "read {}: {error}",
                workspaces_dir.display()
            )));
        }
    };
    Ok(Some(
        entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect(),
    ))
}

/// Task-store partition id a partition directory is named for.
pub fn partition_id_of(partition: &Path) -> Option<&str> {
    partition.file_name().and_then(|name| name.to_str())
}

/// Task bundles directly under one partition: subdirectories named for a task
/// id, counting a `<task-id>.deleted` tombstone as data the way
/// `orbit task reindex` does when it rebuilds the index from these directories.
fn count_task_bundles(partition: &Path) -> usize {
    std::fs::read_dir(partition)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter(|entry| {
            entry.file_name().to_str().is_some_and(|name| {
                is_valid_orb_task_id(name.strip_suffix(".deleted").unwrap_or(name))
            })
        })
        .count()
}

/// Whether `partition_id`'s partition holds *another* checkout's task state,
/// and so is not this checkout's to delete. The registry normalizes the paths
/// it stores, so the comparison canonicalizes too.
fn bound_to_another_checkout(
    tasks: &TaskRegistryStore,
    partition_id: &str,
    orbit_dir: &Path,
) -> Result<bool, OrbitError> {
    let binding = match tasks.find_workspace_checkout(partition_id) {
        Ok(binding) => binding,
        // Not a well-formed partition id, so no binding can name it.
        Err(OrbitError::InvalidInput(_)) => return Ok(false),
        Err(error) => return Err(error),
    };
    let canonical = std::fs::canonicalize(orbit_dir).unwrap_or_else(|_| orbit_dir.to_path_buf());
    Ok(binding.is_some_and(|binding| binding.orbit_dir != canonical))
}

/// Delete one partition's directory, then retire its registry bindings.
/// Keeping the binding until deletion succeeds lets a retry find a partially
/// removed partition even when its id differs from the workspace catalog id.
/// A retry after deletion but before unbinding also succeeds. Returns whether
/// a partition directory was deleted; bindings are retired either way,
/// including for a workspace that never wrote a bundle.
fn remove_partition(
    tasks: &TaskRegistryStore,
    global_root: &Path,
    partition_id: &str,
) -> Result<bool, OrbitError> {
    let path = task_store_partition_path(global_root, partition_id);
    let removed = path.is_dir();
    if removed {
        std::fs::remove_dir_all(&path).map_err(|error| {
            OrbitError::Io(format!("remove task store {}: {error}", path.display()))
        })?;
    }

    // A directory name that is not a well-formed partition id can hold no
    // bindings; its directory is still this function's to remove.
    if let Err(error) = tasks.unbind_workspace(partition_id)
        && !matches!(error, OrbitError::InvalidInput(_))
    {
        return Err(error);
    }

    Ok(removed)
}
