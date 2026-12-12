//! Sibling tests for `runtime/authorization.rs` — the capability chokepoint
//! [ORB-10453].
//!
//! These assert only on outcomes that a session context determines, never on
//! outcomes that ambient process state determines. Session grants outrank every
//! process signal, so a test that supplies them is deterministic whether it runs
//! under CI, under a managed Orbit run, or from a developer's terminal. The
//! process-signal precedence rules themselves are exercised as pure data in
//! `orbit_common::governance::authorization`.

use orbit_common::OrbitError;
use orbit_core::app::task;
use orbit_core::runtime::OrbitRuntime;
use orbit_engine::HostEnvironment;
use orbit_tools::ToolContext;
use orbit_types::task::TaskStatus;
use orbit_types::tool::{McpCapability, ToolSessionContext};
use serde_json::json;
use std::collections::BTreeSet;

use crate::task_params_test_support::task_create_params;

fn context_with(capabilities: [McpCapability; 1]) -> ToolContext {
    ToolContext {
        session_context: ToolSessionContext {
            effective_capabilities: BTreeSet::from(capabilities),
            ..ToolSessionContext::default()
        },
        ..ToolContext::default()
    }
}

fn seed_task(runtime: &OrbitRuntime) -> String {
    crate::admission_audit::store_support::tasks(runtime)
        .create_task(task_create_params(
            "Governed operation fixture",
            "Exercise the capability chokepoint",
            TaskStatus::Backlog,
        ))
        .expect("create task")
        .id
}

#[test]
fn an_agent_session_cannot_delete_a_task_through_any_tool_path() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "an_agent_session_cannot_delete_a_task_through_any_tool_path",
    ) {
        return;
    }

    let runtime = orbit_core::composition::in_memory().expect("build runtime");
    let task_id = seed_task(&runtime);

    let error = orbit_core::test_support::EngineHost::new(runtime.run())
        .run_tool_with_context(
            "orbit.task.delete",
            json!({ "id": task_id, "force": true }),
            context_with([McpCapability::Agent]),
        )
        .expect_err("agent capability must not reach task deletion");

    match error {
        OrbitError::CapabilityDenied(message) => {
            assert!(message.contains("orbit.task.delete"), "{message}");
            assert!(message.contains("operator"), "{message}");
            assert!(message.contains("ORBIT_OPERATOR"), "{message}");
        }
        other => panic!("expected a capability denial, got: {other}"),
    }

    // The refusal is real, not cosmetic: the task is still there.
    assert!(task::get_task(runtime.stored(), &task_id).is_ok());
}

#[test]
fn grant_changes_and_denied_calls_share_the_authorization_audit_predicate() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "grant_changes_and_denied_calls_share_the_authorization_audit_predicate",
    ) {
        return;
    }
    let (_root, runtime, _repo) = crate::admission_audit::tool_support::test_runtime();
    let task = task::add_task(
        runtime.run(),
        orbit_core::app::task::TaskAddParams {
            title: "Audit grant".into(),
            ..Default::default()
        },
    )
    .unwrap();
    orbit_core::test_support::EngineHost::new(runtime.run())
        .run_tool_with_context(
            "orbit.task.update",
            json!({"id": task.id, "granted_tools": ["orbit.auto_task:update"]}),
            context_with([McpCapability::Operator]),
        )
        .unwrap();
    let events =
        orbit_core::app::audit::list_audit_events(runtime.stored(), None, None, None, None, 200)
            .unwrap();
    assert!(
        events.iter().any(|event| event.command == "authorization"
            && event.target_id.as_deref() == Some("orbit.task.grant_tools")
            && event.status == orbit_types::telemetry::AuditEventStatus::Success),
        "{events:#?}"
    );
    let mut context = context_with([McpCapability::Agent]);
    context.tool_deny_policy = Some(orbit_types::workflow::ActivityToolDenyPolicy {
        activity: "agent_implement".into(),
        disallow_list: vec!["orbit.auto_task:update".into()],
    });
    let error = orbit_core::adapter::command::execute_in_process_tool_dispatch(
        runtime.host(),
        "orbit.auto_task.update",
        json!({"name": "never-applied"}),
        orbit_core::adapter::command::ToolEntryPoint::Cli,
        context.session_context.clone(),
        |input| {
            orbit_core::test_support::EngineHost::new(runtime.run()).run_tool_with_context(
                "orbit.auto_task.update",
                input,
                context,
            )
        },
    )
    .expect_err("a mutating grant must remain denied live");
    assert!(error.to_string().contains("disallow list"), "{error}");
    let events =
        orbit_core::app::audit::list_audit_events(runtime.stored(), None, None, None, None, 200)
            .unwrap();
    assert!(
        events.iter().any(|event| event.command == "authorization"
            && event.target_id.as_deref() == Some("orbit.auto_task.update")
            && event.status == orbit_types::telemetry::AuditEventStatus::Denied),
        "{events:#?}"
    );
    let authorization = events
        .iter()
        .find(|event| {
            event.command == "authorization"
                && event.target_id.as_deref() == Some("orbit.auto_task.update")
                && event.status == orbit_types::telemetry::AuditEventStatus::Denied
        })
        .unwrap();
    let wrapper = events
        .iter()
        .find(|event| {
            event.command == "tool"
                && event.tool_name.as_deref() == Some("orbit.auto_task.update")
                && event.status == orbit_types::telemetry::AuditEventStatus::Denied
        })
        .unwrap();
    let auth_arguments: serde_json::Value =
        serde_json::from_str(authorization.arguments_json.as_deref().unwrap()).unwrap();
    assert_eq!(
        auth_arguments["dispatch_execution_id"],
        wrapper.execution_id
    );
    let arguments: serde_json::Value =
        serde_json::from_str(wrapper.arguments_json.as_deref().unwrap()).unwrap();
    assert_eq!(arguments["denial_correlation_version"], 1);
    assert_eq!(arguments["authorization_refusal"], true);
    let denials =
        orbit_core::app::audit::audit_denials_by_operation(runtime.stored(), None).unwrap();
    assert_eq!(denials, vec![("orbit.auto_task.update".to_string(), 1)]);
    assert_eq!(
        task::get_task(runtime.stored(), &task.id)
            .unwrap()
            .granted_tools,
        ["orbit.auto_task:update"]
    );
}

#[test]
fn plugin_raise_denial_correlates_even_after_refusal_remapping() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "plugin_raise_denial_correlates_even_after_refusal_remapping",
    ) {
        return;
    }
    let (_root, runtime, _repo) = crate::admission_audit::tool_support::test_runtime();
    let context = context_with([McpCapability::Agent]);
    let name = "orbit.decision.plugin_raise";
    let error = orbit_core::adapter::command::execute_in_process_tool_dispatch(
        runtime.host(),
        name,
        json!({}),
        orbit_core::adapter::command::ToolEntryPoint::Cli,
        context.session_context.clone(),
        |input| {
            orbit_core::test_support::EngineHost::new(runtime.run())
                .run_tool_with_context(name, input, context)
        },
    )
    .expect_err("agent cannot invoke plugin callback");
    assert!(matches!(error, OrbitError::DecisionRefused { .. }));
    let events =
        orbit_core::app::audit::list_audit_events(runtime.stored(), None, None, None, None, 200)
            .unwrap();
    let authorization = events
        .iter()
        .find(|event| {
            event.command == "authorization"
                && event.target_id.as_deref() == Some(name)
                && event.status == orbit_types::telemetry::AuditEventStatus::Denied
        })
        .unwrap();
    let wrapper = events
        .iter()
        .find(|event| {
            event.command == "tool"
                && event.tool_name.as_deref() == Some(name)
                && event.status == orbit_types::telemetry::AuditEventStatus::Denied
        })
        .unwrap();
    let auth_args: serde_json::Value =
        serde_json::from_str(authorization.arguments_json.as_deref().unwrap()).unwrap();
    let wrapper_args: serde_json::Value =
        serde_json::from_str(wrapper.arguments_json.as_deref().unwrap()).unwrap();
    assert_eq!(auth_args["dispatch_execution_id"], wrapper.execution_id);
    assert_eq!(wrapper_args["authorization_refusal"], false);
    assert_eq!(
        orbit_core::app::audit::audit_denials_by_operation(runtime.stored(), None).unwrap(),
        vec![(name.to_string(), 1)]
    );

    // A refusal produced by the tool itself has no authorization row.
    orbit_core::adapter::command::execute_in_process_tool_dispatch(
        runtime.host(),
        name,
        json!({}),
        orbit_core::adapter::command::ToolEntryPoint::Cli,
        context_with([McpCapability::Agent]).session_context,
        |_| {
            Err(OrbitError::decision_refused(
                orbit_common::DecisionRefusalCode::CallerNotAllowed,
                "standalone refusal",
            ))
        },
    )
    .expect_err("standalone refusal");
    assert_eq!(
        orbit_core::app::audit::audit_denials_by_operation(runtime.stored(), None).unwrap(),
        vec![(name.to_string(), 2)]
    );
}
