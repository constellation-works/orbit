#![cfg(unix)]
#![allow(missing_docs)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use isolated_cli_fixture::Fixture;
use orbit_core::app::task;
use orbit_core::runtime::context::ActorIdentity;
use orbit_core::test_support::fixture_engine::RunLifecycle;
use orbit_core::test_support::fixture_engine::TaskAutomationUpdate;
use orbit_core::test_support::fixture_engine::blocked_workflow_failure_update;
use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use crate::isolated_cli_fixture;

#[test]
fn recheck_blocked_cli_previews_and_requeues_only_cleared_launchers_without_execution() {
    if crate::isolated_test::run_in_child(
        "task_recheck_blocked_cli::recheck_blocked_cli_previews_and_requeues_only_cleared_launchers_without_execution",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let text = |args: &[&str]| {
        String::from_utf8(
            fixture
                .command(args)
                .assert()
                .success()
                .get_output()
                .stdout
                .clone(),
        )
        .unwrap()
    };
    let empty = text(&["task", "recheck-blocked"]);
    assert!(
        empty.contains(
            "no task is blocked by a missing provider launcher or transient infrastructure"
        ),
        "{empty}"
    );
    let empty_confirmed = text(&["task", "recheck-blocked", "--confirm"]);
    assert!(
        empty_confirmed.contains("0 infra-blocked task(s); 0 returned to backlog"),
        "{empty_confirmed}"
    );
    assert!(
        empty_confirmed.contains("0 transient-infra-blocked task(s); 0 returned to backlog"),
        "{empty_confirmed}"
    );
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap());
    let runtime = orbit_core::runtime::with_actor(
        orbit_core::composition::from_roots(&fixture.root, workspace_root).unwrap(),
        ActorIdentity::human("isolated-recheck-fixture"),
    );
    let marker = fixture._temp.path().join("launcher-executed");
    let launcher = fixture._temp.path().join("fixture-launcher");
    let escaped_marker = marker.to_string_lossy().replace('\'', "'\"'\"'");
    fs::write(
        &launcher,
        format!("#!/bin/sh\nprintf executed > '{escaped_marker}'\nexit 1\n"),
    )
    .unwrap();
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700)).unwrap();
    let missing_launcher = fixture._temp.path().join("absent-launcher");
    let mut ids = Vec::new();
    for title in [
        "Cleared launcher",
        "Still missing launcher",
        "Task-level failure",
    ] {
        let task = fixture.json(&[
            "task",
            "add",
            "--title",
            title,
            "--complexity",
            "low",
            "--json",
        ]);
        ids.push(task["id"].as_str().unwrap().to_string());
    }
    let launcher_error = |program: &Path| {
        format!(
            "execution failed: v2 job dispatch: cli invocation failed (permanent): provider launcher `{}` for provider `codex` was not found; searched: /usr/bin/codex",
            program.display()
        )
    };
    for (id, run, error) in [
        (&ids[0], "jrun-recheck-cleared", launcher_error(&launcher)),
        (
            &ids[1],
            "jrun-recheck-missing",
            launcher_error(&missing_launcher),
        ),
        (
            &ids[2],
            "jrun-recheck-task",
            "step `implement_one` completed with success=false".to_string(),
        ),
    ] {
        orbit_core::test_support::EngineHost::new(&runtime)
            .apply_task_automation_update(
                id,
                TaskAutomationUpdate {
                    job_run_id: Some(run.into()),
                    ..blocked_workflow_failure_update(
                        "task_pr_pipeline",
                        run,
                        Some("STEP_FAILED"),
                        Some(&error),
                    )
                },
            )
            .unwrap();
    }
    let read = |id: &str| fixture.json(&["task", "show", id, "--json"]);
    let before: Vec<Value> = ids.iter().map(|id| read(id)).collect();
    let preview = fixture.json(&["task", "recheck-blocked", "--json"]);
    assert_eq!(preview["confirm"], false);
    assert_eq!(preview["requeued"], 0);
    let rows = preview["infra_blocked"].as_array().unwrap();
    assert_eq!(
        rows.len(),
        2,
        "task-level failures are not infrastructure blocks"
    );
    assert_eq!(
        rows.iter().find(|r| r["task_id"] == ids[0]).unwrap()["launcher"],
        launcher.to_string_lossy().as_ref()
    );
    assert_eq!(
        rows.iter().find(|r| r["task_id"] == ids[1]).unwrap()["launcher"],
        Value::Null
    );
    assert_eq!(ids.iter().map(|id| read(id)).collect::<Vec<_>>(), before);
    let preview_text = text(&["task", "recheck-blocked"]);
    assert!(
        preview_text.contains(
            "2 infra-blocked task(s); 1 cleared — run with --confirm to return them to backlog"
        ),
        "{preview_text}"
    );
    assert!(
        preview_text.contains("no task is blocked by transient infrastructure"),
        "{preview_text}"
    );
    let confirmed = fixture.json(&["task", "recheck-blocked", "--confirm", "--json"]);
    assert_eq!(confirmed["requeued"], 1);
    assert_eq!(read(&ids[0])["status"], "backlog");
    assert_eq!(
        read(&ids[1]),
        before[1],
        "missing launcher block is untouched"
    );
    assert_eq!(read(&ids[2]), before[2], "task failure is untouched");
    let history = task::get_task_history(runtime.stored(), &ids[0]).unwrap();
    let note = history.last().unwrap();
    assert_eq!(note.event, "infra_block_cleared");
    assert!(
        note.note
            .as_ref()
            .unwrap()
            .contains(launcher.to_str().unwrap())
    );
    assert!(
        note.note
            .as_ref()
            .unwrap()
            .contains("run_id=jrun-recheck-cleared")
    );
    let after = read(&ids[0]);
    assert_eq!(
        fixture.json(&["task", "recheck-blocked", "--confirm", "--json"])["requeued"],
        0
    );
    let confirmed_text = text(&["task", "recheck-blocked", "--confirm"]);
    assert!(
        confirmed_text.contains("1 infra-blocked task(s); 0 returned to backlog"),
        "{confirmed_text}"
    );
    assert!(
        confirmed_text.contains("0 transient-infra-blocked task(s); 0 returned to backlog"),
        "{confirmed_text}"
    );
    assert_eq!(read(&ids[0]), after);
    assert_eq!(
        task::get_task_history(runtime.stored(), &ids[0])
            .unwrap()
            .len(),
        history.len()
    );
    assert!(
        !marker.exists(),
        "rechecking must resolve, never execute a provider launcher"
    );
}
