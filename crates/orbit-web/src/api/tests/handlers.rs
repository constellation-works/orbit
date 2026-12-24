use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use orbit_common::OrbitError;
use orbit_common::governance::authorization::{DASHBOARD_CLOCK_SERVICE, OPERATOR_OVERRIDE_ENV};
use orbit_core::app::routine::ClockStatus;
use orbit_core::test_support::{FixtureRuntime, fixture_core};
use orbit_types::telemetry::AuditEventStatus;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tower::ServiceExt;

use super::test_support::{body_json, enter_isolated_child};
use crate::api::router;
use crate::press_binding::{PRESS_TOKEN_HEADER, PressKey};
use crate::state::DashboardState;

#[tokio::test]
async fn successful_clock_change_with_failed_follow_up_read_is_audited_and_unknown() {
    if !enter_isolated_child(
        module_path!(),
        "successful_clock_change_with_failed_follow_up_read_is_audited_and_unknown",
    ) {
        return;
    }
    let _env = orbit_common::test_env::scoped([
        (OPERATOR_OVERRIDE_ENV, None),
        ("ORBIT_AGENT_NAME", Some("orbit-web-test")),
        ("ORBIT_AGENT_MODEL", Some("orbit-web-test")),
    ]);
    let runtime = Arc::new(orbit_core::composition::in_memory().expect("build runtime"));
    orbit_registry::ensure_machine_identity(
        &orbit_common::EnvSnapshot::capture(),
        &runtime.base().global_root(),
        || {
            Ok(orbit_registry::NewMachineIdentity {
                name: "clock-fixture".to_string(),
                task_prefix: "CF".to_string(),
            })
        },
    )
    .expect("ensure machine identity");
    let state = DashboardState::single(Arc::new(fixture_core(&runtime)));
    state.set_operator_session(true);
    let (_press, press_token) = enrolled_press(&state);
    let status_reads = Arc::new(AtomicUsize::new(0));
    let reads = status_reads.clone();
    state.set_clock_status_hook(Arc::new(move || {
        if reads.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(ClockStatus {
                configured_cadence_seconds: 300,
                effective_cadence_seconds: Some(300),
                enabled: true,
                loaded: true,
                running: Some(true),
                schedulable: true,
                health_issue: None,
                last_tick_at: None,
                next_tick_at: None,
                platform: "test",
            })
        } else {
            Err(OrbitError::Execution(
                "manager status read failed".to_string(),
            ))
        }
    }));
    state.set_clock_mutation_hook(Arc::new(|| Ok(())));
    let machine_name = orbit_cmd::registry_routines::routine_statuses(
        runtime.base().env(),
        &runtime.base().global_root(),
    )
    .expect("routine status")
    .machine_name;
    let request = Request::builder()
        .method(Method::POST)
        .uri("/routines/clock?workspace=default")
        .header(header::HOST, "localhost:7878")
        .header(header::ORIGIN, "http://localhost:7878")
        .header(PRESS_TOKEN_HEADER, press_token)
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "action": "disable",
                "machine_name": machine_name,
                "expected_enabled": true,
                "expected_cadence_seconds": 300,
            })
            .to_string(),
        ))
        .expect("request");

    let response = router(state.clone())
        .with_state(state)
        .oneshot(request)
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let result = body_json(response).await;
    assert_eq!(result["clock"]["health"], "unknown");
    assert!(result["clock"]["enabled"].is_null());
    assert!(
        result["clock"]["error"]
            .as_str()
            .expect("clock error")
            .contains("manager status read failed")
    );
    assert!(result["changed"].is_null());

    let clock_audits =
        orbit_core::app::audit::list_audit_events(runtime.stored(), None, None, None, None, 20)
            .expect("list audit events")
            .into_iter()
            .filter(|event| {
                event.command == "dashboard.operations"
                    && event.target_type.as_deref() == Some(DASHBOARD_CLOCK_SERVICE.id)
                    && event.target_id.as_deref() == Some("clock")
            })
            .collect::<Vec<_>>();
    assert_eq!(clock_audits.len(), 1);
    assert_eq!(clock_audits[0].status, AuditEventStatus::Success);
    assert_eq!(clock_audits[0].error_message, None);
}

#[tokio::test]
async fn routine_health_clock_token_for_each_status_combination() {
    if !enter_isolated_child(
        module_path!(),
        "routine_health_clock_token_for_each_status_combination",
    ) {
        return;
    }
    let runtime = Arc::new(orbit_core::composition::in_memory().expect("build runtime"));
    orbit_registry::ensure_machine_identity(
        &orbit_common::EnvSnapshot::capture(),
        &runtime.base().global_root(),
        || {
            Ok(orbit_registry::NewMachineIdentity {
                name: "clock-fixture".to_string(),
                task_prefix: "CF".to_string(),
            })
        },
    )
    .expect("ensure machine identity");
    // (enabled, running, schedulable, issue, health): a reported issue alone
    // does not change the dashboard's token.
    // Cover the full product, including synthetic combinations such as an
    // enabled, schedulable clock with an issue, which native probes don't emit.
    for (enabled, running, schedulable, issue, health) in [
        (true, Some(true), true, false, "healthy"),
        (true, Some(true), true, true, "healthy"),
        (true, Some(true), false, false, "missed"),
        (true, Some(true), false, true, "missed"),
        (true, Some(false), true, false, "healthy"),
        (true, Some(false), true, true, "healthy"),
        (true, Some(false), false, false, "missed"),
        (true, Some(false), false, true, "missed"),
        (true, None, true, false, "healthy"),
        (true, None, true, true, "healthy"),
        (true, None, false, false, "missed"),
        (true, None, false, true, "missed"),
        (false, Some(true), true, false, "unhealthy"),
        (false, Some(true), true, true, "unhealthy"),
        (false, Some(true), false, false, "unhealthy"),
        (false, Some(true), false, true, "unhealthy"),
        (false, Some(false), true, false, "paused"),
        (false, Some(false), true, true, "paused"),
        (false, Some(false), false, false, "paused"),
        (false, Some(false), false, true, "paused"),
        (false, None, true, false, "paused"),
        (false, None, true, true, "paused"),
        (false, None, false, false, "paused"),
        (false, None, false, true, "paused"),
    ] {
        let status = ClockStatus {
            configured_cadence_seconds: 60,
            effective_cadence_seconds: schedulable.then_some(60),
            enabled,
            loaded: enabled,
            running,
            schedulable,
            health_issue: issue.then(|| "fixture issue".to_string()),
            last_tick_at: None,
            next_tick_at: None,
            platform: "test",
        };
        let case = format!("{status:?}");
        // A fresh state per case: the routine read is memoized per server.
        let state = DashboardState::single(Arc::new(fixture_core(&runtime)));
        state.set_clock_status_hook(Arc::new(move || Ok(status.clone())));
        let request = Request::builder()
            .uri("/routines?workspace=default")
            .header(header::HOST, "localhost:7878")
            .body(Body::empty())
            .expect("request");
        let response = router(state.clone())
            .with_state(state)
            .oneshot(request)
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK, "{case}");
        let report = body_json(response).await;
        assert_eq!(report["clock"]["health"], health, "{case}");
    }
}

/// Build the in-memory runtime, machine identity and stubbed clock a governed
/// `POST /routines/clock` needs, served with `--operator` as given.
#[cfg(unix)]
fn clock_fixture(operator: bool) -> (Arc<FixtureRuntime>, DashboardState, String) {
    let runtime = Arc::new(orbit_core::composition::in_memory().expect("build runtime"));
    orbit_registry::ensure_machine_identity(
        &orbit_common::EnvSnapshot::capture(),
        &runtime.base().global_root(),
        || {
            Ok(orbit_registry::NewMachineIdentity {
                name: "clock-fixture".to_string(),
                task_prefix: "CF".to_string(),
            })
        },
    )
    .expect("ensure machine identity");
    let state = DashboardState::single(Arc::new(fixture_core(&runtime)));
    state.set_operator_session(operator);
    state.set_clock_status_hook(Arc::new(|| {
        Ok(ClockStatus {
            configured_cadence_seconds: 300,
            effective_cadence_seconds: Some(300),
            enabled: true,
            loaded: true,
            running: Some(true),
            schedulable: true,
            health_issue: None,
            last_tick_at: None,
            next_tick_at: None,
            platform: "test",
        })
    }));
    state.set_clock_mutation_hook(Arc::new(|| Ok(())));
    let machine_name = orbit_cmd::registry_routines::routine_statuses(
        runtime.base().env(),
        &runtime.base().global_root(),
    )
    .expect("routine status")
    .machine_name;
    (runtime, state, machine_name)
}

/// A press key for `state` and the token of a browser enrolled under it. A
/// dashboard takes a write only from an enrolled browser.
fn enrolled_press(state: &DashboardState) -> (tempfile::TempDir, String) {
    let press = tempfile::tempdir().expect("press key directory");
    let key = PressKey::load_or_create(press.path()).expect("press key");
    let token = key
        .trade(press.path(), &key.ticket().expect("ticket"))
        .expect("trade the ticket")
        .expect("a press token");
    state.set_press_dir(press.path().to_path_buf());
    (press, token)
}

/// A curl-shaped governed POST: a valid loopback Host and matching Origin, no
/// Fetch-Metadata and no other credential.
#[cfg(unix)]
fn forged_clock_disable(machine_name: &str) -> Request<Body> {
    Request::builder()
        .method(Method::POST)
        .uri("/routines/clock?workspace=default")
        .header(header::HOST, "localhost:7878")
        .header(header::ORIGIN, "http://localhost:7878")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "action": "disable",
                "machine_name": machine_name,
                "expected_enabled": true,
                "expected_cadence_seconds": 300,
            })
            .to_string(),
        ))
        .expect("request")
}

#[cfg(unix)]
fn clock_audit_rows(runtime: &FixtureRuntime) -> Vec<orbit_types::telemetry::AuditEvent> {
    orbit_core::app::audit::list_audit_events(runtime.stored(), None, None, None, None, 20)
        .expect("list audit events")
        .into_iter()
        .filter(|event| {
            event.command == "dashboard.operations"
                && event.target_type.as_deref() == Some(DASHBOARD_CLOCK_SERVICE.id)
        })
        .collect()
}

#[cfg(unix)]
fn assert_on_terminal() {
    use std::io::IsTerminal;
    assert!(
        std::io::stdin().is_terminal() && std::io::stderr().is_terminal(),
        "the fixture must give the server a terminal on stdin and stderr"
    );
}

// ORB-23047: `web connect --no-operator` spawns `web serve` behind `ssh -tt`,
// so the server has a pty on stdin and stderr. That terminal resolved the
// dashboard caller as an interactive-terminal operator, and every governed
// write a local process forged (loopback Host and Origin, no credential) went
// through from the "read-only" session, audited as a person at the terminal.
#[cfg(unix)]
#[tokio::test]
async fn non_operator_dashboard_on_a_terminal_refuses_governed_writes() {
    if !super::test_support::enter_isolated_child_on_terminal(
        module_path!(),
        "non_operator_dashboard_on_a_terminal_refuses_governed_writes",
    ) {
        return;
    }
    assert_on_terminal();
    let _env = orbit_common::test_env::scoped([(OPERATOR_OVERRIDE_ENV, None)]);
    let (runtime, state, machine_name) = clock_fixture(false);
    let (_press, press_token) = enrolled_press(&state);
    let send = |request| {
        router(state.clone())
            .with_state(state.clone())
            .oneshot(request)
    };
    // A client that enrolled no browser is refused before the route decides.
    let response = send(forged_clock_disable(&machine_name))
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(body_json(response).await["code"], "press_token_required");
    assert!(clock_audit_rows(&runtime).is_empty());

    let mut pressed = forged_clock_disable(&machine_name);
    pressed.headers_mut().insert(
        PRESS_TOKEN_HEADER,
        press_token.parse().expect("token header"),
    );
    let response = send(pressed).await.expect("response");
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "the server's terminal must not grant a --no-operator dashboard"
    );
    let body = body_json(response).await;
    assert_eq!(body["code"], "authorization_denied");
    assert_eq!(body["provenance"], "unknown");

    let audits = clock_audit_rows(&runtime);
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].status, AuditEventStatus::Denied);
    assert_eq!(audits[0].subcommand.as_deref(), Some("unknown"));
}
