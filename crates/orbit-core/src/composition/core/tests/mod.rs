use orbit_store::maintenance::task_registry::task_registry_path;
use orbit_types::identity::RecordActorKind;
use serde_json::json;

use super::{Core, Layers, Opening, core_for_request};
use crate::app::{DashboardOrigin, Session, config, task};
use crate::runtime::OrbitRuntimeRoots;
use crate::runtime::context::ActorIdentity;

fn lazy_workspace(root: &tempfile::TempDir) -> (Core, std::path::PathBuf) {
    let global_root = root.path().join("home/.orbit");
    let shared_root = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global_root).expect("global root");
    std::fs::create_dir_all(&shared_root).expect("workspace root");
    std::fs::write(shared_root.join("config.toml"), "# workspace\n").expect("workspace config");
    crate::composition::seed_identity(&global_root).expect("machine identity");
    let registry = task_registry_path(&global_root);
    let roots = OrbitRuntimeRoots {
        global_root,
        local_root: shared_root.clone(),
        shared_root,
    };
    let env = orbit_common::Env::from_vars([("HOME", root.path().join("home"))]);
    let core = Opening::unbound(&env, &roots, None)
        .expect("open base")
        .with_actor(ActorIdentity::unidentified(Some("daniel".into())))
        .into_service_core();
    (core, registry)
}

#[test]
fn scoped_config_and_task_reads_open_only_the_layers_they_need() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &scoped_config_and_task_reads_open_only_the_layers_they_need,
    )) {
        return;
    }
    let root = tempfile::tempdir().expect("temporary workspace");
    let (core, registry) = lazy_workspace(&root);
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

    // Deriving request handles for guest or operator sessions on an
    // unidentified server opens no store, host or run layer and creates no
    // database file.
    let guest = core_for_request(&core, Session::new(false));
    let operator = core_for_request(&core, Session::new(true));
    assert!(workspace.stored.get().is_none());
    assert!(workspace.host.get().is_none());
    assert!(workspace.run.get().is_none());
    assert!(workspace.named.get().is_none());
    assert!(!paths.audit_db.exists());
    assert!(!paths.semantic_db.exists());
    assert!(!registry.exists());

    assert_eq!(guest.base().actor().label, "unidentified");
    assert_eq!(operator.base().actor().label, "human:daniel");
    assert_eq!(
        core_for_request(&operator, Session::new(false))
            .base()
            .actor()
            .label,
        "unidentified"
    );
    assert!(workspace.stored.get().is_none());
    assert!(workspace.host.get().is_none());
    assert!(workspace.run.get().is_none());
    assert!(!paths.audit_db.exists());

    // Opening stored via the operator handle keeps host and run unopened and
    // leaves the server and non-operator handles `unidentified`.
    task::exec(&operator, task::Command::Contention).expect("read task locks");
    assert!(workspace.stored.get().is_some());
    assert!(paths.audit_db.exists());
    assert!(!paths.semantic_db.exists());
    assert!(workspace.host.get().is_none());
    assert!(workspace.run.get().is_none());
    assert_eq!(
        operator
            .stored()
            .expect("operator stored")
            .base()
            .actor()
            .label,
        "human:daniel"
    );
    assert_eq!(
        guest.stored().expect("guest stored").base().actor().label,
        "unidentified"
    );
    assert_eq!(
        core.stored().expect("server stored").base().actor().label,
        "unidentified"
    );

    // Opening host via the operator handle keeps run unopened and preserves
    // both actors.
    assert_eq!(
        operator.host().expect("operator host").base().actor().label,
        "human:daniel"
    );
    assert!(workspace.run.get().is_none());
    assert_eq!(
        core.host().expect("server host").base().actor().label,
        "unidentified"
    );

    // Dashboard task writes record `human:daniel` for the operator session and
    // `unidentified` for the non-operator session.
    let task_record = task::add_task(
        guest.run().expect("guest run"),
        task::TaskAddParams {
            title: "Lazy operator write check".into(),
            ..Default::default()
        },
    )
    .expect("add task");
    let update = |description: &str| {
        task::Command::dashboard(task::DashboardWrite {
            verb: "update",
            target_id: None,
            caller: None,
            role: None,
            model: None,
            detail: json!({}),
            origin: DashboardOrigin::default(),
            action: task::DashboardAction::Update {
                id: task_record.id.clone(),
                input: Box::new(task::TaskUpdateInput {
                    description: Some(description.into()),
                    ..Default::default()
                }),
                allow_missing_context: false,
                status_note: None,
            },
        })
    };
    task::exec(&guest, update("guest edit")).expect("guest update");
    task::exec(&operator, update("operator edit")).expect("operator update");
    let history = task::get_task_history(core.stored().expect("stored"), &task_record.id)
        .expect("task history");
    let guest_entry = history
        .iter()
        .find(|entry| {
            entry
                .actor
                .as_deref()
                .is_some_and(|a| a.label == "unidentified")
        })
        .expect("guest history entry");
    assert_eq!(
        guest_entry.actor.as_deref().unwrap().actor_kind,
        RecordActorKind::Unknown
    );
    let operator_entry = history
        .iter()
        .rev()
        .find(|entry| {
            entry
                .actor
                .as_deref()
                .is_some_and(|a| a.label == "human:daniel")
        })
        .expect("operator history entry");
    assert_eq!(
        operator_entry.actor.as_deref().unwrap().actor_kind,
        RecordActorKind::Human
    );
    assert_eq!(
        core.run().expect("server run").base().actor().label,
        "unidentified"
    );
}
