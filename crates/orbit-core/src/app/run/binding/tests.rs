//! Issue and call-time admission of owner-issued run bindings, against
//! owner config documents and a fixed clock.

use chrono::{DateTime, Duration, Utc};
use orbit_common::{OrbitError, RunBindingRefusalCode};
use orbit_config::RunBindings;
use orbit_types::workflow::RunBindingDispatcher;

use super::{admit_plugin_call, issue};

const OWNER: &str = r#"
[run_bindings.governor]
workspace = "ws_orbit"
plugin = "policy"
subject = "ws_orbit/governor"
role = "governor"
mandate = "steward"
ttl = "1h"
dispatchers = ["operator", "routine:policy-cycle", "job:policy_council"]

[plugins.policy.roles.governor]
may = ["convene"]
"#;

fn write_roles(root: &std::path::Path, raw: &str) {
    let path = root.join("protected/policy");
    std::fs::create_dir_all(&path).unwrap();
    let roles = raw
        .split_once("[plugins.policy.roles.")
        .map(|(_, body)| format!("[roles.{body}"))
        .unwrap_or_default();
    std::fs::write(path.join("roles.toml"), roles).unwrap();
}

fn owner(raw: &str) -> RunBindings {
    let dir = tempfile::tempdir().unwrap();
    write_roles(dir.path(), raw);
    RunBindings::from_global_document(
        &toml::from_str(raw).unwrap(),
        &dir.path().join("config.toml"),
    )
    .unwrap()
}

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000, 0).unwrap()
}

fn code(error: OrbitError) -> RunBindingRefusalCode {
    match error {
        OrbitError::RunBindingRefused { code, .. } => code,
        other => panic!("expected a run binding refusal, got {other:?}"),
    }
}

#[test]
fn only_dispatchers_the_owner_names_issue_the_binding() {
    let bindings = owner(OWNER);
    for dispatcher in [
        RunBindingDispatcher::Operator,
        RunBindingDispatcher::Routine("policy-cycle".into()),
        RunBindingDispatcher::Job("policy_council".into()),
    ] {
        let binding = issue(&bindings, "governor", &dispatcher, "ws_orbit", now()).unwrap();
        assert_eq!(binding.id, "governor");
        assert_eq!(binding.subject, "ws_orbit/governor");
        assert_eq!(binding.issued_at, now());
        assert_eq!(binding.expires_at, now() + Duration::hours(1));
        assert!(binding.actor.is_none());
    }
    for dispatcher in [
        RunBindingDispatcher::Routine("other".into()),
        RunBindingDispatcher::Job("task_auto_pipeline".into()),
    ] {
        let error = issue(&bindings, "governor", &dispatcher, "ws_orbit", now()).unwrap_err();
        assert_eq!(code(error), RunBindingRefusalCode::DispatchUnauthorized);
    }
    let operator_only = owner(&OWNER.replace(
        "[\"operator\", \"routine:policy-cycle\", \"job:policy_council\"]",
        "[\"routine:policy-cycle\"]",
    ));
    let error = issue(
        &operator_only,
        "governor",
        &RunBindingDispatcher::Operator,
        "ws_orbit",
        now(),
    )
    .unwrap_err();
    assert_eq!(code(error), RunBindingRefusalCode::DispatchUnauthorized);
}

#[test]
fn issue_refuses_unknown_missing_role_and_other_workspace() {
    let bindings = owner(OWNER);
    let operator = RunBindingDispatcher::Operator;
    assert_eq!(
        code(issue(&bindings, "chair", &operator, "ws_orbit", now()).unwrap_err()),
        RunBindingRefusalCode::Unknown
    );
    assert_eq!(
        code(issue(&bindings, "governor", &operator, "ws_other", now()).unwrap_err()),
        RunBindingRefusalCode::WorkspaceMismatch
    );
    let no_role = owner(&OWNER.replace("[plugins.policy.roles.governor]", "[plugins.policy]"));
    assert_eq!(
        code(issue(&no_role, "governor", &operator, "ws_orbit", now()).unwrap_err()),
        RunBindingRefusalCode::Missing
    );
}

#[test]
fn a_bound_call_is_refused_once_expired_changed_missing_or_ended() {
    let bindings = owner(OWNER);
    let binding = issue(
        &bindings,
        "governor",
        &RunBindingDispatcher::Operator,
        "ws_orbit",
        now(),
    )
    .unwrap();
    let current = bindings.current("governor");

    // Live run, same revision, before expiry: delivered unchanged.
    let admitted = admit_plugin_call(
        binding.clone(),
        current,
        true,
        now() + Duration::minutes(59),
    )
    .unwrap();
    assert_eq!(admitted, binding);

    // Fake clock at and past expiry.
    for at in [binding.expires_at, binding.expires_at + Duration::days(1)] {
        let error = admit_plugin_call(binding.clone(), current, true, at).unwrap_err();
        assert_eq!(code(error), RunBindingRefusalCode::Expired);
    }

    // The owner changes the role definition, then the binding itself.
    let role_changed =
        owner(&OWNER.replace("may = [\"convene\"]", "may = [\"convene\", \"veto\"]"));
    let error = admit_plugin_call(
        binding.clone(),
        role_changed.current("governor"),
        true,
        now(),
    )
    .unwrap_err();
    assert_eq!(code(error), RunBindingRefusalCode::RevisionChanged);
    let widened = owner(&OWNER.replace("ttl = \"1h\"", "ttl = \"30d\""));
    let error =
        admit_plugin_call(binding.clone(), widened.current("governor"), true, now()).unwrap_err();
    assert_eq!(code(error), RunBindingRefusalCode::RevisionChanged);

    // The owner removes the binding, or the role definition it names.
    let removed = owner("[plugins.policy.roles.governor]\nmay = [\"convene\"]\n");
    let error =
        admit_plugin_call(binding.clone(), removed.current("governor"), true, now()).unwrap_err();
    assert_eq!(code(error), RunBindingRefusalCode::Missing);
    let no_role = owner(&OWNER.replace("[plugins.policy.roles.governor]", "[plugins.policy]"));
    let error =
        admit_plugin_call(binding.clone(), no_role.current("governor"), true, now()).unwrap_err();
    assert_eq!(code(error), RunBindingRefusalCode::Missing);

    // The run ended.
    let error = admit_plugin_call(binding, current, false, now()).unwrap_err();
    assert_eq!(code(error), RunBindingRefusalCode::RunEnded);
}

/// A fresh runtime whose global config declares the governor binding for its
/// own workspace.
fn bound_runtime() -> (tempfile::TempDir, crate::OrbitRuntime) {
    let root = tempfile::tempdir().expect("tempdir");
    let global_root = root.path().join("global");
    let workspace_root = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global_root).expect("global root");
    std::fs::create_dir_all(&workspace_root).expect("workspace root");
    let runtime = crate::composition::from_roots(&global_root, &workspace_root).expect("runtime");
    write_roles(&global_root, OWNER);
    let workspace = runtime.base().workspace_id().expect("workspace id");
    std::fs::write(
        global_root.join("config.toml"),
        OWNER.replace("ws_orbit", &workspace),
    )
    .expect("owner config");
    (root, runtime)
}

#[test]
fn submissions_issue_a_binding_only_from_an_authorized_dispatcher() {
    use orbit_types::workflow::JobRunTrigger;
    use serde_json::json;

    use super::admit_submission_binding;

    let (_root, runtime) = bound_runtime();
    let admit = |input: &mut serde_json::Value,
                 operator: Option<&str>,
                 trigger: JobRunTrigger,
                 parent: Option<&str>| {
        admit_submission_binding(runtime.run(), input, operator, &trigger, parent)
    };

    // Tool input, an MCP session, the dashboard and a CLI submission cannot
    // supply a binding through job input.
    for trigger in [
        JobRunTrigger::cli(),
        JobRunTrigger::mcp(),
        JobRunTrigger::dashboard(),
        JobRunTrigger::routine("someone-else", "slot"),
    ] {
        let mut input = json!({"binding": "governor", "task_id": "T-1"});
        let error = admit(&mut input, None, trigger, None).unwrap_err();
        assert_eq!(code(error), RunBindingRefusalCode::DispatchUnauthorized);
    }
    let mut input = json!({"binding": {"id": "governor"}});
    let error = admit(
        &mut input,
        None,
        JobRunTrigger::routine("policy-cycle", "slot"),
        None,
    )
    .unwrap_err();
    assert_eq!(code(error), RunBindingRefusalCode::DispatchUnauthorized);

    // The named routine issues it, and the key leaves the stored input.
    let mut input = json!({"binding": "governor", "task_id": "T-1"});
    let binding = admit(
        &mut input,
        None,
        JobRunTrigger::routine("policy-cycle", "slot"),
        None,
    )
    .unwrap()
    .expect("issued");
    assert_eq!(binding.id, "governor");
    assert_eq!(input, json!({"task_id": "T-1"}));

    // The operator's flag issues it; naming it in input as well is refused.
    let mut input = json!({});
    assert!(
        admit(&mut input, Some("governor"), JobRunTrigger::cli(), None)
            .unwrap()
            .is_some()
    );
    let mut input = json!({"binding": "governor"});
    let error = admit(&mut input, Some("governor"), JobRunTrigger::cli(), None).unwrap_err();
    assert_eq!(code(error), RunBindingRefusalCode::DispatchUnauthorized);

    // A child is issued it only by a parent run of the named job.
    let jobs = runtime.stored().stores().jobs();
    let council = jobs
        .insert_job_run("policy_council", 1, Utc::now(), None, None)
        .unwrap();
    let other = jobs
        .insert_job_run("task_auto_pipeline", 1, Utc::now(), None, None)
        .unwrap();
    let mut input = json!({"binding": "governor"});
    assert!(
        admit(
            &mut input,
            None,
            JobRunTrigger::child(),
            Some(&council.run_id)
        )
        .unwrap()
        .is_some()
    );
    let mut input = json!({"binding": "governor"});
    let error = admit(
        &mut input,
        None,
        JobRunTrigger::child(),
        Some(&other.run_id),
    )
    .unwrap_err();
    assert_eq!(code(error), RunBindingRefusalCode::DispatchUnauthorized);

    // No binding asked for: nothing issued, input untouched.
    let mut input = json!({"task_id": "T-1"});
    assert!(
        admit(&mut input, None, JobRunTrigger::cli(), None)
            .unwrap()
            .is_none()
    );
    assert_eq!(input, json!({"task_id": "T-1"}));
}

#[test]
fn a_run_records_its_binding_once_and_stamps_its_actor_once() {
    let (_root, runtime) = bound_runtime();
    let workspace = runtime.base().workspace_id().unwrap();
    let bindings = orbit_config::load_run_bindings(&runtime.base().global_root()).unwrap();
    let issued = issue(
        &bindings,
        "governor",
        &RunBindingDispatcher::Operator,
        &workspace,
        now(),
    )
    .unwrap();
    let jobs = runtime.stored().stores().jobs();
    let run = jobs
        .with_run_binding(Some(issued.clone()))
        .insert_job_run("policy_office", 1, Utc::now(), None, None)
        .unwrap();
    assert_eq!(
        jobs.get_run_binding(&run.run_id).unwrap(),
        Some(issued.clone())
    );

    let crew = |name: &str, model: &str| orbit_types::identity::Crew {
        name: name.into(),
        assignment: orbit_types::identity::CrewAssignment {
            model: model.into(),
            provider: "anthropic".into(),
            effort: None,
        },
        ..serde_json::from_value(serde_json::json!({
            "name": name,
            "assignment": {"model": model, "provider": "anthropic"}
        }))
        .unwrap()
    };
    assert!(
        jobs.record_job_run_crew(&run.run_id, &crew("opus", "claude-opus"))
            .unwrap()
    );
    assert!(
        jobs.record_job_run_crew(&run.run_id, &crew("sonnet", "claude-sonnet"))
            .unwrap()
    );
    let recorded = jobs.get_run_binding(&run.run_id).unwrap().unwrap();
    let actor = recorded.actor.expect("actor stamped");
    assert_eq!(actor.crew, "opus");
    assert_eq!(actor.model, "claude-opus");
    assert_eq!(actor.provider, "anthropic");
    assert_eq!(
        orbit_types::workflow::RunBinding {
            actor: None,
            ..recorded
        },
        issued
    );

    // A second record for the same run is refused: a binding is never
    // replaced or widened after admission.
    let rewrite = jobs.store().write(|tx| {
        tx.job_run()
            .put_binding(&workspace, &run.run_id, "{\"id\":\"wider\"}")
    });
    assert!(rewrite.is_err());

    // An unbound run has no record.
    let unbound = jobs
        .insert_job_run("policy_office", 1, Utc::now(), None, None)
        .unwrap();
    assert!(jobs.get_run_binding(&unbound.run_id).unwrap().is_none());
}

#[test]
fn only_the_native_operator_passes_binding_on_the_command_line() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &only_the_native_operator_passes_binding_on_the_command_line,
    )) {
        return;
    }
    use super::require_operator_dispatch;

    let operator = orbit_common::test_env::scoped([
        ("ORBIT_OPERATOR", Some("1")),
        ("ORBIT_AGENT_NAME", None),
        ("ORBIT_AGENT_MODEL", None),
        ("ORBIT_TASK_ACTOR_KIND", None),
        (
            crate::runtime::run_input::ORBIT_MANAGED_RUN_CONTEXT_ENV,
            None,
        ),
    ]);
    let (_root, runtime) = bound_runtime();
    assert!(
        require_operator_dispatch(&crate::composition::core_for_command(runtime.clone())).is_ok()
    );
    // A tool entry (an MCP session or an agent's tool call) is refused.
    let error = require_operator_dispatch(&crate::Core::within_tool_entry(runtime.run().clone()))
        .unwrap_err();
    assert_eq!(code(error), RunBindingRefusalCode::DispatchUnauthorized);
    drop(operator);

    // An agent's nested `orbit run job --binding` is refused even with the
    // operator override in its environment.
    let _agent = orbit_common::test_env::scoped([
        ("ORBIT_OPERATOR", Some("1")),
        ("ORBIT_AGENT_NAME", Some("claude")),
    ]);
    let (_root, runtime) = bound_runtime();
    let error =
        require_operator_dispatch(&crate::composition::core_for_command(runtime)).unwrap_err();
    assert_eq!(code(error), RunBindingRefusalCode::DispatchUnauthorized);
}
