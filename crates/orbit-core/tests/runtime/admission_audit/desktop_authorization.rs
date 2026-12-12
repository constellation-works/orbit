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
    let agent = session(false);
    let snapshot = task::desktop_task_write(
        runtime.run(),
        create("authority-create"),
        None,
        None,
        &agent,
    )
    .unwrap()
    .snapshot;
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
    let anonymous = ToolSessionContext::default();
    let anonymous_snapshot =
        task::desktop_task_snapshot(runtime.run(), &snapshot.task.id, &anonymous).unwrap();
    assert!(!anonymous_snapshot.actions.edit.enabled);
    let mut crew_edit = edit.clone();
    if let DesktopTaskOperation::Edit { fields, .. } = &mut crew_edit.operation {
        fields.status = None;
        fields.crew = Some(String::new());
    }
    assert!(task::desktop_task_write(runtime.run(), crew_edit, None, None, &anonymous).is_err());
    assert!(task::desktop_task_write(runtime.run(), edit.clone(), None, None, &anonymous).is_err());
    assert_eq!(
        task::desktop_task_snapshot(runtime.run(), &snapshot.task.id, &agent)
            .unwrap()
            .revision,
        snapshot.revision
    );
    let result = task::desktop_task_write(runtime.run(), edit.clone(), None, None, &agent).unwrap();
    assert!(task::desktop_task_write(runtime.run(), edit, None, None, &anonymous).is_err());
    assert_eq!(
        task::desktop_task_snapshot(runtime.run(), &snapshot.task.id, &agent)
            .unwrap()
            .revision,
        result.snapshot.revision
    );
}
