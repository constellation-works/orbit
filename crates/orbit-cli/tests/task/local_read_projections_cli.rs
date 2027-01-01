#![allow(missing_docs)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use chrono::{DateTime, Utc};
use isolated_cli_fixture::Fixture;
use orbit_core::app::task;
use orbit_core::app::task::{FinalRecoveryCompletion, FinalRecoveryOutcome, FinalRecoveryRequest};
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::Run;
use orbit_core::runtime::context::ActorIdentity;
use orbit_core::test_support::fixture_engine::RunLifecycle;
use orbit_core::test_support::fixture_engine::TaskAutomationUpdate;
use orbit_core::test_support::fixture_engine::blocked_workflow_failure_update;
use orbit_types::task::{
    ExecutionLocation, ExternalRef, TaskComplexity, TaskHistoryEntry, TaskStatus,
};
use orbit_types::workflow::{
    FailureHandoffDecision, JobRun, JobRunState, PipelineState, TASK_PR_PIPELINE_JOB,
};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

use crate::isolated_cli_fixture;

fn local_read_projections_return_registered_keys_and_artifact_manifest() {
    let fixture = Fixture::new();
    let keys = fixture.json(&["config", "keys", "--json"]);
    let supported = keys["keys"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["key"] == "retention.audit_days")
        .unwrap();
    assert!(
        supported["description"]
            .as_str()
            .is_some_and(|value| !value.is_empty())
    );
    fixture
        .command(&["config", "set", "--global", "retention.audit_days", "45"])
        .assert()
        .success();
    assert_eq!(
        fixture.json(&["config", "get", "retention.audit_days", "--json"])["value"],
        45
    );

    let tasks = fixture.json(&["task", "list", "--json"]);
    let id = tasks.as_array().unwrap()[0]["id"].as_str().unwrap();
    let source = fixture.repo.join("report.txt");
    fs::write(&source, "fixture artifact\n").unwrap();
    let stored = fixture.json(&[
        "task",
        "artifact",
        "put",
        id,
        source.to_str().unwrap(),
        "--path",
        "reports/fixture.txt",
        "--json",
    ]);
    let before = fixture.json(&["task", "show", id, "--json"]);
    let manifest = &before["artifacts"];
    assert_eq!(manifest[0]["path"], stored["artifacts"][0]["path"]);
    assert_eq!(
        manifest[0]["media_type"],
        stored["artifacts"][0]["media_type"]
    );
    assert_eq!(
        manifest[0]["created_by"],
        stored["artifacts"][0]["created_by"]
    );
    assert_eq!(
        manifest[0]["size_bytes"],
        stored["artifacts"][0]["size_bytes"]
    );
    assert_eq!(manifest.as_array().unwrap().len(), 1);
    assert_eq!(manifest[0]["path"], "reports/fixture.txt");
    assert_eq!(manifest[0]["size_bytes"], 17);
    assert_eq!(fixture.json(&["task", "show", id, "--json"]), before);
}

fn task_show_formats_status_history_and_short_utc_timestamps_without_changing_json() {
    let fixture = Fixture::new();
    let id = fixture.json(&["task", "list", "--json"])[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap());
    let _authority = orbit_common::test_env::unset(
        orbit_common::test_env::INHERITED_AUTHORITY_ENV
            .iter()
            .copied(),
    );
    let runtime = orbit_core::runtime::with_actor(
        orbit_core::composition::from_roots(&fixture.root, workspace_root).unwrap(),
        ActorIdentity::human("history-fixture"),
    );
    let note = json!({
        "summary": "Choose the delivery route",
        "operation_id": "secret-operation-id",
        "binding": {"digest": "sha256:secret-digest"},
        "answers": ["a".repeat(4000)],
    })
    .to_string();
    let entry = |event: &str, note: &str| TaskHistoryEntry {
        actor: None,
        at: Utc::now(),
        by: "system".into(),
        event: event.into(),
        note: Some(note.into()),
        from_status: None,
        to_status: None,
        operation_id: None,
        decision: None,
        surface: None,
        caller: None,
    };
    // A fixed past year pins the cross-year short form and the full UTC machine value.
    let dated = TaskHistoryEntry {
        actor: None,
        at: "2020-03-04T05:06:07Z".parse::<DateTime<Utc>>().unwrap(),
        ..entry("fixture_dated_event", "dated note")
    };
    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(&id, TaskAutomationUpdate {
        append_history: vec![entry("decision_requested", &note), entry("resident_action", r#"{"tool":"orbit.task.show","phase":"started","input_digest":"sha256:secret-digest","key":"secret-operation-id"}"#), entry("fixture_event", "ordinary note")],
        ..Default::default()
    }).unwrap();
    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &id,
            TaskAutomationUpdate {
                append_history: vec![dated],
                ..Default::default()
            },
        )
        .unwrap();
    let changed = fixture.json(&["task", "update", &id, "--status", "backlog", "--json"]);
    assert!(changed["history"].as_array().unwrap().iter().any(|entry| {
        entry["event"] == "proposal_approved"
            && entry["from_status"] == "proposed"
            && entry["to_status"] == "backlog"
    }));
    fixture.json(&[
        "task",
        "update",
        &id,
        "--comment",
        "timestamp comment",
        "--json",
    ]);

    let before = fixture
        .command(&["task", "show", &id, "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let human = fixture
        .command(&["task", "show", &id])
        .env("NO_COLOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let human = String::from_utf8(human).unwrap();
    let line = human
        .lines()
        .find(|line| line.contains("decision_requested"))
        .unwrap();
    assert!(line.chars().count() <= 160, "{line}");
    assert!(line.contains("Choose the delivery route"), "{line}");
    assert!(
        !line.contains("sha256") && !line.contains("secret-operation-id"),
        "{line}"
    );
    assert!(
        human
            .lines()
            .any(|line| line.contains("fixture_event (ordinary note)")),
        "{human}"
    );
    let history = fixture.json(&["task", "show", &id, "--field", "history", "--json"]);
    assert!(
        history
            .to_string()
            .contains(&serde_json::to_string(&note).unwrap()),
        "{history}"
    );
    assert!(
        history.as_array().unwrap().iter().any(|entry| {
            entry["event"] == "fixture_dated_event" && entry["at"] == "2020-03-04T05:06:07Z"
        }),
        "{history}"
    );
    let field = fixture
        .command(&["task", "show", &id, "--field", "history"])
        .env("NO_COLOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let field = String::from_utf8(field).unwrap();
    assert!(
        field.lines().any(|line| line.contains("decision_requested")
            && line.chars().count() <= 160
            && !line.contains("sha256")),
        "{field}"
    );
    assert!(human.contains("proposal_approved"), "{human}");
    assert!(human.contains("timestamp comment"), "{human}");
    for label in ["Created: ", "Updated: "] {
        let stamp = human
            .lines()
            .find_map(|line| line.strip_prefix(label))
            .unwrap_or_else(|| panic!("no {label}line: {human}"));
        assert!(is_short_utc(stamp), "{label}{stamp}");
    }
    let mut bracketed = 0;
    for line in human.lines() {
        if let Some(rest) = line.trim_start().strip_prefix('[')
            && let Some((stamp, _)) = rest.split_once(']')
        {
            bracketed += 1;
            assert!(is_short_utc(stamp), "history stamp: {line}");
        }
    }
    assert!(bracketed > 0, "{human}");
    assert!(
        human.lines().any(|line| {
            line.contains("[2020-03-04 05:06]") && line.contains("fixture_dated_event")
        }),
        "{human}"
    );
    // Machine output keeps the full RFC 3339 UTC value.
    let json = serde_json::from_slice::<serde_json::Value>(&before).unwrap();
    for field in ["created_at", "updated_at"] {
        let stamp = json[field].as_str().unwrap();
        assert!(
            stamp.contains('T') && !stamp.contains(' '),
            "{field}: {stamp}"
        );
        assert!(
            chrono::DateTime::parse_from_rfc3339(stamp).is_ok(),
            "{stamp}"
        );
    }

    let after = fixture
        .command(&["task", "show", &id, "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert_eq!(
        before, after,
        "human rendering must leave the JSON bytes unchanged"
    );
}

#[test]
fn task_show_summarizes_active_run_and_limits_artifacts() {
    if crate::isolated_test::run_in_child(
        "local_read_projections_cli::task_show_summarizes_active_run_and_limits_artifacts",
    ) {
        return;
    }

    let fixture = Fixture::new();
    let shown_workspace = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown_workspace["orbit_root"].as_str().unwrap());
    let run_id = "jrun-show-summary";
    let now = Utc::now();
    let pid = std::process::id();
    let id = {
        let _authority = orbit_common::test_env::unset(
            orbit_common::test_env::INHERITED_AUTHORITY_ENV
                .iter()
                .copied(),
        );
        let runtime = orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(&fixture.root, workspace_root).unwrap(),
            ActorIdentity::human("task-show-fixture"),
        );
        let run = JobRun {
            build: None,
            run_id: run_id.into(),
            job_id: "local-run-fixture".into(),
            attempt: 1,
            state: JobRunState::Running,
            scheduled_at: now,
            created_at: now,
            started_at: Some(now),
            finished_at: None,
            duration_ms: None,
            pid: Some(pid),
            pid_start_time: orbit_common::process::identity::process_start_identity_token(pid),
            input: None,
            retry_source_run_id: None,
            knowledge_metrics: None,
            resolved_crew: None,
            crew_model: None,
            steps: Vec::new(),
            executed_on: Some(ExecutionLocation {
                machine_id: "machine-show-fixture".into(),
                machine_name: Some("show-fixture-host".into()),
            }),
        };
        runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .write(|tx| {
                tx.job_run()
                    .put(&runtime.base().workspace_id().unwrap(), &run, None)
            })
            .unwrap();
        let task = task::add_task(
            &runtime,
            TaskAddParams {
                title: "Run summary fixture".into(),
                acceptance_criteria: vec!["Show the active run".into()],
                complexity: TaskComplexity::Low,
                status: Some(TaskStatus::InProgress),
                external_refs: vec![ExternalRef::github_pr("42").unwrap()],
                ..Default::default()
            },
        )
        .unwrap();
        task::update_task_as_human(
            &runtime,
            &task.id.to_string(),
            TaskUpdateParams {
                pr_status: Some(Some("approve".into())),
                ..Default::default()
            },
            "task-show-fixture".into(),
        )
        .unwrap();
        orbit_core::test_support::EngineHost::new(&runtime)
            .apply_task_automation_update(
                &task.id.to_string(),
                TaskAutomationUpdate {
                    job_run_id: Some(run_id.into()),
                    ..Default::default()
                },
            )
            .unwrap();
        task.id.to_string()
    };

    let source = fixture.repo.join("show-summary.txt");
    for index in 0..7 {
        fs::write(&source, format!("artifact {index}\n")).unwrap();
        let source_path = source.to_str().unwrap();
        let artifact_path = format!("reports/show-summary-{index}.txt");
        fixture
            .command(&[
                "task",
                "artifact",
                "put",
                &id,
                source_path,
                "--path",
                &artifact_path,
            ])
            .assert()
            .success();
    }

    let json_before = fixture.json(&["task", "show", &id, "--json"]);
    assert_eq!(json_before["job_run_id"], run_id);
    assert_eq!(json_before["pr_status"], "approve");
    assert_eq!(json_before["artifacts"].as_array().unwrap().len(), 7);
    assert_eq!(
        json_before["artifacts"][6]["path"],
        "reports/show-summary-6.txt"
    );

    let plain = fixture
        .command(&["task", "show", &id])
        .env("NO_COLOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let plain = String::from_utf8(plain).unwrap();
    assert!(
        plain.contains("Run: jrun-show-summary on show-fixture-host (running)"),
        "{plain}"
    );
    assert!(plain.contains("PR: #42 (approve)"));
    assert!(!plain.contains("PR Status:"));
    assert!(!plain.contains("github-pr: 42"));
    assert!(plain.contains("Artifacts: 7 total (showing first 5)"));
    let artifact_lines = plain
        .lines()
        .filter(|line| line.starts_with("  - reports/show-summary-"))
        .collect::<Vec<_>>();
    assert_eq!(artifact_lines.len(), 5, "{plain}");
    for index in 0..5 {
        assert!(plain.contains(&format!("reports/show-summary-{index}.txt")));
    }
    assert!(!plain.contains("reports/show-summary-5.txt"));
    assert!(!plain.contains("reports/show-summary-6.txt"));

    let fields = fixture
        .command(&[
            "task",
            "show",
            &id,
            "--fields",
            "job_run_id,job_run_machine,external_refs,pr_status",
        ])
        .env("NO_COLOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let fields = String::from_utf8(fields).unwrap();
    assert!(fields.contains("Field: job_run_id\njrun-show-summary"));
    assert!(fields.contains("Field: pr_status\napprove"));
    assert!(!fields.contains("Run:"));
    assert!(!fields.contains("PR: #42"));
    assert_eq!(
        fixture.json(&["task", "show", &id, "--json"]),
        json_before,
        "text and --fields rendering must not mutate the JSON projection"
    );
}

/// `orbit task show --json` and `task list --json` serve the same task JSON as
/// the tool host's `orbit.task.show` and `orbit.task.list`: one base
/// projection (including `job_run_machine`) and, for the full record, the same
/// sidecars, artifact manifest and crew enrichment. A tool-host write response
/// keeps the base record without the sidecars.
fn task_show_and_list_json_match_the_tool_host_projection() {
    let fixture = Fixture::new();
    let id = fixture.json(&["task", "list", "--json"])[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let dependency = fixture.json(&[
        "task",
        "add",
        "--title",
        "Parity dependency",
        "--complexity",
        "low",
        "--acceptance-criteria",
        "Exist",
        "--json",
    ])["id"]
        .as_str()
        .unwrap()
        .to_string();
    let update = serde_json::json!({"id": id, "dependencies": [dependency]}).to_string();
    let written = fixture.json(&[
        "tool",
        "run",
        "orbit.task.update",
        "--full",
        "--input",
        &update,
    ]);
    for sidecar in ["comments", "history", "artifacts", "review"] {
        assert!(
            written.get(sidecar).is_none(),
            "a write response omits `{sidecar}`: {written}"
        );
    }
    assert!(written.as_object().unwrap().contains_key("job_run_machine"));
    let source = fixture.repo.join("parity.txt");
    fs::write(&source, "parity artifact\n").unwrap();
    fixture
        .command(&[
            "task",
            "artifact",
            "put",
            &id,
            source.to_str().unwrap(),
            "--path",
            "reports/parity.txt",
        ])
        .assert()
        .success();

    // `workspace` is lookup-owner metadata both CLI paths attach; not task data.
    let without_workspace = |mut doc: serde_json::Value| {
        doc.as_object_mut().unwrap().remove("workspace");
        doc
    };
    let shown = without_workspace(fixture.json(&["task", "show", &id, "--json"]));
    let input = serde_json::json!({"id": id}).to_string();
    let tool_shown = without_workspace(fixture.json(&[
        "tool",
        "run",
        "orbit.task.show",
        "--full",
        "--input",
        &input,
    ]));
    assert_eq!(shown, tool_shown, "CLI and tool host serve one task record");
    assert_eq!(shown["job_run_machine"], serde_json::Value::Null);
    assert_eq!(
        shown["resolved_dependencies"],
        serde_json::json!([format!("{dependency} [proposed]")])
    );
    assert_eq!(shown["artifacts"][0]["path"], "reports/parity.txt");
    assert_eq!(shown["artifacts"][0]["size_bytes"], 16);
    assert!(shown["artifacts"][0]["sha256"].is_string());

    let listed = fixture.json(&["task", "list", "--json"]);
    let tool_listed = fixture.json(&["tool", "run", "orbit.task.list", "--full", "--input", "{}"]);
    let by_id = |rows: &serde_json::Value| {
        rows.as_array()
            .unwrap()
            .iter()
            .map(|row| (row["id"].as_str().unwrap().to_string(), row.clone()))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    assert_eq!(
        by_id(&listed),
        by_id(&tool_listed["tasks"]),
        "CLI and tool host list the same rows"
    );
    for row in listed.as_array().unwrap() {
        assert!(
            row.as_object().unwrap().contains_key("job_run_machine"),
            "every list row carries job_run_machine: {row}"
        );
    }
}

/// A run-blocked task with an escalation recorded without another status change.
fn block_with_final_recovery(runtime: &Run, repo: &Path, id: &str, run_id: &str) {
    orbit_core::test_support::EngineHost::new(runtime)
        .apply_task_automation_update(
            id,
            TaskAutomationUpdate {
                job_run_id: Some(run_id.into()),
                ..blocked_workflow_failure_update(
                    "task_pr_pipeline",
                    run_id,
                    Some("STEP_FAILED"),
                    Some("step `implement` completed with success=false"),
                )
            },
        )
        .unwrap();
    let task = task::get_task(runtime.stored(), id).unwrap();
    let observed = task::final_recovery_revision(runtime.stored(), &task).unwrap();
    let outcome = task::apply_final_recovery(
        runtime,
        &FinalRecoveryRequest {
            task_id: id.to_string(),
            run_id: run_id.to_string(),
            observed,
            repo_root: repo.to_path_buf(),
            base_ref: "main".into(),
            completion: FinalRecoveryCompletion::Review,
            requeue_bound: Default::default(),
        },
        Some(&json!({
            "decision": "escalate",
            "diagnosis": "the failure needs an operator",
            "human_action": "move the task back to backlog after fixing the cause",
        })),
    )
    .unwrap();
    assert_eq!(outcome, FinalRecoveryOutcome::Escalated { reason: None });
}

fn guidance_lines(id: &str, run_id: &str, at: &str, now: DateTime<Utc>) -> (String, String) {
    use chrono::Datelike;
    let at = DateTime::parse_from_rfc3339(at)
        .unwrap()
        .with_timezone(&Utc);
    let formatted = if at.date_naive() == now.date_naive() {
        at.format("%H:%M").to_string()
    } else if at.year() == now.year() {
        at.format("%m-%d %H:%M").to_string()
    } else {
        at.format("%Y-%m-%d %H:%M").to_string()
    };
    (
        format!(
            "Next: move the task back to backlog with `orbit task update {id} --status backlog` to run it again"
        ),
        format!("Final Recovery: escalate (escalated) by run {run_id} at {formatted}"),
    )
}

/// Local `orbit task show` text, its `--json`, and `orbit.task.show` carry the
/// same blocked guidance. List rows omit it. A task with neither key prints
/// neither line.
fn task_show_prints_blocked_guidance_on_cli_and_tool() {
    let fixture = Fixture::new();
    let blocked = fixture.json(&["task", "list", "--json"])[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let plain = fixture.json(&[
        "task",
        "add",
        "--title",
        "Plain show",
        "--complexity",
        "low",
        "--acceptance-criteria",
        "Stay quiet",
        "--json",
    ])["id"]
        .as_str()
        .unwrap()
        .to_string();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap());
    let run_id = "jrun-show-guidance";
    // A managed run exports worker authority. The fixture runtime must not
    // inherit it: the marker fails construction when this temp root has no
    // binding, and the other variables would point the write at the live store.
    {
        let _authority = orbit_common::test_env::unset(
            orbit_common::test_env::INHERITED_AUTHORITY_ENV
                .iter()
                .copied(),
        );
        let runtime = orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(&fixture.root, workspace_root).unwrap(),
            ActorIdentity::human("show-guidance-fixture"),
        );
        block_with_final_recovery(&runtime, &fixture.repo, &blocked, run_id);
    }

    let without_workspace = |mut doc: Value| {
        doc.as_object_mut().unwrap().remove("workspace");
        doc
    };
    let cli = without_workspace(fixture.json(&["task", "show", &blocked, "--json"]));
    let input = json!({"id": blocked}).to_string();
    let tool = without_workspace(fixture.json(&[
        "tool",
        "run",
        "orbit.task.show",
        "--full",
        "--input",
        &input,
    ]));
    assert_eq!(cli, tool, "CLI and tool host serve one show record");
    assert_eq!(
        cli["next_step"],
        json!({
            "run_id": run_id,
            "resume_command": null,
            "requeue_command": format!("orbit task update {blocked} --status backlog"),
            "requeue": {
                "tool": "orbit.task.update",
                "input": {"id": blocked, "status": "backlog"},
            },
        })
    );
    assert_eq!(cli["final_recovery"]["run_id"], run_id);
    assert_eq!(cli["final_recovery"]["decision"], "escalate");
    assert_eq!(cli["final_recovery"]["outcome"], "escalated");
    assert!(cli["final_recovery"]["at"].as_str().unwrap().contains('T'));
    for extra in ["status_transitions", "job_run_navigable"] {
        assert!(
            cli.get(extra).is_none(),
            "the tool show does not add dashboard extra `{extra}`"
        );
    }

    let before = Utc::now();
    let human = fixture
        .command(&["task", "show", &blocked])
        .env("NO_COLOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let after = Utc::now();
    let human = String::from_utf8(human).unwrap();
    let raw_at = cli["final_recovery"]["at"].as_str().unwrap();
    let (next_line, recovery_before) = guidance_lines(&blocked, run_id, raw_at, before);
    let (_, recovery_after) = guidance_lines(&blocked, run_id, raw_at, after);
    assert!(
        human.lines().any(|line| line == next_line),
        "local show Next: line:\n{human}"
    );
    assert!(
        human
            .lines()
            .any(|line| line == recovery_before || line == recovery_after),
        "local show Final Recovery: line:\n{human}"
    );

    let quiet = fixture
        .command(&["task", "show", &plain])
        .env("NO_COLOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let quiet = String::from_utf8(quiet).unwrap();
    assert!(
        !quiet.lines().any(|line| line.starts_with("Next:")),
        "an unblocked task prints no Next: line:\n{quiet}"
    );
    assert!(
        !quiet
            .lines()
            .any(|line| line.starts_with("Final Recovery:")),
        "a task with no decision prints no Final Recovery: line:\n{quiet}"
    );
    let quiet_json = fixture.json(&["task", "show", &plain, "--json"]);
    assert!(quiet_json.get("next_step").is_none());
    assert!(quiet_json.get("final_recovery").is_none());

    let listed = fixture.json(&["task", "list", "--json"]);
    let tool_listed = fixture.json(&["tool", "run", "orbit.task.list", "--full", "--input", "{}"]);
    for rows in [
        listed.as_array().unwrap(),
        tool_listed["tasks"].as_array().unwrap(),
    ] {
        let row = rows.iter().find(|row| row["id"] == blocked).unwrap();
        assert!(
            row.get("next_step").is_none() && row.get("final_recovery").is_none(),
            "a list row omits show guidance: {row}"
        );
    }
}

/// [ORB-17401] An object-valued single-field `orbit.task.show` projection keeps
/// its value under an explicit `--fields`, as scalar, array and multi-field
/// projections already do. An ordinary record filtered by `--fields` stays a
/// keyed selection, and `terminal` keeps its own key.
fn task_show_object_field_projection_keeps_its_value_under_fields() {
    let fixture = Fixture::new();
    let id = fixture.json(&[
        "task",
        "add",
        "--title",
        "Object projection",
        "--complexity",
        "low",
        "--acceptance-criteria",
        "Keep readiness",
        "--json",
    ])["id"]
        .as_str()
        .unwrap()
        .to_string();

    let field = json!({"id": id, "field": "readiness"}).to_string();
    let proposed_readiness = fixture.json(&["task", "show", &id, "--json"])["readiness"].clone();
    assert!(
        proposed_readiness.is_object(),
        "a proposed task carries a readiness object: {proposed_readiness}"
    );
    assert_eq!(
        fixture.json(&[
            "tool",
            "run",
            "orbit.task.show",
            "--input",
            &field,
            "--fields",
            "readiness",
        ]),
        json!({ "readiness": proposed_readiness }),
        "a proposed readiness object survives its single-field projection"
    );

    fixture.json(&["task", "update", &id, "--status", "backlog", "--json"]);
    let backlog_readiness = fixture.json(&["task", "show", &id, "--json"])["readiness"].clone();
    assert!(
        backlog_readiness.is_object(),
        "a backlog task carries a readiness object: {backlog_readiness}"
    );
    assert_eq!(
        fixture.json(&[
            "tool",
            "run",
            "orbit.task.show",
            "--input",
            &field,
            "--fields",
            "readiness",
        ]),
        json!({ "readiness": backlog_readiness }),
        "a backlog readiness object survives its single-field projection"
    );

    let title = json!({"id": id, "field": "title"}).to_string();
    assert_eq!(
        fixture.json(&[
            "tool",
            "run",
            "orbit.task.show",
            "--input",
            &title,
            "--fields",
            "title",
        ]),
        json!({ "title": "Object projection" }),
        "a scalar single-field projection"
    );
    let criteria = json!({"id": id, "field": "acceptance_criteria"}).to_string();
    assert_eq!(
        fixture.json(&[
            "tool",
            "run",
            "orbit.task.show",
            "--input",
            &criteria,
            "--fields",
            "acceptance_criteria",
        ]),
        json!({ "acceptance_criteria": ["Keep readiness"] }),
        "an array single-field projection"
    );
    let pair = json!({"id": id, "fields": ["title", "readiness"]}).to_string();
    assert_eq!(
        fixture.json(&[
            "tool",
            "run",
            "orbit.task.show",
            "--input",
            &pair,
            "--fields",
            "title,readiness",
        ]),
        json!({ "title": "Object projection", "readiness": backlog_readiness }),
        "a multi-field projection is already keyed"
    );
    let record = json!({"id": id}).to_string();
    assert_eq!(
        fixture.json(&[
            "tool",
            "run",
            "orbit.task.show",
            "--input",
            &record,
            "--fields",
            "readiness",
        ]),
        json!({ "readiness": backlog_readiness }),
        "an ordinary record filtered by --fields stays a keyed selection"
    );
    let terminal = json!({"id": id, "field": "terminal"}).to_string();
    assert_eq!(
        fixture.json(&[
            "tool",
            "run",
            "orbit.task.show",
            "--input",
            &terminal,
            "--fields",
            "terminal",
        ]),
        json!({ "terminal": false }),
        "terminal keeps its own key"
    );
}

#[test]
fn local_read_projection_contracts() {
    if crate::isolated_test::run_in_child(
        "local_read_projections_cli::local_read_projection_contracts",
    ) {
        return;
    }
    for (name, check) in [
        (
            "local_read_projections_return_registered_keys_and_artifact_manifest",
            local_read_projections_return_registered_keys_and_artifact_manifest as fn(),
        ),
        (
            "task_show_formats_status_history_and_short_utc_timestamps_without_changing_json",
            task_show_formats_status_history_and_short_utc_timestamps_without_changing_json
                as fn(),
        ),
        (
            "task_show_and_list_json_match_the_tool_host_projection",
            task_show_and_list_json_match_the_tool_host_projection as fn(),
        ),
        (
            "task_show_prints_blocked_guidance_on_cli_and_tool",
            task_show_prints_blocked_guidance_on_cli_and_tool as fn(),
        ),
        (
            "task_show_object_field_projection_keeps_its_value_under_fields",
            task_show_object_field_projection_keeps_its_value_under_fields as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
        orbit_common::test_env::record_scenario_pass(name);
    }
}

/// A retry-exhaustion note keeps its classification and attempt count only as
/// JSON fields; the text history line must still name them.
#[test]
fn task_show_text_names_retry_exhaustion_classification_and_attempts() {
    if crate::isolated_test::run_in_child(
        "local_read_projections_cli::task_show_text_names_retry_exhaustion_classification_and_attempts",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let id = fixture.json(&["task", "list", "--json"])[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap());
    let _authority = orbit_common::test_env::unset(
        orbit_common::test_env::INHERITED_AUTHORITY_ENV
            .iter()
            .copied(),
    );
    let runtime = orbit_core::runtime::with_actor(
        orbit_core::composition::from_roots(&fixture.root, workspace_root).unwrap(),
        ActorIdentity::human("retry-readout-fixture"),
    );
    let note = json!({
        "head": "0123456789abcdef0123456789abcdef01234567",
        "pr_number": 7,
        "classification": "transient",
        "attempts": 3,
        "reason": "fixture budget spent",
    })
    .to_string();
    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &id,
            TaskAutomationUpdate {
                append_history: vec![TaskHistoryEntry {
                    actor: None,
                    at: Utc::now(),
                    by: "system".into(),
                    event: "ci_infrastructure_retry_exhausted".into(),
                    note: Some(note),
                    from_status: None,
                    to_status: None,
                    operation_id: None,
                    decision: None,
                    surface: None,
                    caller: None,
                }],
                ..Default::default()
            },
        )
        .unwrap();
    let human = fixture
        .command(&["task", "show", &id])
        .env("NO_COLOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let human = String::from_utf8(human).unwrap();
    let line = human
        .lines()
        .find(|line| line.contains("ci_infrastructure_retry_exhausted"))
        .unwrap();
    assert!(
        line.contains("classification=transient") && line.contains("attempts=3"),
        "{human}"
    );
}

/// The public show record explains the current block, including an escalation
/// recorded while the task was already blocked, without leaking stale reasons.
#[test]
fn task_show_explains_latest_block() {
    if crate::isolated_test::run_in_child(
        "local_read_projections_cli::task_show_explains_latest_block",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let id = fixture.json(&["task", "list", "--json"])[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap());
    let _authority = orbit_common::test_env::unset(
        orbit_common::test_env::INHERITED_AUTHORITY_ENV
            .iter()
            .copied(),
    );
    let runtime = orbit_core::runtime::with_actor(
        orbit_core::composition::from_roots(&fixture.root, workspace_root).unwrap(),
        ActorIdentity::human("block-readout-fixture"),
    );
    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &id,
            blocked_workflow_failure_update(
                "ship",
                "jrun-first-block",
                Some("STEP_FAILED"),
                Some("Required check failed"),
            ),
        )
        .unwrap();
    let failed = fixture.json(&["task", "show", &id, "--json"]);
    assert_eq!(failed["block"]["reason"], "Required check failed");
    assert_eq!(failed["block"]["cause"], "run");
    assert_eq!(failed["block"]["run_id"], "jrun-first-block");
    assert!(failed["block"]["at"].as_str().is_some());

    block_with_final_recovery(&runtime, &fixture.repo, &id, "jrun-latest-escalation");
    let escalated = fixture.json(&["task", "show", &id, "--json"]);
    assert_eq!(
        escalated["block"]["reason"],
        "final recovery (run_id=jrun-latest-escalation) escalated: the failure needs an operator"
    );
    assert_eq!(
        escalated["block"]["next_action"],
        "move the task back to backlog after fixing the cause"
    );
    assert_eq!(escalated["block"]["run_id"], "jrun-latest-escalation");
    assert_eq!(escalated["next_step"]["run_id"], "jrun-latest-escalation");
    assert_eq!(escalated["block"]["at"], escalated["final_recovery"]["at"]);
    let index = escalated["block"]["comment_index"].as_u64().unwrap() as usize;
    let message = escalated["comments"][index]["message"].as_str().unwrap();
    assert!(
        message.ends_with("Next step: move the task back to backlog after fixing the cause")
            && message.lines().count() == 2,
        "the comment says the next step in one line: {message}"
    );
    assert_eq!(
        escalated,
        fixture.json(&["task", "show", &id, "--json"]),
        "show is read-only"
    );
    let input = json!({"id": id}).to_string();
    assert_eq!(
        escalated["block"],
        fixture.json(&[
            "tool",
            "run",
            "orbit.task.show",
            "--full",
            "--input",
            &input
        ])["block"]
    );

    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &id,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .unwrap();
    let queued = fixture.json(&["task", "show", &id, "--json"]);
    assert!(queued.get("block").is_none());
    assert!(queued.get("next_step").is_none());
    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &id,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Blocked),
                status_event: Some("status_changed".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let unknown = fixture.json(&["task", "show", &id, "--json"]);
    assert!(
        unknown["block"]["reason"].is_null(),
        "a newer unexplained block must not reuse the escalation"
    );
    assert!(unknown["block"]["run_id"].is_null());
    assert!(unknown["block"]["comment_index"].is_null());
}

/// [ORB-17206] An escalated block with a local run in failed, timeout or
/// interrupted state offers the resume route in `next_step`.
#[test]
fn task_show_offers_resume_for_resumable_escalated_run() {
    if crate::isolated_test::run_in_child(
        "local_read_projections_cli::task_show_offers_resume_for_resumable_escalated_run",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let id = fixture.json(&["task", "list", "--json"])[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap());
    let _authority = orbit_common::test_env::unset(
        orbit_common::test_env::INHERITED_AUTHORITY_ENV
            .iter()
            .copied(),
    );
    let runtime = orbit_core::runtime::with_actor(
        orbit_core::composition::from_roots(&fixture.root, workspace_root).unwrap(),
        ActorIdentity::human("escalation-resume-fixture"),
    );
    let run_id = "jrun-escalated-failed";
    let now = Utc::now();
    let run = JobRun {
        build: None,
        run_id: run_id.into(),
        job_id: "task_pr_pipeline".into(),
        attempt: 1,
        state: JobRunState::Failed,
        scheduled_at: now,
        created_at: now,
        started_at: Some(now),
        finished_at: Some(now),
        duration_ms: Some(1000),
        pid: None,
        pid_start_time: None,
        input: None,
        retry_source_run_id: None,
        knowledge_metrics: None,
        resolved_crew: None,
        crew_model: None,
        steps: Vec::new(),
        executed_on: None,
    };
    runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            tx.job_run()
                .put(&runtime.base().workspace_id().unwrap(), &run, None)
        })
        .unwrap();
    block_with_final_recovery(&runtime, &fixture.repo, &id, run_id);

    let cli = fixture.json(&["task", "show", &id, "--json"]);
    assert_eq!(
        cli["next_step"]["resume_command"],
        json!(format!("orbit job resume {run_id}"))
    );
    assert_eq!(
        cli["next_step"]["requeue_command"],
        format!("orbit task update {id} --status backlog")
    );
    assert_eq!(cli["next_step"]["run_id"], run_id);

    let human = fixture
        .command(&["task", "show", &id])
        .env("NO_COLOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let human = String::from_utf8(human).unwrap();
    assert!(
        human.lines().any(|line| line == format!(
            "Next: run `orbit job resume {run_id}` to retry the failed work, or move the task back to backlog with `orbit task update {id} --status backlog`"
        )),
        "resumable Next line:\n{human}"
    );

    let nonlocal_id = fixture.json(&[
        "task",
        "add",
        "--title",
        "Nonlocal escalated",
        "--complexity",
        "low",
        "--acceptance-criteria",
        "Stay unresumed",
        "--json",
    ])["id"]
        .as_str()
        .unwrap()
        .to_string();
    let nonlocal_run_id = "jrun-escalated-nonlocal";
    let nonlocal_run = JobRun {
        build: None,
        run_id: nonlocal_run_id.into(),
        job_id: "task_pr_pipeline".into(),
        attempt: 1,
        state: JobRunState::Failed,
        scheduled_at: now,
        created_at: now,
        started_at: Some(now),
        finished_at: Some(now),
        duration_ms: Some(1000),
        pid: None,
        pid_start_time: None,
        input: None,
        retry_source_run_id: None,
        knowledge_metrics: None,
        resolved_crew: None,
        crew_model: None,
        steps: Vec::new(),
        executed_on: Some(ExecutionLocation {
            machine_id: "machine-other".into(),
            machine_name: Some("other-host".into()),
        }),
    };
    runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            tx.job_run()
                .put(&runtime.base().workspace_id().unwrap(), &nonlocal_run, None)
        })
        .unwrap();
    block_with_final_recovery(&runtime, &fixture.repo, &nonlocal_id, nonlocal_run_id);
    let nonlocal_cli = fixture.json(&["task", "show", &nonlocal_id, "--json"]);
    assert_eq!(nonlocal_cli["next_step"]["resume_command"], Value::Null);
    assert_eq!(
        nonlocal_cli["next_step"]["requeue_command"],
        format!("orbit task update {nonlocal_id} --status backlog")
    );
    assert_eq!(nonlocal_cli["next_step"]["run_id"], nonlocal_run_id);
    let nonlocal_human = fixture
        .command(&["task", "show", &nonlocal_id])
        .env("NO_COLOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let nonlocal_human = String::from_utf8(nonlocal_human).unwrap();
    assert!(
        nonlocal_human.lines().any(|line| line == format!(
            "Next: move the task back to backlog with `orbit task update {nonlocal_id} --status backlog` to run it again"
        )),
        "nonlocal Next line:\n{nonlocal_human}"
    );
    assert!(
        !nonlocal_human.contains("cannot be resumed"),
        "nonlocal run must not claim it cannot be resumed:\n{nonlocal_human}"
    );

    let nonresumable_id = fixture.json(&[
        "task",
        "add",
        "--title",
        "Nonresumable escalated",
        "--complexity",
        "low",
        "--acceptance-criteria",
        "Stay unresumed",
        "--json",
    ])["id"]
        .as_str()
        .unwrap()
        .to_string();
    let nonresumable_run_id = "jrun-escalated-succeeded";
    let nonresumable_run = JobRun {
        build: None,
        run_id: nonresumable_run_id.into(),
        job_id: "task_pr_pipeline".into(),
        attempt: 1,
        state: JobRunState::Success,
        scheduled_at: now,
        created_at: now,
        started_at: Some(now),
        finished_at: Some(now),
        duration_ms: Some(1000),
        pid: None,
        pid_start_time: None,
        input: None,
        retry_source_run_id: None,
        knowledge_metrics: None,
        resolved_crew: None,
        crew_model: None,
        steps: Vec::new(),
        executed_on: None,
    };
    runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            tx.job_run().put(
                &runtime.base().workspace_id().unwrap(),
                &nonresumable_run,
                None,
            )
        })
        .unwrap();
    block_with_final_recovery(
        &runtime,
        &fixture.repo,
        &nonresumable_id,
        nonresumable_run_id,
    );
    let nonresumable_cli = fixture.json(&["task", "show", &nonresumable_id, "--json"]);
    assert_eq!(nonresumable_cli["next_step"]["resume_command"], Value::Null);
    assert_eq!(
        nonresumable_cli["next_step"]["requeue_command"],
        format!("orbit task update {nonresumable_id} --status backlog")
    );
    assert_eq!(nonresumable_cli["next_step"]["run_id"], nonresumable_run_id);
    let nonresumable_human = fixture
        .command(&["task", "show", &nonresumable_id])
        .env("NO_COLOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let nonresumable_human = String::from_utf8(nonresumable_human).unwrap();
    assert!(
        nonresumable_human.lines().any(|line| line == format!(
            "Next: move the task back to backlog with `orbit task update {nonresumable_id} --status backlog` to run it again"
        )),
        "nonresumable Next line:\n{nonresumable_human}"
    );
    assert!(
        !nonresumable_human.contains("cannot be resumed"),
        "nonresumable run must not claim it cannot be resumed:\n{nonresumable_human}"
    );
}

/// The requeue fixture shared by the ORB-24468 and ORB-24497 tests: a task
/// whose earlier pull request (9189) stays recorded after a requeue, and whose
/// fresh run opened a second one (9244). Storage appends, so 9244 is the last
/// recorded `github-pr`.
fn requeued_task_with_fresh_pr(fixture: &Fixture) -> String {
    let shown_workspace = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown_workspace["orbit_root"].as_str().unwrap());
    let _authority = orbit_common::test_env::unset(
        orbit_common::test_env::INHERITED_AUTHORITY_ENV
            .iter()
            .copied(),
    );
    let runtime = orbit_core::runtime::with_actor(
        orbit_core::composition::from_roots(&fixture.root, workspace_root).unwrap(),
        ActorIdentity::human("requeue-pr-fixture"),
    );
    // The earlier run's pull request, still recorded after the requeue.
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Requeue PR fixture".into(),
            acceptance_criteria: vec!["Show the fresh pull request".into()],
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::InProgress),
            external_refs: vec![ExternalRef::github_pr("9189").unwrap()],
            ..Default::default()
        },
    )
    .unwrap();
    // The requeue back to backlog with a discarded candidate keeps the
    // old ref; it does not clear `external_refs`.
    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &task.id.to_string(),
            TaskAutomationUpdate {
                status: Some(TaskStatus::Backlog),
                status_event: Some("status_changed".into()),
                ..Default::default()
            },
        )
        .unwrap();
    // The fresh run opens its own pull request, appended after the old one.
    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &task.id.to_string(),
            TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                job_run_id: Some("jrun-requeue-fresh-pr".into()),
                external_refs: vec![ExternalRef::github_pr("9244").unwrap()],
                ..Default::default()
            },
        )
        .unwrap();
    task.id.to_string()
}

/// [ORB-24468] After a requeue with a discarded candidate opens a fresh pull
/// request, show reports the new pull request, not the closed earlier one.
/// The old ref stays recorded (storage appends); the show projection presents
/// the latest recorded `github-pr` first and the `PR:` line uses it.
#[test]
fn task_show_reports_latest_pr_after_requeue_with_new_pr() {
    if crate::isolated_test::run_in_child(
        "local_read_projections_cli::task_show_reports_latest_pr_after_requeue_with_new_pr",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let id = requeued_task_with_fresh_pr(&fixture);

    let shown = fixture.json(&["task", "show", &id, "--json"]);
    assert_eq!(
        shown["external_refs"][0]["id"], "9244",
        "show JSON presents the fresh pull request first: {shown}"
    );
    assert_eq!(
        shown["external_refs"][1]["id"], "9189",
        "the closed earlier pull request stays recorded: {shown}"
    );

    let human = fixture
        .command(&["task", "show", &id])
        .env("NO_COLOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let human = String::from_utf8(human).unwrap();
    assert!(
        human.lines().any(|line| line.starts_with("PR: #9244")),
        "show reports the fresh pull request:\n{human}"
    );
    assert!(
        !human.lines().any(|line| line.starts_with("PR: #9189")),
        "show must not report the closed earlier pull request:\n{human}"
    );

    let input = json!({"id": id}).to_string();
    let tool = fixture.json(&[
        "tool",
        "run",
        "orbit.task.show",
        "--full",
        "--input",
        &input,
    ]);
    assert_eq!(
        tool["external_refs"][0]["id"], "9244",
        "tool show agrees with the CLI on the current pull request: {tool}"
    );
    assert_eq!(
        fixture.json(&["task", "show", &id, "--json"]),
        shown,
        "show is read-only"
    );
}

/// [ORB-24497] The list row, its field projection and a compact write response
/// order `external_refs` as `orbit task show` does: the latest recorded
/// `github-pr` first. They share the base record with show, so a consumer that
/// takes the first pull request from any of them gets the fresh one.
#[test]
fn task_list_and_compact_write_response_order_external_refs_like_show() {
    if crate::isolated_test::run_in_child(
        "local_read_projections_cli::task_list_and_compact_write_response_order_external_refs_like_show",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let id = requeued_task_with_fresh_pr(&fixture);
    let expected = json!(["9244", "9189"]);
    let pr_order = |refs: &Value| -> Value {
        refs.as_array()
            .unwrap()
            .iter()
            .map(|reference| reference["id"].clone())
            .collect()
    };

    let shown = fixture.json(&["task", "show", &id, "--json"]);
    assert_eq!(
        pr_order(&shown["external_refs"]),
        expected,
        "show presents the fresh pull request first: {shown}"
    );

    let listed = fixture.json(&["tool", "run", "orbit.task.list", "--full", "--input", "{}"]);
    let row = listed["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id)
        .unwrap();
    assert_eq!(
        pr_order(&row["external_refs"]),
        expected,
        "list full row agrees with show: {row}"
    );

    let projection = json!({"fields": ["id", "external_refs"]}).to_string();
    let projected = fixture.json(&[
        "tool",
        "run",
        "orbit.task.list",
        "--full",
        "--input",
        &projection,
    ]);
    let projected_row = projected["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id)
        .unwrap();
    assert_eq!(
        pr_order(&projected_row["external_refs"]),
        expected,
        "list field projection agrees with show: {projected_row}"
    );

    let update = json!({"id": id, "title": "Requeue PR fixture, retitled"}).to_string();
    let written = fixture.json(&[
        "tool",
        "run",
        "orbit.task.update",
        "--full",
        "--input",
        &update,
    ]);
    assert_eq!(
        pr_order(&written["external_refs"]),
        expected,
        "compact write response agrees with show: {written}"
    );
}

fn seed_stale_kept_claim(runtime: &Run, task_id: &str, task_spec_digest: String) {
    let now = Utc::now().to_rfc3339();
    let claim_id = format!("claim-stale-{task_id}");
    let claim = json!({
        "claim_id": claim_id,
        "task_id": task_id,
        "request_id": format!("req-stale-{task_id}"),
        "executed_on": {"machine_id": "hm_other", "machine_name": null},
        "run_context": {
            "run_id": "parent-stale",
            "job_name": "workspace_auto_pipeline",
            "machine_name": null,
        },
        "footprint": [],
        "reservation_id": format!("res-stale-{task_id}"),
        "reservation_expires_at": now,
        "phase": "failed",
    });
    let inspection = json!({
        "claim": claim,
        "bound_run": {"machine_id": "hm_other", "run_id": "jrun-stale"},
        "created_at": now,
        "updated_at": now,
        "last_event": "claim_failed",
        "age_seconds": 1,
        "unresolved_merge_intent": null,
        "landing_invalidated": false,
        "preserved_candidate": {
            "candidate": {
                "branch": "orbit/stale-kept-claim",
                "head_sha": "c".repeat(40),
                "source_run_id": "jrun-stale",
                "failed_step_id": "validate",
                "published": false,
                "durable_ref": format!("refs/orbit/candidates/{task_id}/jrun-stale"),
                "source_claim_id": claim_id,
                "source_machine_id": "hm_other",
            },
            "task_spec_digest": task_spec_digest,
            "recorded_at": now,
        },
    });
    let conn = rusqlite::Connection::open(runtime.base().global_root().join("orbit.db")).unwrap();
    let ws_id = runtime.base().workspace_id().unwrap();
    for (kind, payload) in [
        ("distributed-execution-claim-v1", claim.to_string()),
        ("distributed-claim-lifecycle-v1", inspection.to_string()),
    ] {
        conn.execute(
            "INSERT INTO task_coordination_rows \
             (workspace_id, kind, row_id, payload_json, journal_id, created_at) \
             VALUES (?1, ?2, ?3, ?4, 'fixture', ?5)",
            rusqlite::params![ws_id, kind, claim_id, payload, now],
        )
        .unwrap();
    }
}

fn seed_blocked_refused_pr_task(fixture: &Fixture, runtime: &Run, run_id: &str) -> String {
    let added = fixture.json(&[
        "task",
        "add",
        "--title",
        &format!("Refused blocked PR ({run_id})"),
        "--description",
        "Spec v1 description.",
        "--acceptance-criteria",
        "Spec v1 criterion.",
        "--complexity",
        "low",
        "--json",
    ]);
    let id = added["id"].as_str().unwrap().to_string();
    let spec_v1 = task::get_task(runtime.stored(), &id).unwrap().spec_digest();
    seed_stale_kept_claim(runtime, &id, spec_v1);

    fixture.json(&[
        "task",
        "update",
        &id,
        "--description",
        "Spec v2 description.",
        "--json",
    ]);
    let spec_v2 = task::get_task(runtime.stored(), &id).unwrap().spec_digest();

    let now = Utc::now();
    let input = json!({ "task_ids": [id] });
    let run = JobRun {
        build: None,
        run_id: run_id.into(),
        job_id: TASK_PR_PIPELINE_JOB.into(),
        attempt: 1,
        state: JobRunState::Interrupted,
        scheduled_at: now,
        created_at: now,
        started_at: Some(now),
        finished_at: Some(now),
        duration_ms: Some(1000),
        pid: None,
        pid_start_time: None,
        input: Some(input.clone()),
        retry_source_run_id: None,
        knowledge_metrics: None,
        resolved_crew: None,
        crew_model: None,
        steps: Vec::new(),
        executed_on: None,
    };
    runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            tx.job_run()
                .put(&runtime.base().workspace_id().unwrap(), &run, None)
        })
        .unwrap();

    let missing_worktree = fixture.root.join(format!("gc-removed-worktree-{run_id}"));
    let mut state = PipelineState::new(run_id.into(), TASK_PR_PIPELINE_JOB.into(), input);
    state.pipeline = json!({
        "worktree": {
            "workspace_path": missing_worktree,
        }
    });
    state.record_failure_activity(
        "pr_failure_handoff".into(),
        "validate".into(),
        json!({
            "phase": "failure_handoff",
            "decision": FailureHandoffDecision::BlockedPrRefused.as_str(),
            "task_id": id,
            "handoff_run_id": run_id,
            "failed_step_id": "validate",
            "branch": "orbit/refused-pr-v2",
            "head_sha": "d".repeat(40),
            "pr_created": false,
            "pr_refused_reason": "pr_required_section_missing",
            "candidate_preserved": true,
            "task_status": "blocked",
            "task_spec_digest": spec_v2,
        }),
    );
    orbit_core::app::run::write_run_state(runtime.stored(), run_id, &state).unwrap();

    orbit_core::test_support::EngineHost::new(runtime)
        .apply_task_automation_update(
            &id,
            TaskAutomationUpdate {
                job_run_id: Some(run_id.into()),
                ..blocked_workflow_failure_update(
                    TASK_PR_PIPELINE_JOB,
                    run_id,
                    Some("STEP_FAILED"),
                    Some("blocked PR creation was refused"),
                )
            },
        )
        .unwrap();
    id
}

/// A stopped local run with a current-spec `blocked_pr_refused` candidate
/// overrides an earlier stale kept claim in the public `task show` readout,
/// while an unbound PR or a stale current candidate still requires discard.
#[test]
fn task_show_refused_pr_guidance_with_prior_stale_kept_claim() {
    if crate::isolated_test::run_in_child(
        "local_read_projections_cli::task_show_refused_pr_guidance_with_prior_stale_kept_claim",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap());
    let _authority = orbit_common::test_env::unset(
        orbit_common::test_env::INHERITED_AUTHORITY_ENV
            .iter()
            .copied(),
    );
    let runtime = orbit_core::runtime::with_actor(
        orbit_core::composition::from_roots(&fixture.root, workspace_root).unwrap(),
        ActorIdentity::human("refused-pr-guidance-fixture"),
    );

    let assert_show_guidance = |id: &str, run_id: &str, discard: bool| {
        let cli = fixture.json(&["task", "show", id, "--json"]);
        let input = json!({"id": id}).to_string();
        let tool = fixture.json(&[
            "tool",
            "run",
            "orbit.task.show",
            "--full",
            "--input",
            &input,
        ]);
        assert_eq!(
            cli["next_step"], tool["next_step"],
            "CLI and tool show agree on next_step for {id}"
        );
        let expected = if discard {
            json!({
                "run_id": run_id,
                "resume_command": format!("orbit job resume {run_id}"),
                "resume": {
                    "tool": "orbit.run",
                    "input": {"action": "resume", "id": run_id},
                },
                "requeue_command": format!(
                    "orbit task update {id} --status backlog --discard-candidate"
                ),
                "requeue": {
                    "tool": "orbit.task.recover",
                    "input": {
                        "action": "requeue",
                        "id": id,
                        "discard_candidate": true,
                    },
                    "needs": ["reason"],
                },
            })
        } else {
            json!({
                "run_id": run_id,
                "resume_command": format!("orbit job resume {run_id}"),
                "resume": {
                    "tool": "orbit.run",
                    "input": {"action": "resume", "id": run_id},
                },
                "requeue_command": format!("orbit task update {id} --status backlog"),
                "requeue": {
                    "tool": "orbit.task.update",
                    "input": {"id": id, "status": "backlog"},
                },
            })
        };
        assert_eq!(cli["next_step"], expected, "next_step for {id}");

        let human = fixture
            .command(&["task", "show", id])
            .env("NO_COLOR", "1")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let human = String::from_utf8(human).unwrap();
        let next_line = human
            .lines()
            .find(|line| line.starts_with("Next: "))
            .unwrap_or_else(|| panic!("missing Next: line:\n{human}"));
        if discard {
            assert!(
                next_line.contains(&format!(
                    "orbit task update {id} --status backlog --discard-candidate"
                )),
                "discard Next line:\n{next_line}"
            );
        } else {
            assert!(
                next_line.contains(&format!("orbit task update {id} --status backlog"))
                    && !next_line.contains("--discard-candidate"),
                "plain backlog Next line:\n{next_line}"
            );
        }
    };

    // Valid current-spec blocked_pr_refused overrides the prior stale kept claim.
    let id_valid = seed_blocked_refused_pr_task(&fixture, &runtime, "jrun-refused-pr-valid");
    assert_show_guidance(&id_valid, "jrun-refused-pr-valid", false);

    // Unbound PR publication still forces candidate discard alongside a valid refused-PR candidate.
    let id_unbound = seed_blocked_refused_pr_task(&fixture, &runtime, "jrun-refused-pr-unbound");
    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &id_unbound,
            TaskAutomationUpdate {
                external_refs: vec![ExternalRef::github_pr("42").unwrap()],
                ..Default::default()
            },
        )
        .unwrap();
    assert_show_guidance(&id_unbound, "jrun-refused-pr-unbound", true);

    // Spec drift on the current refused-PR candidate still forces candidate discard.
    fixture.json(&[
        "task",
        "update",
        &id_valid,
        "--description",
        "Spec v3 description.",
        "--json",
    ]);
    assert_show_guidance(&id_valid, "jrun-refused-pr-valid", true);
}

/// The CLI's short UTC time forms: `HH:MM`, `MM-DD HH:MM` or
/// `YYYY-MM-DD HH:MM`, never a seconds or zone suffix.
fn is_short_utc(stamp: &str) -> bool {
    let digits =
        |text: &str, count: usize| text.len() == count && text.bytes().all(|b| b.is_ascii_digit());
    let (date, clock) = stamp
        .rsplit_once(' ')
        .map_or(("", stamp), |(date, clock)| (date, clock));
    let clock_ok = clock
        .split_once(':')
        .is_some_and(|(hour, minute)| digits(hour, 2) && digits(minute, 2));
    let date_ok = match date.split('-').collect::<Vec<_>>().as_slice() {
        [""] => true,
        [month, day] => digits(month, 2) && digits(day, 2),
        [year, month, day] => digits(year, 4) && digits(month, 2) && digits(day, 2),
        _ => false,
    };
    clock_ok && date_ok
}
