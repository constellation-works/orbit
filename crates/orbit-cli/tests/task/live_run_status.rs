//! Operator status writes cannot interrupt a local run's task ownership.

use chrono::Utc;
use orbit_core::app::task;
use orbit_core::runtime::context::ActorIdentity;
use orbit_core::test_support::fixture_engine::RunLifecycle;
use orbit_core::test_support::fixture_engine::TaskActivityUpdate;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::JobRunState;
use serde_json::json;
use std::path::Path;

use crate::isolated_cli_fixture::Fixture;

#[test]
fn archive_of_a_run_owned_task_requires_explicit_force() {
    if crate::isolated_test::run_in_child(
        "live_run_status::archive_of_a_run_owned_task_requires_explicit_force",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let workspace = fixture.json(&["workspace", "show", "--json"]);
    let runtime = orbit_core::composition::from_roots(
        &fixture.root,
        Path::new(workspace["orbit_root"].as_str().unwrap()),
    )
    .unwrap();
    let tasks = fixture.json(&["task", "list", "--json"]);
    let id = tasks[0]["id"].as_str().unwrap();
    let run = RunLifecycle::insert_job_run(
        &orbit_core::test_support::EngineHost::new(&runtime),
        "archive-fixture",
        1,
        Utc::now(),
        Some(json!({ "task_ids": [id] })),
        None,
    )
    .unwrap();
    let before = fixture.json(&["task", "show", id, "--json"]);
    let refused = fixture
        .command(&["task", "archive", id, "--json"])
        .output()
        .unwrap();
    assert_eq!(
        refused.status.code(),
        Some(1),
        "archive must refuse a run-owned task"
    );
    let error: serde_json::Value = serde_json::from_slice(&refused.stderr).unwrap();
    assert_eq!(error["code"], "force_overridable");
    assert_eq!(error["guard"], "run_still_owns_task");
    assert_eq!(error["run_id"], run.run_id);
    assert_eq!(fixture.json(&["task", "show", id, "--json"]), before);

    if crate::confined_answer::defer_confined_answer(
        "live_run_status::archive_of_a_run_owned_task_requires_explicit_force",
    ) {
        return;
    }

    let archived = fixture.json_as_operator(&["task", "archive", id, "--force", "--json"]);
    assert_eq!(archived["id"], id);
    assert_eq!(archived["status"], "archived");
    assert_eq!(
        archived["history"].as_array().unwrap().last().unwrap()["event"],
        "forced"
    );
}

#[test]
fn status_changes_respect_local_run_ownership_and_explicit_force() {
    if crate::isolated_test::run_in_child(
        "live_run_status::status_changes_respect_local_run_ownership_and_explicit_force",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    assert_eq!(shown["registered"], true);
    // macOS temp dirs live under /var, a symlink to /private/var: compare
    // canonical paths so the assertions hold for either spelling.
    let canonical = |path: &str| Path::new(path).canonicalize().unwrap();
    assert_eq!(
        canonical(shown["checkout"]["repo_root"].as_str().unwrap()),
        fixture.repo.canonicalize().unwrap()
    );
    assert_eq!(
        canonical(shown["checkout"]["orbit_dir"].as_str().unwrap()),
        canonical(shown["orbit_root"].as_str().unwrap())
    );
    assert!(
        canonical(shown["orbit_root"].as_str().unwrap())
            .starts_with(fixture._temp.path().canonicalize().unwrap())
    );
    let runtime = orbit_core::runtime::with_actor(
        orbit_core::composition::from_roots(
            &fixture.root,
            Path::new(shown["orbit_root"].as_str().unwrap()),
        )
        .unwrap(),
        ActorIdentity::human("live-run-fixture"),
    );
    let id = fixture.json(&["task", "list", "--json"])[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    // The tool's proposal-approval route is a status write too, and a
    // submitted run owns its selection before it starts executing.
    let pending = RunLifecycle::insert_job_run(
        &orbit_core::test_support::EngineHost::new(&runtime),
        "local-run-fixture",
        1,
        Utc::now(),
        Some(json!({"task_ids": [id]})),
        None,
    )
    .unwrap();
    let before = fixture.json(&["task", "show", &id, "--json"]);
    assert_approve_refused(&fixture, &id, &pending.run_id, &before);
    let input = json!({"id": id, "status": "backlog"}).to_string();
    let refused = fixture
        .command(&["tool", "run", "orbit.task.update", "--input", &input])
        .output()
        .unwrap();
    assert!(
        !refused.status.success()
            && String::from_utf8_lossy(&refused.stderr).contains(&pending.run_id),
        "the tool approval path must preserve pending run ownership: {}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert_eq!(fixture.json(&["task", "show", &id, "--json"]), before);
    RunLifecycle::finalize_job_run(
        &orbit_core::test_support::EngineHost::new(&runtime),
        &pending.run_id,
        JobRunState::Cancelled,
        Utc::now(),
        None,
    )
    .unwrap();
    // An unowned task still follows ordinary lifecycle transitions.
    fixture.json(&["task", "update", &id, "--status", "backlog", "--json"]);
    fixture.json(&["task", "update", &id, "--status", "in-progress", "--json"]);
    let run = RunLifecycle::insert_job_run(
        &orbit_core::test_support::EngineHost::new(&runtime),
        "local-run-fixture",
        1,
        Utc::now(),
        Some(json!({"task_ids": [id]})),
        None,
    )
    .unwrap();
    RunLifecycle::mark_job_run_running(
        &orbit_core::test_support::EngineHost::new(&runtime),
        &run.run_id,
        Utc::now(),
        std::process::id(),
    )
    .unwrap();
    // A newer run naming only a singular task_id must neither confer
    // ownership nor hide the older run whose task_ids names the task.
    RunLifecycle::insert_job_run(
        &orbit_core::test_support::EngineHost::new(&runtime),
        "local-run-fixture",
        1,
        Utc::now(),
        Some(json!({"task_id": id})),
        None,
    )
    .unwrap();
    // The task deliberately has no job_run_id and no distributed claim.
    assert!(
        task::get_task(runtime.stored(), &id)
            .unwrap()
            .job_run_id
            .is_none()
    );
    let before = fixture.json(&["task", "show", &id, "--json"]);
    let input = json!({"id": id, "status": "someday", "comment": "must not persist"}).to_string();
    if crate::confined_answer::defer_confined_answer(
        "live_run_status::status_changes_respect_local_run_ownership_and_explicit_force",
    ) {
        return;
    }

    for (args, expect_force) in [
        (vec!["task", "update", &id, "--status", "someday"], true),
        (
            vec!["tool", "run", "orbit.task.update", "--input", &input],
            false,
        ),
    ] {
        let refused = fixture
            .command(&args)
            .env("ORBIT_OPERATOR", "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(
            !refused.status.success() && stderr.contains(&run.run_id),
            "a live local run must refuse operator CLI/tool status changes and name its run: {stderr}"
        );
        if expect_force {
            assert!(
                stderr.contains("--force"),
                "human CLI `orbit task update` refusal must still name --force: {stderr}"
            );
        } else {
            assert!(
                !stderr.contains("--force")
                    && stderr.contains("wait for the run to finish or ask the operator to stop it"),
                "tool refusal must not name --force and must name caller recovery: {stderr}"
            );
        }
        assert_eq!(fixture.json(&["task", "show", &id, "--json"]), before);
    }
    // Same-status and metadata writes remain usable during execution.
    let updated = fixture.json(&[
        "task",
        "update",
        &id,
        "--status",
        "in-progress",
        "--comment",
        "progress",
        "--json",
    ]);
    assert_eq!(updated["status"], "in-progress");
    assert_eq!(
        updated["comments"].as_array().unwrap().last().unwrap()["message"],
        "progress"
    );

    task::update_task_from_activity(
        &runtime,
        &id,
        TaskActivityUpdate {
            status: TaskStatus::Review,
            expected_status: TaskStatus::InProgress,
            execution_summary: None,
            comment: None,
            note: None,
            status_decision: None,
            agent: None,
            model: None,
            calling_run_id: Some(run.run_id.clone()),
        },
    )
    .unwrap();
    assert_eq!(
        fixture.json(&["task", "show", &id, "--json"])["status"],
        "review"
    );
    // The task still has no job_run_id and no execution claim. Approval must
    // refuse on the non-terminal run's task_ids alone, without writing a
    // comment or a history entry.
    assert!(
        task::get_task(runtime.stored(), &id)
            .unwrap()
            .job_run_id
            .is_none()
    );
    assert!(
        task::inspect_execution_claims(runtime.stored())
            .unwrap()
            .iter()
            .all(|inspection| inspection.claim.task_id != id)
    );
    let before_review = fixture.json(&["task", "show", &id, "--json"]);
    assert_approve_refused(&fixture, &id, &run.run_id, &before_review);
    let forced = fixture.json_as_operator(&[
        "task", "update", &id, "--status", "someday", "--force", "--json",
    ]);
    assert_eq!(forced["status"], "someday");
    assert_eq!(
        forced["history"].as_array().unwrap().last().unwrap()["event"],
        "forced"
    );
    // MCP's special start path must not bypass the same guard.
    let input = json!({"id": id, "status": "in-progress"}).to_string();
    let refused = fixture
        .command(&["tool", "run", "orbit.task.update", "--input", &input])
        .output()
        .unwrap();
    assert!(
        !refused.status.success() && String::from_utf8_lossy(&refused.stderr).contains(&run.run_id),
        "the tool start path must preserve local run ownership: {}",
        String::from_utf8_lossy(&refused.stderr)
    );
    RunLifecycle::finalize_job_run(
        &orbit_core::test_support::EngineHost::new(&runtime),
        &run.run_id,
        JobRunState::Success,
        Utc::now(),
        None,
    )
    .unwrap();
    // Retained terminal history must not block the next operator write.
    assert_eq!(
        fixture.json(&["task", "update", &id, "--status", "backlog", "--json"])["status"],
        "backlog"
    );
    assert_eq!(
        fixture.json(&[
            "tool",
            "run",
            "orbit.task.update",
            "--input",
            &json!({"id": id, "status": "someday"}).to_string()
        ])["status"],
        "someday"
    );
    // Retained terminal history does not block the operator approval that
    // completes review.
    fixture.json(&[
        "task",
        "update",
        &id,
        "--status",
        "in-progress",
        "--plan",
        "Approve after the owner run ends.",
        "--json",
    ]);
    task::update_task_from_activity(
        &runtime,
        &id,
        TaskActivityUpdate {
            status: TaskStatus::Review,
            expected_status: TaskStatus::InProgress,
            execution_summary: Some("Ready for approval.".to_string()),
            comment: None,
            note: None,
            status_decision: None,
            agent: None,
            model: None,
            calling_run_id: None,
        },
    )
    .unwrap();
    assert_eq!(
        fixture.json(&[
            "task",
            "update",
            &id,
            "--approve",
            "--lands-nothing",
            "Fixture close",
            "--json"
        ])["status"],
        "done"
    );

    // Drain promotion calls approve_task while its own run still lists the
    // task. That trusted path stays available.
    let trusted = fixture.json(&[
        "task",
        "add",
        "--title",
        "Drain approval",
        "--complexity",
        "low",
        "--acceptance-criteria",
        "Trusted approval stays available",
        "--json",
    ]);
    let trusted_id = trusted["id"].as_str().unwrap();
    assert!(
        task::get_task(runtime.stored(), trusted_id)
            .unwrap()
            .job_run_id
            .is_none()
    );
    assert!(
        task::inspect_execution_claims(runtime.stored())
            .unwrap()
            .iter()
            .all(|inspection| inspection.claim.task_id != trusted_id)
    );
    let trusted_run = RunLifecycle::insert_job_run(
        &orbit_core::test_support::EngineHost::new(&runtime),
        "local-run-fixture",
        1,
        Utc::now(),
        Some(json!({"task_ids": [trusted_id]})),
        None,
    )
    .unwrap();
    assert_eq!(
        task::approve_task(
            &runtime,
            trusted_id,
            Some("drain promotion".to_string()),
            None
        )
        .unwrap()
        .status,
        TaskStatus::Backlog
    );
    assert_eq!(
        RunLifecycle::get_job_run(
            &orbit_core::test_support::EngineHost::new(&runtime),
            &trusted_run.run_id
        )
        .unwrap()
        .unwrap()
        .state,
        JobRunState::Pending
    );
}

fn assert_approve_refused(fixture: &Fixture, id: &str, run_id: &str, before: &serde_json::Value) {
    let refused = fixture
        .command(&[
            "task",
            "update",
            id,
            "--approve",
            "--comment",
            "must not persist",
            "--note",
            "must not persist",
        ])
        .env("ORBIT_OPERATOR", "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        !refused.status.success() && stderr.contains(run_id),
        "CLI --approve must refuse while local run {run_id} owns the task and name that run: {stderr}"
    );
    assert_eq!(fixture.json(&["task", "show", id, "--json"]), *before);
}
