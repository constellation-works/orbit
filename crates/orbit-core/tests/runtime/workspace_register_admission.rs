//! The workspace app owns the dashboard's replica-registration admission:
//! a session without the operator capability is denied and recorded once
//! before any request is read, and only an admitted session reaches the write.

use orbit_common::{EnvSnapshot, OrbitError};
use orbit_core::app::host::Ports;
use orbit_core::app::workspace::{
    DashboardRegistration, RegisterRefusal, RegisterReplicaError, ReplicaRegistration,
    ReplicaWorkspace, admit_register_replica, register_replica,
};
use orbit_core::app::{DashboardOrigin, Session};
use orbit_core::test_support::fixture_store::{AuditEventFilter, Store};
use orbit_types::telemetry::AuditEventStatus;
use std::path::Path;

use super::host_dashboard::{UnusedProbe, UnusedPullDrains};

fn register_audits(
    global_root: &Path,
    env: &EnvSnapshot,
) -> Vec<orbit_types::telemetry::AuditEvent> {
    let audit_db = orbit_config::resolved_audit_db_path(
        env,
        &orbit_config::ConfigRoots::global_only(global_root),
    )
    .expect("audit db path");
    if !audit_db.exists() {
        return Vec::new();
    }
    let store = Store::open_read_only(&audit_db).expect("open audit store");
    let snapshot = store.read().expect("read audit store");
    snapshot
        .audit_event()
        .list(&AuditEventFilter {
            target_type: Some("workspace.register".into()),
            ..Default::default()
        })
        .expect("list workspace.register audits")
}

fn audit(operator: bool) -> DashboardRegistration {
    DashboardRegistration {
        session: Session::new(operator),
        origin: DashboardOrigin {
            session: Some("web-session-1".into()),
            ..Default::default()
        },
        caller: Some("caller-1".into()),
    }
}

#[test]
fn a_non_operator_is_denied_and_recorded_once_before_any_request_is_read() {
    let temp = tempfile::tempdir().expect("tempdir");
    let global_root = temp.path();
    let env = EnvSnapshot::default();

    let Err(err) = admit_register_replica(global_root, &env, audit(false)) else {
        panic!("a non-operator session must be denied");
    };
    match err {
        OrbitError::AuthorizationDenied(denial) => {
            assert_eq!(denial.operation.id, "workspace.register");
        }
        other => panic!("expected AuthorizationDenied, got {other:?}"),
    }
    let rows = register_audits(global_root, &env);
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert_eq!(rows[0].command, "dashboard.operations");
    assert_eq!(rows[0].status, AuditEventStatus::Denied);
    assert_eq!(rows[0].target_id.as_deref(), Some("unread"));
    assert_eq!(rows[0].session_id.as_deref(), Some("web-session-1"));
    let args: serde_json::Value =
        serde_json::from_str(rows[0].arguments_json.as_deref().expect("arguments_json"))
            .expect("valid json");
    assert_eq!(args["caller"], "caller-1");
    assert!(
        !orbit_registry::workspace_registry::registry_path_for(global_root).exists(),
        "a denial writes no registry"
    );
}

#[test]
fn an_operator_is_admitted_without_a_row_and_its_run_records_one_outcome() {
    let temp = tempfile::tempdir().expect("tempdir");
    let global_root = temp.path();
    let env = EnvSnapshot::default();

    let admitted = admit_register_replica(global_root, &env, audit(true))
        .expect("an operator session is admitted");
    assert!(
        register_audits(global_root, &env).is_empty(),
        "admission records nothing"
    );

    let probe = UnusedProbe;
    let pull_drains = UnusedPullDrains;
    let Err(err) = register_replica(
        Ports {
            probe: &probe,
            pull_drains: &pull_drains,
        },
        global_root,
        &env,
        admitted,
        ReplicaRegistration {
            root: "/no/such/checkout".into(),
            owner: "hm_0000000000000099".into(),
            workspace: ReplicaWorkspace {
                id: "ws_demo".into(),
                name: "demo".into(),
                retired_names: Vec::new(),
                base_branch: "main".into(),
                ship_mode: "pr".into(),
                git_remote: "https://github.com/example/demo.git".into(),
            },
            owner_ssh: None,
            dry_run: false,
            role: Some("owner".into()),
        },
    ) else {
        panic!("an owner role is refused");
    };
    assert!(
        matches!(
            err,
            RegisterReplicaError::Refused {
                refusal: RegisterRefusal::RoleNotReplica,
                ..
            }
        ),
        "{err:?}"
    );
    let rows = register_audits(global_root, &env);
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert_eq!(rows[0].target_id.as_deref(), Some("ws_demo"));
    assert_ne!(rows[0].status, AuditEventStatus::Denied);
}
