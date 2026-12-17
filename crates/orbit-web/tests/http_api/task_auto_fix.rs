use orbit_core::app::run::JobRunListParams;
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_types::task::TaskStatus;
use serde_json::{Value, json};

use super::support::{Fixture, error_code, isolated};

/// Fix PR answers its readiness and refuses a start with a typed code, and an
/// unauthorized session neither reads the forge nor starts anything.
#[test]
fn fix_pr_refuses_with_typed_codes_without_starting_a_run() {
    isolated(
        "task_auto_fix::fix_pr_refuses_with_typed_codes_without_starting_a_run",
        || {
            let fixture = Fixture::new();
            let task = task::add_task(
                &fixture.runtime,
                TaskAddParams {
                    title: "in review without a delivery".into(),
                    description: "fix PR refusal fixture".into(),
                    status: Some(TaskStatus::Review),
                    ..Default::default()
                },
            )
            .unwrap();
            let uri = |id: &str| format!("/api/tasks/{id}/auto-fix?workspace=ws_http_fixture");
            let before =
                orbit_core::app::run::list_job_runs(&fixture.runtime, JobRunListParams::default())
                    .unwrap();

            let operator = fixture.server(true);
            let readiness: Value = operator.get(&uri(&task.id)).json().unwrap();
            assert_eq!(readiness["authorized"], true, "{readiness}");
            assert_eq!(readiness["available"], false, "{readiness}");
            assert_eq!(readiness["reason"], "no_delivery_leaf", "{readiness}");
            let payload = error_code(
                operator.send("POST", &uri(&task.id), json!({})),
                409,
                "task_auto_fix_no_delivery_leaf",
            );
            assert_eq!(payload["reason"], "no_delivery_leaf");
            assert_eq!(
                operator
                    .send("POST", &uri("ORB-99999"), json!({}))
                    .status()
                    .as_u16(),
                404
            );

            let agent = fixture.server(false);
            let readiness: Value = agent.get(&uri(&task.id)).json().unwrap();
            assert_eq!(readiness["authorized"], false, "{readiness}");
            assert_eq!(readiness["reason"], "not_authorized", "{readiness}");
            assert_eq!(readiness["available"], false);
            for field in ["pr_number", "blocker", "hold_code", "head_sha"] {
                assert!(readiness[field].is_null(), "{readiness}");
            }
            assert_eq!(
                readiness["detail"],
                orbit_core::app::dashboard_access(
                    &orbit_common::governance::authorization::DASHBOARD_AUTO_DRAIN_AUTO_FIX,
                    false
                )
                .unwrap_err()
                .to_string()
            );
            let payload = error_code(
                agent.send("POST", &uri(&task.id), json!({})),
                403,
                "authorization_denied",
            );
            assert_eq!(payload["operation"], "auto_drain.auto_fix");

            assert_eq!(
                orbit_core::app::run::list_job_runs(&fixture.runtime, JobRunListParams::default())
                    .unwrap(),
                before,
                "a refused Fix PR must not persist a run"
            );
            assert_eq!(
                task::get_task(fixture.runtime.stored(), &task.id)
                    .unwrap()
                    .status,
                TaskStatus::Review
            );
        },
    );
}

#[test]
fn run_commands_enforce_dashboard_authority_without_http() {
    use orbit_core::app::{Session, run};
    use orbit_types::workflow::JobRunTrigger;

    let runtime = orbit_core::composition::in_memory().unwrap();
    let reader = orbit_core::composition::core_for_session(runtime.clone(), Session::new(false));
    let operator = orbit_core::composition::core_for_session(runtime, Session::new(true));
    let pilot = || run::Command::submit_task_pilot(Ok("missing"), None, JobRunTrigger::dashboard());
    let triage =
        || run::Command::submit_escalation_triage(Ok("missing"), None, JobRunTrigger::dashboard());
    let fix = || run::Command::start_task_pr_auto_fix(Ok("missing"), None);
    for error in [
        run::exec(&reader, pilot()).err().unwrap(),
        run::exec(&reader, triage()).err().unwrap(),
        run::exec(&reader, fix()).err().unwrap(),
    ] {
        assert!(
            matches!(error, orbit_common::OrbitError::AuthorizationDenied(_)),
            "{error}"
        );
    }
    let readiness = run::exec(&reader, run::Command::task_pr_auto_fix_readiness("missing"))
        .unwrap()
        .value;
    assert_eq!(readiness["reason"], "not_authorized");
    assert!(run::exec(&operator, pilot()).is_ok());
    assert!(run::exec(&operator, triage()).is_ok());
    assert!(run::exec(&operator, fix()).is_ok());
}
