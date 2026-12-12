use orbit_common::{Env, OrbitError};
use orbit_core::app::host::{
    DashboardHostEdit, HostRow, Ports, Probe, ProbedHost, PullDrains, admit_dashboard_edit,
    dashboard_edit,
};
use orbit_core::app::{DashboardOrigin, Session};
use orbit_core::test_support::fixture_store::{AuditEventFilter, Store};
use orbit_registry::hosts::HostEntry;
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workspace::{Workspace, WorkspaceCheckout};
use std::path::Path;

struct UnusedProbe;

impl Probe for UnusedProbe {
    fn remote_row(&self, _target: &HostEntry, _caller_machine_id: &str, _probe: bool) -> HostRow {
        panic!("probe should not be called")
    }

    fn doctor_row(&self, _target: &HostEntry, _caller_machine_id: &str) -> HostRow {
        panic!("probe should not be called")
    }

    fn probe_ssh(&self, _ssh: &str, _caller_machine_id: &str) -> Result<ProbedHost, OrbitError> {
        panic!("probe should not be called")
    }
}

struct UnusedPullDrains;

impl PullDrains for UnusedPullDrains {
    fn open_read_only(
        &self,
        _global_root: &Path,
        _workspace: &Workspace,
        _checkout: &WorkspaceCheckout,
    ) -> Result<orbit_core::Core, OrbitError> {
        panic!("pull_drains should not be called")
    }
}

fn host_edit_audits(global_root: &Path, env: &Env) -> Vec<orbit_types::telemetry::AuditEvent> {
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
            target_type: Some("host.edit".into()),
            ..Default::default()
        })
        .expect("list host.edit audits")
}

#[test]
fn dashboard_edit_denies_non_operator_session_and_records_audit_row() {
    let temp = tempfile::tempdir().expect("tempdir");
    let global_root = temp.path();
    let env = Env::default();
    let probe = UnusedProbe;
    let pull_drains = UnusedPullDrains;
    let ports = Ports {
        probe: &probe,
        pull_drains: &pull_drains,
    };

    for (edit, expected_op, expected_target) in [
        (
            DashboardHostEdit::Add {
                ssh: "alpha.example",
                name: Some("alpha"),
            },
            "add",
            "alpha",
        ),
        (
            DashboardHostEdit::Rename {
                host: "alpha",
                name: "beta",
            },
            "rename",
            "alpha",
        ),
        (
            DashboardHostEdit::Remove {
                host: "alpha",
                force: true,
            },
            "remove",
            "alpha",
        ),
    ] {
        let origin = DashboardOrigin {
            host: Some("test-host".into()),
            session: Some("web-session-1".into()),
            ..Default::default()
        };
        let err = dashboard_edit(ports, global_root, &env, Session::new(false), origin, edit)
            .expect_err("non-operator session must be denied");
        match err {
            OrbitError::AuthorizationDenied(denial) => {
                assert_eq!(denial.operation.id, "host.edit");
            }
            other => panic!("expected AuthorizationDenied, got {other:?}"),
        }
        let rows = host_edit_audits(global_root, &env);
        let latest = rows.first().expect("recorded denial row");
        assert_eq!(latest.command, "dashboard.operations");
        assert_eq!(latest.status, AuditEventStatus::Denied);
        assert_eq!(latest.target_type.as_deref(), Some("host.edit"));
        assert_eq!(latest.target_id.as_deref(), Some(expected_target));
        assert_eq!(latest.session_id.as_deref(), Some("web-session-1"));
        assert!(
            latest
                .error_message
                .as_deref()
                .is_some_and(|m| !m.is_empty())
        );
        let args: serde_json::Value =
            serde_json::from_str(latest.arguments_json.as_deref().expect("arguments_json"))
                .expect("valid json");
        assert_eq!(args["operation"], expected_op);
    }

    assert_eq!(host_edit_audits(global_root, &env).len(), 3);
    assert!(!orbit_registry::hosts::hosts_path(global_root).exists());
}

#[test]
fn admit_dashboard_edit_enforces_operator_and_audits_only_denials() {
    let temp = tempfile::tempdir().expect("tempdir");
    let global_root = temp.path();
    let env = Env::default();

    admit_dashboard_edit(
        Some(global_root),
        &env,
        Session::new(true),
        DashboardOrigin::default(),
        serde_json::json!({"operation": "add"}),
        "unread",
    )
    .expect("operator session should be admitted");
    assert!(
        host_edit_audits(global_root, &env).is_empty(),
        "admitted pre-body check writes no audit row"
    );

    let err = admit_dashboard_edit(
        Some(global_root),
        &env,
        Session::new(false),
        DashboardOrigin {
            session: Some("web-session-2".into()),
            ..Default::default()
        },
        serde_json::json!({"operation": "rename"}),
        "alpha",
    )
    .expect_err("non-operator session must be denied");
    match err {
        OrbitError::AuthorizationDenied(denial) => {
            assert_eq!(denial.operation.id, "host.edit");
        }
        other => panic!("expected AuthorizationDenied, got {other:?}"),
    }

    let rows = host_edit_audits(global_root, &env);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].command, "dashboard.operations");
    assert_eq!(rows[0].status, AuditEventStatus::Denied);
    assert_eq!(rows[0].target_id.as_deref(), Some("alpha"));
    assert_eq!(rows[0].session_id.as_deref(), Some("web-session-2"));
    let args: serde_json::Value =
        serde_json::from_str(rows[0].arguments_json.as_deref().expect("arguments_json"))
            .expect("valid json");
    assert_eq!(args["operation"], "rename");
}

#[test]
fn admit_dashboard_edit_denies_without_an_audit_root_and_writes_no_row() {
    let temp = tempfile::tempdir().expect("tempdir");
    let global_root = temp.path();
    let fallback_home = tempfile::tempdir().expect("fallback home");
    // Isolate HOME so a fallback root derived from env/HOME lands here,
    // where the assertions below can observe it.
    let fallback_home_str = fallback_home.path().to_string_lossy().into_owned();
    let _home = orbit_common::test_env::scoped([
        ("HOME", Some(fallback_home_str.as_str())),
        ("USERPROFILE", Some(fallback_home_str.as_str())),
    ]);
    let env = Env::capture();

    let err = admit_dashboard_edit(
        None,
        &env,
        Session::new(false),
        DashboardOrigin::default(),
        serde_json::json!({"operation": "add"}),
        "unread",
    )
    .expect_err("non-operator session must be denied");
    assert!(matches!(err, OrbitError::AuthorizationDenied(_)), "{err:?}");
    assert!(host_edit_audits(global_root, &env).is_empty());
    // The unused temp root was never passed in, so also check the
    // env/HOME-derived fallback: a denial with no root must not write there.
    assert!(host_edit_audits(fallback_home.path(), &env).is_empty());
    assert!(
        !fallback_home.path().join("orbit.db").exists()
            && !fallback_home
                .path()
                .join(".orbit")
                .join("orbit.db")
                .exists(),
        "denial with no root must not write a fallback audit row"
    );

    admit_dashboard_edit(
        None,
        &env,
        Session::new(true),
        DashboardOrigin::default(),
        serde_json::json!({"operation": "add"}),
        "unread",
    )
    .expect("operator session is admitted regardless of the root");
}

#[test]
fn dashboard_edit_allows_operator_session_and_records_outcome() {
    let temp = tempfile::tempdir().expect("tempdir");
    let global_root = temp.path();
    let env = Env::default();
    orbit_registry::ensure_machine_identity(&env, global_root, || {
        Ok(orbit_registry::NewMachineIdentity {
            name: "local-box".into(),
            task_prefix: "LB".into(),
        })
    })
    .expect("machine identity");
    std::fs::write(
        orbit_registry::hosts::hosts_path(global_root),
        "schema_version = 1\n\n[[hosts]]\nname = \"alpha\"\nmachine_id = \"hm_0000000000000099\"\nssh = \"alpha.example\"\ntask_prefix = \"AA\"\n",
    )
    .expect("write hosts.toml");

    let probe = UnusedProbe;
    let pull_drains = UnusedPullDrains;
    let ports = Ports {
        probe: &probe,
        pull_drains: &pull_drains,
    };

    let change = dashboard_edit(
        ports,
        global_root,
        &env,
        Session::new(true),
        DashboardOrigin {
            session: Some("web-operator-1".into()),
            ..Default::default()
        },
        DashboardHostEdit::Rename {
            host: "alpha",
            name: "primary",
        },
    )
    .expect("operator rename should succeed");
    assert_eq!(change.action, "renamed");
    assert_eq!(change.entry.name, "primary");

    let rows = host_edit_audits(global_root, &env);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].command, "dashboard.operations");
    assert_eq!(rows[0].status, AuditEventStatus::Success);
    assert_eq!(rows[0].target_id.as_deref(), Some("alpha"));
    assert_eq!(rows[0].session_id.as_deref(), Some("web-operator-1"));
}
