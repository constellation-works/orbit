//! Core assembly for routine sources and target catalog resolution.

use orbit_automation::routines::loader::{
    ROUTINES_DIR, manual_retirement_advice, retired_routine_job_reason, retired_routine_reason,
    retired_trigger_reason,
};
use orbit_common::OrbitError;
use orbit_types::workflow::RoutineDefinition;
use orbit_types::workspace::Workspace;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::template::sync_retires_routine;
use crate::app::plugin::PluginActivity;
use crate::app::run::V2JobExecutionMembership;
use crate::app::run::load_v2_job_execution_membership;
use crate::runtime::Host;
use crate::runtime::Run;

pub use orbit_automation::routines::loader::{
    LoadedRoutine, RetiredRoutine, RoutineCatalogLookup, RoutineCollection, RoutineLoadError,
    RoutineSource,
};

/// Worktree GC, the replica-local job that reclaims this host's run worktrees
/// [ORB-14173].
///
/// It reads task settlement from the owner over its tool surface and writes
/// nothing to the owner's coordination store.
pub const REPLICA_LOCAL_ROUTINE_JOB: &str = "worktree_gc_pipeline";

/// Store GC, the replica-local job that prunes this host's own store
/// [ORB-16354].
///
/// It deletes command audit and resource history in the local host store, and
/// this workspace's run audit plus rows of workspace ids that are no longer
/// registered, unreferenced audit blobs, and old terminal runs' pipeline
/// state. Another registered workspace keeps its own window. It never opens
/// the owner's coordination store.
const REPLICA_LOCAL_STORE_GC_JOB: &str = "store_gc_pipeline";

/// Cron jobs a replica checkout may schedule for itself. Every other target
/// mints or moves owner tasks or ships work, and stays with the owner.
const REPLICA_LOCAL_ROUTINE_JOBS: &[&str] =
    &[REPLICA_LOCAL_ROUTINE_JOB, REPLICA_LOCAL_STORE_GC_JOB];

/// Registered workspaces with their runtimes, ready for routine discovery
/// and dispatch, plus the workspaces that failed to open (reported loudly —
/// registry hygiene must not silently shrink the source set).
#[derive(Default)]
pub struct DiscoveredWorkspaces {
    /// Active, openable owner checkouts with their runtimes.
    pub entries: Vec<(Workspace, Run)>,
    /// Registered workspaces that could not be opened.
    pub errors: Vec<RoutineLoadError>,
    /// Active replica checkouts. The sweep delivers the pull settlements
    /// their follower drains recorded and fires only their replica-local
    /// routines (`runs_in_replica`); no other routine, auto-task
    /// or task recovery runs in them.
    pub replicas: Vec<(Workspace, Run)>,
    /// Registered workspaces not opened because this tick exhausted its budget.
    pub skipped_workspaces: Vec<String>,
    /// Registered workspaces left unopened without a load error: inactive,
    /// checkout directory missing, or a replica that failed to open.
    pub unloaded_workspaces: Vec<String>,
}

impl DiscoveredWorkspaces {
    /// One selected checkout as the whole discovery scope, placed by its own
    /// role: a replica checkout contributes only its replica-local routines.
    pub(crate) fn single_checkout(workspace: Workspace, runtime: Run) -> Self {
        let checkout = vec![(workspace, runtime)];
        if checkout[0].1.base().role().is_replica() {
            Self {
                replicas: checkout,
                ..Self::default()
            }
        } else {
            Self {
                entries: checkout,
                ..Self::default()
            }
        }
    }
}

/// A routine a replica checkout defines that only its owner may schedule.
/// Reported so every surface can explain it; never fired.
#[derive(Debug, Clone)]
pub struct OwnerOnlyRoutine {
    /// The loaded definition plus its provenance.
    pub routine: LoadedRoutine,
    /// The machine that owns the workspace's coordination store.
    pub owner_machine: String,
    /// Operator-facing explanation naming the owner.
    pub reason: String,
}

/// Everything this host's discovered checkouts define: the routines it
/// schedules (owner routines and replica-local ones) and the replica
/// definitions it defers to their owners.
pub struct HostRoutines {
    /// Schedulable routines, retired definitions and load errors.
    pub collection: RoutineCollection,
    /// Replica definitions that only the owner may schedule.
    pub owner_only: Vec<OwnerOnlyRoutine>,
}

/// Registry-neutral source of workspace runtimes for routine status and sweep.
/// Implementations may consult a catalog, but Core only observes the prepared
/// workspaces and fail-closed discovery errors.
pub trait RoutineWorkspaceProvider {
    fn discover_workspaces(&self, global_root: &Path) -> Result<DiscoveredWorkspaces, OrbitError>;

    /// Whether discovery is limited to selected workspaces, so a pass says
    /// nothing about the host's other routines.
    fn is_scoped(&self) -> bool {
        false
    }

    /// Discover within a tick budget, finishing the current open before
    /// skipping remaining checkouts. Providers without iterative discovery
    /// still yield at the next scheduler boundary.
    fn discover_workspaces_until(
        &self,
        global_root: &Path,
        _deadline: std::time::Instant,
    ) -> Result<DiscoveredWorkspaces, OrbitError> {
        self.discover_workspaces(global_root)
    }

    /// Discover active local peer checkouts that declare any name in
    /// `routine_names`, when `discover_workspaces` was scoped to a subset of
    /// the host's workspaces. Providers that already discover the full host
    /// leave the default empty result. A `deadline` bounds the scan: peers not
    /// reached by then are left undiscovered, and the caller decides what an
    /// incomplete scan means.
    fn discover_name_collision_peers(
        &self,
        _global_root: &Path,
        _discovered: &DiscoveredWorkspaces,
        _routine_names: &BTreeSet<String>,
        _deadline: Option<std::time::Instant>,
    ) -> Result<DiscoveredWorkspaces, OrbitError> {
        Ok(DiscoveredWorkspaces::default())
    }
}

/// One discovered workspace's plugin surface, keyed by its routines
/// directory so a seeded file is judged by the workspace it lives in.
struct WorkspacePluginState {
    workspace: String,
    routines_dir: PathBuf,
    active: BTreeSet<String>,
    /// Host-enabled plugins this workspace's toggle switched off.
    switched_off: BTreeSet<String>,
}

impl PluginActivity for WorkspacePluginState {
    fn is_active(&self, namespace: &str) -> bool {
        self.active.contains(namespace)
    }

    fn is_disabled_in_workspace(&self, namespace: &str) -> bool {
        self.switched_off.contains(namespace)
    }
}

/// The host-wide view, for a path outside every discovered source: a plugin
/// counts as active when any workspace has it on, and no workspace toggle
/// applies.
struct HostPluginActivity<'a>(&'a [WorkspacePluginState]);

impl PluginActivity for HostPluginActivity<'_> {
    fn is_active(&self, namespace: &str) -> bool {
        self.0.iter().any(|state| state.active.contains(namespace))
    }

    fn is_disabled_in_workspace(&self, _namespace: &str) -> bool {
        false
    }
}

/// Whether a replica checkout may schedule `definition` on this host's clock:
/// a cron routine targeting worktree GC or store GC. Delivery, state and
/// condition triggers observe owner coordination state, so they are
/// owner-only even for those jobs. Listing, toggling and the sweep all ask
/// this one rule.
pub fn runs_in_replica(definition: &RoutineDefinition) -> bool {
    REPLICA_LOCAL_ROUTINE_JOBS.contains(&definition.target.job_name())
        && definition.trigger.is_cron()
}

/// Why a replica checkout does not schedule `definition`, naming the owner
/// whose checkout does.
pub fn replica_owner_only_reason(definition: &RoutineDefinition, owner_machine: &str) -> String {
    format!(
        "replica checkout schedules only host-local worktree GC (job:{REPLICA_LOCAL_ROUTINE_JOB}) \
         and store GC (job:{REPLICA_LOCAL_STORE_GC_JOB}) on a cron trigger; '{}' -> {} is owner \
         work: enable it in the owner checkout on machine '{owner_machine}'",
        definition.name,
        definition.target.as_ref_string(),
    )
}

/// Collect routines from owner and replica checkouts together, so name
/// collisions across them still fail closed, then keep only the
/// [replica-local](runs_in_replica) routines a replica defines.
pub fn collect_host_routines(discovered: &DiscoveredWorkspaces) -> HostRoutines {
    collect_host_routines_across(&[discovered])
}

/// Collect routines across `groups` of discovered workspaces together, failing
/// closed on host-wide name collisions before filtering replica checkouts down
/// to their [replica-local](runs_in_replica) routines.
pub(crate) fn collect_host_routines_across(groups: &[&DiscoveredWorkspaces]) -> HostRoutines {
    let workspaces = groups
        .iter()
        .flat_map(|discovered| discovered.entries.iter().chain(&discovered.replicas))
        .collect::<Vec<_>>();
    let mut collection = collect_routines(&workspaces);
    let replica_owners: BTreeMap<PathBuf, String> = groups
        .iter()
        .flat_map(|discovered| discovered.replicas.iter())
        .map(|(workspace, runtime)| {
            let owner = runtime
                .base()
                .role()
                .replica_owner()
                .map(str::to_owned)
                .or_else(|| workspace.owner_machine_id.clone())
                .unwrap_or_else(|| "its owner".to_string());
            (runtime.base().shared_root(), owner)
        })
        .collect();
    let mut owner_only = Vec::new();
    collection.routines.retain(|routine| {
        let Some(owner) = replica_owners.get(&routine.source_orbit_dir) else {
            return true;
        };
        if runs_in_replica(&routine.definition) {
            return true;
        }
        owner_only.push(OwnerOnlyRoutine {
            routine: routine.clone(),
            owner_machine: owner.clone(),
            reason: replica_owner_only_reason(&routine.definition, owner),
        });
        false
    });
    HostRoutines {
        collection,
        owner_only,
    }
}

/// Reject host routine names that a registered workspace outside `discovered`
/// also declares, when the provider scoped discovery to a subset of the host.
/// Host scheduler state is keyed by routine name alone, so a collision fails
/// closed across the whole host. Returns `false` when `deadline` passed before
/// the peer scan finished: the scan could not rule a collision out.
pub(crate) fn apply_peer_name_collisions(
    provider: &dyn RoutineWorkspaceProvider,
    global_root: &Path,
    discovered: &DiscoveredWorkspaces,
    host: &mut HostRoutines,
    deadline: Option<std::time::Instant>,
) -> Result<bool, OrbitError> {
    let routine_names: BTreeSet<String> = host
        .collection
        .routines
        .iter()
        .map(|routine| routine.definition.name.clone())
        .chain(
            host.owner_only
                .iter()
                .map(|owned| owned.routine.definition.name.clone()),
        )
        .collect();
    let peers = provider.discover_name_collision_peers(
        global_root,
        discovered,
        &routine_names,
        deadline,
    )?;
    if !peers.entries.is_empty() || !peers.replicas.is_empty() {
        drop_peer_name_collisions(discovered, &peers, host);
    }
    Ok(deadline.is_none_or(|deadline| std::time::Instant::now() < deadline))
}

/// Apply host-wide name collision rejection against `peers` when workspace
/// discovery was scoped to a subset of the host, dropping colliding routines
/// from `host` and keeping only collision errors for the selected workspaces'
/// dropped definitions.
fn drop_peer_name_collisions(
    discovered: &DiscoveredWorkspaces,
    peers: &DiscoveredWorkspaces,
    host: &mut HostRoutines,
) {
    let combined = collect_host_routines_across(&[discovered, peers]);
    let surviving_routines: BTreeSet<&str> = combined
        .collection
        .routines
        .iter()
        .map(|routine| routine.definition.name.as_str())
        .collect();
    let surviving_owner_only: BTreeSet<&str> = combined
        .owner_only
        .iter()
        .map(|owned| owned.routine.definition.name.as_str())
        .collect();
    let mut dropped_paths: BTreeSet<PathBuf> = BTreeSet::new();
    host.collection.routines.retain(|routine| {
        let keep = surviving_routines.contains(routine.definition.name.as_str());
        if !keep {
            dropped_paths.insert(routine.path.clone());
        }
        keep
    });
    host.owner_only.retain(|owned| {
        let keep = surviving_owner_only.contains(owned.routine.definition.name.as_str());
        if !keep {
            dropped_paths.insert(owned.routine.path.clone());
        }
        keep
    });
    if !dropped_paths.is_empty() {
        for error in combined.collection.errors {
            if error
                .path
                .as_ref()
                .is_some_and(|path| dropped_paths.contains(path))
            {
                host.collection.errors.push(error);
            }
        }
    }
}

/// Whether `orbit_dir` contains any parseable routine definition whose declared
/// `name` is in `names`. Unreadable directories and unparseable files are
/// ignored, matching `collect_host_routines`.
pub fn declares_any_routine_name(orbit_dir: &Path, names: &BTreeSet<String>) -> bool {
    !names.is_empty()
        && orbit_automation::routines::loader::declared_routine_names(orbit_dir)
            .keys()
            .any(|name| names.contains(name))
}

fn collect_routines(workspaces: &[&(Workspace, Run)]) -> RoutineCollection {
    let job_names_by_root = preload_job_execution_names(workspaces);
    let sources = workspaces
        .iter()
        .map(|(workspace, runtime)| RoutineSource {
            workspace: workspace.name.clone(),
            orbit_dir: runtime.base().shared_root(),
        })
        .collect::<Vec<_>>();
    let plugin_states = workspace_plugin_states(workspaces);
    let mut collection =
        collect_from_sources(&sources, &job_names_by_root, &move |path, _definition| {
            inactive_plugin_skip(path, &plugin_states)
        });
    narrow_retired_advice(&sources, &mut collection);
    collection
}

/// The routines directory as discovery spells the paths under it.
///
/// Discovery resolves symlinks in the Orbit directory before it lists, so every
/// loaded or retired routine path is symlink-free. A caller that matches those
/// paths against a workspace's routines directory has to resolve the directory
/// the same way, or a workspace reached through a symlinked ancestor (macOS
/// `/tmp` and `/var`, a symlinked home) never matches its own files.
fn discovered_routines_dir(orbit_dir: &Path) -> PathBuf {
    std::fs::canonicalize(orbit_dir)
        .unwrap_or_else(|_| orbit_dir.to_path_buf())
        .join(ROUTINES_DIR)
}

/// Plugin installs are host-local, but each workspace narrows them with its
/// own `[plugin_enablement]` toggles, so the active set is per workspace.
fn workspace_plugin_states(workspaces: &[&(Workspace, Run)]) -> Vec<WorkspacePluginState> {
    workspaces
        .iter()
        .map(|(workspace, runtime)| {
            let load = runtime.host().plugin_load();
            WorkspacePluginState {
                workspace: workspace.name.clone(),
                routines_dir: discovered_routines_dir(&runtime.base().shared_root()),
                active: load
                    .active()
                    .map(|plugin| plugin.namespace().to_string())
                    .collect(),
                switched_off: load
                    .registered
                    .iter()
                    .filter(|entry| load.is_disabled_in_workspace(&entry.name))
                    .map(|entry| entry.name.clone())
                    .collect(),
            }
        })
        .collect()
}

/// Skip a definition a plugin seeded while that plugin is disabled, removed,
/// or switched off in the workspace the definition lives in.
///
/// The seeded file stays on disk with the operator's edits; it simply does not
/// fire, and the reason names the plugin (design §4.5). This is deliberately
/// not a load error: a disabled plugin is an ordinary operator state, not a
/// broken workspace. The judgement is the shared
/// [`inactive_plugin`](crate::app::plugin::inactive_plugin) rule, so
/// `routine list` hides exactly what the sweep skips.
fn inactive_plugin_skip(path: &Path, states: &[WorkspacePluginState]) -> Option<String> {
    use crate::app::plugin::inactive_plugin;
    if let Some(state) = states
        .iter()
        .find(|state| path.starts_with(&state.routines_dir))
    {
        return inactive_plugin(&state.routines_dir, path, state)
            .map(|inactive| inactive.reason(path, Some(&state.workspace)));
    }
    // A collected path can miss the lexical prefix when an ancestor is a
    // symlink (macOS `/tmp`). Resolve it and read only when that canonical
    // file sits inside a discovered routines directory and is not itself a
    // symlink. A path outside every discovered directory is not opened.
    let canonical = std::fs::canonicalize(path).ok()?;
    if std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return None;
    }
    let state = states
        .iter()
        .find(|state| canonical.starts_with(&state.routines_dir))?;
    inactive_plugin(&state.routines_dir, &canonical, &HostPluginActivity(states))
        .map(|inactive| inactive.reason(path, None))
}

/// Discovery states the synchronization step for every retired definition
/// because it cannot tell one Orbit seeded from one the operator wrote. Core
/// owns the managed-routine templates and the manifest, so it is the layer
/// that can: replace the advice wherever synchronization would leave the file
/// exactly where it is, so the operator is never sent back to a command that
/// reports `unchanged` forever [DANI-10502].
fn narrow_retired_advice(sources: &[RoutineSource], collection: &mut RoutineCollection) {
    let routines_dirs: BTreeMap<&str, PathBuf> = sources
        .iter()
        .map(|source| {
            (
                source.workspace.as_str(),
                discovered_routines_dir(&source.orbit_dir),
            )
        })
        .collect();
    for retired in &mut collection.retired {
        let Some(routines_dir) = routines_dirs.get(retired.source_workspace.as_str()) else {
            continue;
        };
        if sync_retires_routine(routines_dir, &retired.path) {
            continue;
        }
        if let Some(kind) = retired.retired_trigger {
            retired.reason = retired_trigger_reason(kind, &manual_retirement_advice(&retired.path));
            continue;
        }
        let Some(retirement) = retired_routine_job_reason(&retired.job) else {
            continue;
        };
        retired.reason = retired_routine_reason(
            &retired.job,
            retirement,
            &manual_retirement_advice(&retired.path),
        );
    }
}

fn collect_from_sources(
    sources: &[RoutineSource],
    job_names_by_root: &BTreeMap<PathBuf, std::rc::Rc<V2JobExecutionMembership>>,
    skip: &orbit_automation::routines::loader::RoutineSkipRule<'_>,
) -> RoutineCollection {
    orbit_automation::routines::loader::collect_routines_with_skips(
        sources,
        &|root, job| {
            job_names_by_root
                .get(root)
                .map(|membership| RoutineCatalogLookup {
                    resolves: membership.names.contains(job),
                    error: (!membership.errors.is_empty()).then(|| {
                        membership
                            .errors
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join("; ")
                    }),
                })
                .unwrap_or_default()
        },
        skip,
    )
}

/// What one workspace's job execution membership is built from: the global
/// job layer, the workspace job layer when that directory is on disk, and the
/// active plugins' job files, in layer order. Workspaces on one host share
/// the global layer and usually the plugin set, so keying the parse by these
/// inputs reads the global job YAML once per collection instead of once per
/// workspace. A workspace jobs directory that is not on disk contributes
/// nothing to the catalog; one equal to the global jobs directory still
/// matters, because it switches off the shipped-default exclusion, so it
/// stays in the key either way.
fn membership_share_key(runtime: &Host) -> (PathBuf, Option<PathBuf>, Vec<PathBuf>) {
    let paths = runtime.base().paths();
    let global_dir = paths.global_dir.clone();
    let jobs_dir = paths.jobs_dir.clone();
    let workspace_jobs_dir =
        (jobs_dir.is_dir() || jobs_dir == global_dir.join("resources/jobs")).then_some(jobs_dir);
    let plugin_job_files = runtime
        .plugin_load()
        .active()
        .flat_map(|plugin| plugin.definitions.jobs.iter().cloned())
        .collect();
    (global_dir, workspace_jobs_dir, plugin_job_files)
}

fn preload_job_execution_names(
    workspaces: &[&(Workspace, Run)],
) -> BTreeMap<PathBuf, std::rc::Rc<V2JobExecutionMembership>> {
    let mut job_names_by_root = BTreeMap::new();
    let mut shared: BTreeMap<
        (PathBuf, Option<PathBuf>, Vec<PathBuf>),
        std::rc::Rc<V2JobExecutionMembership>,
    > = BTreeMap::new();
    for (_, runtime) in workspaces {
        let membership = shared
            .entry(membership_share_key(runtime.host()))
            .or_insert_with(|| std::rc::Rc::new(load_v2_job_execution_membership(runtime.host())))
            .clone();
        job_names_by_root
            .entry(runtime.base().shared_root())
            .or_insert(membership);
    }
    job_names_by_root
}
