use orbit_core::app::task;
use orbit_types::desktop::*;
use orbit_types::tool::ToolSessionContext;

use super::desktop_support::{create, session};
use super::task_support::{enter_isolated_child, test_runtime};

// A crafted empty session cannot be produced by the ordinary MCP launcher;
// exercise this authority boundary directly, including a stolen retry identity.
#[test]
fn desktop_status_receipt_does_not_grant_authority() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "desktop_status_receipt_does_not_grant_authority",
    ) {
        return;
    }

    if !enter_isolated_child(
        module_path!(),
        "desktop_status_receipt_does_not_grant_authority",
    ) {
        return;
    }
    let (_root, runtime) = test_runtime();
    let anonymous = ToolSessionContext::default();
    let agent = session(false);
    let operator = session(true);
    assert!(matches!(
        task::desktop_task_write(&runtime, create("anonymous-create"), None, None, &anonymous),
        Err(orbit_common::OrbitError::CapabilityDenied(_))
    ));
    assert!(
        task::list_tasks(runtime.stored()).unwrap().is_empty(),
        "an unauthorized guarded create must write no task"
    );
    let snapshot =
        task::desktop_task_write(&runtime, create("authority-create"), None, None, &agent)
            .unwrap()
            .snapshot;
    assert!(matches!(
        task::desktop_task_write(&runtime, create("authority-create"), None, None, &anonymous),
        Err(orbit_common::OrbitError::CapabilityDenied(_))
    ));
    let operator_created =
        task::desktop_task_write(&runtime, create("operator-create"), None, None, &operator)
            .unwrap();
    assert_ne!(operator_created.snapshot.task.id, snapshot.task.id);
    let edit = DesktopTaskRequest {
        request_id: "authority-status".into(),
        operation: DesktopTaskOperation::Edit {
            id: snapshot.task.id.clone(),
            expected_revision: snapshot.revision.clone(),
            fields: DesktopTaskFields {
                status: Some(orbit_types::task::TaskStatus::Backlog),
                ..Default::default()
            },
        },
    };
    let anonymous_snapshot =
        task::desktop_task_snapshot(&runtime, &snapshot.task.id, &anonymous).unwrap();
    assert!(!anonymous_snapshot.actions.edit.enabled);
    let mut crew_edit = edit.clone();
    if let DesktopTaskOperation::Edit { fields, .. } = &mut crew_edit.operation {
        fields.status = None;
        fields.crew = Some(String::new());
    }
    assert!(task::desktop_task_write(&runtime, crew_edit, None, None, &anonymous).is_err());
    assert!(task::desktop_task_write(&runtime, edit.clone(), None, None, &anonymous).is_err());
    assert_eq!(
        task::desktop_task_snapshot(&runtime, &snapshot.task.id, &agent)
            .unwrap()
            .revision,
        snapshot.revision
    );
    let result = task::desktop_task_write(&runtime, edit.clone(), None, None, &agent).unwrap();
    assert!(task::desktop_task_write(&runtime, edit, None, None, &anonymous).is_err());
    assert_eq!(
        task::desktop_task_snapshot(&runtime, &snapshot.task.id, &agent)
            .unwrap()
            .revision,
        result.snapshot.revision
    );

    // A bound owner checkout refuses guarded create when the local machine
    // identity disagrees with the registered owner machine identity.
    let global = runtime.base().global_root();
    let orbit_dir = runtime.base().paths().orbit_dir.clone();
    let repo_root = runtime.base().paths().repo_root.clone();
    std::fs::write(
        global.join(orbit_registry::machine_identity::CONFIG_TOML_FILE),
        "[machine]\nid = \"hm_local_machine01\"\nname = \"fixture\"\ntask_prefix = \"TST\"\n",
    )
    .unwrap();
    let workspace_id = runtime.base().workspace_id().unwrap();
    let binding = orbit_core::app::workspace::WorkspaceRuntimeBinding {
        logical_workspace_id: workspace_id.clone(),
        task_partition_id: workspace_id,
        owner_machine_id: Some("hm_other_owner0001".into()),
        checkout_role: Some(orbit_types::workspace::WorkspaceCheckoutRole::Owner),
        repo_root,
        ship_mode: orbit_core::app::run::ShipMode::Local,
        base_branch: Some("agent-main".into()),
    };
    let roots = orbit_core::runtime::OrbitRuntimeRoots {
        global_root: global,
        shared_root: orbit_dir.clone(),
        local_root: orbit_dir,
    };
    let mismatched = orbit_core::runtime::with_automation_machine_identity(
        orbit_core::composition::Opening::bound(
            &orbit_common::EnvSnapshot::capture(),
            &roots,
            binding,
            None,
        )
        .unwrap()
        .into_run()
        .unwrap(),
        Some("hm_local_machine01".into()),
    );
    let refused =
        task::desktop_task_write(&mismatched, create("owner-mismatch"), None, None, &agent)
            .unwrap_err();
    assert!(
        matches!(
            &refused,
            orbit_common::OrbitError::CapabilityRefused(message) if message.contains("owner host")
        ),
        "owner-host mismatch must fail closed with CapabilityRefused: {refused:?}"
    );
}
