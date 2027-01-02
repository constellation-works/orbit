//! Fleet notice authority at the tool boundary: the poster class comes from
//! the caller's session, never from input, and each class is held to its
//! rights, caps and limits, with an audit row for every write and refusal.

mod managed_run;
mod posting;
mod pull_request_closure;

use orbit_core::adapter::command::ToolEntryPoint;
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::Run;
use orbit_engine::Dispatch;
use orbit_engine::Recovery;
use orbit_engine::RunLifecycle;
use orbit_types::task::ExecutionLocation;
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::tool::{McpCapability, ToolSessionContext, WorkerInvocation};
use serde_json::{Value, json};
use std::path::Path;

#[cfg(unix)]
use managed_run::ambiguous_bundle_dispatch_drops_inherited_task_identity;
#[cfg(unix)]
use managed_run::managed_notice_writes_use_the_brokers_activity_task;
#[cfg(unix)]
use managed_run::resident_cycle_closes_its_mandates_notices_only;
use managed_run::{
    managed_notice_mutations_follow_the_host_attested_activity,
    managed_run_notice_authority_preserves_fail_closed_rejections,
};
use posting::{
    lost_reply_retries_bypass_a_reached_post_rate_only_for_the_latest_request,
    lost_reply_retries_preserve_editor_and_corroborator_state, post_parse_refusals_come_from_core,
    post_refuses_bad_evidence_type_long_title_and_placeholder_title,
};
use pull_request_closure::owner_sweep_closes_finished_pull_request_warnings;

/// Synthetic worker credential. The macOS guard refuses `claude` unless
/// `CLAUDE_CODE_OAUTH_TOKEN` or `ANTHROPIC_API_KEY` reaches the provider
/// environment; this fixture value is not a real token [ORB-15154].
const FIXTURE_CLAUDE_WORKER_TOKEN: &str = "fixture-claude-worker-token";

/// Built-in pass names plus the synthetic credential. `[execution.env] pass`
/// replaces the default list, so the fixture restates every built-in name.
const CONFIG: &str = "[workflow]\ndefault_crew = \"sol\"\n\n[crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n\n\
     [execution.env]\npass = [\"HOME\", \"PATH\", \"CODEX_HOME\", \"TMPDIR\", \"USER\", \
     \"__CF_USER_TEXT_ENCODING\", \"CLAUDE_CODE_OAUTH_TOKEN\"]\n";

fn runtime_at(root: &Path) -> Run {
    runtime_at_config(root, CONFIG)
}

fn runtime_at_config(root: &Path, config: &str) -> Run {
    let global = root.join("home/.orbit");
    let orbit = root.join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&orbit).unwrap();
    std::fs::write(orbit.join("config.toml"), config).unwrap();
    orbit_core::composition::from_roots(&global, &orbit).unwrap()
}

/// The resolved tools of one shipped activity, through its own declared
/// disallow list.
fn activity_resolved_tools(runtime: &Run, activity: &str) -> orbit_engine::ResolvedActivityTools {
    let yaml = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("assets/activities/{activity}.yaml")),
    )
    .unwrap();
    let asset = orbit_engine::activity_job::load_activity_asset(&yaml).unwrap();
    let orbit_types::workflow::ActivityV2Spec::AgentLoop(spec) = asset.spec.spec else {
        panic!("agent activity")
    };
    let denied = spec.tool_disallow_list.unwrap_or_default();
    orbit_core::test_support::EngineHost::new(runtime)
        .resolve_activity_tool_denials(None, &[], activity, &denied)
        .unwrap()
}

#[cfg(unix)]
/// `runtime` with the synthetic worker credential in its caller snapshot. A
/// runtime reads its child environment from the snapshot it was built with, so
/// a variable set in the process environment afterwards never reaches the
/// macOS guard. The process environment itself is left alone.
fn runtime_with_worker_credential(runtime: &Run) -> Run {
    let caller = orbit_common::Env::capture();
    let env = orbit_common::Env::from_vars(caller.vars().chain([(
        std::ffi::OsStr::new("CLAUDE_CODE_OAUTH_TOKEN"),
        std::ffi::OsStr::new(FIXTURE_CLAUDE_WORKER_TOKEN),
    )]));
    orbit_core::test_support::with_runtime_env(runtime.clone(), env)
}

#[cfg(unix)]
/// The deny list the child of one shipped activity receives from the real CLI
/// dispatcher. A fixture provider records the `ORBIT_ACTIVITY_TOOLS_DENY` it
/// was launched with, so the claimed-mode additions, granted-tool lifts and
/// host suppressions are exactly what production stamps.
fn dispatched_deny_list(runtime: &Run, root: &Path, activity: &str) -> Vec<String> {
    use std::os::unix::fs::PermissionsExt as _;

    // The fixture carries its own synthetic worker credential in the runtime's
    // caller snapshot, so the macOS tokenless-Claude guard passes with neither
    // real variable in the parent environment. Same class as ORB-15247; the
    // production guard is unchanged.
    let runtime = &runtime_with_worker_credential(runtime);
    let recorded = root.join(format!("{activity}.deny"));
    let bin = root.join(format!("{activity}-provider"));
    std::fs::write(
        &bin,
        format!(
            "#!/bin/sh\ncat > /dev/null\nprintf '%s' \"$ORBIT_ACTIVITY_TOOLS_DENY\" > '{}'\nprintf '%s\\n' '{{\"type\":\"result\",\"is_error\":false,\"result\":\"{{\\\"schemaVersion\\\":1,\\\"status\\\":\\\"success\\\",\\\"result\\\":{{}},\\\"error\\\":null}}\"}}'\n",
            recorded.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    let mut executor: orbit_types::resource::ExecutorResource = serde_yaml::from_str(
        &std::fs::read_to_string(assets.join("executors/claude.yaml")).unwrap(),
    )
    .unwrap();
    executor.spec.command = Some(bin.display().to_string());
    executor.spec.sandbox = Some(orbit_types::workflow::ExecutorSandboxKind::Off);
    runtime
        .stored()
        .upsert_executor_def(&executor.spec.into_executor_def(executor.metadata.name))
        .unwrap();
    let yaml = std::fs::read_to_string(assets.join(format!("activities/{activity}.yaml"))).unwrap();
    let asset = orbit_engine::activity_job::load_activity_asset(&yaml).unwrap();
    let orbit_types::workflow::ActivityV2Spec::AgentLoop(mut spec) = asset.spec.spec else {
        panic!("agent activity")
    };
    spec.provider = orbit_types::workflow::activity_job::Provider::Claude;
    let run = orbit_core::test_support::EngineHost::new(runtime)
        .insert_job_run("notice_policy_fixture", 1, chrono::Utc::now(), None, None)
        .unwrap();
    let audit = orbit_engine::V2AuditWriter::with_disk_sinks(
        &root.join("audit"),
        runtime.stored().sqlite_store().unwrap(),
        runtime.base().workspace_id().unwrap(),
        &run.run_id,
        "fixture",
        None,
    )
    .unwrap();
    orbit_engine::activity_job::cli_runner::run_cli_backend(
        &orbit_core::test_support::EngineHost::new(runtime),
        &spec,
        activity,
        &run.run_id,
        audit,
        &json!({"workspace_path": root.join("repo")}),
        None,
    )
    .unwrap();
    let list: Vec<String> = std::fs::read_to_string(&recorded)
        .unwrap_or_else(|error| panic!("{activity} provider never ran: {error}"))
        .split(',')
        .filter(|tool| !tool.is_empty())
        .map(str::to_string)
        .collect();
    // The shipped activity declares denials, so an empty recorded list means
    // the dispatcher stamped nothing and every allow check below would pass.
    assert!(
        !list.is_empty(),
        "{activity} child received no ORBIT_ACTIVITY_TOOLS_DENY"
    );
    list
}

#[cfg(unix)]
/// Whether the child `run_cli_backend` launches for `activity` may call `tool`.
fn propagated_policy_allows(runtime: &Run, root: &Path, activity: &str, tool: &str) -> bool {
    let context = orbit_tools::ToolContext {
        tool_deny_policy: Some(orbit_types::workflow::ActivityToolDenyPolicy {
            activity: activity.to_string(),
            disallow_list: dispatched_deny_list(runtime, root, activity),
        }),
        ..Default::default()
    };
    orbit_runtime::tool_exec::check_activity_tool_policy(tool, &context).is_ok()
}

fn session(capability: McpCapability) -> ToolSessionContext {
    ToolSessionContext {
        effective_capabilities: [capability].into(),
        ..Default::default()
    }
}

fn agent_session(runtime: &Run, task_id: &str) -> ToolSessionContext {
    ToolSessionContext {
        worker_invocation: Some(WorkerInvocation {
            owner_machine_id: "owner-machine".into(),
            owner_workspace_id: runtime.base().workspace_id().unwrap(),
            owner_destination: "owner".into(),
            task_id: task_id.into(),
            claim_id: "claim-1".into(),
            execution: ExecutionLocation {
                machine_id: "leaf-machine".into(),
                machine_name: None,
            },
            bound_run_id: "jrun-notice-1".into(),
        }),
        ..session(McpCapability::Agent)
    }
}

fn call(
    runtime: &Run,
    tool: &str,
    input: Value,
    session: &ToolSessionContext,
) -> Result<Value, String> {
    orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
        runtime,
        tool,
        input,
        None,
        None,
        ToolEntryPoint::Mcp,
        session.clone(),
    )
    .map(|outcome| outcome.value)
    .map_err(|error| error.to_string())
}

fn refused(result: Result<Value, String>, code: &str) {
    let error = result.expect_err(&format!("expected {code}"));
    assert!(error.starts_with(code), "expected {code}, got: {error}");
}

fn add_task(runtime: &Run, title: &str) -> String {
    task::add_task(
        runtime,
        TaskAddParams {
            title: title.into(),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string()
}

fn notice_audit(runtime: &Run, status: AuditEventStatus) -> usize {
    orbit_core::app::audit::list_audit_events_with_kind(
        runtime.stored(),
        None,
        None,
        Some("notice".into()),
        Some(status),
        None,
        500,
    )
    .unwrap()
    .len()
}

fn operator_posts_updates_and_closes_any_notice() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let operator = session(McpCapability::Operator);
    let orchestrator = session(McpCapability::Agent);

    let created = call(
        &runtime,
        "orbit.notice.post",
        json!({"kind": "maintenance", "title": "Swap disks", "scope": "global",
               "hosts": ["dk-server-1"], "expires_in_hours": 720}),
        &operator,
    )
    .unwrap();
    assert_eq!(created["outcome"], "created");
    assert_eq!(created["notice"]["author"]["class"], "operator");
    assert_eq!(created["notice"]["dedupe_key"], "maintenance:swap-disks");
    let id = created["notice"]["id"].as_str().unwrap().to_string();
    refused(
        call(
            &runtime,
            "orbit.notice.post",
            json!({"kind": "info", "title": "Too long", "expires_in_hours": 721}),
            &operator,
        ),
        "notice_expiry_exceeds_cap",
    );
    let updated = call(
        &runtime,
        "orbit.notice.post",
        json!({"kind": "maintenance", "title": "Swap disks", "body": "Hold dispatch",
               "hosts": ["dk-server-1"]}),
        &operator,
    )
    .unwrap();
    assert_eq!(updated["outcome"], "updated");
    assert_eq!(updated["notice"]["id"], id);
    assert_eq!(updated["notice"]["revision"], 2);
    assert_eq!(updated["notice"]["scope"], "global");

    // An orchestrator re-posting the operator's key only corroborates it,
    // and may not close it.
    let corroborated = call(
        &runtime,
        "orbit.notice.post",
        json!({"kind": "maintenance", "title": "Swap disks", "body": "changed",
               "orchestrator": "sol"}),
        &orchestrator,
    )
    .unwrap();
    assert_eq!(corroborated["outcome"], "corroborated");
    assert_eq!(corroborated["notice"]["body"], "Hold dispatch");
    assert_eq!(corroborated["notice"]["reports"]["count"], 3);
    refused(
        call(
            &runtime,
            "orbit.notice.close",
            json!({"id": id, "reason": "not mine", "orchestrator": "sol"}),
            &orchestrator,
        ),
        "notice_close_refused",
    );

    let closed = call(
        &runtime,
        "orbit.notice.close",
        json!({"id": id, "reason": "disks swapped"}),
        &operator,
    )
    .unwrap();
    assert_eq!(closed["notice"]["status"], "closed");
    let again = call(
        &runtime,
        "orbit.notice.close",
        json!({"id": id, "reason": "again"}),
        &operator,
    )
    .unwrap();
    assert_eq!(again["already_inactive"], true);
    let shown = call(&runtime, "orbit.notice.show", json!({"id": id}), &operator).unwrap();
    assert_eq!(shown["history"].as_array().map(Vec::len), Some(4));

    // Created, updated, corroborated and closed each produced a success row;
    // repeat close produces no row, and the cap and orchestrator close were refused.
    assert_eq!(notice_audit(&runtime, AuditEventStatus::Success), 4);
    assert_eq!(notice_audit(&runtime, AuditEventStatus::Denied), 2);
}

fn orchestrator_session_posts_fleet_wide_within_its_caps() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let orchestrator = session(McpCapability::Agent);

    let posted = call(
        &runtime,
        "orbit.notice.post",
        json!({"kind": "maintenance", "title": "Rotate keys", "scope": "global",
               "expires_in_hours": 72, "orchestrator": "sol", "model": "codex"}),
        &orchestrator,
    )
    .unwrap();
    assert_eq!(posted["notice"]["author"]["class"], "orchestrator");
    assert_eq!(posted["notice"]["author"]["crew"], "sol");
    refused(
        call(
            &runtime,
            "orbit.notice.post",
            json!({"kind": "maintenance", "title": "Too long", "expires_in_hours": 73,
                   "orchestrator": "sol"}),
            &orchestrator,
        ),
        "notice_expiry_exceeds_cap",
    );
    refused(
        call(
            &runtime,
            "orbit.notice.post",
            json!({"kind": "info", "title": "Unknown crew", "orchestrator": "nobody"}),
            &orchestrator,
        ),
        "notice_poster_unidentified",
    );
    // An agent session without orchestrator attribution or a run binding
    // has no poster class.
    refused(
        call(
            &runtime,
            "orbit.notice.post",
            json!({"kind": "info", "title": "Who am I"}),
            &orchestrator,
        ),
        "notice_poster_unidentified",
    );
    let closed = call(
        &runtime,
        "orbit.notice.close",
        json!({"dedupe_key": "maintenance:rotate-keys", "reason": "rotated",
               "orchestrator": "sol"}),
        &orchestrator,
    )
    .unwrap();
    assert_eq!(closed["notice"]["closed"]["by"]["class"], "orchestrator");
    assert_eq!(notice_audit(&runtime, AuditEventStatus::Denied), 3);
}

fn run_bound_agent_reports_only_about_its_task() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let task = add_task(&runtime, "Agent's bound task");
    let other = add_task(&runtime, "Another agent's task");
    let agent = agent_session(&runtime, &task);
    let other_agent = agent_session(&runtime, &other);

    // Operator capability on a run-bound session does not make it the
    // operator, and the input cannot choose a class.
    let mut escalated = agent.clone();
    escalated
        .effective_capabilities
        .insert(McpCapability::Operator);
    refused(
        call(
            &runtime,
            "orbit.notice.post",
            json!({"kind": "incident", "title": "Global", "scope": "global",
                   "linked_task": task, "orchestrator": "sol"}),
            &escalated,
        ),
        "notice_scope_refused",
    );
    refused(
        call(
            &runtime,
            "orbit.notice.post",
            json!({"kind": "maintenance", "title": "Hold", "linked_task": task}),
            &agent,
        ),
        "notice_kind_refused",
    );
    refused(
        call(
            &runtime,
            "orbit.notice.post",
            json!({"kind": "incident", "title": "No evidence"}),
            &agent,
        ),
        "notice_evidence_required",
    );
    refused(
        call(
            &runtime,
            "orbit.notice.post",
            json!({"kind": "incident", "title": "Too long", "linked_task": task,
                   "expires_in_hours": 25}),
            &agent,
        ),
        "notice_expiry_exceeds_cap",
    );

    let posted = call(
        &runtime,
        "orbit.notice.post",
        json!({"kind": "incident", "title": "Shard 2 is red",
               "evidence": [{"type": "run", "value": "jrun-notice-1"}]}),
        &agent,
    )
    .unwrap();
    assert_eq!(posted["outcome"], "created");
    let author = &posted["notice"]["author"];
    assert_eq!(author["class"], "agent");
    assert_eq!(author["task_id"], task.as_str());
    assert_eq!(author["run_id"], "jrun-notice-1");
    let id = posted["notice"]["id"].as_str().unwrap().to_string();

    // Another task's agent corroborates and may not close it.
    let corroborated = call(
        &runtime,
        "orbit.notice.post",
        json!({"kind": "incident", "title": "Shard 2 is red", "body": "rewrite",
               "evidence": [{"type": "run", "value": "jrun-other"}]}),
        &other_agent,
    )
    .unwrap();
    assert_eq!(corroborated["outcome"], "corroborated");
    assert_eq!(corroborated["notice"]["reports"]["count"], 2);
    refused(
        call(
            &runtime,
            "orbit.notice.close",
            json!({"id": id, "reason": "not mine"}),
            &other_agent,
        ),
        "notice_close_refused",
    );

    // Two open notices per bound task.
    call(
        &runtime,
        "orbit.notice.post",
        json!({"kind": "info", "title": "Second", "linked_task": task}),
        &agent,
    )
    .unwrap();
    refused(
        call(
            &runtime,
            "orbit.notice.post",
            json!({"kind": "info", "title": "Third", "linked_task": other}),
            &agent,
        ),
        "notice_limit_exceeded",
    );

    let closed = call(
        &runtime,
        "orbit.notice.close",
        json!({"id": id, "reason": "fixed"}),
        &agent,
    )
    .unwrap();
    assert_eq!(closed["notice"]["status"], "closed");
    // Six refusals: scope, kind, evidence, cap, close and the open limit.
    assert_eq!(notice_audit(&runtime, AuditEventStatus::Denied), 6);
}

fn linked_task_done_closes_the_notice_and_frees_its_key() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let operator = session(McpCapability::Operator);
    let workspace = root.path().join("repo").to_string_lossy().into_owned();
    let update = |input: Value| {
        orbit_core::adapter::tool_execution::run_tool(&runtime, "orbit.task.update", input).unwrap()
    };
    let task = orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.add",
        json!({"title": "Fix shard 2", "description": "Fixture fix.",
                   "acceptance_criteria": ["Shard 2 is green."], "complexity": "low",
                   "workspace": workspace, "type": "bug", "model": "codex"}),
    )
    .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let posted = call(
        &runtime,
        "orbit.notice.post",
        json!({"kind": "incident", "title": "Shard 2 is red", "linked_task": task}),
        &operator,
    )
    .unwrap();
    assert_eq!(
        posted["notice"]["dedupe_key"],
        format!("task:{}", task.to_lowercase())
    );
    assert_eq!(posted["notice"]["close_on_linked_done"], true);
    let id = posted["notice"]["id"].as_str().unwrap().to_string();

    update(json!({"id": task, "plan": "1. Fix it.", "model": "codex"}));
    update(json!({"id": task, "status": "backlog", "model": "codex"}));
    update(json!({"id": task, "status": "in_progress", "model": "codex"}));
    update(
        json!({"id": task, "status": "review", "execution_summary": "Fixed.",
                  "model": "codex"}),
    );
    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &task,
            orbit_engine::TaskAutomationUpdate {
                status: Some(orbit_types::task::TaskStatus::Done),
                status_note: Some("completion authorized by run jrun-notice".into()),
                ..Default::default()
            },
        )
        .unwrap();

    let shown = call(&runtime, "orbit.notice.show", json!({"id": id}), &operator).unwrap();
    assert_eq!(shown["notice"]["status"], "closed");
    assert_eq!(shown["notice"]["closed"]["cause"], "linked_task_done");
    assert_eq!(shown["notice"]["linked_task"]["status"], "done");
    let history = shown["history"].as_array().unwrap();
    assert_eq!(history.last().unwrap()["action"], "linked_task_done");
    let open = call(&runtime, "orbit.notice.list", json!({}), &operator).unwrap();
    assert_eq!(open["notices"].as_array().map(Vec::len), Some(0));
    let reposted = call(
        &runtime,
        "orbit.notice.post",
        json!({"kind": "incident", "title": "Shard 2 is red", "linked_task": task}),
        &operator,
    )
    .unwrap();
    assert_eq!(reposted["outcome"], "created");
    assert_ne!(reposted["notice"]["id"], id);
}

fn updated_task_links_control_notice_closure() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let operator = session(McpCapability::Operator);
    let workspace = root.path().join("repo").to_string_lossy().into_owned();
    let add = |title: &str| {
        orbit_core::adapter::tool_execution::run_tool(
            &runtime,
            "orbit.task.add",
            json!({"title": title, "description": "Fixture fix.",
            "acceptance_criteria": ["Fixed."], "complexity": "low", "workspace": workspace,
            "type": "bug", "model": "codex"}),
        )
        .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let done = |task: &str| {
        for input in [
            json!({"id": task, "plan": "Fix it.", "model": "codex"}),
            json!({"id": task, "status": "backlog", "model": "codex"}),
            json!({"id": task, "status": "in_progress", "model": "codex"}),
            json!({"id": task, "status": "review", "execution_summary": "Fixed.", "model": "codex"}),
        ] {
            orbit_core::adapter::tool_execution::run_tool(&runtime, "orbit.task.update", input)
                .unwrap();
        }
        orbit_core::test_support::EngineHost::new(&runtime)
            .apply_task_automation_update(
                task,
                orbit_engine::TaskAutomationUpdate {
                    status: Some(orbit_types::task::TaskStatus::Done),
                    status_note: Some("completion authorized by run jrun-notice".into()),
                    ..Default::default()
                },
            )
            .unwrap();
    };
    let post = |key: &str, link: Option<&str>, close: bool| {
        call(
            &runtime,
            "orbit.notice.post",
            json!({"kind": "info", "title": key,
            "dedupe_key": key, "linked_task": link, "close_on_linked_done": close}),
            &operator,
        )
        .unwrap()
    };
    let show =
        |id: &str| call(&runtime, "orbit.notice.show", json!({"id": id}), &operator).unwrap();
    let a = add("Original task");
    let b = add("Replacement task");
    let already_done = add("Already completed task");
    done(&already_done);

    let effective = post("effective", None, false)["notice"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        post("effective", Some(&already_done), true)["outcome"],
        "updated"
    );
    assert_eq!(show(&effective)["notice"]["status"], "closed");
    let closed = call(
        &runtime,
        "orbit.notice.list",
        json!({"status": "closed"}),
        &operator,
    )
    .unwrap();
    assert!(
        closed["notices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|notice| notice["id"] == effective)
    );

    let linked = post("linked", None, false)["notice"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(post("linked", Some(&b), true)["outcome"], "updated");
    let relinked = post("relinked", Some(&a), true)["notice"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(post("relinked", Some(&b), true)["outcome"], "updated");
    let opted_out = post("opted-out", Some(&a), true)["notice"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(post("opted-out", Some(&b), false)["outcome"], "updated");
    done(&a);
    assert_eq!(show(&relinked)["notice"]["status"], "open");
    assert_eq!(show(&opted_out)["notice"]["status"], "open");
    done(&b);
    for id in [&linked, &relinked] {
        let shown = show(id);
        assert_eq!(shown["notice"]["status"], "closed");
        assert_eq!(
            shown["history"].as_array().unwrap().last().unwrap()["action"],
            "linked_task_done"
        );
    }
    assert_eq!(show(&opted_out)["notice"]["status"], "open");
    let open = call(&runtime, "orbit.notice.list", json!({}), &operator).unwrap();
    assert!(
        open["notices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|notice| notice["id"] == opted_out)
    );
}

fn assert_close_kept_corroboration(closed: &Value, corroborated: &Value, revision: &Value) {
    assert_eq!(
        corroborated["notice"]["revision"], *revision,
        "the overlapping post must leave content and revision unchanged"
    );
    assert!(
        corroborated["notice"]["reports"]["count"].as_u64().unwrap() > 1,
        "the corroboration must commit a higher report count before close writes"
    );
    assert_eq!(
        closed["notice"]["reports"]["count"],
        corroborated["notice"]["reports"]["count"]
    );
    assert_eq!(
        closed["notice"]["reports"]["last_at"],
        corroborated["notice"]["reports"]["last_at"]
    );
    assert_eq!(closed["notice"]["revision"], *revision);
}

/// Commit one corroboration of the open notice `dedupe_key` at `at`.
///
/// This is the store write a poster's transaction makes after it has already
/// decided the notice is open. A later tool post would not, once a linked
/// task is done.
fn commit_open_corroboration(
    runtime: &Run,
    dedupe_key: &str,
    at: chrono::DateTime<chrono::Utc>,
) -> Value {
    use orbit_store::contract::NoticeEventRow;

    let store = runtime.stored().sqlite_store().unwrap();
    let workspace_id = runtime.base().workspace_id().unwrap();
    let written = store
        .write(|tx| {
            let notices = tx.notice();
            let unclosed = notices.list_unclosed(&workspace_id)?;
            let matched = unclosed
                .iter()
                .find(|row| row.dedupe_key == dedupe_key)
                .expect("the notice is still stored open");
            let mut document: Value =
                serde_json::from_str(&matched.record_json).expect("notice document");
            let count = document["reports"]["count"].as_u64().expect("report count") + 1;
            document["reports"]["count"] = json!(count);
            document["reports"]["last_at"] = json!(at);
            let mut row = matched.clone();
            row.record_json = serde_json::to_string(&document).expect("notice document");
            let expected_revision = matched.revision;
            let event = NoticeEventRow {
                workspace_id: row.workspace_id.clone(),
                notice_id: row.id.clone(),
                at,
                action: "corroborated".into(),
                poster_class: "orchestrator".into(),
                poster_crew: Some("sol".into()),
                poster_task_id: None,
                detail_json: json!({ "revision": expected_revision }).to_string(),
            };
            assert!(
                notices.replace_open(&row, expected_revision)?,
                "corroboration updates open notice"
            );
            notices.put_event(&event)?;
            Ok(row)
        })
        .expect("corroboration commits");
    let document: Value = serde_json::from_str(&written.record_json).expect("written notice");
    json!({
        "outcome": "corroborated",
        "notice": {
            "revision": written.revision,
            "reports": document["reports"],
        }
    })
}

/// Close reads the notice, a corroboration commits at that same revision,
/// then the close writes. The stored reports and the close result keep the
/// corroboration. No timing or extra load: the hook runs in that window.
fn close_preserves_corroboration_committed_after_close_read() {
    use std::cell::RefCell;
    use std::rc::Rc;

    use chrono::{Duration, Utc};
    use orbit_core::test_support;

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let operator = session(McpCapability::Operator);
    let later = Utc::now() + Duration::hours(5);

    let posted = call(
        &runtime,
        "orbit.notice.post",
        json!({"kind": "incident", "title": "Disk shelf", "dedupe_key": "incident:disk-shelf"}),
        &operator,
    )
    .unwrap();
    let id = posted["notice"]["id"].as_str().unwrap().to_string();
    let revision = posted["notice"]["revision"].clone();
    let seen = Rc::new(RefCell::new(None));
    let seen_hook = Rc::clone(&seen);
    let hooked = runtime.clone();
    let manual_id = id.clone();
    let closed = test_support::with_notice_close_snapshot_hook(
        move || {
            let corroborated = test_support::with_notice_post_time(later, || {
                call(
                    &hooked,
                    "orbit.notice.post",
                    json!({"kind": "incident", "title": "Disk shelf",
                           "dedupe_key": "incident:disk-shelf", "body": "A second report",
                           "orchestrator": "sol"}),
                    &session(McpCapability::Agent),
                )
                .unwrap()
            });
            *seen_hook.borrow_mut() = Some(corroborated);
        },
        || {
            call(
                &runtime,
                "orbit.notice.close",
                json!({"id": manual_id, "reason": "shelf replaced"}),
                &operator,
            )
            .unwrap()
        },
    );
    let corroborated = seen.borrow().clone().unwrap();
    assert_close_kept_corroboration(&closed, &corroborated, &revision);
    assert_eq!(closed["notice"]["status"], "closed");
    assert_eq!(closed["notice"]["closed"]["cause"], "manual");
    let shown = call(&runtime, "orbit.notice.show", json!({"id": id}), &operator).unwrap();
    assert_close_kept_corroboration(&shown, &corroborated, &revision);

    let workspace = root.path().join("repo").to_string_lossy().into_owned();
    let task = orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.add",
        json!({"title": "Replace the shelf", "description": "Fixture fix.",
                   "acceptance_criteria": ["Shelf replaced."], "complexity": "low",
                   "workspace": workspace, "type": "bug", "model": "codex"}),
    )
    .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let linked = call(
        &runtime,
        "orbit.notice.post",
        json!({"kind": "incident", "title": "Shelf still dead",
               "dedupe_key": "incident:shelf-still-dead", "linked_task": task,
               "close_on_linked_done": true}),
        &operator,
    )
    .unwrap();
    let linked_id = linked["notice"]["id"].as_str().unwrap().to_string();
    let linked_revision = linked["notice"]["revision"].clone();
    for input in [
        json!({"id": task, "plan": "Replace it.", "model": "codex"}),
        json!({"id": task, "status": "backlog", "model": "codex"}),
        json!({"id": task, "status": "in_progress", "model": "codex"}),
        json!({"id": task, "status": "review", "execution_summary": "Replaced.", "model": "codex"}),
    ] {
        orbit_core::adapter::tool_execution::run_tool(&runtime, "orbit.task.update", input)
            .unwrap();
    }
    let seen = Rc::new(RefCell::new(None));
    let seen_hook = Rc::clone(&seen);
    let hooked = runtime.clone();
    test_support::with_notice_close_snapshot_hook(
        move || {
            // The task is already done, so a tool post no longer matches this
            // notice. Commit the corroboration through the store, which is the
            // write that can still land in this window.
            *seen_hook.borrow_mut() = Some(commit_open_corroboration(
                &hooked,
                "incident:shelf-still-dead",
                later,
            ));
        },
        || {
            orbit_core::test_support::EngineHost::new(&runtime)
                .apply_task_automation_update(
                    &task,
                    orbit_engine::TaskAutomationUpdate {
                        status: Some(orbit_types::task::TaskStatus::Done),
                        status_note: Some("completion authorized by run jrun-notice".into()),
                        ..Default::default()
                    },
                )
                .unwrap();
        },
    );
    let corroborated = seen.borrow().clone().unwrap();
    let shown = call(
        &runtime,
        "orbit.notice.show",
        json!({"id": linked_id}),
        &operator,
    )
    .unwrap();
    assert_close_kept_corroboration(&shown, &corroborated, &linked_revision);
    assert_eq!(shown["notice"]["status"], "closed");
    assert_eq!(shown["notice"]["closed"]["cause"], "linked_task_done");
}

/// Close reads the notice, its author renews the expiry at that same revision,
/// then the close writes. The close keeps the renewed expiry and update time,
/// the revision stays put, and later reads agree with the stored columns.
fn close_preserves_expiry_renewed_after_close_read() {
    use std::cell::RefCell;
    use std::rc::Rc;

    use chrono::{Duration, Utc};
    use orbit_core::test_support;

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let operator = session(McpCapability::Operator);
    let later = Utc::now() + Duration::hours(1);
    let post = |hours: u32| {
        json!({"kind": "incident", "title": "Disk shelf",
               "dedupe_key": "incident:disk-shelf", "expires_in_hours": hours})
    };

    let posted = call(&runtime, "orbit.notice.post", post(2), &operator).unwrap();
    let id = posted["notice"]["id"].as_str().unwrap().to_string();
    let revision = posted["notice"]["revision"].clone();
    let seen = Rc::new(RefCell::new(None));
    let seen_hook = Rc::clone(&seen);
    let hooked = runtime.clone();
    let hook_operator = operator.clone();
    let closed = test_support::with_notice_close_snapshot_hook(
        move || {
            let renewed = test_support::with_notice_post_time(later, || {
                call(&hooked, "orbit.notice.post", post(48), &hook_operator).unwrap()
            });
            *seen_hook.borrow_mut() = Some(renewed);
        },
        || {
            call(
                &runtime,
                "orbit.notice.close",
                json!({"id": id, "reason": "shelf replaced"}),
                &operator,
            )
            .unwrap()
        },
    );
    let renewed = seen.borrow().clone().unwrap();
    assert_eq!(
        renewed["notice"]["revision"], revision,
        "an expiry-only renewal leaves the content revision unchanged"
    );
    assert_ne!(
        renewed["notice"]["expires_at"],
        posted["notice"]["expires_at"]
    );
    let shown = call(&runtime, "orbit.notice.show", json!({"id": id}), &operator).unwrap();
    for read in [&closed, &shown] {
        assert_eq!(read["notice"]["status"], "closed");
        assert_eq!(read["notice"]["closed"]["cause"], "manual");
        assert_eq!(read["notice"]["revision"], revision);
        assert_eq!(
            read["notice"]["expires_at"],
            renewed["notice"]["expires_at"]
        );
        assert_eq!(
            read["notice"]["updated_at"],
            renewed["notice"]["updated_at"]
        );
    }

    let store = runtime.stored().sqlite_store().unwrap();
    let row = store.read().unwrap().notice().get(&id).unwrap().unwrap();
    let document: Value = serde_json::from_str(&row.record_json).unwrap();
    // The indexed columns keep microseconds; the document keeps nanoseconds.
    let micros = |value: &Value| {
        chrono::DateTime::parse_from_rfc3339(value.as_str().unwrap())
            .unwrap()
            .timestamp_micros()
    };
    assert_eq!(
        micros(&document["expires_at"]),
        row.expires_at.timestamp_micros()
    );
    assert_eq!(
        micros(&document["updated_at"]),
        row.updated_at.timestamp_micros()
    );
    assert_eq!(
        micros(&shown["notice"]["expires_at"]),
        row.expires_at.timestamp_micros()
    );
}

/// The done-task closure reads a notice that closes on its linked task. The
/// author then opts it out at the same revision, and the closure must not
/// write: the stored link no longer asks for it.
fn linked_close_skips_notice_whose_link_changed_after_the_read() {
    use chrono::Utc;
    use orbit_core::test_support;

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let operator = session(McpCapability::Operator);
    let workspace = root.path().join("repo").to_string_lossy().into_owned();
    let task = orbit_core::adapter::tool_execution::run_tool(
        &runtime,
        "orbit.task.add",
        json!({"title": "Replace the shelf", "description": "Fixture fix.",
               "acceptance_criteria": ["Shelf replaced."], "complexity": "low",
               "workspace": workspace, "type": "bug", "model": "codex"}),
    )
    .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let linked = call(
        &runtime,
        "orbit.notice.post",
        json!({"kind": "incident", "title": "Shelf still dead",
               "dedupe_key": "incident:shelf-still-dead", "linked_task": task,
               "close_on_linked_done": true}),
        &operator,
    )
    .unwrap();
    let id = linked["notice"]["id"].as_str().unwrap().to_string();
    for input in [
        json!({"id": task, "plan": "Replace it.", "model": "codex"}),
        json!({"id": task, "status": "backlog", "model": "codex"}),
        json!({"id": task, "status": "in_progress", "model": "codex"}),
        json!({"id": task, "status": "review", "execution_summary": "Replaced.", "model": "codex"}),
    ] {
        orbit_core::adapter::tool_execution::run_tool(&runtime, "orbit.task.update", input)
            .unwrap();
    }
    let hooked = runtime.clone();
    let hooked_id = id.clone();
    test_support::with_notice_close_snapshot_hook(
        move || {
            let store = hooked.stored().sqlite_store().unwrap();
            store
                .write(|tx| {
                    let notices = tx.notice();
                    let mut row = notices.get(&hooked_id)?.expect("the notice is stored");
                    let mut document: Value = serde_json::from_str(&row.record_json).unwrap();
                    document["close_on_linked_done"] = json!(false);
                    document["updated_at"] = json!(Utc::now());
                    row.close_on_linked_done = false;
                    row.record_json = serde_json::to_string(&document).unwrap();
                    let expected_revision = row.revision;
                    assert!(notices.replace_open(&row, expected_revision)?);
                    Ok(())
                })
                .unwrap();
        },
        || {
            orbit_core::test_support::EngineHost::new(&runtime)
                .apply_task_automation_update(
                    &task,
                    orbit_engine::TaskAutomationUpdate {
                        status: Some(orbit_types::task::TaskStatus::Done),
                        status_note: Some("completion authorized by run jrun-notice".into()),
                        ..Default::default()
                    },
                )
                .unwrap();
        },
    );
    let row = runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .read()
        .unwrap()
        .notice()
        .get(&id)
        .unwrap()
        .unwrap();
    assert!(row.closed_at.is_none(), "the opted-out notice stays open");
    let shown = call(&runtime, "orbit.notice.show", json!({"id": id}), &operator).unwrap();
    assert_eq!(shown["notice"]["status"], "open");
}

fn agent_posting_baseline_governs_managed_runs() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let task = add_task(&runtime, "Posting agent's bound task");
    let agent = agent_session(&runtime, &task);

    // The three agent activities permit the notice tools checked below.
    for activity in ["agent_implement", "agent_review_repair", "final_recovery"] {
        let resolved = activity_resolved_tools(&runtime, activity);
        assert!(
            !resolved
                .suppressed_tools
                .iter()
                .any(|tool| tool.starts_with("orbit.notice.")),
            "{activity} must suppress no notice tool when agent posting is on: {:?}",
            resolved.suppressed_tools
        );
        for tool in [
            "orbit.notice.post",
            "orbit.notice.show",
            "orbit.notice.close",
            "orbit.notice.list",
        ] {
            assert!(
                resolved.effective_tools.iter().any(|name| name == tool),
                "{activity} baseline must carry {tool}"
            );
            #[cfg(unix)]
            assert!(
                propagated_policy_allows(&runtime, root.path(), activity, tool),
                "{activity} child policy must allow {tool} when agent posting is on"
            );
        }
    }

    // A managed run posts through its own task, and a later prompt build's
    // brief (what a second run sees) quotes the stored agent notice.
    let posted = call(
        &runtime,
        "orbit.notice.post",
        json!({"kind": "incident", "title": "Every agent hits the red shard",
               "linked_task": task}),
        &agent,
    )
    .unwrap();
    assert_eq!(posted["notice"]["author"]["class"], "agent");
    assert_eq!(posted["notice"]["author"]["task_id"], task.as_str());
    assert_eq!(posted["notice"]["author"]["run_id"], "jrun-notice-1");
    let id = posted["notice"]["id"].as_str().unwrap().to_string();
    let brief = orbit_core::test_support::EngineHost::new(&runtime)
        .notices_for_agent_input("jrun-second", "agent_implement", &json!({"task_id": task}))
        .expect("a second run's brief carries the open notice");
    assert_eq!(brief.block["trust"], "untrusted_data");
    assert!(
        brief.notices.iter().any(|entry| entry.starts_with(&id)),
        "the brief names the agent's notice: {:?}",
        brief.notices
    );
}

/// A link must resolve on the home owner: a task id whose prefix this
/// host never issued belongs to another host and is refused, as is one
/// no workspace here holds.
fn linked_task_this_owner_does_not_hold_is_refused() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let operator = session(McpCapability::Operator);
    // Touch the local allocator so its prefix is the known one.
    add_task(&runtime, "Local fixture");

    let foreign = call(
        &runtime,
        "orbit.notice.post",
        json!({"kind": "incident", "title": "Foreign link", "linked_task": "XYZ-123"}),
        &operator,
    );
    let error = foreign.expect_err("a foreign task must not link");
    assert!(error.starts_with("notice_invalid_field"), "{error}");
    assert!(error.contains("another host"), "{error}");

    refused(
        call(
            &runtime,
            "orbit.notice.post",
            json!({"kind": "incident", "title": "Missing link", "linked_task": "ORB-999999"}),
            &operator,
        ),
        "notice_invalid_field",
    );
}

fn runtime_at_roots(global: &Path, orbit: &Path) -> Run {
    runtime_at_roots_config(global, orbit, CONFIG)
}

fn runtime_at_roots_config(global: &Path, orbit: &Path, config: &str) -> Run {
    std::fs::create_dir_all(global).unwrap();
    std::fs::create_dir_all(orbit).unwrap();
    std::fs::write(orbit.join("config.toml"), config).unwrap();
    orbit_core::composition::from_roots(global, orbit).unwrap()
}

fn attention_notice_config() -> String {
    "[workflow]\ndefault_crew = \"sol\"\n\n[crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n"
        .to_string()
}

fn attention_pages_home_notices() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let home_root = root.path().join("home-ws/.orbit");
    let other_root = root.path().join("other-ws/.orbit");
    let config = attention_notice_config();
    let home = runtime_at_roots_config(&global, &home_root, &config);
    let other = runtime_at_roots_config(&global, &other_root, &config);
    let operator = session(McpCapability::Operator);
    let home_id = home.base().workspace_id().unwrap().to_string();
    assert_ne!(home_id, other.base().workspace_id().unwrap().as_str());

    // Within the fixed open-notice limit of 20 per workspace.
    let mut home_notice_ids = Vec::new();
    for index in 0..11 {
        let posted = call(
            &home,
            "orbit.notice.post",
            json!({"kind": "info", "title": format!("Home notice {index:02}")}),
            &operator,
        )
        .unwrap();
        home_notice_ids.push(posted["notice"]["id"].as_str().unwrap().to_string());
    }

    let query =
        |runtime: &Run, input: Value| call(runtime, "orbit.attention", input, &operator).unwrap();
    let first = query(&home, json!({"kind": "notice_open", "limit": 10}));
    assert_eq!(first["counts"]["matching"], 11);
    assert_eq!(first["counts"]["returned"], 10);
    assert_eq!(first["counts"]["by_kind"]["notice_open"], 10);
    assert_eq!(first["counts"]["truncated"], true);
    assert_eq!(first["items"].as_array().map(Vec::len), Some(10));
    assert!(first["degraded"].as_array().unwrap().is_empty());
    for item in first["items"].as_array().unwrap() {
        assert_eq!(item["workspace"]["id"], home_id);
        assert!(
            home_notice_ids
                .iter()
                .any(|id| item["refs"]["notice_id"].as_str() == Some(id.as_str()))
        );
    }

    let first_cursor = first["cursor"]["next"].as_str().unwrap();
    let second = query(
        &home,
        json!({"kind": "notice_open", "limit": 10, "since": first_cursor}),
    );
    assert_eq!(second["counts"]["matching"], 1);
    assert_eq!(second["counts"]["returned"], 1);
    assert_eq!(second["counts"]["unchanged"], 10);
    assert_eq!(second["cursor"]["status"], "accepted");
    assert!(second["degraded"].as_array().unwrap().is_empty());
    let second_cursor = second["cursor"]["next"].as_str().unwrap();
    let settled = query(
        &home,
        json!({"kind": "notice_open", "limit": 10, "since": second_cursor}),
    );
    assert_eq!(settled["counts"]["matching"], 0);
    assert_eq!(settled["counts"]["returned"], 0);
    assert_eq!(settled["counts"]["unchanged"], 11);
    assert!(settled["degraded"].as_array().unwrap().is_empty());

    let filtered = query(
        &home,
        json!({"kind": "notice_open", "severity": "medium", "limit": 100}),
    );
    assert_eq!(filtered["counts"]["matching"], 0);
    assert!(filtered["items"].as_array().unwrap().is_empty());
    assert!(filtered["degraded"].as_array().unwrap().is_empty());
}

/// A notice's home is the runtime's store partition, which a registered
/// checkout can hold under an id other than its registry selector
/// (`ws_orbit` against `orbit-5c61b3`). Attention must still list the
/// workspace's own notices, and a global notice homed in another workspace
/// on the same owner, once each.
fn attention_lists_notices_under_a_registry_id_that_differs_from_the_store_id() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let bind = |name: &str, logical: &str| {
        let orbit = root.path().join(format!("{name}/.orbit"));
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&orbit).unwrap();
        std::fs::write(orbit.join("config.toml"), CONFIG).unwrap();
        orbit_core::composition::from_roots_with_binding(
            &global,
            &orbit,
            orbit_core::runtime::WorkspaceRuntimeBinding {
                logical_workspace_id: logical.into(),
                task_partition_id: format!("{}-5c61b3", logical.trim_start_matches("ws_")),
                owner_machine_id: None,
                checkout_role: None,
                repo_root: root.path().join(name),
                ship_mode: orbit_core::app::run::ShipMode::Local,
                base_branch: Some("main".into()),
            },
        )
        .unwrap()
    };
    let home = bind("home-ws", "ws_home");
    let other = bind("other-ws", "ws_other");
    let operator = session(McpCapability::Operator);
    let home_store_id = home.base().workspace_id().unwrap();
    assert_ne!(
        home_store_id, "ws_home",
        "the fixture needs a store id that differs from the registry selector"
    );

    let post = |runtime: &Run, input: Value| {
        call(runtime, "orbit.notice.post", input, &operator).unwrap()["notice"]["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let scoped = post(&home, json!({"kind": "info", "title": "Home only"}));
    let maintenance = post(
        &home,
        json!({"kind": "maintenance", "title": "Binary update", "scope": "global"}),
    );
    let closed = post(&home, json!({"kind": "info", "title": "Closed one"}));
    call(
        &home,
        "orbit.notice.close",
        json!({"id": closed, "reason": "done"}),
        &operator,
    )
    .unwrap();

    let ids_of = |runtime: &Run| -> Vec<(String, String, String)> {
        let page = call(
            runtime,
            "orbit.attention",
            json!({"kind": "notice_open", "severity": "low"}),
            &operator,
        )
        .unwrap();
        assert!(page["degraded"].as_array().unwrap().is_empty(), "{page}");
        let mut found = page["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| {
                (
                    item["refs"]["notice_id"].as_str().unwrap().to_string(),
                    item["severity"].as_str().unwrap().to_string(),
                    item["workspace"]["id"].as_str().unwrap().to_string(),
                )
            })
            .collect::<Vec<_>>();
        found.sort();
        found
    };

    // Home workspace: its own notice and the global one; severity follows
    // the kind (maintenance medium, info low); the closed notice is absent.
    let mut expected = vec![
        (scoped.clone(), "low".to_string(), "ws_home".to_string()),
        (
            maintenance.clone(),
            "medium".to_string(),
            "ws_home".to_string(),
        ),
    ];
    expected.sort();
    assert_eq!(ids_of(&home), expected);

    // A different workspace on the same owner sees the global notice, and
    // not the home workspace's scoped one.
    assert_eq!(
        ids_of(&other),
        vec![(
            maintenance.clone(),
            "medium".to_string(),
            "ws_other".to_string()
        )]
    );
}

/// A notice in one workspace may link a task in another workspace the
/// same host owns: it reads closed once that task is done, and the
/// closure tick (the scheduler sweep's writer) stores the closure and
/// frees the dedupe key.
fn cross_workspace_linked_task_closes_on_read_and_in_the_closure_tick() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let home = runtime_at_roots(&global, &root.path().join("home-ws/.orbit"));
    let other = runtime_at_roots(&global, &root.path().join("other-ws/.orbit"));
    assert_ne!(
        home.base().workspace_id().unwrap(),
        other.base().workspace_id().unwrap(),
        "the fixture needs two workspace partitions on one host"
    );
    let operator = session(McpCapability::Operator);

    // Complete the linked task in the other workspace before the notice
    // exists, so no transition writer can materialize the closure.
    let other_root = root.path().join("other-ws").to_string_lossy().into_owned();
    let update = |input: Value| {
        orbit_core::adapter::tool_execution::run_tool(&other, "orbit.task.update", input).unwrap()
    };
    let task = orbit_core::adapter::tool_execution::run_tool(
        &other,
        "orbit.task.add",
        json!({"title": "Fix in other workspace", "description": "Fixture fix.",
                   "acceptance_criteria": ["Fixed."], "complexity": "low",
                   "workspace": other_root, "type": "bug", "model": "codex"}),
    )
    .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    update(json!({"id": task, "plan": "1. Fix it.", "model": "codex"}));
    update(json!({"id": task, "status": "backlog", "model": "codex"}));
    update(json!({"id": task, "status": "in_progress", "model": "codex"}));
    update(
        json!({"id": task, "status": "review", "execution_summary": "Fixed.", "model": "codex"}),
    );
    orbit_core::test_support::EngineHost::new(&other)
        .apply_task_automation_update(
            &task,
            orbit_engine::TaskAutomationUpdate {
                status: Some(orbit_types::task::TaskStatus::Done),
                status_note: Some("completion authorized by run jrun-notice-xws".into()),
                ..Default::default()
            },
        )
        .unwrap();

    let posted = call(
        &home,
        "orbit.notice.post",
        json!({"kind": "incident", "title": "Cross-workspace fix", "linked_task": task}),
        &operator,
    )
    .expect("a same-owner cross-workspace link is accepted");
    assert_eq!(
        posted["notice"]["linked_task"]["workspace_id"],
        other.base().workspace_id().unwrap().as_str()
    );
    let id = posted["notice"]["id"].as_str().unwrap().to_string();

    // Closed on read, because the linked task is done; not yet stored, so
    // the history has no linked_task_done event.
    let shown = call(&home, "orbit.notice.show", json!({"id": id}), &operator).unwrap();
    assert_eq!(shown["notice"]["status"], "closed");
    assert_eq!(shown["notice"]["closed"]["cause"], "linked_task_done");
    assert_eq!(shown["notice"]["linked_task"]["status"], "done");
    assert!(
        shown["history"]
            .as_array()
            .unwrap()
            .iter()
            .all(|event| event["action"] != "linked_task_done"),
        "{shown}"
    );

    orbit_core::app::notice::run_notice_closure_tick(&home).unwrap();
    let shown = call(&home, "orbit.notice.show", json!({"id": id}), &operator).unwrap();
    assert_eq!(
        shown["history"].as_array().unwrap().last().unwrap()["action"],
        "linked_task_done"
    );

    // The stored closure freed the dedupe key.
    let reposted = call(
        &home,
        "orbit.notice.post",
        json!({"kind": "incident", "title": "Cross-workspace fix", "linked_task": task}),
        &operator,
    )
    .unwrap();
    assert_eq!(reposted["outcome"], "created");
}

/// The local list refuses an out-of-range `limit` with the notice
/// `invalid_field` refusal the workspace-less federated list also gives
/// (ORB-24017), and orders by kind, then newest update.
fn list_limit_and_order_follow_the_shared_rules() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let operator = session(McpCapability::Operator);
    for limit in [json!(0), json!(201), json!(500)] {
        let error = call(
            &runtime,
            "orbit.notice.list",
            json!({"limit": limit}),
            &operator,
        )
        .expect_err("an out-of-range limit is refused");
        assert_eq!(
            error,
            "notice_invalid_field: `limit` must be between 1 and 200"
        );
    }
    for (kind, title) in [
        ("info", "First info"),
        ("incident", "Older incident"),
        ("maintenance", "Planned swap"),
        ("incident", "Newer incident"),
    ] {
        call(
            &runtime,
            "orbit.notice.post",
            json!({"kind": kind, "title": title}),
            &operator,
        )
        .unwrap();
    }
    let listed = call(
        &runtime,
        "orbit.notice.list",
        json!({"limit": 3}),
        &operator,
    )
    .unwrap();
    let titles: Vec<&str> = listed["notices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|notice| notice["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["Newer incident", "Older incident", "Planned swap"]);
}

/// The local tool applies the shared default limit when the caller omits it.
fn list_uses_the_shared_default_limit() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let operator = session(McpCapability::Operator);
    for index in 0..51 {
        let posted = call(
            &runtime,
            "orbit.notice.post",
            json!({"kind": "info", "title": format!("Default limit {index}")}),
            &operator,
        )
        .unwrap();
        call(
            &runtime,
            "orbit.notice.close",
            json!({"id": posted["notice"]["id"], "reason": "default limit fixture"}),
            &operator,
        )
        .unwrap();
    }
    let listed = call(
        &runtime,
        "orbit.notice.list",
        json!({"status": "all"}),
        &operator,
    )
    .unwrap();
    assert_eq!(listed["notices"].as_array().unwrap().len(), 50);
}

/// An unreadable notice document matching all three closure-sweep passes, and
/// a row whose timestamp column does not decode, are logged and skipped so
/// readable notices in the same workspace still close. Closing the unreadable
/// document directly and listing strictly still return their errors.
fn closure_tick_skips_unreadable_notice_and_closes_readable_ones() {
    use chrono::{Duration, Utc};
    use orbit_core::app::notice::run_notice_closure_tick;
    use orbit_core::test_support::EngineHost;
    use orbit_engine::TaskAutomationUpdate;
    use orbit_store::contract::NoticeRow;
    use orbit_types::record::resident_notice_key_prefix;
    use orbit_types::task::{ExternalRef, TaskStatus};

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    std::fs::write(root.path().join("repo/fixture.txt"), "fixture").unwrap();
    let operator = session(McpCapability::Operator);
    let done_task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Delivery for PR #410".into(),
            description: "Observe closure past an unreadable notice row.".into(),
            acceptance_criteria: vec!["Closure proceeds.".into()],
            plan: "Complete the task.".into(),
            context_files: vec!["file:fixture.txt".into()],
            status: Some(TaskStatus::Review),
            external_refs: vec![
                ExternalRef::github_pr_with_url(
                    "410",
                    Some("https://github.com/example/project/pull/410"),
                )
                .unwrap(),
            ],
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();

    let pr_warning_id = call(
        &runtime,
        "orbit.notice.post",
        json!({
            "kind": "warn",
            "title": "PR warning",
            "dedupe_key": "pr-warning",
            "linked_task": done_task,
            "close_on_linked_done": false,
            "evidence": [{"type": "pull_request", "value": "#410"}],
        }),
        &operator,
    )
    .unwrap()["notice"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    EngineHost::new(&runtime)
        .apply_task_automation_update(
            &done_task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Done),
                status_note: Some("completion authorized by run jrun-notice".into()),
                ..Default::default()
            },
        )
        .unwrap();

    // Posted after the task is already done so the row stays unclosed in SQLite
    // until `run_notice_closure_tick` materializes it.
    let linked_notice_id = call(
        &runtime,
        "orbit.notice.post",
        json!({
            "kind": "info",
            "title": "Linked done notice",
            "dedupe_key": "linked-done-notice",
            "linked_task": done_task,
            "close_on_linked_done": true,
        }),
        &operator,
    )
    .unwrap()["notice"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let store = runtime.stored().sqlite_store().unwrap();
    let workspace_id = runtime.base().workspace_id().unwrap();
    let resident_notice_id = "ntc_readable_resident_fixture";
    let unreadable_id = "ntc_unreadable_fixture";
    let undecodable_id = "ntc_undecodable_fixture";
    let prefix = resident_notice_key_prefix(&done_task);
    let now = Utc::now();
    store
        .write(|tx| {
            let notices = tx.notice();
            let template = notices
                .get(&linked_notice_id)?
                .expect("posted linked notice exists");
            let mut document: Value =
                serde_json::from_str(&template.record_json).expect("valid notice json");
            let resident_key = format!("{prefix}readable");
            document["id"] = json!(resident_notice_id);
            document["kind"] = json!("warn");
            document["dedupe_key"] = json!(resident_key);
            document["author"] = json!({"class": "agent", "task_id": done_task});
            document.as_object_mut().unwrap().remove("linked_task");
            document["close_on_linked_done"] = json!(false);
            document["evidence"] = json!([{"type": "task", "value": done_task}]);
            let mut resident_row = template.clone();
            resident_row.id = resident_notice_id.into();
            resident_row.kind = "warn".into();
            resident_row.dedupe_key = resident_key;
            resident_row.author_class = "agent".into();
            resident_row.author_crew = None;
            resident_row.author_task_id = Some(done_task.clone());
            resident_row.linked_task_id = None;
            resident_row.close_on_linked_done = false;
            resident_row.expires_at = now + Duration::hours(24);
            resident_row.record_json = serde_json::to_string(&document).expect("serialize notice");
            notices.put(&resident_row)?;

            // Matches the pre-filters of all three loops and sorts first in
            // both `list` (updated_at DESC) and `list_linked` (opened_at ASC).
            notices.put(&NoticeRow {
                workspace_id: workspace_id.clone(),
                id: unreadable_id.into(),
                scope: "workspace".into(),
                kind: "warn".into(),
                dedupe_key: format!("{prefix}unreadable"),
                author_class: "agent".into(),
                author_crew: None,
                author_task_id: Some(done_task.clone()),
                linked_task_id: Some(done_task.clone()),
                close_on_linked_done: true,
                expires_at: now + Duration::hours(24),
                opened_at: now - Duration::hours(2),
                updated_at: now + Duration::hours(1),
                closed_at: None,
                revision: 1,
                record_json: "{not-json".into(),
            })?;

            // Linked to the same done task; its column is damaged below.
            let mut undecodable_row = template.clone();
            undecodable_row.id = undecodable_id.into();
            undecodable_row.dedupe_key = "undecodable".into();
            notices.put(&undecodable_row)?;
            Ok(())
        })
        .unwrap();
    // A malformed timestamp column fails SQLite row hydration, before any
    // `record_json` is parsed.
    rusqlite::Connection::open(root.path().join("home/.orbit/orbit.db"))
        .unwrap()
        .execute(
            "UPDATE notices SET opened_at = 'not-a-timestamp' WHERE id = ?1",
            [undecodable_id],
        )
        .unwrap();

    let log = root.path().join("notice-closure-warn.log");
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .with_writer(std::sync::Mutex::new(std::fs::File::create(&log).unwrap()))
        .finish();
    let _logging = tracing::subscriber::set_default(subscriber);
    run_notice_closure_tick(&runtime).unwrap();
    drop(_logging);

    let show =
        |id: &str| call(&runtime, "orbit.notice.show", json!({"id": id}), &operator).unwrap();
    for (id, cause) in [
        (&pr_warning_id, "linked_pull_request_task_finished"),
        (&linked_notice_id, "linked_task_done"),
        (&resident_notice_id.to_string(), "resident_warning_resolved"),
    ] {
        let row = store.read().unwrap().notice().get(id).unwrap().unwrap();
        assert!(row.closed_at.is_some(), "{id} should be stored closed");
        let shown = show(id);
        assert_eq!(shown["notice"]["status"], "closed", "{id}");
        assert_eq!(shown["notice"]["closed"]["cause"], cause, "{id}");
    }
    let unreadable = store
        .read()
        .unwrap()
        .notice()
        .get(unreadable_id)
        .unwrap()
        .unwrap();
    assert!(
        unreadable.closed_at.is_none(),
        "unreadable row must remain unclosed"
    );

    let logs = std::fs::read_to_string(&log).unwrap();
    assert!(logs.contains(unreadable_id), "logs missing id: {logs}");
    assert!(logs.contains("is unreadable"), "logs missing error: {logs}");
    for pass in [
        "pull request closure sweep",
        "linked-task closure sweep",
        "resident warning reconciliation",
    ] {
        assert!(logs.contains(pass), "logs missing pass '{pass}': {logs}");
    }
    // Both reads that reach the damaged row name it and the column at fault.
    for pass in ["notice closure sweep", "linked-task closure sweep"] {
        assert!(
            logs.lines().any(|line| line.contains(pass)
                && line.contains(undecodable_id)
                && line.contains("index: 11")),
            "logs missing damaged row in '{pass}': {logs}"
        );
    }
    let error = call(&runtime, "orbit.notice.list", json!({}), &operator)
        .expect_err("strict listing must still refuse a damaged row");
    assert!(
        error.contains("index: 11"),
        "unexpected strict listing error: {error}"
    );

    let error = call(
        &runtime,
        "orbit.notice.close",
        json!({"id": unreadable_id, "reason": "cleanup"}),
        &operator,
    )
    .expect_err("single-notice close must still refuse an unreadable notice");
    assert!(
        error.contains("is unreadable"),
        "unexpected single-notice close error: {error}"
    );
}

crate::scenario_table!(
    notice_authority,
    agent_posting_baseline_governs_managed_runs,
    operator_posts_updates_and_closes_any_notice,
    orchestrator_session_posts_fleet_wide_within_its_caps,
    run_bound_agent_reports_only_about_its_task,
    linked_task_done_closes_the_notice_and_frees_its_key,
    updated_task_links_control_notice_closure,
    lost_reply_retries_preserve_editor_and_corroborator_state,
    lost_reply_retries_bypass_a_reached_post_rate_only_for_the_latest_request,
    close_preserves_corroboration_committed_after_close_read,
    close_preserves_expiry_renewed_after_close_read,
    linked_close_skips_notice_whose_link_changed_after_the_read,
    linked_task_this_owner_does_not_hold_is_refused,
    post_parse_refusals_come_from_core,
    post_refuses_bad_evidence_type_long_title_and_placeholder_title,
    list_limit_and_order_follow_the_shared_rules,
    list_uses_the_shared_default_limit,
    cross_workspace_linked_task_closes_on_read_and_in_the_closure_tick,
    owner_sweep_closes_finished_pull_request_warnings,
    closure_tick_skips_unreadable_notice_and_closes_readable_ones,
    attention_pages_home_notices,
    attention_lists_notices_under_a_registry_id_that_differs_from_the_store_id,
    managed_run_notice_authority_preserves_fail_closed_rejections,
    managed_notice_mutations_follow_the_host_attested_activity,
);

// Mutates the process environment for the provider dispatch, so it runs only in
// this table's re-executed child, never in the parallel libtest parent.
#[cfg(unix)]
crate::scenario_table!(
    ambiguous_bundle_dispatch,
    ambiguous_bundle_dispatch_drops_inherited_task_identity,
);

// Serves a real broker socket, so it runs in this table's re-executed child too.
#[cfg(unix)]
crate::scenario_table!(
    broker_activity_writes,
    managed_notice_writes_use_the_brokers_activity_task,
    resident_cycle_closes_its_mandates_notices_only,
);
