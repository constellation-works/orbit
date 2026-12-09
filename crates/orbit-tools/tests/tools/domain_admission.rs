//! Domain mutation modes must retain the managed-run dispatch denial.

use orbit_common::OrbitError;
use orbit_tools::{
    OrbitBuiltinAction, OrbitTaskScope, OrbitToolHost, ReservationOwnerContext, ToolContext,
    ToolRegistry,
};
use orbit_types::task::{PipelineChildAdmissionMeta, ReservationOwnerMetadata};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct ManagedHost(AtomicUsize);

impl OrbitToolHost for ManagedHost {
    fn task_scope(&self) -> OrbitTaskScope {
        OrbitTaskScope {
            run_id: Some("jrun-managed".into()),
            ..Default::default()
        }
    }

    fn execute(
        &self,
        _: OrbitBuiltinAction,
        _: Value,
        _: Option<String>,
        _: Option<String>,
        _: Option<ReservationOwnerContext>,
    ) -> Result<Value, OrbitError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(json!({}))
    }
}

struct ReceiptHost(Value);

impl OrbitToolHost for ReceiptHost {
    fn task_scope(&self) -> OrbitTaskScope {
        OrbitTaskScope::default()
    }

    fn execute(
        &self,
        _: OrbitBuiltinAction,
        _: Value,
        _: Option<String>,
        _: Option<String>,
        _: Option<ReservationOwnerContext>,
    ) -> Result<Value, OrbitError> {
        Ok(self.0.clone())
    }
}

#[test]
fn projected_review_retains_accepted_refresh_failure() {
    let receipt = json!({"accepted":true,"task_id":"TST-1","refresh_error":"refresh failed","workspace":"ws_fixture"});
    let ctx = ToolContext {
        orbit_host: Some(Arc::new(ReceiptHost(receipt.clone()))),
        ..Default::default()
    };
    for projection in [json!({"fields":["replayed"]}), json!({"field":"snapshot"})] {
        let mut input = json!({"workspace":"ws_fixture","id":"TST-1","request_id":"review","expected_revision":"rev","verdict":{"decision":"accept","rationale":"ok","criteria":[],"evidence":[]}});
        input
            .as_object_mut()
            .unwrap()
            .extend(projection.as_object().unwrap().clone());
        assert_eq!(
            registry()
                .execute("orbit.task.update", &ctx, input)
                .unwrap(),
            receipt
        );
    }
}

#[test]
fn domain_operator_modes_never_dispatch_from_a_managed_run() {
    let host = Arc::new(ManagedHost(AtomicUsize::new(0)));
    let ctx = ToolContext {
        orbit_host: Some(host.clone()),
        ..Default::default()
    };
    let calls: Vec<(&str, Value)> = vec![
        (
            "orbit.task.retry_handoff",
            json!({"handoff_id":"hand-1","expected_candidate_commit":"c","expected_base_commit":"b","expected_latest_attempt":1,"expected_latest_state":"stopped","reason":"retry","request_key":"rk"}),
        ),
        (
            "orbit.task.recover_claim",
            json!({"claim_id":"claim-1","expected_phase":"running","status":"backlog","reason":"recover","request_key":"rk"}),
        ),
        (
            "orbit.task.revoke_handoff",
            json!({"handoff_id":"hand-1","expected_candidate_commit":"c","expected_base_commit":"b","reason":"revoke","request_key":"rk"}),
        ),
        (
            "orbit.workflow.auto",
            json!({"workspace":"ws_fixture","action":"start","for_seconds":60}),
        ),
        (
            "orbit.routine.control",
            json!({"workspace":"ws_fixture","action":"toggle","name":"routine","target":"job:maintenance","expected_enabled":true,"enabled":false}),
        ),
        (
            "orbit.workflow.auto",
            json!({"workspace":"ws_fixture","action":"resize","concurrency":2}),
        ),
        (
            "orbit.auto_task.update",
            json!({"workspace":"ws_fixture","name":"routine","expected_enabled":true,"enabled":false}),
        ),
        (
            "orbit.auto_task.mint",
            json!({"workspace":"ws_fixture","name":"routine","acknowledge_unconditional":true}),
        ),
        (
            "orbit.pipeline.invoke",
            json!({"workspace":"ws_fixture","job_name":"maintenance","default_input":true}),
        ),
    ];
    let ordinary = registry().execute(
        "orbit.pipeline.invoke",
        &ctx,
        json!({"workspace":"ws_fixture","job_name":"delivery","input":{"task_ids":["TST-1"]}}),
    );
    assert!(
        matches!(ordinary, Err(OrbitError::CapabilityDenied(_))),
        "public input cannot bypass the managed-leaf denial"
    );
    for (tool, input) in calls {
        assert!(
            matches!(
                registry().execute(tool, &ctx, input),
                Err(OrbitError::CapabilityDenied(_))
            ),
            "{}",
            tool
        );
    }
    assert_eq!(
        host.0.load(Ordering::SeqCst),
        0,
        "refusal precedes host execution"
    );
}

#[test]
fn trusted_child_admission_preserves_internal_pipeline_invocation() {
    let host = Arc::new(ManagedHost(AtomicUsize::new(0)));
    let ctx = ToolContext {
        orbit_host: Some(host.clone()),
        reservation_owner: Some(ReservationOwnerContext {
            owner_run_id: "jrun-managed".into(),
            owner_metadata: Some(ReservationOwnerMetadata {
                pipeline_child_admission: Some(PipelineChildAdmissionMeta {
                    action: "ship".to_string(),
                    parent_step_id: None,
                    blocking: false,
                }),
                ..Default::default()
            }),
        }),
        ..Default::default()
    };
    registry()
        .execute(
            "orbit.pipeline.invoke",
            &ctx,
            json!({"job_name":"child","input":{}}),
        )
        .unwrap();
    assert_eq!(host.0.load(Ordering::SeqCst), 1);
    assert!(matches!(
        registry().execute(
            "orbit.pipeline.invoke",
            &ctx,
            json!({"workspace":"ws_fixture","job_name":"child","default_input":true})
        ),
        Err(OrbitError::CapabilityDenied(_))
    ));
    assert_eq!(host.0.load(Ordering::SeqCst), 1);
}

#[test]
fn acknowledged_auto_task_mint_routes_to_auto_task_action_and_screens_fields() {
    use orbit_common::governance::auto_task::AutoTaskVerb;
    use std::sync::Mutex;

    struct RecordingHost(Mutex<Vec<(OrbitBuiltinAction, Value)>>);

    impl OrbitToolHost for RecordingHost {
        fn task_scope(&self) -> OrbitTaskScope {
            OrbitTaskScope::default()
        }

        fn execute(
            &self,
            action: OrbitBuiltinAction,
            input: Value,
            _: Option<String>,
            _: Option<String>,
            _: Option<ReservationOwnerContext>,
        ) -> Result<Value, OrbitError> {
            self.0.lock().unwrap().push((action, input));
            Ok(json!({"task_id": "TST-1"}))
        }
    }

    let host = Arc::new(RecordingHost(Mutex::new(Vec::new())));
    let ctx = ToolContext {
        orbit_host: Some(host.clone()),
        ..Default::default()
    };

    let with_extra = json!({
        "workspace": "ws_fixture",
        "name": "chore",
        "acknowledge_unconditional": true,
        "extra": 1,
    });
    assert!(matches!(
        registry().execute("orbit.auto_task.mint", &ctx, with_extra),
        Err(OrbitError::InvalidInput(_))
    ));
    assert!(matches!(
        registry().execute(
            "orbit.auto_task.mint",
            &ctx,
            json!({"name":"chore","acknowledge_unconditional":true}),
        ),
        Err(OrbitError::InvalidInput(_))
    ));
    assert!(
        host.0.lock().unwrap().is_empty(),
        "input screening must reject before host dispatch"
    );

    registry()
        .execute(
            "orbit.auto_task.mint",
            &ctx,
            json!({"workspace":"ws_fixture","name":"chore","acknowledge_unconditional":true}),
        )
        .unwrap();

    let calls = host.0.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, OrbitBuiltinAction::AutoTask(AutoTaskVerb::Mint));
    assert_eq!(
        calls[0].1,
        json!({"workspace":"ws_fixture","name":"chore","acknowledge_unconditional":true})
    );
}

fn registry() -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    registry
}
