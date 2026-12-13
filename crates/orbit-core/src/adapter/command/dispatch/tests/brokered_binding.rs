//! Owner-issued run bindings on the two authenticated paths: a run broker's
//! nested call and a dispatcher's in-process call with a host-attested
//! activity. A bound run's call to its binding's plugin carries the binding,
//! is audited with its id and revision, and is refused once the owner config
//! changes or the run ends; no other plugin, and no caller without an attested
//! run, ever sees it.

use chrono::Utc;
use orbit_tools::{ActivityBinding, ToolContext};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workflow::{JobRunState, PluginCallBinding, RunBinding};
use serde_json::{Value, json};

use super::brokered::{ECHO_BACKEND, Fixture, request, serve};

/// The owner's global config: one binding for plugin `policy`, and the role
/// definition it names.
fn owner_config(workspace: &str, abilities: &str) -> String {
    format!(
        r#"
[run_bindings.governor]
workspace = "{workspace}"
plugin = "policy"
subject = "{workspace}/governor"
role = "governor"
mandate = "steward"
ttl = "1h"
dispatchers = ["operator"]

[plugins.policy.roles.governor]
may = [{abilities}]
"#
    )
}

fn write_roles(root: &std::path::Path, raw: &str) {
    let path = root.join("protected/policy");
    std::fs::create_dir_all(&path).unwrap();
    let roles = raw
        .split_once("[plugins.policy.roles.")
        .map(|(_, body)| format!("[roles.{body}"))
        .unwrap_or_default();
    std::fs::write(path.join("roles.toml"), roles).unwrap();
}

fn write_owner(fixture: &Fixture, raw: &str) {
    write_roles(&fixture.global_root, raw);
    std::fs::write(fixture.global_root.join("config.toml"), raw).expect("write owner config");
}

/// Two echo plugins, the owner's binding, and a pending run issued it.
fn bound_fixture() -> (Fixture, String, String, RunBinding) {
    let fixture = Fixture::new();
    fixture.plugin("policy", ECHO_BACKEND, None);
    fixture.plugin("demo", ECHO_BACKEND, None);
    let workspace = fixture
        .runtime()
        .base()
        .workspace_id()
        .expect("workspace id");
    write_owner(&fixture, &owner_config(&workspace, "\"convene\""));
    let binding = orbit_config::load_run_bindings(&fixture.global_root)
        .expect("owner bindings")
        .resolve("governor")
        .expect("governor")
        .issue(Utc::now());
    let run = fixture
        .runtime()
        .stored()
        .stores()
        .jobs()
        .with_run_binding(Some(binding.clone()))
        .insert_job_run("policy_office", 1, Utc::now(), None, None)
        .expect("insert bound run");
    (fixture, workspace, run.run_id, binding)
}

fn context(response: &Value) -> &Value {
    &response["output"]["envelope"]["context"]
}

fn error_code(response: &Value) -> &str {
    response["error"]["code"].as_str().unwrap_or_default()
}

#[test]
fn a_bound_runs_brokered_call_carries_its_binding_to_its_own_plugin_only() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &a_bound_runs_brokered_call_carries_its_binding_to_its_own_plugin_only,
    )) {
        return;
    }
    let (fixture, workspace, run_id, binding) = bound_fixture();
    let mut run = fixture.run(&["policy.hello", "demo.hello"]);
    run.run_id = run_id.clone();
    run.job_run_id = Some(run_id.clone());
    let serving = serve(&fixture, run);

    // Tool input that names a binding stays input; the context carries the
    // run's own record, read by the run id the broker authenticated.
    let forged = json!({"binding": {"id": "forged", "plugin": "policy", "role": "everything"}});
    let response = serving.call(request("policy.hello", forged.clone(), &fixture.worktree));
    assert_eq!(response["ok"], true, "{response}");
    let delivered = &context(&response)["binding"];
    assert_eq!(delivered["id"], "governor", "{response}");
    assert_eq!(delivered["role_json"], r#"{"may":["convene"]}"#);
    assert_eq!(
        delivered["role_revision"],
        orbit_types::identity::sha256_hex(delivered["role_json"].as_str().unwrap())
    );
    assert_eq!(delivered["revision"], binding.revision.as_str());
    assert_eq!(delivered["subject"], format!("{workspace}/governor"));
    assert_eq!(delivered["role"], "governor");
    assert_eq!(delivered["mandate"], "steward");
    assert_eq!(delivered["plugin"], "policy");
    assert_eq!(context(&response)["job_run_id"], run_id.as_str());
    assert_eq!(response["output"]["envelope"]["input"], forged);

    // Another plugin served for the same run reads null.
    let response = serving.call(request("demo.hello", json!({}), &fixture.worktree));
    assert_eq!(response["ok"], true, "{response}");
    assert!(context(&response)["binding"].is_null(), "{response}");

    let audited = Some(PluginCallBinding {
        id: "governor".into(),
        revision: binding.revision.clone(),
    });
    let rows = serving.rows("policy.hello");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].plugin_binding, audited);
    assert!(serving.rows("demo.hello")[0].plugin_binding.is_none());

    // The owner changes the role definition: refused, never served unbound.
    write_owner(&fixture, &owner_config(&workspace, "\"convene\", \"veto\""));
    let response = serving.call(request("policy.hello", json!({}), &fixture.worktree));
    assert_eq!(
        error_code(&response),
        "run_binding_revision_changed",
        "{response}"
    );
    // The owner removes the binding.
    write_owner(
        &fixture,
        "[plugins.policy.roles.governor]\nmay = [\"convene\"]\n",
    );
    let response = serving.call(request("policy.hello", json!({}), &fixture.worktree));
    assert_eq!(error_code(&response), "run_binding_missing", "{response}");
    // Back as issued, but the run has ended.
    write_owner(&fixture, &owner_config(&workspace, "\"convene\""));
    serving
        .runtime
        .stored()
        .stores()
        .jobs()
        .finalize_job_run(&run_id, JobRunState::Cancelled, Utc::now(), None)
        .expect("end the run");
    let response = serving.call(request("policy.hello", json!({}), &fixture.worktree));
    assert_eq!(error_code(&response), "run_binding_run_ended", "{response}");

    let rows = serving.rows("policy.hello");
    assert_eq!(rows.len(), 4);
    let refused: Vec<_> = rows
        .iter()
        .filter(|row| row.status == AuditEventStatus::Denied)
        .collect();
    assert_eq!(refused.len(), 3, "each refusal is audited as denied");
    assert!(rows.iter().all(|row| row.plugin_binding == audited));
    // The other plugin is unaffected by the binding's state.
    let response = serving.call(request("demo.hello", json!({}), &fixture.worktree));
    assert_eq!(response["ok"], true, "{response}");
}

#[test]
fn only_a_host_attested_activity_reaches_a_runs_binding() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &only_a_host_attested_activity_reaches_a_runs_binding,
    )) {
        return;
    }
    let (fixture, _workspace, run_id, binding) = bound_fixture();
    let runtime = fixture.runtime();
    let call = |context: ToolContext| -> Value {
        crate::adapter::tool_execution::run_tool_with_context(
            runtime.run(),
            "policy.hello",
            json!({}),
            context,
        )
        .expect("plugin call")
    };

    // The dispatcher's attested activity names the bound run.
    let attested = ToolContext {
        activity_binding: Some(ActivityBinding {
            job_run_id: run_id.clone(),
            task_id: None,
        }),
        ..Default::default()
    };
    let output = call(attested);
    assert_eq!(output["envelope"]["context"]["binding"]["id"], "governor");

    // A binding already on the context is discarded, whoever set it, and an
    // environment naming the bound run as a managed run attests nothing.
    let _env = orbit_common::test_env::scoped([
        ("ORBIT_RUN_ID", Some(run_id.as_str())),
        (
            crate::runtime::run_input::ORBIT_MANAGED_RUN_CONTEXT_ENV,
            Some("1"),
        ),
    ]);
    let output = call(ToolContext {
        run_binding: Some(binding.clone()),
        ..Default::default()
    });
    assert!(
        output["envelope"]["context"]["binding"].is_null(),
        "{output}"
    );

    // An unbound run's activity reads null and is not refused.
    let unbound = runtime
        .stored()
        .stores()
        .jobs()
        .insert_job_run("policy_office", 1, Utc::now(), None, None)
        .expect("insert unbound run");
    let output = call(ToolContext {
        activity_binding: Some(ActivityBinding {
            job_run_id: unbound.run_id,
            task_id: None,
        }),
        run_binding: Some(binding),
        ..Default::default()
    });
    assert!(
        output["envelope"]["context"]["binding"].is_null(),
        "{output}"
    );
}
