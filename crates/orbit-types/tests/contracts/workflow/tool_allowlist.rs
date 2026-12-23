use orbit_types::workflow::activity_job::{
    ActivityToolDenyPolicy, ActivityV2, ActivityV2Spec, AgentLoopSpec, Provider,
};
use orbit_types::workflow::activity_job::{ToolAllowlistError, validate_activity_tool_allowlist};
use serde_json::Value;

/// [ORB-40579] A denied call used to surface only the disallow entry, and the
/// implementer retried it until the criterion went partial. The refusal now
/// says the denial is final and names the criterion to report for an operator.
#[test]
fn denial_message_says_not_to_retry_and_reports_the_criterion() {
    let policy = ActivityToolDenyPolicy {
        activity: "agent_implement".to_string(),
        disallow_list: vec!["orbit.auto_task:update".to_string()],
    };

    let reason = policy.denial_reason("orbit.auto_task:update");
    let message = policy.denial_message("orbit.auto_task:update");

    assert!(
        message.starts_with(&reason),
        "the refusal keeps the disallow reason first: {message}"
    );
    assert!(
        message.contains("do not retry"),
        "the refusal must tell the caller not to retry (ORB-40579): {message}"
    );
    assert!(
        message.contains("acceptance criterion") && message.contains("as unmet for an operator"),
        "the refusal must name the criterion to report for an operator (ORB-40579): {message}"
    );
}

/// [ORB-10959] Granting `proc.spawn` without declaring the program allowlist
/// used to mean "unconstrained" — the omitted key was more permissive than an
/// explicit `[]`. Load-time validation now refuses the pairing.
#[test]
fn activity_validation_rejects_proc_spawn_grant_without_program_allowlist() {
    let activity = agent_loop_activity(vec!["proc.spawn".to_string()], None);

    let err = validate_activity_tool_allowlist(&activity)
        .expect_err("proc.spawn without an allowlist must fail closed");

    assert_eq!(
        err,
        ToolAllowlistError::ProcSpawnWithoutProgramAllowlist {
            entry: "proc.spawn".to_string()
        }
    );
    let message = err.to_string();
    assert!(message.contains("proc_allowed_programs: []"), "{message}");
}

fn agent_loop_activity(
    tools: Vec<String>,
    proc_allowed_programs: Option<Vec<String>>,
) -> ActivityV2 {
    ActivityV2 {
        description: "test".to_string(),
        input_schema_json: Value::Null,
        output_schema_json: Value::Null,
        fs_profile: None,
        spec: ActivityV2Spec::AgentLoop(AgentLoopSpec {
            tools,
            proc_allowed_programs,
            ..AgentLoopSpec::for_provider("test".to_string(), Provider::default(), 30)
        }),
    }
}
