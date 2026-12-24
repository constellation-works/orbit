use orbit_store::maintenance::task_registry::task_registry_path;

use super::{Layers, Opening};
use crate::app::{config, task};
use crate::runtime::OrbitRuntimeRoots;

#[test]
fn scoped_config_and_task_reads_open_only_the_layers_they_need() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &scoped_config_and_task_reads_open_only_the_layers_they_need,
    )) {
        return;
    }
    let root = tempfile::tempdir().expect("temporary workspace");
    let global_root = root.path().join("home/.orbit");
    let shared_root = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global_root).expect("global root");
    std::fs::create_dir_all(&shared_root).expect("workspace root");
    std::fs::write(shared_root.join("config.toml"), "# workspace\n").expect("workspace config");
    let registry = task_registry_path(&global_root);
    let roots = OrbitRuntimeRoots {
        global_root,
        local_root: shared_root.clone(),
        shared_root,
    };
    // A session exercises the read independently of CLI invocation auditing.
    let env = orbit_common::EnvSnapshot::from_vars([("HOME", root.path().join("home"))]);
    let core = Opening::unbound(&env, &roots, None)
        .expect("open base")
        .into_service_core();
    let Layers::Lazy(workspace) = core.layers.as_ref() else {
        panic!("eager workspace")
    };
    let paths = core.base().persistence();
    let config::Outcome::Shown(view) = config::exec(
        &core,
        config::Command::Show {
            scope: config::ConfigReadScope::Workspace,
        },
    )
    .expect("read workspace config") else {
        panic!("expected config view")
    };
    assert!(matches!(*view, config::ConfigShowData::Scoped { roots, .. } if roots.store_exists));
    assert!(workspace.stored.get().is_none());
    assert!(!paths.audit_db.exists());
    assert!(!paths.semantic_db.exists());
    assert!(!registry.exists());

    task::exec(&core, task::Command::Contention).expect("read task locks");
    assert!(workspace.stored.get().is_some());
    assert!(paths.audit_db.exists());
    assert!(!paths.semantic_db.exists());
    assert!(workspace.host.get().is_none());
    assert!(workspace.run.get().is_none());
}
