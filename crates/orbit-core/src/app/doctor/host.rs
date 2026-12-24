//! The doctor's port to the reads above this crate: the host registry, MCP
//! client files, the registered workspaces' routines, the browser kit, the
//! task-store partitions, the managed services' environments and the store
//! opener the database probes use.
//!
//! The composition tier implements [`Host`] and a surface passes it in its
//! [`Command`](super::Command); the checks that read it stay here.

use orbit_common::{EnvSnapshot, OrbitError};
use orbit_exec::browser_kit::{KitInspection, KitLayout};
use orbit_types::identity::CrewEnvVar;
use std::path::{Path, PathBuf};

use super::{OrphanTaskStoreRemoval, WorkspaceDoctorResult};
use crate::app::routine::{RoutineStatusReport, StoreOpener};

pub use orbit_runtime::host::service_environment::CrewSourceWarnings;

/// What the doctor reads from the host through the composition tier.
pub trait Host: Send + Sync {
    /// The `hosts` row: every registered remote host and its reachability, or
    /// with `owner` set only that machine as the host this one pulls from.
    fn hosts_row(
        &self,
        env: &orbit_common::EnvSnapshot,
        global_root: &Path,
        owner: Option<&str>,
    ) -> WorkspaceDoctorResult;

    /// The MCP clients that register Orbit for this workspace, as labels.
    fn registered_mcp_clients(
        &self,
        repo_root: &Path,
        workspace_id: Option<&str>,
        home_dir: Option<&Path>,
        env: &EnvSnapshot,
    ) -> Vec<String>;

    /// The routine status report across every registered workspace.
    fn routine_statuses(
        &self,
        env: &orbit_common::EnvSnapshot,
        global_root: &Path,
    ) -> Result<RoutineStatusReport, OrbitError>;

    /// The opener for the databases the probes open by path. A probe takes a
    /// fresh handle through it, so a missing or replaced file is seen as it is.
    fn store_opener(&self) -> StoreOpener;

    /// Declared crew sources missing from the current shell or a managed
    /// service, split into those verified absent and those this process could
    /// not check.
    fn crew_source_environment_warnings(
        &self,
        global_root: &Path,
        crews: &[(String, Vec<CrewEnvVar>)],
        env: &EnvSnapshot,
    ) -> CrewSourceWarnings;

    /// The browser kit under `layout` and what is wrong with it.
    fn browser_kit(&self, layout: &KitLayout, env: &EnvSnapshot) -> BrowserKit;

    /// `program` on the colon-separated `path`.
    fn find_in_path(&self, program: &str, path: &str) -> Option<PathBuf>;

    /// Every task-store partition on this host, classified by its claim.
    /// `None` when no partition directory exists yet.
    fn task_store_partitions(
        &self,
        global_root: &Path,
    ) -> Result<Option<TaskStorePartitions>, OrbitError>;

    /// Delete the unclaimed empty partitions and those whose checkout is
    /// confirmed gone.
    fn remove_unclaimed_task_stores(
        &self,
        global_root: &Path,
    ) -> Result<OrphanTaskStoreRemoval, OrbitError>;
}

/// The browser kit as the doctor reports it.
pub struct BrowserKit {
    /// What the kit's directory holds.
    pub inspection: KitInspection,
    /// What is wrong with an installed kit, each with its fix.
    pub problems: Vec<KitProblem>,
    /// The system libraries Chromium cannot resolve, as one problem.
    pub library_problem: Option<KitProblem>,
    /// Whether the libraries were checked at all.
    pub libraries_checked: bool,
    /// How to install Node.js when no `node` is found.
    pub node_fix: &'static str,
}

/// One thing wrong with the kit, and the command that fixes it.
pub struct KitProblem {
    /// What is wrong.
    pub problem: String,
    /// The command that fixes it.
    pub fix: String,
}

/// One task-store partition no registry claims, with the amount of task
/// data it still holds.
#[derive(Debug, Clone)]
pub struct TaskStorePartition {
    /// The partition directory itself.
    pub path: PathBuf,
    /// Task bundles directly inside it — each a directory named for a task id.
    pub task_bundles: usize,
}

/// A populated partition whose bound checkout the filesystem could not answer
/// for — neither present nor confirmed absent.
#[derive(Debug, Clone)]
pub struct UnreachableTaskStorePartition {
    /// The partition and the task data deleting it would cost.
    pub partition: TaskStorePartition,
    /// The path that could not be resolved and what the filesystem said.
    pub reason: String,
}

/// An unclaimed partition whose bundle inventory could not be read completely,
/// so how much task data it holds is unknown.
#[derive(Debug, Clone)]
pub struct UnreadableTaskStorePartition {
    /// The partition directory itself.
    pub path: PathBuf,
    /// The path that could not be read and what the filesystem said.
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
    pub removable: Vec<TaskStorePartition>,
    /// Partitions whose task-registry checkout binding points at a repository
    /// root (`repo_root`) confirmed absent beneath a populated, readable
    /// immediate parent. That the checkout is gone is sufficient evidence to
    /// remove the partition, including its bundles.
    pub stale: Vec<TaskStorePartition>,
    /// Unclaimed but still holding task bundles, which `orbit task reindex`
    /// can rebind from the bundles themselves. Never deleted automatically.
    pub unowned: Vec<TaskStorePartition>,
    /// Populated partitions whose bound checkout could not be confirmed
    /// absent — an empty or missing mount point, a permission or I/O error, a
    /// dangling parent or checkout entry, or a non-directory parent. Never
    /// deleted automatically: the checkout may still exist on an offline
    /// volume or behind the failure.
    pub unreachable: Vec<UnreachableTaskStorePartition>,
    /// Unclaimed partitions that could not be read completely. Never deleted:
    /// neither emptiness nor the cost of deletion was established.
    pub unreadable: Vec<UnreadableTaskStorePartition>,
}
