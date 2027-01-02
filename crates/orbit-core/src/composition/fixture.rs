//! Each standalone runtime fixture acts as its own entry point.

use orbit_common::{Env, OrbitError};
use orbit_config::{ConfigScope, ConfigStore};
use orbit_types::identity::LEGACY_TASK_PREFIX;
use std::path::Path;

use super::Opening;
use super::runtime::{prepare_resolved_config, runtime_config_loader};
#[cfg(unix)]
use crate::runtime::plugin::report_audit_row;
use crate::runtime::{Base, OrbitRuntimeRoots, Run, StateAccess, Stored, WorkspaceRuntimeBinding};

/// Give a fixture's global root the machine identity `orbit init` would have
/// written, so its first task can be added. It keeps the historical `ORB`
/// prefix fixtures assert, which `orbit init` refuses for a new machine. A
/// root that already has an identity keeps it, and every other key stays.
pub fn seed_identity(global_root: &Path) -> Result<(), OrbitError> {
    if !matches!(
        orbit_registry::inspect_machine_identity(global_root)?,
        orbit_registry::MachineIdentityState::Absent
    ) {
        return Ok(());
    }
    let path = global_root.join("config.toml");
    let mut store = ConfigStore::open(&Env::capture(), ConfigScope::Global, path)?;
    store.set_machine_identity("hm_00000000000000f1", "fixture", LEGACY_TASK_PREFIX)?;
    store.save()
}

pub fn from_roots(global_root: &Path, workspace_root: &Path) -> Result<Run, OrbitError> {
    seed_identity(global_root)?;
    super::from_resolved_roots(&Env::capture(), global_root, workspace_root, workspace_root)
        .map(|run| run.map_host(|host| host.with_fixture_confinement(false)))
}

pub fn from_roots_with_binding(
    global_root: &Path,
    workspace_root: &Path,
    binding: WorkspaceRuntimeBinding,
) -> Result<Run, OrbitError> {
    seed_identity(global_root)?;
    let roots = OrbitRuntimeRoots {
        global_root: global_root.into(),
        shared_root: workspace_root.into(),
        local_root: workspace_root.into(),
    };
    Opening::bound(&Env::capture(), &roots, binding, None)?.into_run()
}

pub fn in_memory() -> Result<Run, OrbitError> {
    let temp_dir = tempfile::Builder::new()
        .prefix("orbit-in-memory-")
        .tempdir()?;
    let data_root = temp_dir.path().to_path_buf();
    seed_identity(&data_root)?;
    let workspace_root = data_root.join(".orbit");
    let binding = WorkspaceRuntimeBinding {
        logical_workspace_id: "ws_memory".into(),
        task_partition_id: "ws_memory".into(),
        owner_machine_id: None,
        checkout_role: None,
        repo_root: data_root.clone(),
        ship_mode: orbit_types::workflow::ShipMode::Local,
        base_branch: None,
    };
    let roots = OrbitRuntimeRoots {
        global_root: data_root,
        shared_root: workspace_root.clone(),
        local_root: workspace_root,
    };
    let env = Env::capture();
    let config = prepare_resolved_config(&env, &roots.global_root, &roots.shared_root)?;
    let paths = Stored::workspace_paths(&roots, Some(&binding), false)?;
    let base = Base::open(
        paths,
        &env,
        Some(binding),
        &config,
        runtime_config_loader(env.clone(), &roots.global_root, &roots.shared_root),
        None,
        Some(temp_dir),
    )?;
    let store = super::open_store(&base.persistence().audit_db)?;
    let stored = Stored::open(base, store, StateAccess::Write, None, Default::default())?;
    #[cfg(unix)]
    let stored = stored.with_audit_row_reporter(report_audit_row);
    Run::open(stored)
}
