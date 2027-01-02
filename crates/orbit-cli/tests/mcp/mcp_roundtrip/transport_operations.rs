//! Positive production-stdio proofs with disposable records and deterministic jobs.

use super::*;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::workflow_gate::WorkflowGate;

// Keep every process-sensitive scenario in the same isolated child harness.
macro_rules! isolated_scenario {
    ($name:ident) => {
        if crate::isolated_test::run_in_child(concat!(
            "mcp_roundtrip::transport_operations::",
            stringify!($name)
        )) {
            return;
        }
    };
}

/// Cancel a fixture pipeline run on drop, including when an assertion unwinds.
/// Dropping the MCP server does not reach the detached worker.
struct DrainCleanup<'a> {
    workspace: &'a McpWorkspace,
    run_id: String,
    armed: bool,
}

impl Drop for DrainCleanup<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut command = McpWorkspace::orbit_command(&self.workspace.work, &self.workspace.home);
        command.args(["run", "cancel", self.run_id.as_str(), "--confirm"]);
        // Production cancellation waits for the verified owner to exit. Keep
        // cleanup bounded without a second panic during assertion unwinding.
        let output = orbit_common::process::run_bounded_capped(
            &mut command,
            test_env::FIXTURE_STEP_DEADLINE,
            64 * 1024,
        );
        if !matches!(&output, Ok(output) if output.status.success()) {
            tracing::warn!(?output, "drain fixture cleanup failed");
        }
    }
}

/// Retain a bound identity before deleting the registry so even the failing
/// pre-fix regression cannot leak a worker or signal a reused PID.
#[cfg(any(target_os = "linux", target_os = "macos"))]
struct DeletedCwdWorkerCleanup(orbit_common::process::signal::BoundProcess);

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Drop for DeletedCwdWorkerCleanup {
    fn drop(&mut self) {
        let _ = self.0.signal(libc::SIGTERM);
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.0.is_alive().unwrap_or(false) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.0.signal(libc::SIGKILL);
    }
}

fn stdio_artifact_put_reopens_intact_bytes_and_refuses_workspace_escape() {
    let workspace = McpWorkspace::init();
    let selector = workspace.work.to_str().unwrap();
    let mut client = workspace.serve();
    let task = client.call_tool_ok("orbit_task_add", json!({"title":"Artifact wire proof","description":"Disposable evidence","complexity":"low","model":"codex"}));
    let id = task["id"].as_str().unwrap();
    let source = workspace.work.join(".orbit/tmp/source.txt");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, "Exact evidence\nπ\n").unwrap();
    // MCP keeps its shipped source-string trimming while the local CLI
    // preserves exact filesystem names.
    for sibling in [false, true] {
        if sibling {
            std::fs::write(
                source.with_file_name("source.txt "),
                "wrong sibling bytes\n",
            )
            .unwrap();
        }
        client.call_tool_ok("orbit_task_artifact",json!({"action": "put", "workspace":selector,"id":id,"source_path":format!(" {} ", source.display()),"path":" evidence/report.txt ","model":"codex"}));
        let read = client.call_tool_ok(
            "orbit_task_artifact",
            json!({"action": "get", "workspace":selector,"id":id,"path":"evidence/report.txt"}),
        );
        assert_eq!(read["content"], "Exact evidence\nπ\n");
    }
    drop(client);
    let mut client = workspace.serve();
    let read = client.call_tool_ok(
        "orbit_task_artifact",
        json!({"action": "get", "workspace":selector,"id":id,"path":"evidence/report.txt"}),
    );
    assert_eq!(read["content"], "Exact evidence\nπ\n");
    assert_eq!(read["encoding"], "utf8");
    let before = client.call_tool_ok("orbit_task_show", json!({"id":id,"fields":["artifacts"]}));
    let outside = workspace.home.join("outside.txt");
    std::fs::write(&outside, "must not be attached").unwrap();
    client.call_tool_err("orbit_task_artifact",json!({"action": "put", "workspace":selector,"id":id,"source_path":outside,"path":"escape.txt","model":"codex"}));
    client.call_tool_err("orbit_task_artifact",json!({"action": "put", "workspace":selector,"id":id,"source_path":source,"path":"../escape.txt","model":"codex"}));
    client.call_tool_err("orbit_task_artifact",json!({"action": "put", "workspace":"ws_missing","id":id,"source_path":source,"path":"wrong-workspace.txt","model":"codex"}));
    assert_eq!(
        client.call_tool_ok("orbit_task_show", json!({"id":id,"fields":["artifacts"]})),
        before
    );
    assert_eq!(
        std::fs::read_to_string(&outside).unwrap(),
        "must not be attached"
    );
}

// Auto-task public contract runs as the
// `stdio_auto_task_crud_mints_without_dispatch_and_reopens_definition_state` row of
// `artifact_and_auto_task_stdio_contracts`, which also runs the drain/ship notice
// row; there is no separate `#[test]` registration.
fn stdio_auto_task_crud_mints_without_dispatch_and_reopens_definition_state() {
    let workspace = McpWorkspace::init();
    let selector = workspace.work.to_str().unwrap();
    let mut client = workspace.serve_with_args(&["--operator", "--toolset", "automation"]);
    let added=client.call_tool_ok("orbit_auto_task",json!({"action": "add", "workspace":selector,"name":"stdio-chore","description":"Initial","schedule":{"every_minutes":60},"template":{"title":"Wire chore","description":"No provider dispatch","acceptance_criteria":["Persisted"],"complexity":"low","status":"proposed"}}));
    assert_eq!(added["name"], "stdio-chore");
    let definition = workspace.work.join(".orbit/auto_tasks/stdio-chore.yaml");
    client.call_tool_ok(
        "orbit_auto_task",
        json!({"action": "update", "workspace":selector,"name":"stdio-chore","description":"Updated over stdio"}),
    );
    client.call_tool_ok(
        "orbit_auto_task",
        json!({"action": "update", "workspace":selector,"name":"stdio-chore","enabled":false,"expected_enabled":true}),
    );
    // The compare is atomic: a stale expectation changes nothing.
    client.call_tool_err(
        "orbit_auto_task",
        json!({"action": "update", "workspace":selector,"name":"stdio-chore","enabled":true,"expected_enabled":true}),
    );
    let bytes = std::fs::read(&definition).unwrap();
    drop(client);
    let mut client = workspace.serve_with_args(&["--operator", "--toolset", "automation"]);
    let definitions = client.call_tool_ok(
        "orbit_auto_task",
        json!({"action": "list", "workspace":selector}),
    );
    let chore = definitions["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == "stdio-chore")
        .unwrap();
    assert_eq!(chore["title"], "Wire chore");
    assert_eq!(chore["enabled"], false);
    assert!(chore.get("template").is_none(), "{chore}");
    assert!(chore.get("schemaVersion").is_none(), "{chore}");
    assert!(chore.get("plugin_inactive").is_none());
    assert!(chore.get("condition").is_none());
    assert!(chore["last_fire"].is_null());
    let full_chore = client.call_tool_ok(
        "orbit_auto_task",
        json!({"action": "list", "workspace":selector,"name":"stdio-chore"}),
    );
    assert_eq!(full_chore["description"], "Updated over stdio");
    assert_eq!(full_chore["enabled"], false);
    assert!(full_chore.get("schemaVersion").is_some(), "{full_chore}");
    assert_eq!(
        full_chore["template"]["acceptance_criteria"],
        json!(["Persisted"])
    );
    assert!(full_chore.get("plugin_inactive").is_none());
    assert!(full_chore.get("condition").is_none());
    assert!(full_chore["last_fire"].is_null());
    let bounded = client.call_tool_ok(
        "orbit_auto_task",
        json!({"action": "list", "workspace":selector,"view":"bounded","limit":50}),
    );
    let bounded_chore = bounded["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "stdio-chore")
        .unwrap();
    assert_eq!(bounded_chore["description"], "Updated over stdio");
    assert_eq!(bounded_chore["target"], "Wire chore");
    assert_eq!(bounded_chore["state"], "disabled");
    for field in [
        "template",
        "schemaVersion",
        "condition",
        "last_fire",
        "plugin_inactive",
        "inactive_plugin",
        "skipped_reason",
    ] {
        assert!(bounded_chore.get(field).is_none(), "{bounded_chore}");
    }
    let secret = format!("ghp_{}", "a".repeat(36));
    let raw = format!("  {secret} {}", "π".repeat(2200));
    client.call_tool_ok("orbit_auto_task", json!({"action": "add", "workspace":selector,"name":"stdio-profile","description":raw,"schedule":{"every_minutes":60},"template":{"title":raw,"description":"Retained ordinary body"},"dedupe":"always"}));
    client.call_tool_ok("orbit_auto_task", json!({"action": "add", "workspace":selector,"name":"stdio-condition","schedule":{"condition":{"scope":"task","when":"'wire-profile' in task.tags"}},"template":{"title":"Wire condition"}}));
    let ordinary = client.call_tool_ok(
        "orbit_auto_task",
        json!({"action": "list", "workspace":selector}),
    );
    let bounded = client.call_tool_ok(
        "orbit_auto_task",
        json!({"action": "list", "workspace":selector,"view":"bounded","limit":50}),
    );
    for name in ["stdio-profile", "stdio-condition"] {
        let ordinary_row = ordinary["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == name)
            .unwrap();
        let bounded_row = bounded["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == name)
            .unwrap();
        let single = client.call_tool_ok(
            "orbit_auto_task",
            json!({"action": "list", "workspace":selector,"name":name}),
        );
        if name == "stdio-profile" {
            // Tool mutation redacts before persistence. Compact list keeps the
            // full title; single-definition read keeps the full description and
            // template; only the bounded row applies a byte cap.
            let stored = format!("  [REDACTED_SECRET] {}", "π".repeat(2200));
            assert_eq!(ordinary_row["title"], stored);
            assert_eq!(single["description"], stored);
            assert_eq!(single["template"]["title"], stored);
            for field in ["description", "target"] {
                let text = bounded_row[field].as_str().unwrap();
                assert!(text.starts_with("  [REDACTED_SECRET] "));
                assert!(!text.contains(&secret));
                let prefix = text.strip_suffix(" [display truncated]").unwrap();
                assert!((4095..=4096).contains(&prefix.len()));
                assert!(prefix.ends_with('π'));
            }
        } else {
            assert!(ordinary_row["condition"].is_object(), "{ordinary_row}");
        }
        assert!(ordinary_row.get("dedupe").is_none(), "{ordinary_row}");
        assert!(bounded_row.get("condition").is_none());
        assert!(bounded_row.get("template").is_none());
        assert_eq!(bounded_row["schedule"], ordinary_row["schedule"]);
        assert_eq!(bounded_row["dedupe"], single["dedupe"]);
    }
    client.call_tool_err(
        "orbit_auto_task",
        json!({"action": "update", "workspace":"ws_missing","name":"stdio-chore","description":"Wrong workspace"}),
    );
    assert_eq!(std::fs::read(&definition).unwrap(), bytes);
    let minted = client.call_tool_ok(
        "orbit_auto_task",
        json!({"action": "mint", "workspace":selector,"name":"stdio-chore"}),
    );
    assert_eq!(minted["status"], "proposed");
    let task_id = minted["id"].as_str().unwrap().to_owned();
    // Deletion is a CLI-only operation: MCP does not offer it.
    client.call_tool_err(
        "orbit_auto_task_delete",
        json!({"workspace":selector,"name":"stdio-chore","force":true}),
    );
    drop(client);
    // The CLI delete is governed `operator`, so the refusal below is the
    // open-mint one rather than a capability denial.
    let refused = McpWorkspace::orbit_command(&workspace.work, &workspace.home)
        .env("ORBIT_OPERATOR", "1")
        .args(["auto-task", "remove", "stdio-chore"])
        .output()
        .unwrap();
    assert!(!refused.status.success(), "{refused:?}");
    assert_eq!(
        std::fs::read(&definition).unwrap(),
        bytes,
        "open-mint deletion refusal preserves definition"
    );
    orbit_ok(
        McpWorkspace::orbit_command(&workspace.work, &workspace.home)
            .env("ORBIT_OPERATOR", "1")
            .args(["auto-task", "remove", "stdio-chore", "--force"]),
    );
    assert!(!definition.exists());
    let mut client = workspace.serve_with_args(&["--operator", "--toolset", "automation"]);
    let definitions = client.call_tool_ok(
        "orbit_auto_task",
        json!({"action": "list", "workspace":selector}),
    );
    assert!(
        !definitions["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == "stdio-chore")
    );
    let task = client.call_tool_ok(
        "orbit_task_show",
        json!({"workspace":selector,"id":task_id}),
    );
    assert_eq!(
        task["status"], "proposed",
        "forced definition deletion keeps the minted task"
    );
    let runs = client.call_tool_ok("orbit_run", json!({"action": "list", "workspace":selector}));
    assert!(
        runs["items"].as_array().unwrap().is_empty(),
        "CRUD and mint dispatch no jobs"
    );
}

fn seeded_run(
    workspace: &McpWorkspace,
    id: &str,
    job: &str,
    state: &str,
    input: Value,
) -> orbit_core::runtime::Run {
    let runtime = orbit_core::composition::from_roots(
        &workspace.home.join(".orbit"),
        &workspace.work.join(".orbit"),
    )
    .unwrap();
    Connection::open(workspace.home.join(".orbit/orbit.db")).unwrap().execute(
        "INSERT INTO job_runs (run_id,workspace_id,job_id,attempt,state,input_json,scheduled_at,started_at,finished_at,created_at,pid) VALUES (?1,?2,?3,1,?4,?5,?6,?6,?7,?6,?8)",
        rusqlite::params![
            id,
            runtime.base().workspace_id().unwrap(),
            job,
            state,
            input.to_string(),
            chrono::Utc::now().to_rfc3339(),
            if state=="running"{None}else{Some(chrono::Utc::now().to_rfc3339())},
            if state=="running"{Some(std::process::id())}else{None}
        ],
    ).unwrap();
    orbit_core::app::run::write_run_state(
        runtime.stored(),
        id,
        &orbit_types::workflow::PipelineState::new(id.into(), job.into(), input),
    )
    .unwrap();
    runtime
}

#[test]
fn stdio_run_list_since_accepts_shared_windows_and_refuses_invalid_filters() {
    let workspace = McpWorkspace::init();
    let selector = workspace.work.to_str().unwrap();
    seeded_run(
        &workspace,
        "jrun-since",
        "task_pr_pipeline",
        "success",
        json!({}),
    );
    let mut client = workspace.serve_with_args(&["--operator"]);
    for since in ["24h", "7d", "2000-01-01T00:00:00", "2000-01-01T00:00:00Z"] {
        let result = client.call_tool_ok(
            "orbit_run",
            json!({"action":"list", "workspace":selector, "since":since}),
        );
        assert!(
            result["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["run_id"] == "jrun-since"),
            "{since}: {result}"
        );
    }
    for since in ["2999-01-01T00:00:00", "2999-01-01T00:00:00Z"] {
        let result = client.call_tool_ok(
            "orbit_run",
            json!({"action":"list", "workspace":selector, "since":since}),
        );
        assert!(
            result["items"].as_array().unwrap().is_empty(),
            "{since}: {result}"
        );
    }
    for since in ["bogus", "3600", "", "all"] {
        let error = client.call_tool_err(
            "orbit_run",
            json!({"action":"list", "workspace":selector, "since":since}),
        );
        assert_eq!(error["code"], "invalid_input", "{since}: {error}");
    }
    let error = client.call_tool_err(
        "orbit_run",
        json!({"action":"list", "workspace":selector, "view":"bounded", "since":"24h"}),
    );
    assert_eq!(error["code"], "invalid_input", "{error}");
}

/// Both run-list views share one state vocabulary: every concrete state plus
/// `terminal`, with `failed` the concrete state and the dashboard-only groups
/// refused with the same message.
#[test]
fn stdio_run_list_views_share_one_state_vocabulary() {
    let workspace = McpWorkspace::init();
    let selector = workspace.work.to_str().unwrap();
    for (id, state) in [
        ("jrun-vocab-success", "success"),
        ("jrun-vocab-timeout", "timeout"),
    ] {
        seeded_run(&workspace, id, "task_pr_pipeline", state, json!({}));
    }
    let mut client = workspace.serve_with_args(&["--operator"]);
    let ids = |rows: &Value| {
        let mut ids = rows
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["run_id"].as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        ids.sort();
        ids
    };
    for (token, expected) in [
        ("terminal", vec!["jrun-vocab-success", "jrun-vocab-timeout"]),
        ("timeout", vec!["jrun-vocab-timeout"]),
        ("failed", vec![]),
    ] {
        let default = client.call_tool_ok(
            "orbit_run",
            json!({"action":"list", "workspace":selector, "state":token}),
        );
        assert_eq!(
            ids(&default["items"]),
            expected,
            "default {token}: {default}"
        );
        let bounded = client.call_tool_ok(
            "orbit_run",
            json!({"action":"list", "workspace":selector, "view":"bounded", "status":token}),
        );
        assert_eq!(
            ids(&bounded["items"]),
            expected,
            "bounded {token}: {bounded}"
        );
        assert_eq!(
            bounded["total"],
            expected.len(),
            "bounded {token}: {bounded}"
        );
    }
    let expected = "invalid state; expected one of: terminal, pending, running, success, \
        failed, timeout, skipped, retrying, cancelled, interrupted, held";
    for token in ["active", "all", "bogus"] {
        for input in [
            json!({"action":"list", "workspace":selector, "state":token}),
            json!({"action":"list", "workspace":selector, "view":"bounded", "status":token}),
        ] {
            let error = client.call_tool_err("orbit_run", input.clone());
            assert_eq!(error["code"], "invalid_input", "{input}: {error}");
            assert!(
                error["message"].as_str().unwrap().contains(expected),
                "{input}: {error}"
            );
        }
    }
}

#[test]
fn stdio_run_list_task_filter_matches_both_views_and_bounds_total() {
    let workspace = McpWorkspace::init();
    let selector = workspace.work.to_str().unwrap();
    for (id, input) in [
        ("jrun-task-filter-array", json!({"task_ids": ["TST-31425"]})),
        (
            "jrun-task-filter-top-level",
            json!({"task_id": "TST-31425"}),
        ),
        (
            "jrun-task-filter-other",
            json!({"task_ids": ["TST-elsewhere"]}),
        ),
        (
            "jrun-task-filter-nested",
            json!({"metadata": {"task_id": "TST-31425"}}),
        ),
    ] {
        seeded_run(&workspace, id, "task_pr_pipeline", "success", input);
    }
    let mut client = workspace.serve_with_args(&["--operator"]);
    let default = client.call_tool_ok(
        "orbit_run",
        json!({"action":"list", "workspace":selector, "task_id":"TST-31425"}),
    );
    let mut default_ids = default["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["run_id"].as_str().unwrap())
        .collect::<Vec<_>>();
    default_ids.sort_unstable();
    assert_eq!(
        default_ids,
        ["jrun-task-filter-array", "jrun-task-filter-top-level"]
    );

    let bounded = client.call_tool_ok(
        "orbit_run",
        json!({
            "action": "list",
            "workspace": selector,
            "view": "bounded",
            "task_id": "TST-31425",
            "limit": 1,
            "include_catalog": true,
        }),
    );
    assert_eq!(bounded["runs"]["total"], 2, "{bounded}");
    assert_eq!(bounded["runs"]["items"].as_array().unwrap().len(), 1);
    let next_page = client.call_tool_ok(
        "orbit_run",
        json!({
            "action": "list",
            "workspace": selector,
            "view": "bounded",
            "task_id": "TST-31425",
            "limit": 1,
            "offset": 1,
        }),
    );
    assert_eq!(next_page["total"], 2, "{next_page}");
    assert_eq!(next_page["items"].as_array().unwrap().len(), 1);
}

#[test]
fn stdio_workers_changes_one_running_record_and_preserves_it_on_stale_or_unauthorized_calls() {
    isolated_scenario!(
        stdio_workers_changes_one_running_record_and_preserves_it_on_stale_or_unauthorized_calls
    );
    let workspace = McpWorkspace::init();
    let selector = workspace.work.to_str().unwrap();
    let id = "jrun-stdio-workers";
    let runtime = seeded_run(
        &workspace,
        id,
        "workspace_auto_pipeline",
        "running",
        json!({"max_active_leaf_runs":2}),
    );
    let original = orbit_core::app::run::show_job_run(&runtime, id).unwrap();
    let mut client = workspace.serve_with_args(&["--operator"]);
    let changed=client.call_tool_ok("orbit_workflow",json!({"action": "auto", "workspace":selector,"mode":"resize","id":id,"concurrency":3,"if_revision":0,"reason":"Wire fixture"}));
    assert_eq!(changed["outcome"], "updated");
    assert_eq!(changed["revision"], 1);
    drop(client);
    let mut client = workspace.serve_with_args(&["--operator"]);
    let unchanged = client.call_tool_ok(
        "orbit_workflow",
        json!({"action": "auto", "workspace":selector,"mode":"resize","concurrency":3,"if_revision":1}),
    );
    assert_eq!(unchanged["outcome"], "unchanged");
    assert_eq!(unchanged["revision"], 1);
    let before = orbit_core::app::run::read_run_state(runtime.stored(), id)
        .unwrap()
        .unwrap();
    client.call_tool_err(
        "orbit_workflow",
        json!({"action": "auto", "workspace":selector,"mode":"resize","id":id,"concurrency":4,"if_revision":0}),
    );
    client.call_tool_err(
        "orbit_workflow",
        json!({"action": "auto", "workspace":"ws_missing","mode":"resize","id":id,"concurrency":4}),
    );
    assert_eq!(
        orbit_core::app::run::read_run_state(runtime.stored(), id)
            .unwrap()
            .unwrap(),
        before
    );
    let current = orbit_core::app::run::show_job_run(&runtime, id).unwrap();
    assert_eq!(current.run_id, original.run_id);
    assert_eq!(current.state, original.state);
    assert_eq!(current.input, original.input);
    drop(client);
    let mut client = workspace.serve_with_args(&["--toolset", "dispatch"]);
    assert_eq!(
        client.call_tool_err(
            "orbit_workflow",
            json!({"action": "auto", "workspace":selector,"mode":"resize","id":id,"concurrency":4})
        )["code"],
        "capability_denied"
    );
    assert_eq!(
        orbit_core::app::run::read_run_state(runtime.stored(), id)
            .unwrap()
            .unwrap(),
        before
    );
    // The run list projects each row with its pipeline state, and still lists
    // the run, without that state, when the states cannot be read.
    drop(client);
    let mut client = workspace.serve_with_args(&["--operator"]);
    let listed = client.call_tool_ok("orbit_run", json!({"action": "list", "workspace":selector}));
    assert_eq!(listed["items"][0]["run_id"], id);
    assert_eq!(listed["items"][0]["drain_worker_limit"]["revision"], 1);
    Connection::open(workspace.home.join(".orbit/orbit.db"))
        .unwrap()
        .execute_batch("DROP TABLE job_run_states")
        .unwrap();
    let listed = client.call_tool_ok("orbit_run", json!({"action": "list", "workspace":selector}));
    assert_eq!(listed["items"][0]["run_id"], id);
    assert_eq!(listed["items"][0]["drain_worker_limit"], Value::Null);
}

/// A start window longer than the drain itself accepts is refused before any
/// run exists, and resize retunes a replica's pull drain — the workspace's one
/// live drain when no `id` is given — past the former leaf ceiling of ten.
#[test]
fn stdio_drain_window_matches_the_drain_and_resize_reaches_a_pull_drain() {
    isolated_scenario!(stdio_drain_window_matches_the_drain_and_resize_reaches_a_pull_drain);
    let workspace = McpWorkspace::init();
    // The unset-mode draw below reads the configured mode; pin it so the
    // check does not depend on what `orbit init` seeds.
    workspace.run_ok(&[
        "config",
        "set",
        "machine.auto_concurrency.mode",
        "off",
        "--global",
    ]);
    let selector = workspace.work.to_str().unwrap();
    let id = "jrun-stdio-pull-workers";
    let runtime = seeded_run(
        &workspace,
        id,
        "workspace_pull_pipeline",
        "running",
        json!({"max_active_leaf_runs":5}),
    );
    let mut client = workspace.serve_with_args(&["--operator"]);
    for seconds in [json!(86_401), json!(172_800), json!(u64::MAX), json!(0)] {
        let refused = client.call_tool_err(
            "orbit_workflow",
            json!({"action": "auto", "workspace":selector,"mode":"start","for_seconds":seconds}),
        );
        assert_eq!(refused["code"], "invalid_input", "{refused}");
        assert_eq!(
            refused["message"],
            "invalid input: for_seconds must be a whole number from 1 to 86400 (24 hours)"
        );
    }
    for seconds in [json!(1.5), json!("60"), json!(null)] {
        let refused = client.call_tool_err(
            "orbit_workflow",
            json!({"action": "auto", "workspace":selector,"mode":"start","for_seconds":seconds}),
        );
        assert_eq!(refused["code"], "invalid_input", "{refused}");
    }
    assert_eq!(
        client.call_tool_err(
            "orbit_workflow",
            json!({"action": "auto", "workspace":selector,"mode":"start"})
        )["code"],
        "invalid_input"
    );
    for (action, modes, expected_message) in [
        (
            "start",
            vec![json!(false), json!(null), json!("invalid")],
            "invalid input: auto_concurrency must be off, shadow or enforce",
        ),
        (
            "stop",
            vec![json!("off")],
            "invalid input: auto_concurrency is a start setting",
        ),
        (
            "resize",
            vec![json!("enforce")],
            "invalid input: auto_concurrency is a start setting",
        ),
        (
            "status",
            vec![json!("shadow")],
            "invalid input: auto_concurrency is a start setting",
        ),
    ] {
        for mode in modes {
            let mut input = json!({
                "action": "auto", "workspace": selector,
                "mode": action, "auto_concurrency": mode,
            });
            if action == "start" {
                input["for_seconds"] = json!(60);
            }
            if action == "resize" {
                input["concurrency"] = json!(24);
            }
            let refused = client.call_tool_err("orbit_workflow", input);
            assert_eq!(
                refused["code"], "invalid_input",
                "{action} {mode}: {refused}"
            );
            assert_eq!(
                refused["message"], expected_message,
                "{action} {mode}: {refused}"
            );
        }
    }
    let runs = client.call_tool_ok("orbit_run", json!({"action": "list", "workspace":selector}));
    assert_eq!(
        runs["items"].as_array().unwrap().len(),
        1,
        "only the seeded pull drain exists: {runs}"
    );

    let changed = client.call_tool_ok(
        "orbit_workflow",
        json!({"action": "auto", "workspace":selector,"mode":"resize","concurrency":24}),
    );

    assert_eq!(changed["run_id"], id);
    assert_eq!(changed["previous_concurrency"], 5);
    assert_eq!(changed["concurrency"], 24);
    let state = orbit_core::app::run::read_run_state(runtime.stored(), id)
        .unwrap()
        .unwrap();
    assert_eq!(state.effective_max_active_leaf_runs(5), 24);
    let root = workspace.home.join(".orbit");
    let jobs = root.join("resources/jobs");
    std::fs::write(jobs.join("workspace_auto_pipeline.yaml"),
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: workspace_auto_pipeline\nspec:\n  state: enabled\n  kind: workflow\n  steps:\n    - id: done\n      spec:\n        type: deterministic\n        action: sleep\n        config: {}\n      default_input:\n        seconds: 0\n").unwrap();
    let config = std::fs::read(root.join("config.toml")).unwrap();
    for mode in [None, Some("off"), Some("shadow"), Some("enforce")] {
        let seconds = if mode.is_none() { 86_400 } else { 1 };
        let mut input =
            json!({"action": "auto", "workspace":selector,"mode":"start","for_seconds":seconds});
        if let Some(mode) = mode {
            input["auto_concurrency"] = json!(mode);
        }
        let receipt = client.call_tool_ok("orbit_workflow", input);
        let id = receipt["run_id"].as_str().unwrap().to_owned();
        // The worker is detached from the MCP server. A 24h window does not
        // stop it, so cancel on unwind unless this run has already finished.
        let mut cleanup = DrainCleanup {
            workspace: &workspace,
            run_id: id.clone(),
            armed: true,
        };
        assert!(receipt["submitted_at"].is_string(), "{receipt}");
        assert!(receipt.get("review").is_some());
        assert!(receipt.get("job_id").is_none());
        assert!(receipt.get("auto_fix").is_none());
        assert_eq!(receipt["auto_concurrency"]["mode"], mode.unwrap_or("off"));
        assert_eq!(
            receipt["auto_concurrency"]["source"],
            if mode.is_some() {
                "explicit"
            } else {
                "configured"
            }
        );
        let shown = client.call_tool_ok(
            "orbit_run",
            json!({"action": "show", "workspace":selector,"id":&id}),
        );
        assert_eq!(shown["auto_concurrency"]["mode"], mode.unwrap_or("off"));
        let recorded = orbit_core::app::run::show_job_run(&runtime, &id).unwrap();
        assert_eq!(recorded.input.as_ref().unwrap()["for_seconds"], seconds);
        assert_eq!(
            recorded.input.as_ref().unwrap()["auto_concurrency"],
            mode.unwrap_or("off")
        );
        let waited =
            orbit_core::app::run::wait_pipeline_runs(&runtime, &[id], 10, 1, None).unwrap();
        assert!(
            waited.results[0].status == orbit_core::app::run::PipelineWaitStatus::Success,
            "fixture worker must finish before handoff"
        );
        cleanup.armed = false;
    }
    assert_eq!(std::fs::read(root.join("config.toml")).unwrap(), config);
    let before = orbit_core::app::run::list_job_runs(&runtime, Default::default()).unwrap();
    drop(client);
    let mut unprivileged = workspace.serve_with_args(&["--toolset", "dispatch"]);
    assert_eq!(unprivileged.call_tool_err("orbit_workflow",
        json!({"action": "auto", "workspace":selector,"mode":"start","for_seconds":60,"auto_concurrency":"enforce"}))["code"], "capability_denied");
    assert_eq!(
        orbit_core::app::run::list_job_runs(&runtime, Default::default()).unwrap(),
        before
    );
}

#[test]
fn stdio_resume_runs_only_deterministic_remaining_steps_and_reopens_checkpoint_lineage() {
    isolated_scenario!(
        stdio_resume_runs_only_deterministic_remaining_steps_and_reopens_checkpoint_lineage
    );
    let workspace = McpWorkspace::init();
    let selector = workspace.work.to_str().unwrap();
    let jobs = workspace.home.join(".orbit/resources/jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    std::fs::write(jobs.join("stdio-resume.yaml"),"schemaVersion: 2\nkind: Job\nmetadata:\n  name: stdio-resume\nspec:\n  state: enabled\n  kind: workflow\n  steps:\n    - id: first\n      spec:\n        type: deterministic\n        action: sleep\n        config: {}\n    - id: second\n      spec:\n        type: deterministic\n        action: sleep\n        config: {}\n").unwrap();
    let source = "jrun-stdio-resume-source";
    let runtime = seeded_run(
        &workspace,
        source,
        "stdio-resume",
        "failed",
        json!({"seconds":0}),
    );
    let mut checkpoint = orbit_core::app::run::read_run_state(runtime.stored(), source)
        .unwrap()
        .unwrap();
    checkpoint.record_step(
        0,
        orbit_types::workflow::JobRunState::Success,
        Some(json!({"sentinel":"preserve successful checkpoint"})),
        None,
    );
    checkpoint.record_pipeline_output(
        "first",
        json!({"sentinel":"preserve successful checkpoint"}),
    );
    orbit_core::app::run::write_run_state(runtime.stored(), source, &checkpoint).unwrap();
    let mut client = workspace.serve_with_args(&["--operator"]);
    let submitted = client.call_tool_ok(
        "orbit_run",
        json!({"action": "resume", "workspace":selector,"id":source,"model":"codex"}),
    );
    let resumed = submitted["run_id"].as_str().unwrap().to_owned();
    assert_ne!(resumed, source);
    assert_eq!(submitted["retry_source_run_id"], source);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let run = client.call_tool_ok(
            "orbit_run",
            json!({"action": "show", "workspace":selector,"id":resumed}),
        );
        if run["state"] == "success" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "deterministic resumed worker did not settle: {run}"
        );
        assert!(
            run["state"] != "failed",
            "deterministic resumed worker failed: {run}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(client);
    let mut client = workspace.serve_with_args(&["--operator"]);
    let reopened = client.call_tool_ok(
        "orbit_run",
        json!({"action": "show", "workspace":selector,"id":resumed}),
    );
    assert_eq!(reopened["state"], "success");
    assert_eq!(reopened["retry_source_run_id"], source);
    let state = orbit_core::app::run::read_run_state(runtime.stored(), &resumed)
        .unwrap()
        .unwrap();
    assert_eq!(
        state.pipeline["first"]["sentinel"],
        "preserve successful checkpoint"
    );
    assert_eq!(
        orbit_core::app::run::show_job_run(&runtime, source)
            .unwrap()
            .state,
        orbit_types::workflow::JobRunState::Failed
    );
    assert_eq!(
        orbit_core::app::run::read_run_state(runtime.stored(), source)
            .unwrap()
            .unwrap(),
        checkpoint,
        "resume preserves its source checkpoints"
    );
    client.call_tool_err(
        "orbit_run",
        json!({"action": "resume", "workspace":selector,"id":resumed,"model":"codex"}),
    );
    drop(client);
    let mut client = workspace.serve_with_args(&["--toolset", "dispatch"]);
    assert_eq!(
        client.call_tool_err(
            "orbit_run",
            json!({"action": "resume", "workspace":selector,"id":source})
        )["code"],
        "capability_denied"
    );
}

#[test]
fn review_reset_requires_an_operator_and_audits_cli_and_mcp_decisions() {
    isolated_scenario!(review_reset_requires_an_operator_and_audits_cli_and_mcp_decisions);
    let workspace = McpWorkspace::init();
    let selector = workspace.work.to_str().unwrap();
    let mut client = workspace.serve();
    let task = client.call_tool_ok("orbit_task_add", json!({"title":"Review reset proof","description":"Disposable review lineage","complexity":"low","model":"codex"}));
    let id = task["id"].as_str().unwrap();
    drop(client);
    let runtime = orbit_core::composition::from_roots(
        &workspace.home.join(".orbit"),
        &workspace.work.join(".orbit"),
    )
    .unwrap();
    let ws = runtime.base().workspace_id().unwrap();
    // Seed the persisted shape produced before timeout accounting was fixed,
    // deliberately omitting `decisions` and carrying the retired start and
    // repair-cycle limits to exercise compatibility.
    let lineage = format!("{ws}/{id}/main");
    let now = chrono::Utc::now();
    let ledger = json!({
        "lineage_key": lineage, "task_ids": [id], "budget": {"reviewer_starts": 1, "repair_cycles": 2, "minutes": 120},
        "attempts": [{"attempt_id": "rvw-fixture-1", "index": 1, "run_id": "old-run", "task_meaning_digest": "old", "candidate": {"commit": "candidate", "tree": "tree"}, "started_at": now,
        "state": {"state": "settled", "verdict": "incomplete"}, "repair_cycles": 0, "elapsed_seconds": 19385}],
        "consumed_seconds": 19385, "revision": 1, "updated_at": now,
    });
    // How that ledger reads today: the retired limits drop out.
    let mut current = ledger.clone();
    for retired in ["reviewer_starts", "repair_cycles"] {
        current["budget"].as_object_mut().unwrap().remove(retired);
    }
    current["attempts"][0]
        .as_object_mut()
        .unwrap()
        .remove("repair_cycles");
    let conn = Connection::open(workspace.home.join(".orbit/orbit.db")).unwrap();
    conn.execute("INSERT INTO review_lineages(workspace_id,lineage_key,revision,ledger_json) VALUES(?1,?2,1,?3)", rusqlite::params![ws,lineage,ledger.to_string()]).unwrap();
    let persisted = || {
        conn.query_row(
            "SELECT ledger_json FROM review_lineages WHERE lineage_key=?1",
            [&lineage],
            |row| row.get::<_, String>(0),
        )
        .unwrap()
    };
    let original = persisted();
    let args = json!({"action": "review_reset", "workspace":selector,"id":id,"lineage_key":lineage,"reason":"Repair old timeout charges"});
    let mut client = workspace.serve();
    client.call_tool_err("orbit_task_recover", args.clone());
    assert_eq!(
        persisted(),
        original,
        "ordinary MCP authority cannot reset an exhausted ledger"
    );
    drop(client);
    let denied = McpWorkspace::orbit_command(&workspace.work, &workspace.home)
        .args([
            "task",
            "review-reset",
            id,
            "--lineage",
            &lineage,
            "--reason",
            "agent override",
        ])
        .env("ORBIT_AGENT_NAME", "fixture-agent")
        .output()
        .unwrap();
    assert!(!denied.status.success());
    assert_eq!(persisted(), original);
    let elevated_agent = McpWorkspace::orbit_command(&workspace.work, &workspace.home)
        .args([
            "task",
            "review-reset",
            id,
            "--lineage",
            &lineage,
            "--reason",
            "managed override",
        ])
        .env("ORBIT_AGENT_NAME", "fixture-agent")
        .env("ORBIT_OPERATOR", "1")
        .output()
        .unwrap();
    assert!(
        !elevated_agent.status.success(),
        "a managed agent cannot use elevated operator authority to reset its budget"
    );
    assert_eq!(persisted(), original);
    let mut client = workspace.serve_with_args(&["--operator"]);
    client.call_tool_err(
        "orbit_task_recover",
        json!({"action": "review_reset", "workspace":selector,"id":id,"lineage_key":lineage,"reason":" "}),
    );
    assert_eq!(persisted(), original, "a blank decision changes nothing");
    let reset = client.call_tool_ok("orbit_task_recover", args);
    assert_eq!(reset["ledger"]["attempts"], current["attempts"]);
    assert_eq!(reset["ledger"]["consumed_seconds"], 0);
    assert_eq!(
        reset["ledger"]["decisions"][0]["previous_consumption"]["seconds"],
        19385
    );
    assert_eq!(
        reset["ledger"]["decisions"][0]["reason"],
        "Repair old timeout charges"
    );
    assert!(
        !reset["ledger"]["decisions"][0]["actor"]
            .as_str()
            .unwrap()
            .is_empty()
    );
    assert_eq!(reset["ledger"]["budget"], current["budget"]);
    drop(client);
    let output = orbit_ok(
        McpWorkspace::orbit_command(&workspace.work, &workspace.home)
            .args([
                "task",
                "review-reset",
                id,
                "--lineage",
                &lineage,
                "--reason",
                "Explicit current budget",
                "--adopt-configured-budget",
                "--json",
            ])
            .env("ORBIT_OPERATOR", "1"),
    );
    let reset: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(reset["ledger"]["attempts"], current["attempts"]);
    assert_eq!(reset["ledger"]["decisions"].as_array().unwrap().len(), 2);
    assert_eq!(
        reset["ledger"]["decisions"][1]["reason"],
        "Explicit current budget"
    );
    assert_eq!(
        reset["ledger"]["budget"],
        serde_json::to_value(runtime.base().operation_policy().review_budget()).unwrap()
    );
    assert_eq!(
        serde_json::from_str::<Value>(&persisted()).unwrap(),
        reset["ledger"],
        "the CLI decision survives reopening the store"
    );
}

/// An operator who starts a drain through MCP with no
/// `workflow.required_validation_commands` gets a note, not a refusal: an
/// empty list means no required check, and the drain runs. A drain or ship
/// start also names each `execution.env.pass` variable the server's
/// environment does not hold, in its `warning`.
fn stdio_drain_and_ship_starts_report_their_notices() {
    // Not `ORBIT_`-prefixed: those names are never reported unset.
    const UNSET: &str = "FIXTURE_MCP_NOTICE_TOKEN";
    let workspace = McpWorkspace::init();
    let selector = workspace.work.to_str().unwrap();
    let jobs = workspace.home.join(".orbit/resources/jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    for job in ["workspace_auto_pipeline", "task_auto_pipeline"] {
        std::fs::write(
            jobs.join(format!("{job}.yaml")),
            format!("schemaVersion: 2\nkind: Job\nmetadata:\n  name: {job}\nspec:\n  state: enabled\n  kind: workflow\n  steps:\n    - id: nap\n      default_input:\n        seconds: 0\n      spec:\n        type: deterministic\n        action: sleep\n        config: {{}}\n"),
        )
        .unwrap();
    }
    // The workspace policy seeded by init owns the effective allowlist.
    let config = workspace.work.join(".orbit/config.toml");
    let mut document: toml_edit::DocumentMut =
        std::fs::read_to_string(&config).unwrap().parse().unwrap();
    let mut pass = toml_edit::Array::new();
    for name in ["HOME", "PATH", UNSET] {
        pass.push(name);
    }
    document["execution"]["env"]["pass"] = toml_edit::value(pass);
    std::fs::write(&config, document.to_string()).unwrap();
    let added = orbit_ok(
        McpWorkspace::orbit_command(&workspace.work, &workspace.home).args([
            "task",
            "add",
            "--title",
            "Ship fixture",
            "--description",
            "An explicit selection for the ship start.",
            "--complexity",
            "low",
            "--status",
            "backlog",
            "--json",
        ]),
    );
    let task: Value = serde_json::from_slice(&added.stdout).unwrap();
    let mut client = workspace.serve_with_args(&["--operator"]);

    let started = client.call_tool_ok(
        "orbit_workflow",
        json!({"action": "auto", "workspace":selector,"mode":"start","for_seconds":60}),
    );
    let mut drain_cleanup = DrainCleanup {
        workspace: &workspace,
        run_id: started["run_id"].as_str().unwrap().to_owned(),
        armed: true,
    };
    assert!(
        started["note"]
            .as_str()
            .is_some_and(|note| note.contains("workflow.required_validation_commands")),
        "the start names the empty key it read: {started}"
    );
    let shipped = client.call_tool_ok(
        "orbit_workflow",
        json!({"action": "ship", "workspace":selector,"task_ids":[task["id"]],"mode":"local"}),
    );
    let mut ship_cleanup = DrainCleanup {
        workspace: &workspace,
        run_id: shipped["run_id"].as_str().unwrap().to_owned(),
        armed: true,
    };
    for receipt in [&started, &shipped] {
        let unset = receipt["warning"]
            .as_str()
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains("execution.env.pass"))
            .collect::<Vec<_>>();
        assert!(
            unset.len() == 1 && unset[0].contains(UNSET),
            "the start names the unset variable once: {receipt}"
        );
    }
    // A ship names no required-validation note. A macOS host still reports its
    // worker-containment note [ORB-19251], an independent informational line.
    let ship_notes = shipped["note"]
        .as_str()
        .unwrap_or_default()
        .lines()
        .collect::<Vec<_>>();
    assert!(
        ship_notes.len() == usize::from(cfg!(target_os = "macos"))
            && ship_notes
                .iter()
                .all(|note| !note.contains("workflow.required_validation_commands")),
        "the ship's only note is the host's worker-containment note: {shipped}"
    );
    for receipt in [&started, &shipped] {
        let run_id = receipt["run_id"].as_str().expect("the run starts");
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let run = client.call_tool_ok(
                "orbit_run",
                json!({"action": "show", "workspace":selector,"id":run_id}),
            );
            if run["state"] == "success" {
                break;
            }
            assert!(
                Instant::now() < deadline && run["state"] != "failed",
                "the run completes: {run}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    drain_cleanup.armed = false;
    ship_cleanup.armed = false;
}

/// [ORB-13987] The MCP drain status and the CLI doctor report the required
/// validation environment before a drain is started; without required
/// commands there is nothing to warn about. Doctor reports configured tool
/// shadowing, the selected startup mode, and the reason a broken interactive
/// rc falls back to login-only resolution. The launcher-fallback warning a
/// disabled probe gives is covered at the resolver
/// (`disabled_resolution_never_starts_the_login_shell`), since configured
/// runtimes always probe [ORB-22808].
#[test]
fn drain_status_and_doctor_report_the_validation_environment() {
    let workspace = McpWorkspace::init();
    let selector = workspace.work.to_str().unwrap();
    let configure = |key: &str, value: &str| {
        orbit_ok(
            McpWorkspace::orbit_command(&workspace.work, &workspace.home).args([
                "config",
                "set",
                "--seed-from-global",
                key,
                value,
            ]),
        );
    };
    let observe = || {
        let mut client = workspace.serve_with_args(&["--operator"]);
        let readiness = client.call_tool_ok(
            "orbit_workflow",
            json!({"action": "auto", "workspace":selector,"mode":"status"}),
        );
        let doctor = orbit_ok(
            McpWorkspace::orbit_command(&workspace.work, &workspace.home)
                .args(["doctor", "--json"]),
        );
        let rows: Value = serde_json::from_slice(&doctor.stdout).unwrap();
        let row = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["check"] == "validation-env")
            .cloned()
            .unwrap_or_else(|| panic!("doctor has a validation-env row: {rows}"));
        (readiness["validation_env_warning"].clone(), row)
    };

    let (warning, row) = observe();
    assert_eq!(
        warning,
        Value::Null,
        "no required commands, nothing to warn"
    );
    assert_eq!(row["status"], "skipped", "{row}");

    configure(
        "workflow.required_validation_commands",
        r#"["make ci-fast"]"#,
    );
    // The validation PATH is separate from the fixture command's PATH, so
    // these stubs affect only doctor resolution, never workspace setup.
    let first = workspace.home.join("validation-first");
    let later = workspace.home.join("validation-later");
    for tool in ["python3", "git", "make"] {
        plant_agent_cli_stub(&first, tool);
        plant_agent_cli_stub(&later, tool);
    }
    configure(
        "workflow.validation_env.path",
        &json!([first, later]).to_string(),
    );
    let (warning, row) = observe();
    assert!(
        warning.is_null(),
        "configured entries are prepended, keeping the login-shell PATH: {warning}"
    );
    assert_eq!(row["status"], "warning", "shadowing is advisory: {row}");
    let message = row["message"].as_str().unwrap();
    assert!(
        message.contains(&format!("PATH={}:{}", first.display(), later.display())),
        "{message}"
    );
    for tool in ["python3", "git", "make"] {
        assert!(
            message.contains(&format!(
                "{tool} resolves to {}",
                first.join(tool).display()
            )),
            "{message}"
        );
        assert!(
            message.contains(&format!("{tool}: {} shadows", first.join(tool).display())),
            "{message}"
        );
        assert!(
            message.contains(&later.join(tool).display().to_string()),
            "{message}"
        );
    }
    // With no rc files the interactive probe succeeds unless a saturated host
    // holds `bash -i -l` past the resolver's production timeout. That bounded
    // fallback is the resolver working, so it passes only when the report says
    // so: the login mode and the reason the interactive attempt was abandoned.
    // A fallback that drops its reason still fails.
    let timed_out_fallback = message.contains("probe mode: login;")
        && message.contains("interactive fallback reason: interactive login shell")
        && message.contains("did not finish within");
    assert!(
        message.contains("probe mode: interactive_login;") || timed_out_fallback,
        "the runtime resolver tries the interactive login shell first ({}): {row}",
        orbit_common::test_env::host_load()
    );
    let cli = orbit_ok(
        McpWorkspace::orbit_command(&workspace.work, &workspace.home).args([
            "run",
            "readiness",
            "--json",
        ]),
    );
    let cli: Value = serde_json::from_slice(&cli.stdout).unwrap();
    assert_eq!(cli["validation_env_warning"], warning);

    // Fixture rc files affect only the probe, with no dependency on the
    // operator's dotfiles. Cover the common account shells on Linux/macOS.
    for profile in [".bash_profile", ".profile"] {
        std::fs::write(workspace.home.join(profile), ". \"$HOME/.bashrc\"\n").unwrap();
    }
    for rc in [".bashrc", ".zshrc"] {
        std::fs::write(workspace.home.join(rc), "case $- in *i*) exit 42 ;; esac\n").unwrap();
    }
    let fish = workspace.home.join(".config/fish");
    std::fs::create_dir_all(&fish).unwrap();
    std::fs::write(
        fish.join("config.fish"),
        "if status is-interactive\nexit 42\nend\n",
    )
    .unwrap();
    let (_, row) = observe();
    assert_eq!(row["status"], "warning", "fallback is advisory: {row}");
    let message = row["message"].as_str().unwrap();
    // The rc guard exits 42, which the probe reports. A saturated host can
    // instead hold `bash -i -l` past the production timeout, the same bounded
    // fallback accepted above. Either way the reason must be stated: a
    // fallback that drops it still fails.
    assert!(
        message.contains("probe mode: login;")
            && message.contains("interactive fallback reason:")
            && (message.contains("exited with status 42")
                || message.contains("did not finish within")),
        "{message}"
    );
}

fn assert_invalid_field(
    client: &mut McpClient,
    tool: &str,
    base: &Value,
    field: &str,
    value: Value,
) {
    let mut arguments = base.clone();
    arguments[field] = value.clone();
    let refused = client.call_tool_err(tool, arguments);
    assert_eq!(
        refused["code"], "invalid_input",
        "{tool} {field}={value}: {refused}"
    );
}

/// Task writes run through the operation spec, which refuses an unknown or
/// retired field before any write, and keeps the operator command's
/// `cli_options` off the MCP surface.
fn stdio_task_writes_refuse_unknown_retired_and_cli_only_fields() {
    let (workspace, mut client) = McpWorkspace::served();
    let task = client.call_tool_ok(
        "orbit_task_add",
        json!({"title":"Refusal proof","description":"Disposable boundary","complexity":"low","model":"codex"}),
    );
    let id = task["id"].as_str().unwrap();
    let target = client.call_tool_ok("orbit_task_add", json!({"title":"Relation target","description":"Disposable target","complexity":"low","model":"codex"}));
    let relation = json!({"type":"related_to","target":target["id"]});
    // Exercise each culprit shape independently so the baseline records both
    // regressions through the same public boundary used after the repair.
    let mut rejected = Vec::new();
    let mut singleton_id = Value::Null;
    for (tool, arguments) in [
        (
            "orbit_task_add",
            json!({"title":"Singleton","description":"Compatibility control","complexity":"low","model":"codex","relations":relation}),
        ),
        (
            "orbit_task_update",
            json!({"id":id,"model":"codex","relations":relation}),
        ),
        (
            "orbit_task_add",
            json!({"title":"Boolean","description":"Compatibility control","complexity":"low","model":"codex","allow_missing_context":"false"}),
        ),
        (
            "orbit_task_update",
            json!({"id":id,"model":"codex","allow_missing_context":"false"}),
        ),
        (
            "orbit_task_update",
            json!({"id":id,"model":"codex","allow_drop_system_tags":"false"}),
        ),
    ] {
        let result = client.call_tool(tool, arguments.clone());
        if result["isError"] != false {
            rejected.push(format!("{tool} {arguments}: {result}"));
        } else if tool == "orbit_task_add" && arguments.get("relations").is_some() {
            assert_eq!(result["structuredContent"]["relations"], json!([relation]));
            singleton_id = result["structuredContent"]["id"].clone();
        }
    }
    assert!(
        rejected.is_empty(),
        "accepted task-write shapes rejected:\n{}",
        rejected.join("\n")
    );

    let array_added = client.call_tool_ok("orbit_task_add", json!({"title":"Array control","description":"Equivalent relation list","complexity":"low","model":"codex","relations":[relation]}));
    drop(client);
    client = workspace.serve();
    assert_eq!(
        client.call_tool_ok("orbit_task_show", json!({"id":singleton_id}))["relations"],
        json!([relation])
    );
    assert_eq!(
        client.call_tool_ok("orbit_task_show", json!({"id":array_added["id"]}))["relations"],
        json!([relation])
    );
    assert_eq!(
        client.call_tool_ok("orbit_task_show", json!({"id":id}))["relations"],
        json!([relation])
    );

    // Boolean spellings drive actual selector authorization and tag retention,
    // rather than merely producing a successful response.
    for (index, (flag, enabled)) in [
        (json!(true), true),
        (json!(false), false),
        (json!("true"), true),
        (json!("false"), false),
        (json!(" TrUe "), true),
        (json!(" FaLsE "), false),
    ]
    .into_iter()
    .enumerate()
    {
        let context = if enabled {
            json!([format!("file:future-{index}.rs")])
        } else {
            json!([])
        };
        let added = client.call_tool_ok(
            "orbit_task_add",
            json!({
                "title":"Boolean control","description":"Disposable compatibility control",
                "complexity":"low","model":"codex","relations":relation,
                "context_files":context,"allow_missing_context":flag,
                "tags":["ci-failure:compatibility","docs"]
            }),
        );
        let added_id = added["id"].as_str().unwrap();
        // Re-sending a missing selector without the flag proves creation intent
        // was durably recorded by the add, not only accepted at parse time.
        client.call_tool_ok(
            "orbit_task_update",
            json!({"id":added_id,"model":"codex","context_files":context}),
        );
        let replacement = if enabled {
            json!([format!("file:replacement-{index}.rs")])
        } else {
            json!([])
        };
        let tags = if enabled {
            json!(["docs"])
        } else {
            json!(["ci-failure:compatibility", "docs"])
        };
        client.call_tool_ok(
            "orbit_task_update",
            json!({
                "id":added_id,"model":"codex","relations":relation,
                "context_files":replacement,"allow_missing_context":flag,
                "tags":tags,"allow_drop_system_tags":flag
            }),
        );
        client.call_tool_ok(
            "orbit_task_update",
            json!({"id":added_id,"model":"codex","context_files":replacement}),
        );
        drop(client);
        client = workspace.serve();
        let persisted = client.call_tool_ok("orbit_task_show", json!({"id":added_id}));
        assert_eq!(persisted["relations"], json!([relation]));
        assert_eq!(persisted["context_files"], replacement);
        assert_eq!(persisted["tags"], tags);
        if !enabled {
            for arguments in [
                json!({"id":added_id,"model":"codex","title":"Never stored","context_files":["file:missing-parent/unauthorized.rs"],"allow_missing_context":flag}),
                json!({"id":added_id,"model":"codex","title":"Never stored","tags":["docs"],"allow_drop_system_tags":flag}),
            ] {
                client.call_tool_err("orbit_task_update", arguments);
            }
            let unchanged = client.call_tool_ok("orbit_task_show", json!({"id":added_id}));
            assert_eq!(unchanged["title"], "Boolean control");
            assert_eq!(unchanged["context_files"], replacement);
            assert_eq!(unchanged["tags"], tags);
        }
    }
    // An array replaces the same singleton list; null preserves it, while []
    // clears it. Null policy fields also leave selector and tag state intact.
    let other = client.call_tool_ok("orbit_task_add", json!({"title":"Other target","description":"Disposable target","complexity":"low","model":"codex"}));
    let replacement = json!([{"type":"related_to","target":other["id"]}]);
    client.call_tool_ok("orbit_task_update", json!({"id":id,"model":"codex","relations":replacement,"tags":["ci-failure:compatibility"],"context_files":["file:future-null.rs"],"allow_missing_context":true}));
    let before_null = client.call_tool_ok("orbit_task_show", json!({"id":id}));
    client.call_tool_ok("orbit_task_update", json!({"id":id,"model":"codex","relations":null,"title":null,"tags":null,"context_files":null,"allow_missing_context":null,"allow_drop_system_tags":null}));
    drop(client);
    client = workspace.serve();
    let after_null = client.call_tool_ok("orbit_task_show", json!({"id":id}));
    for field in ["relations", "title", "tags", "context_files", "crew"] {
        assert_eq!(
            after_null[field], before_null[field],
            "null changed {field}"
        );
    }
    assert_eq!(after_null["relations"], replacement);
    client.call_tool_ok(
        "orbit_task_update",
        json!({"id":id,"model":"codex","relations":[]}),
    );
    drop(client);
    client = workspace.serve();
    assert_eq!(
        client.call_tool_ok("orbit_task_show", json!({"id":id}))["relations"],
        json!([])
    );
    std::fs::write(workspace.work.join("anchor.rs"), "").unwrap();
    let before_refusals = client.call_tool_ok("orbit_task_show", json!({"id":id}));
    let count_before = client.call_tool_ok("orbit_task_list", json!({}))["total"].clone();
    let add =
        json!({"title":"Refused","description":"Never stored","complexity":"low","model":"codex"});
    let update = json!({"id":id,"title":"Never stored","model":"codex"});
    for (tool, base, rows) in [
        (
            "orbit_task_add",
            &add,
            vec![
                ("bogus", json!(true), "unknown field 'bogus'"),
                ("plan", json!("p"), "unknown field 'plan'"),
                ("parent_id", json!("x"), "unknown field 'parent_id'"),
                ("cli_options", json!({}), "unknown field 'cli_options'"),
            ],
        ),
        (
            "orbit_task_update",
            &update,
            vec![
                ("bogus", json!(true), "unknown field 'bogus'"),
                ("force", json!(true), "override is a human CLI action"),
                (
                    "artifacts",
                    json!([]),
                    "use orbit_task_artifact with action put",
                ),
                (
                    "required_tools",
                    json!(["x"]),
                    "task tool requirements are immutable after creation",
                ),
                (
                    "cli_options",
                    json!({"force":true}),
                    "unknown field 'cli_options'",
                ),
                ("crew", Value::Null, "`crew` must be a string"),
            ],
        ),
    ] {
        for (field, value, expected) in rows {
            let mut arguments = base.clone();
            arguments[field] = value;
            let refused = client.call_tool_err(tool, arguments);
            assert_eq!(
                refused["code"], "invalid_input",
                "{tool} {field}: {refused}"
            );
            assert!(
                refused["message"]
                    .as_str()
                    .is_some_and(|m| m.contains(expected)),
                "{tool} {field}: {refused}"
            );
        }
    }
    for (tool, base, fields) in [
        ("orbit_task_add", &add, &["allow_missing_context"][..]),
        (
            "orbit_task_update",
            &update,
            &["allow_missing_context", "allow_drop_system_tags"][..],
        ),
    ] {
        for field in fields {
            for value in [json!("yes"), json!(""), json!(1), json!({}), json!([])] {
                assert_invalid_field(&mut client, tool, base, field, value);
            }
        }
        for (field, value) in [
            ("relations", json!("related_to")),
            ("relations", json!(true)),
            ("relations", json!({"type":"related_to"})),
            ("context_files", json!({"file":"future.rs"})),
            ("context_files", json!(["file:../outside.rs"])),
            ("context_files", json!(["dir:anchor.rs"])),
        ] {
            assert_invalid_field(&mut client, tool, base, field, value);
        }
    }
    drop(client);
    client = workspace.serve();
    let after_refusals = client.call_tool_ok("orbit_task_show", json!({"id":id}));
    for field in ["relations", "context_files", "tags", "crew"] {
        assert_eq!(
            after_refusals[field], before_refusals[field],
            "refusal changed {field}"
        );
    }
    assert_eq!(
        client.call_tool_ok("orbit_task_list", json!({}))["total"],
        count_before,
        "a refused add persisted a task"
    );
    assert_eq!(
        after_refusals["title"], "Refusal proof",
        "a refused update wrote: {after_refusals}"
    );
}

fn stdio_task_relations_report_missing_tasks_with_a_next_step() {
    let (_workspace, mut client) = McpWorkspace::served();
    let source = client.add_task("Missing relation target", "Disposable boundary proof.");
    let prefix = source.split_once('-').expect("task ID prefix").0;
    let missing_id = format!("{prefix}-99999");

    for refusal in [
        client.call_tool_err(
            "orbit_task_add",
            json!({
                "title":"Missing relation target",
                "description":"This task must not be stored.",
                "complexity":"low",
                "model":"codex",
                "relations":[{"type":"blocked_by","target":missing_id}]
            }),
        ),
        client.call_tool_err(
            "orbit_task_update",
            json!({
                "id":source,
                "model":"codex",
                "relations":[{"type":"blocked_by","target":missing_id}]
            }),
        ),
    ] {
        assert_eq!(refusal["code"], "not_found", "{refusal}");
        let message = refusal["message"].as_str().expect("MCP error message");
        assert!(message.contains(&missing_id), "{message}");
        assert!(message.contains("not found"), "{message}");
        assert!(message.contains("Check the ID"), "{message}");
        assert!(message.contains("create the task first"), "{message}");
        assert!(message.contains("remove the relation"), "{message}");
        assert!(!message.contains("relation target"), "{message}");
        assert!(!message.contains("coordination registry"), "{message}");
    }
}

/// Filing a bug with its regression source takes one `orbit_task_add` call,
/// as `orbit task add --source-task` does, and the `source_task` hint never
/// names a field the same operation then refuses [ORB-24767].
fn stdio_task_add_accepts_source_task_id_at_creation() {
    let (_workspace, mut client) = McpWorkspace::served();
    let source = client.add_task("Culprit", "Disposable origin of the defect.");
    let bug = client.call_tool_ok(
        "orbit_task_add",
        json!({
            "title":"Regression",
            "description":"Disposable defect in what the culprit shipped.",
            "complexity":"low",
            "model":"codex",
            "source_task_id":source,
        }),
    );
    let bug_id = bug["id"].as_str().expect("created bug id");
    let shown = client.call_tool_ok("orbit_task_show", json!({"id":bug_id}));
    assert_eq!(
        shown["source_task_id"], source,
        "one add call must persist the regression source: {shown}"
    );
    // Both fields naming the same target merge into the single classified
    // link from `relations`, not a duplicate or an unclassified edge.
    let merged = client.call_tool_ok(
        "orbit_task_add",
        json!({
            "title":"Classified regression",
            "description":"Disposable defect filed with both source fields.",
            "complexity":"low",
            "model":"codex",
            "source_task_id":source,
            "relations":[{
                "type":"regression_from",
                "target":source,
                "regression":{"nature":"defect_in_new","escape":"no_test","severity":"low","sites":["file:crates/orbit-store/src/repository/task/v2/relations.rs"]}
            }],
        }),
    );
    let merged_id = merged["id"].as_str().expect("merged bug id");
    let merged_shown = client.call_tool_ok("orbit_task_show", json!({"id":merged_id}));
    assert_eq!(
        merged_shown["source_task_id"], source,
        "the merged task must read back the shared regression source: {merged_shown}"
    );
    let merged_relations = merged_shown["relations"]
        .as_array()
        .expect("merged relations list");
    assert_eq!(
        merged_relations.len(),
        1,
        "both fields for one target must store one regression link: {merged_shown}"
    );
    assert_eq!(merged_relations[0]["type"], "regression_from");
    assert_eq!(merged_relations[0]["target"], source);
    assert_eq!(
        merged_relations[0]["regression"]["nature"], "defect_in_new",
        "the relations classification must survive the merge: {merged_shown}"
    );
    assert_eq!(merged_relations[0]["regression"]["escape"], "no_test");
    assert_eq!(merged_relations[0]["regression"]["severity"], "low");
    assert_eq!(
        merged_relations[0]["regression"]["sites"],
        json!(["file:crates/orbit-store/src/repository/task/v2/relations.rs"])
    );
    // Both fields naming different targets are refused, naming both fields,
    // rather than storing divergent edges.
    let other = client.add_task("Other culprit", "Disposable second origin.");
    let conflict = client.call_tool_err(
        "orbit_task_add",
        json!({
            "title":"Conflicting regression",
            "description":"Disposable conflicting filing.",
            "complexity":"low",
            "model":"codex",
            "source_task_id":source,
            "relations":[{
                "type":"regression_from",
                "target":other,
                "regression":{"nature":"defect_in_new","escape":"no_test","severity":"low"}
            }],
        }),
    );
    let conflict_message = conflict["message"].as_str().expect("MCP error message");
    assert!(
        conflict_message.contains("source_task_id"),
        "the conflict error must name `source_task_id`: {conflict_message}"
    );
    assert!(
        conflict_message.contains("relations"),
        "the conflict error must name `relations`: {conflict_message}"
    );
    assert!(
        conflict_message.contains("regression_from"),
        "the conflict error must name the `regression_from` relation: {conflict_message}"
    );
    let refused = client.call_tool_err(
        "orbit_task_add",
        json!({
            "title":"Hint proof",
            "description":"Disposable hint boundary.",
            "complexity":"low",
            "model":"codex",
            "source_task":source,
        }),
    );
    let message = refused["message"].as_str().expect("MCP error message");
    assert!(
        message.contains("source_task_id"),
        "the `source_task` hint must name the accepted field: {message}"
    );
    assert!(
        !message.contains("does not accept"),
        "the hinted field must not be refused by the same operation [ORB-24767]: {message}"
    );
}

fn stdio_task_add_shares_hold_tags_schedule_defaults_and_refusals() {
    let (_workspace, mut client) = McpWorkspace::served();

    // Valid hold plus an unrelated explicit tag appends `no-drain` while keeping the tag.
    let held = client.call_tool_ok(
        "orbit_task_add",
        json!({
            "title": "Held MCP task",
            "description": "Created with hold and unrelated tag.",
            "complexity": "low",
            "model": "codex",
            "tags": ["docs"],
            "hold": { "reason": "Waiting on upstream", "until": "Upstream merges" },
        }),
    );
    let held_id = held["id"].as_str().expect("held id").to_string();
    let shown = client.show_task(&held_id);
    let tags: Vec<&str> = shown["tags"]
        .as_array()
        .expect("tags array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(tags.contains(&"docs"), "{shown}");
    assert!(tags.contains(&"no-drain"), "{shown}");
    assert_eq!(shown["hold"]["reason"], "Waiting on upstream", "{shown}");
    assert_eq!(shown["hold"]["until"], "Upstream merges", "{shown}");
    assert_eq!(shown["priority"], "medium", "{shown}");
    assert_eq!(shown["status"], "proposed", "{shown}");

    // Update still requires explicit `no-drain` when paired with `hold`, and `{}` still releases.
    client.assert_tool_error(
        "orbit_task_update",
        json!({
            "id": held_id,
            "model": "codex",
            "tags": ["docs"],
            "hold": { "reason": "Still waiting", "until": "Later" },
        }),
        "invalid_input",
    );
    let released = client.update_task(&held_id, json!({ "hold": {}, "model": "codex" }));
    assert!(released.get("hold").is_none(), "{released}");
    let after_release = client.show_task(&held_id);
    let release_tags: Vec<&str> = after_release["tags"]
        .as_array()
        .expect("tags array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(release_tags, vec!["docs"], "{after_release}");

    // RFC 3339 offset persists in UTC; null and absent stay unscheduled.
    let scheduled = client.call_tool_ok(
        "orbit_task_add",
        json!({
            "title": "Scheduled MCP task",
            "description": "Scheduled with offset.",
            "complexity": "low",
            "model": "codex",
            "not_before": "2099-01-01T11:00:00+02:00",
        }),
    );
    assert_eq!(
        scheduled["not_before"], "2099-01-01T09:00:00Z",
        "{scheduled}"
    );
    let null_scheduled = client.call_tool_ok(
        "orbit_task_add",
        json!({
            "title": "Null schedule MCP task",
            "description": "Explicit null means unscheduled.",
            "complexity": "low",
            "model": "codex",
            "not_before": null,
        }),
    );
    assert!(
        null_scheduled.get("not_before").is_none(),
        "{null_scheduled}"
    );

    let count_before = client.call_tool_ok("orbit_task_list", json!({}))["total"]
        .as_u64()
        .expect("total");

    // Invalid holds, malformed/local schedules, and retired status are refused without writes.
    for extra in [
        json!({ "hold": {} }),
        json!({ "hold": { "reason": "only reason" } }),
        json!({ "hold": { "reason": " ", "until": "tomorrow" } }),
        json!({ "hold": { "reason": "ok", "until": "tomorrow", "extra": true } }),
        json!({ "not_before": "tomorrow" }),
        json!({ "not_before": "2099-01-01T18:00" }),
        json!({ "status": "backlog" }),
    ] {
        let mut args = json!({
            "title": "Refused MCP create",
            "description": "Must not persist.",
            "complexity": "low",
            "model": "codex",
        });
        for (key, value) in extra.as_object().expect("extra object") {
            args[key] = value.clone();
        }
        client.assert_tool_error("orbit_task_add", args, "invalid_input");
    }

    // Non-operator session cannot supply `granted_tools`.
    client.assert_tool_error(
        "orbit_task_add",
        json!({
            "title": "Unauthorized MCP grant",
            "description": "Must not persist.",
            "complexity": "low",
            "model": "codex",
            "granted_tools": ["orbit.decision:list"],
        }),
        "capability_denied",
    );

    let count_after = client.call_tool_ok("orbit_task_list", json!({}))["total"]
        .as_u64()
        .expect("total");
    assert_eq!(
        count_after, count_before,
        "refused MCP creates must not persist any task"
    );
}

fn stdio_task_update_shares_input_rules_and_keeps_mcp_contracts() -> bool {
    let (workspace, mut client) = McpWorkspace::served();

    let created = client.call_tool_ok(
        "orbit_task_add",
        json!({
            "title": "MCP update parity",
            "description": "Exercises shared update input assembly.",
            "complexity": "medium",
            "model": "codex",
        }),
    );
    let id = created["id"].as_str().expect("id").to_string();

    // Complexity aliases stay accepted; `unassessed` is refused by shared assembly.
    for (alias, expected) in [("trivial", "low"), ("big", "hard")] {
        let updated = client.update_task(&id, json!({ "complexity": alias, "model": "codex" }));
        assert_eq!(updated["complexity"], expected, "{alias}: {updated}");
    }
    client.assert_tool_error(
        "orbit_task_update",
        json!({ "id": id, "complexity": "unassessed", "model": "codex" }),
        "invalid_input",
    );

    // Hold: object form sets and `{}` releases; array and malformed objects
    // are refused with the shared message.
    let held = client.update_task(
        &id,
        json!({
            "hold": { "reason": "Waiting on design", "until": "Design lands" },
            "model": "codex",
        }),
    );
    assert_eq!(held["hold"]["reason"], "Waiting on design", "{held}");
    assert_eq!(held["hold"]["until"], "Design lands", "{held}");
    let malformed = client.call_tool_err(
        "orbit_task_update",
        json!({ "id": id, "hold": { "reason": "only" }, "model": "codex" }),
    );
    assert_eq!(malformed["code"], "invalid_input", "{malformed}");
    assert!(
        malformed["message"].as_str().is_some_and(
            |m| m.contains("hold must be an object with string fields reason and until")
        ),
        "{malformed}"
    );
    client.assert_tool_error(
        "orbit_task_update",
        json!({ "id": id, "hold": ["waiting", "tomorrow"], "model": "codex" }),
        "invalid_input",
    );
    let released = client.update_task(&id, json!({ "hold": {}, "model": "codex" }));
    assert!(released.get("hold").is_none(), "{released}");

    // `not_before`: RFC 3339 sets UTC, empty string clears, invalid refuses.
    let scheduled = client.update_task(
        &id,
        json!({ "not_before": "2099-02-01T10:00:00+01:00", "model": "codex" }),
    );
    assert_eq!(
        scheduled["not_before"], "2099-02-01T09:00:00Z",
        "{scheduled}"
    );
    let bad_schedule = client.assert_tool_error(
        "orbit_task_update",
        json!({ "id": id, "not_before": "tomorrow", "model": "codex" }),
        "invalid_input",
    );
    let message = bad_schedule["message"].as_str().expect("error message");
    assert!(message.contains("RFC 3339"), "{bad_schedule}");
    assert!(message.contains("`not_before`"), "{bad_schedule}");
    assert!(!message.contains("--not-before"), "{bad_schedule}");
    assert!(!message.contains("YYYY-MM-DDTHH:MM"), "{bad_schedule}");
    let cleared = client.update_task(&id, json!({ "not_before": "", "model": "codex" }));
    assert!(cleared.get("not_before").is_none(), "{cleared}");

    // `type` stays the MCP wire name (`task_type` refused) and tool-only fields remain settable.
    let source = client.call_tool_ok(
        "orbit_task_add",
        json!({
            "title": "Source task for update parity",
            "description": "Target for source_task_id.",
            "complexity": "low",
            "model": "codex",
        }),
    );
    let source_id = source["id"].as_str().expect("source id").to_string();
    // This host's OS is its implicit label; a fixed `linux` label is
    // unservable on a macOS host, so require the label this host serves.
    let host_label = orbit_types::task::HostOs::current()
        .expect("supported test host")
        .as_str();
    let typed = client.update_task(
        &id,
        json!({
            "type": "bug",
            "source_task_id": source_id,
            "requires_labels": [host_label],
            "model": "codex",
        }),
    );
    assert_eq!(typed["type"], "bug", "{typed}");
    assert_eq!(typed["source_task_id"], source_id, "{typed}");
    assert_eq!(typed["requires_labels"], json!([host_label]), "{typed}");
    client.assert_tool_error(
        "orbit_task_update",
        json!({ "id": id, "task_type": "feature", "model": "codex" }),
        "invalid_input",
    );

    // Linking a manually opened pull request is operator authority. An
    // agent's session is refused at the chokepoint whatever it states; the
    // same call from a session served with `--operator` is admitted and
    // reaches the link's own checks, which refuse an abbreviated head.
    for fields in [
        json!({ "delivery_pr": 895, "delivery_head": "327a2c8" }),
        json!({ "delivery_pr": 895 }),
        json!({ "delivery_head": "327a2c8" }),
    ] {
        let mut args = fields;
        args["id"] = json!(id);
        let refused = client.call_tool_err("orbit_task_update", args);
        assert_eq!(refused["code"], "capability_denied", "{refused}");
        assert!(
            refused["message"]
                .as_str()
                .is_some_and(|m| m.contains("orbit.task.link_delivery")),
            "{refused}"
        );
    }
    let mut operator = workspace.serve_with_args(&["--operator"]);
    let admitted = operator.call_tool_err(
        "orbit_task_update",
        json!({ "id": id, "delivery_pr": 895, "delivery_head": "327a2c8" }),
    );
    assert_eq!(admitted["code"], "invalid_input", "{admitted}");
    assert!(
        admitted["message"]
            .as_str()
            .is_some_and(|m| m.contains("full 40-character commit id")),
        "{admitted}"
    );
    let shown = operator.call_tool_ok(
        "orbit_task_show",
        json!({ "id": id, "fields": ["history"] }),
    );
    assert!(
        !shown.to_string().contains("manual_delivery_linked"),
        "no refused call linked the task: {shown}"
    );

    // A captain's operator session then links a delivery end to end, with
    // nothing from a person: the forge (a stand-in `gh`) identifies the open
    // pull request, and the owner's history and audit trail record who linked
    // it and under what authority. The agent's session stays refused although
    // the forge would confirm every field it states.
    let head = "327a2c8671908f8769058e4f31d83b5ea6cad90d";
    let config = stdout_json(&workspace.run_ok(&["config", "show", "--json"]));
    let base = config["workspace_binding"]["base_branch"]
        .as_str()
        .or_else(|| config["settings"]["workflow"]["base_branch"].as_str())
        .expect("the workspace's delivery branch")
        .to_string();
    if crate::confined_answer::defer_confined_answer(
        "mcp_roundtrip::transport_operations::artifact_and_auto_task_stdio_contracts",
    ) {
        return false;
    }

    orbit_ok(
        McpWorkspace::orbit_command(&workspace.work, &workspace.home)
            .env("ORBIT_OPERATOR", "1")
            .args(["task", "update", &id, "--status", "review", "--force"]),
    );
    let answer = workspace.home.join("gh-pr-895.json");
    let pull_request = |base: &str| {
        json!({
            "number": 895, "state": "OPEN", "headRefOid": head, "baseRefName": base,
            "url": "https://github.com/owner/repo/pull/895",
            "headRefName": "fix/delivered-by-hand",
        })
        .to_string()
    };
    let bin = McpWorkspace::stub_bin_dir(&workspace.home);
    plant_agent_cli_stub(&bin, "gh");
    std::fs::write(
        bin.join("gh"),
        format!(
            "#!/bin/sh\ncase \"$*\" in\n\"pr view 895 \"*) cat '{}' ;;\n*) exit 1 ;;\nesac\n",
            answer.display()
        ),
    )
    .expect("write gh stub");
    let mut initialize = McpClient::initialize_params("claude-code", Some(utf8(&workspace.work)));
    initialize["_meta"]["orbit"]["seat"] = json!("captain");
    initialize["_meta"]["orbit"]["provider"] = json!("anthropic");
    initialize["_meta"]["orbit"]["model"] = json!("claude-fable-5-2");
    let (mut captain, _) = McpClient::initialized(
        workspace
            .cmd()
            .args(["mcp", "serve", "--operator"])
            .spawn_piped(),
        initialize,
    );
    let link = json!({ "id": id, "delivery_pr": 895, "delivery_head": head });

    // A pull request into another branch is refused even for the captain: a
    // link never moves a delivery off the task's own branch.
    std::fs::write(&answer, pull_request("not-the-delivery-branch")).expect("write gh answer");
    let redirected = captain.call_tool_err("orbit_task_update", link.clone());
    assert_eq!(redirected["code"], "invalid_input", "{redirected}");
    assert!(
        redirected["message"]
            .as_str()
            .is_some_and(|m| m.contains("not-the-delivery-branch") && m.contains(&base)),
        "{redirected}"
    );

    // With the forge confirming every field, the agent's session is still
    // refused, and so is an operator session that names no agent: its link
    // could not be attributed, so none is recorded.
    std::fs::write(&answer, pull_request(&base)).expect("write gh answer");
    let unprivileged = client.call_tool_err("orbit_task_update", link.clone());
    assert_eq!(unprivileged["code"], "capability_denied", "{unprivileged}");
    let unattributed = operator.call_tool_err("orbit_task_update", link.clone());
    assert_eq!(unattributed["code"], "policy_denied", "{unattributed}");
    assert!(
        unattributed["message"]
            .as_str()
            .is_some_and(|m| m.contains("names no agent")),
        "{unattributed}"
    );

    captain.call_tool_ok("orbit_task_update", link);
    let shown = captain.call_tool_ok(
        "orbit_task_show",
        json!({ "id": id, "fields": ["history"] }),
    );
    let links: Vec<&Value> = shown["history"]
        .as_array()
        .expect("task history")
        .iter()
        .filter(|entry| entry["event"] == "manual_delivery_linked")
        .collect();
    assert_eq!(links.len(), 1, "one link, the captain's: {shown}");
    let note: Value = serde_json::from_str(links[0]["note"].as_str().expect("link note"))
        .expect("the link note is structured");
    assert_eq!(
        (
            &note["pull_request"],
            &note["head_sha"],
            &note["base_branch"],
            &note["authority"]
        ),
        (
            &json!(895),
            &json!(head),
            &json!(base),
            &json!("operator_session")
        ),
        "the link binds what the forge confirmed and how its writer was admitted: {note}"
    );
    let actor = &links[0]["actor"];
    assert_eq!(
        (
            &links[0]["by"],
            &actor["actor_kind"],
            &actor["seat"],
            &actor["model"]
        ),
        (
            &json!("claude"),
            &json!("agent_session"),
            &json!("captain"),
            &json!("claude-fable-5-2")
        ),
        "the link is attributed to the session's agent, never to a person: {shown}"
    );
    drop((client, operator, captain));
    let connection = workspace.store();
    let decisions: Vec<String> = connection
        .prepare(
            "SELECT status FROM audit_events \
             WHERE command = 'authorization' AND target_id = 'orbit.task.link_delivery' \
             ORDER BY id",
        )
        .expect("prepare the authorization read")
        .query_map([], |row| row.get(0))
        .expect("read the authorization rows")
        .collect::<Result<_, _>>()
        .expect("authorization statuses");
    let count = |status: &str| decisions.iter().filter(|seen| *seen == status).count();
    assert_eq!(
        (count("success"), count("denied")),
        (4, 4),
        "the owner audits every operator-session admission and every agent-session refusal: \
         {decisions:?}"
    );
    true
}

#[test]
fn artifact_and_auto_task_stdio_contracts() {
    for (name, check) in [
        (
            "stdio_artifact_put_reopens_intact_bytes_and_refuses_workspace_escape",
            (|| {
                stdio_artifact_put_reopens_intact_bytes_and_refuses_workspace_escape();
                true
            }) as fn() -> bool,
        ),
        (
            "stdio_auto_task_crud_mints_without_dispatch_and_reopens_definition_state",
            (|| {
                stdio_auto_task_crud_mints_without_dispatch_and_reopens_definition_state();
                true
            }) as fn() -> bool,
        ),
        (
            "stdio_drain_and_ship_starts_report_their_notices",
            (|| {
                stdio_drain_and_ship_starts_report_their_notices();
                true
            }) as fn() -> bool,
        ),
        (
            "stdio_task_writes_refuse_unknown_retired_and_cli_only_fields",
            (|| {
                stdio_task_writes_refuse_unknown_retired_and_cli_only_fields();
                true
            }) as fn() -> bool,
        ),
        (
            "stdio_task_relations_report_missing_tasks_with_a_next_step",
            (|| {
                stdio_task_relations_report_missing_tasks_with_a_next_step();
                true
            }) as fn() -> bool,
        ),
        (
            "stdio_task_add_accepts_source_task_id_at_creation",
            (|| {
                stdio_task_add_accepts_source_task_id_at_creation();
                true
            }) as fn() -> bool,
        ),
        (
            "stdio_task_add_shares_hold_tags_schedule_defaults_and_refusals",
            (|| {
                stdio_task_add_shares_hold_tags_schedule_defaults_and_refusals();
                true
            }) as fn() -> bool,
        ),
        (
            "stdio_task_update_shares_input_rules_and_keeps_mcp_contracts",
            stdio_task_update_shares_input_rules_and_keeps_mcp_contracts as fn() -> bool,
        ),
    ] {
        tracing::info!(case = name, "MCP contract row");
        match std::panic::catch_unwind(check) {
            Ok(true) => orbit_common::test_env::record_scenario_pass(name),
            Ok(false) => {}
            Err(failure) => panic!("MCP contract row {name} failed: {failure:?}"),
        }
    }
}

/// `stdio_drain_window_matches_the_drain_and_resize_reaches_a_pull_drain`
/// starts this same 24h `orbit_workflow` action `auto` drain. The worker is detached
/// into its own session, so dropping the MCP server does not stop it. A run
/// that is still going when the test returns must not leave that process
/// behind. Observed 2026-10-25: the worker stayed up after the fixture
/// tempdir was gone, held on host admission (`admissions throttled`).
#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn a_fixture_auto_drain_worker_does_not_outlive_the_test() {
    isolated_scenario!(a_fixture_auto_drain_worker_does_not_outlive_the_test);
    let workspace = McpWorkspace::init();
    workspace.run_ok(&[
        "config",
        "set",
        "machine.auto_concurrency.mode",
        "off",
        "--global",
    ]);
    let selector = workspace.work.to_str().unwrap();
    let jobs = workspace.home.join(".orbit/resources/jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    // The step cannot finish during this test, which is the shape of the
    // leaked run: `for_seconds` 86400, auto-concurrency left configured off,
    // and the worker still executing when the test process is gone.
    std::fs::write(
        jobs.join("workspace_auto_pipeline.yaml"),
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: workspace_auto_pipeline\nspec:\n  state: enabled\n  kind: workflow\n  steps:\n    - id: hold\n      spec:\n        type: deterministic\n        action: sleep\n        config: {}\n      default_input:\n        seconds: 600\n",
    )
    .unwrap();
    let mut client = workspace.serve_with_args(&["--operator"]);
    let receipt = client.call_tool_ok(
        "orbit_workflow",
        json!({"action": "auto", "workspace":selector,"mode":"start","for_seconds":86_400}),
    );
    assert_eq!(receipt["auto_concurrency"]["mode"], "off", "{receipt}");
    assert_eq!(
        receipt["auto_concurrency"]["source"], "configured",
        "{receipt}"
    );
    let run_id = receipt["run_id"].as_str().unwrap().to_owned();
    let cleanup = DrainCleanup {
        workspace: &workspace,
        run_id: run_id.clone(),
        armed: true,
    };
    let pid = fixture_worker_pid(&workspace, &run_id);
    assert!(
        cwd_is_in_fixture(&workspace, pid),
        "the drain worker's cwd must be inside the fixture tempdir (pid {pid})"
    );
    drop(client);
    drop(cleanup);
    let survivors = fixture_pipeline_workers(&workspace);
    assert!(
        survivors.is_empty() && !orbit_common::process::identity::process_is_alive(pid),
        "a fixture auto drain must not leave run-pipeline-worker running after the test \
         (2026-10-25 detached-worker leak); pid {pid} still in {survivors:?}"
    );
}

/// Exercise teardown without cancellation: the workspace may disappear before
/// a fixture's cleanup can reach its detached worker (ORB-21762).
#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn a_fixture_auto_drain_worker_exits_when_its_cwd_is_deleted() {
    if crate::workflow_gate::wait_if_requested() {
        return;
    }
    isolated_scenario!(a_fixture_auto_drain_worker_exits_when_its_cwd_is_deleted);
    for teardown in ["complete", "cwd", "fixture"] {
        let gate = WorkflowGate::new();
        let workspace = McpWorkspace::init();
        let jobs = workspace.home.join(".orbit/resources/jobs");
        std::fs::write(
            jobs.join("workspace_auto_pipeline.yaml"),
            json!({"schemaVersion":2,"kind":"Job","metadata":{"name":"workspace_auto_pipeline"},
                "spec":{"state":"enabled","kind":"workflow","steps":[gate.step("hold")]}})
            .to_string(),
        )
        .unwrap();
        let mut client = workspace.serve_with_args(&["--operator"]);
        let receipt = client.call_tool_ok(
            "orbit_workflow",
            json!({"action": "auto", "workspace":workspace.work,"mode":"start","for_seconds":86_400}),
        );
        let run_id = receipt["run_id"].as_str().unwrap().to_owned();
        let mut cleanup = DrainCleanup {
            workspace: &workspace,
            run_id: run_id.clone(),
            armed: true,
        };
        let pid = fixture_worker_pid(&workspace, &run_id);
        let worker = DeletedCwdWorkerCleanup(
            orbit_common::process::signal::BoundProcess::bind(pid, None)
                .unwrap()
                .expect("live fixture worker"),
        );
        gate.wait_ready();
        assert!(cwd_is_in_fixture(&workspace, pid));
        drop(client);
        cleanup.armed = false;
        drop(cleanup);
        if teardown == "fixture" {
            drop(workspace);
        } else if teardown == "cwd" {
            // Keep the registry and run record: cwd deletion alone must stop
            // the worker, independently of store errors or missing run rows.
            std::fs::remove_dir_all(&workspace.work).unwrap();
        } else {
            gate.release();
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while worker.0.is_alive().unwrap() {
            assert!(
                Instant::now() < deadline,
                "detached worker {pid} survived fixture teardown ({teardown})"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn fixture_worker_pid(workspace: &McpWorkspace, run_id: &str) -> u32 {
    let mut pid = None;
    test_env::wait_until("the fixture drain worker to record a live pid", || {
        pid = shown_worker_pid(workspace, run_id)
            .filter(|pid| orbit_common::process::identity::process_is_alive(*pid));
        pid.is_some()
    });
    pid.expect("wait_until only returns after the worker pid is live")
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn shown_worker_pid(workspace: &McpWorkspace, run_id: &str) -> Option<u32> {
    let output = McpWorkspace::orbit_command(&workspace.work, &workspace.home)
        .args(["run", "show", run_id, "--json"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let shown: Value = serde_json::from_slice(&output.stdout).ok()?;
    u32::try_from(shown["run"]["pid"].as_u64()?).ok()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn fixture_pipeline_workers(workspace: &McpWorkspace) -> Vec<u32> {
    worker_pids()
        .into_iter()
        .filter(|pid| cwd_is_in_fixture(workspace, *pid))
        .collect()
}

#[cfg(target_os = "linux")]
fn worker_pids() -> Vec<u32> {
    let mut pids = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return pids;
    };
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
            continue;
        };
        if cmdline
            .split(|byte| *byte == 0)
            .any(|arg| arg == b"run-pipeline-worker")
        {
            pids.push(pid);
        }
    }
    pids
}

#[cfg(target_os = "macos")]
fn worker_pids() -> Vec<u32> {
    let Ok(output) = std::process::Command::new("pgrep")
        .args(["-f", "run-pipeline-worker"])
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn cwd_is_in_fixture(workspace: &McpWorkspace, pid: u32) -> bool {
    let Some(cwd) = process_cwd(pid) else {
        return false;
    };
    [workspace.work.as_path(), workspace.home.as_path()]
        .into_iter()
        .any(|root| path_is_under(&cwd, root))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn path_is_under(path: &Path, root: &Path) -> bool {
    if path.starts_with(root) {
        return true;
    }
    match (path.canonicalize(), root.canonicalize()) {
        (Ok(path), Ok(root)) => path.starts_with(root),
        _ => false,
    }
}

#[cfg(target_os = "linux")]
fn process_cwd(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

#[cfg(target_os = "macos")]
fn process_cwd(pid: u32) -> Option<PathBuf> {
    let output = std::process::Command::new("lsof")
        .args(["-a", "-p", &pid.to_string(), "-d", "cwd", "-Fn"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| {
            line.strip_prefix('n')
                .map(|path| PathBuf::from(path.trim()))
        })
}

/// A top-level `orbit_pipeline_invoke` with explicit input resolves the job
/// through the catalog and refuses `kind: subroutine` with the message
/// `orbit run job` gives; an unknown name fails with the catalog's not-found.
#[test]
fn explicit_input_invoke_refuses_subroutine_jobs_like_the_cli() {
    isolated_scenario!(explicit_input_invoke_refuses_subroutine_jobs_like_the_cli);
    let workspace = McpWorkspace::init();
    let jobs = workspace.home.join(".orbit/resources/jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    std::fs::write(
        jobs.join("sub-fixture.yaml"),
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: sub-fixture\nspec:\n  state: enabled\n  kind: subroutine\n  steps:\n    - id: first\n      spec:\n        type: deterministic\n        action: sleep\n        config: {}\n",
    )
    .unwrap();

    let cli = workspace.run(&["run", "job", "sub-fixture", "--json"]);
    assert!(!cli.status.success(), "{cli:?}");
    let cli_text =
        String::from_utf8_lossy(&cli.stderr).to_string() + &String::from_utf8_lossy(&cli.stdout);
    assert!(
        cli_text.contains("declares `kind: subroutine` and cannot be run directly"),
        "{cli_text}"
    );

    let mut client = workspace.serve_with_args(&["--operator", "--toolset", "pipelines"]);
    let refused = client.call_tool_err(
        "orbit_pipeline_invoke",
        json!({"job_name": "sub-fixture", "input": {}, "priority": "high"}),
    );
    assert_eq!(refused["code"], "invalid_input", "{refused}");
    assert!(
        refused["message"]
            .as_str()
            .unwrap_or_default()
            .contains("declares `kind: subroutine` and cannot be run directly"),
        "{refused}"
    );
    let unknown = client.call_tool_err(
        "orbit_pipeline_invoke",
        json!({"job_name": "no-such-job", "input": {}}),
    );
    assert_eq!(unknown["code"], "not_found", "{unknown}");
}

/// With distinct workspace and global definitions of one name, an explicit
/// top-level invoke judges the definition execution loads (global first),
/// not the one the catalog display prefers (workspace first), in both
/// kind orders.
#[test]
fn explicit_input_invoke_judges_the_definition_execution_loads() {
    isolated_scenario!(explicit_input_invoke_judges_the_definition_execution_loads);
    let job = |name: &str, kind: &str| {
        format!(
            "schemaVersion: 2\nkind: Job\nmetadata:\n  name: {name}\nspec:\n  state: enabled\n  kind: {kind}\n  steps:\n    - id: first\n      spec:\n        type: deterministic\n        action: sleep\n        config: {{}}\n"
        )
    };
    let workspace = McpWorkspace::init();
    let global_jobs = workspace.home.join(".orbit/resources/jobs");
    let workspace_jobs = workspace.work.join(".orbit/resources/jobs");
    assert_ne!(global_jobs, workspace_jobs);
    std::fs::create_dir_all(&global_jobs).unwrap();
    std::fs::create_dir_all(&workspace_jobs).unwrap();
    // Display prefers the workspace subroutine; execution loads the global
    // workflow, so the invoke is admitted.
    std::fs::write(global_jobs.join("probe.yaml"), job("probe", "workflow")).unwrap();
    std::fs::write(
        workspace_jobs.join("probe.yaml"),
        job("probe", "subroutine"),
    )
    .unwrap();
    // The swapped kinds: execution loads the global subroutine.
    std::fs::write(global_jobs.join("swap.yaml"), job("swap", "subroutine")).unwrap();
    std::fs::write(workspace_jobs.join("swap.yaml"), job("swap", "workflow")).unwrap();

    let mut client = workspace.serve_with_args(&["--operator", "--toolset", "pipelines,runs"]);
    let admitted = client.call_tool_ok(
        "orbit_pipeline_invoke",
        json!({"job_name": "probe", "input": {}, "priority": "high"}),
    );
    let run_id = admitted["run_id"].as_str().expect("run id").to_string();
    wait_for_run(&mut client, &run_id);

    let refused = client.call_tool_err(
        "orbit_pipeline_invoke",
        json!({"job_name": "swap", "input": {}, "priority": "high"}),
    );
    assert_eq!(refused["code"], "invalid_input", "{refused}");
    assert!(
        refused["message"]
            .as_str()
            .unwrap_or_default()
            .contains("declares `kind: subroutine` and cannot be run directly"),
        "{refused}"
    );
    let unknown = client.call_tool_err(
        "orbit_pipeline_invoke",
        json!({"job_name": "no-such-job", "input": {}}),
    );
    assert_eq!(unknown["code"], "not_found", "{unknown}");
}

#[test]
fn stdio_decision_list_refuses_blank_csv_and_array_filters() {
    let workspace = McpWorkspace::init();
    let selector = workspace.work.to_str().unwrap();
    let config_path = workspace.work.join(".orbit/config.toml");
    let mut config = std::fs::read_to_string(&config_path).unwrap_or_default();
    config.push_str("\n[crews.dk]\nkind = \"human\"\n");
    std::fs::write(&config_path, config).unwrap();

    let mut client = workspace.serve_with_args(&["--operator"]);
    let task = client.call_tool_ok(
        "orbit_task_add",
        json!({
            "workspace": selector,
            "title": "Confirm filter parity",
            "description": "Disposable decision filter fixture",
            "complexity": "low",
            "crew": "dk",
            "model": "codex",
        }),
    );
    let task_id = task["id"].as_str().unwrap();
    let raised = client.call_tool_ok(
        "orbit_decision",
        json!({
            "action": "raise",
            "workspace": selector,
            "model": "codex",
            "task_id": task_id,
            "question": "Keep strict filter parsing?",
            "options": [
                {
                    "label": "Yes",
                    "consequence": "Blank CSV entries are refused.",
                    "recommended": true,
                },
                {"label": "No", "consequence": "Keep dropping empty entries."},
            ],
        }),
    );
    let request_id = raised["id"].as_str().unwrap();

    for valid in [
        json!({"action": "list", "workspace": selector, "state": "open", "gate": "agent_request"}),
        json!({
            "action": "list",
            "workspace": selector,
            "state": "answered,open",
            "gate": "block_triage,agent_request",
        }),
        json!({
            "action": "list",
            "workspace": selector,
            "state": ["open", "answered"],
            "gate": ["agent_request", "block_triage"],
        }),
    ] {
        let listed = client.call_tool_ok("orbit_decision", valid.clone());
        assert_eq!(listed["count"], 1, "{valid}: {listed}");
        assert_eq!(listed["requests"][0]["id"], request_id, "{valid}: {listed}");
    }
    let none = client.call_tool_ok(
        "orbit_decision",
        json!({"action": "list", "workspace": selector, "gate": "block_triage"}),
    );
    assert_eq!(none["count"], 0, "{none}");

    let bad_states = [
        json!(""),
        json!(" "),
        json!(","),
        json!(" , "),
        json!("open,"),
        json!(",open"),
        json!("open,,answered"),
        json!(["open", ""]),
    ];
    let bad_gates = [
        json!(""),
        json!(" "),
        json!(","),
        json!(" , "),
        json!("agent_request,"),
        json!(",agent_request"),
        json!("agent_request,,block_triage"),
        json!(["agent_request", ""]),
    ];
    for (key, bad_values) in [("state", bad_states), ("gate", bad_gates)] {
        let expected = format!("{key} must not be empty");
        for bad in bad_values {
            let input = json!({"action": "list", "workspace": selector, key: bad});
            let error = client.call_tool_err("orbit_decision", input.clone());
            assert_eq!(error["code"], "invalid_input", "{input}: {error}");
            assert!(
                error["message"]
                    .as_str()
                    .unwrap_or_default()
                    .contains(&expected),
                "{input}: {error}"
            );
        }
    }
}
