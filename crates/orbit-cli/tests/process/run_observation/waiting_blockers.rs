//! Waiting-task diagnostics name the blockers without changing JSON records.

use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_types::task::{TaskComplexity, TaskStatus, TaskType};
use orbit_types::workflow::{DrainAdmissionPass, PipelineState};
use serde_json::json;

use super::*;

#[test]
fn readiness_and_run_show_name_lock_holders_and_unfinished_dependencies() {
    if !isolated_run_observation(
        "run_observation::waiting_blockers::readiness_and_run_show_name_lock_holders_and_unfinished_dependencies",
    ) {
        return;
    }
    let fixture = Fixture::terminal();
    fixture
        .orbit()
        .args([
            "config",
            "set",
            "workflow.resource_throttle.enabled",
            "false",
            "--global",
        ])
        .assert()
        .success();
    let runtime = orbit_core::composition::from_roots(
        &fixture.home.join(".orbit"),
        &fixture.work.join(".orbit"),
    )
    .unwrap();
    for file in [
        "first.rs",
        "second.rs",
        "third.rs",
        "dependency.rs",
        "windows.rs",
    ] {
        fs::write(fixture.work.join(file), "fixture\n").unwrap();
    }
    let add_tagged = |title: &str,
                      status,
                      files: &[&str],
                      dependencies: Vec<orbit_types::identity::OrbitId>,
                      tags: &[&str]| {
        task::add_task(
            &runtime,
            TaskAddParams {
                title: title.into(),
                description: "Waiting task observation fixture".into(),
                acceptance_criteria: vec!["Blocker is observable".into()],
                plan: "Fixture plan".into(),
                status: Some(status),
                task_type: Some(TaskType::Feature),
                complexity: TaskComplexity::Medium,
                context_files: files.iter().map(|file| format!("file:{file}")).collect(),
                dependencies,
                tags: tags.iter().map(ToString::to_string).collect(),
                ..Default::default()
            },
        )
        .unwrap()
        .id
    };
    let add = |title: &str, status, files: &[&str], dependencies| {
        add_tagged(title, status, files, dependencies, &[])
    };
    let holder = add(
        "holder",
        TaskStatus::InProgress,
        &["first.rs", "second.rs"],
        vec![],
    );
    let other_holder = add(
        "other holder",
        TaskStatus::InProgress,
        &["third.rs"],
        vec![],
    );
    let locked = add(
        "locked",
        TaskStatus::Backlog,
        &["first.rs", "second.rs", "third.rs"],
        vec![],
    );
    let dependency = add(
        "dependency",
        TaskStatus::Backlog,
        &["dependency.rs"],
        vec![],
    );
    let dependent = add(
        "dependent",
        TaskStatus::Backlog,
        &["dependency.rs"],
        vec![dependency.clone()],
    );
    // No Orbit host runs Windows natively, so this waits on every CI host;
    // the fixture registers no host of that OS.
    let windows = add_tagged(
        "windows only",
        TaskStatus::Backlog,
        &["windows.rs"],
        vec![],
        &["os:windows"],
    );
    let windows_dependent = add_tagged(
        "windows dependent",
        TaskStatus::Backlog,
        &["windows.rs"],
        vec![dependency.clone()],
        &["os:windows"],
    );
    let windows_wait = "waits for a windows host (os:windows)";
    let scoped_windows_wait = format!("On this {} host: {windows_wait}", std::env::consts::OS);
    let no_host = "no registered host runs windows";
    let before = fixture.json(&["run", "readiness", "--json"]);
    let task = |id: &str| {
        before["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|task| task["task_id"] == id)
            .unwrap()
    };
    let conflicts = task(locked.as_str())["conflicts"].as_array().unwrap();
    assert_eq!(conflicts.len(), 3, "{before:#}");
    assert_eq!(
        conflicts[0],
        json!({"requested_file": "file:first.rs", "locking_task_id": holder})
    );
    assert_eq!(task(dependent.as_str())["reason"], "unmet_dependency");
    assert_eq!(
        task(dependent.as_str())["dependencies"],
        json!([{"task_id": dependency, "status": "backlog"}])
    );
    let text = |args: &[&str]| {
        let output = fixture.orbit().args(args).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let ready = text(&["run", "readiness"]);
    let lock_detail = format!(
        "blocked-by={holder} (in-progress) on file:first.rs +1 more, {other_holder} (in-progress) on file:third.rs"
    );
    let dependency_detail = format!("waits-on {dependency} (backlog)");
    assert!(
        ready.contains(&format!("{locked}: waiting (context_lock_conflict)")),
        "{ready}"
    );
    assert!(
        ready.contains(&lock_detail),
        "missing lock holder/status/files: {ready}"
    );
    assert!(
        ready.contains(&format!("{dependent}: waiting (unmet_dependency)")),
        "{ready}"
    );
    assert!(
        ready.contains(&dependency_detail),
        "missing dependency/status: {ready}"
    );
    let windows_line = ready
        .lines()
        .find(|line| line.starts_with(&format!("{windows}:")))
        .unwrap();
    assert!(
        windows_line.contains(&format!(
            "waiting (host_os_mismatch): {scoped_windows_wait}; {no_host}"
        )),
        "primary OS wait must retain its local scope and matching hosts: {ready}"
    );
    assert_eq!(
        windows_line.matches(windows_wait).count(),
        1,
        "the primary OS wait must appear once: {ready}"
    );
    let dependent_line = ready
        .lines()
        .find(|line| line.starts_with(&format!("{windows_dependent}:")))
        .unwrap();
    assert!(
        dependent_line.contains("waiting (unmet_dependency)")
            && dependent_line.contains(&dependency_detail)
            && dependent_line.contains(&format!("; then {scoped_windows_wait}; {no_host}")),
        "a dependency wait must preserve the secondary scoped OS wait: {ready}"
    );
    assert_eq!(
        dependent_line.matches(windows_wait).count(),
        1,
        "the secondary OS wait must appear once: {ready}"
    );
    let after = fixture.json(&["run", "readiness", "--json"]);
    assert_eq!(
        after["tasks"], before["tasks"],
        "text rendering must preserve readiness JSON"
    );

    // Last-pass records intentionally carry IDs only. Both local and pull
    // drains use the same reason and blocker wording with available statuses.
    for job in ["workspace_auto_pipeline", "workspace_pull_pipeline"] {
        let id = format!("jrun-cli-waiting-{job}");
        let now = chrono::Utc::now();
        fixture.db().execute(
            "INSERT INTO job_runs (run_id,workspace_id,job_id,attempt,state,input_json,scheduled_at,started_at,created_at,pid) VALUES (?1,?2,?3,1,'running','{}',?4,?4,?4,?5)",
            params![id, fixture.workspace_id(), job, now.to_rfc3339(), std::process::id()],
        ).unwrap();
        let pass = json!({
            "recorded_at": now, "queued": 1,
            "deferred": [{"task_id": locked, "reason": "context_lock_conflict", "blocked_by": [holder, other_holder]}],
            "excluded": [
                {"task_id": dependent, "reason": "dependency_not_done", "blocked_by": [dependency]},
                {"task_id": windows, "reason": "host_os_mismatch", "detail": windows_wait},
            ],
            "excluded_total": 2
        });
        let mut state = PipelineState::new(id.clone(), job.into(), json!({}));
        state.pull_drain.drain_last_pass =
            Some(serde_json::from_value::<DrainAdmissionPass>(pass).unwrap());
        orbit_core::app::run::write_run_state(runtime.stored(), &id, &state).unwrap();
        let before = fixture.json(&["run", "show", &id, "--no-reconcile", "--json"]);
        let shown = text(&["run", "show", &id, "--no-reconcile"]);
        assert!(shown.contains(&format!("Task {locked}: context_lock_conflict blocked-by={holder} (in-progress), {other_holder} (in-progress)")), "{shown}");
        assert!(
            shown.contains(&format!(
                "Task {dependent}: unmet_dependency {dependency_detail}"
            )),
            "{shown}"
        );
        // Only a local drain's waits are this workspace's own tasks; a pull
        // drain's come from its owner, whose hosts this one does not know.
        let host_line = if job == "workspace_auto_pipeline" {
            format!("Task {windows}: host_os_mismatch ({windows_wait}; {no_host})")
        } else {
            format!("Task {windows}: host_os_mismatch ({windows_wait})\n")
        };
        assert!(shown.contains(&host_line), "{host_line}: {shown}");
        let after = fixture.json(&["run", "show", &id, "--no-reconcile", "--json"]);
        assert_eq!(after["drain_summary"], before["drain_summary"]);
        assert_eq!(after["pipeline_state"], before["pipeline_state"]);
        assert_eq!(
            after["pipeline_state"]["drain_last_pass"]["excluded"][0]["reason"],
            "dependency_not_done"
        );
    }
}

/// A task named outside the backlog is reported under its status with the
/// next step that moves it on, never as waiting: a proposed task names the
/// approve command, a finished one needs nothing, and in-progress, review
/// and blocked tasks name their status (ORB-44565).
#[test]
fn readiness_names_status_and_next_step_for_tasks_outside_the_backlog() {
    if !isolated_run_observation(
        "run_observation::waiting_blockers::readiness_names_status_and_next_step_for_tasks_outside_the_backlog",
    ) {
        return;
    }
    let fixture = Fixture::terminal();
    let runtime = orbit_core::composition::from_roots(
        &fixture.home.join(".orbit"),
        &fixture.work.join(".orbit"),
    )
    .unwrap();
    fs::write(fixture.work.join("fixture.rs"), "fixture\n").unwrap();
    let add = |title: &str, status: TaskStatus| {
        // Archived cannot be set at creation; archive a backlog task instead.
        let initial = if status == TaskStatus::Archived {
            TaskStatus::Backlog
        } else {
            status
        };
        let id = task::add_task(
            &runtime,
            TaskAddParams {
                title: title.into(),
                description: "Outside-backlog readiness fixture".into(),
                acceptance_criteria: vec!["Status is observable".into()],
                plan: "Fixture plan".into(),
                status: Some(initial),
                task_type: Some(TaskType::Feature),
                complexity: TaskComplexity::Medium,
                context_files: vec!["file:fixture.rs".into()],
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        if status == TaskStatus::Archived {
            task::archive_task_as_operator(&runtime, &id.to_string(), false).unwrap();
        }
        id
    };
    let cases: [(TaskStatus, &str); 7] = [
        (TaskStatus::Proposed, "proposed"),
        (TaskStatus::InProgress, "in-progress"),
        (TaskStatus::Review, "review"),
        (TaskStatus::Done, "done"),
        (TaskStatus::Blocked, "blocked"),
        (TaskStatus::Archived, "archived"),
        (TaskStatus::Rejected, "rejected"),
    ];
    let mut ids: Vec<String> = Vec::new();
    for (status, name) in &cases {
        ids.push(add(&format!("{name} fixture"), *status).to_string());
    }
    // One explicit readiness read names every task outside the backlog.
    let mut json_args: Vec<&str> = vec!["run", "readiness"];
    json_args.extend(ids.iter().map(String::as_str));
    json_args.push("--json");
    let report = fixture.json(&json_args);
    let mut text_args: Vec<&str> = vec!["run", "readiness"];
    text_args.extend(ids.iter().map(String::as_str));
    let output = fixture.orbit().args(&text_args).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    for ((_, name), id) in cases.iter().zip(&ids) {
        let entry = report["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|task| task["task_id"] == id.as_str())
            .unwrap_or_else(|| panic!("{id} missing from readiness JSON: {report}"));
        assert_eq!(entry["status"], *name, "{report}");
        assert_eq!(entry["reason"], "not_backlog", "{report}");
        let detail = entry["detail"]
            .as_str()
            .unwrap_or_else(|| panic!("{id} must carry a detail: {report}"));
        assert!(
            detail.contains(name),
            "detail for a {name} task must name its status: {detail}"
        );
        let line = text
            .lines()
            .find(|line| line.starts_with(&format!("{id}:")))
            .unwrap_or_else(|| panic!("{id} missing from readiness text: {text}"));
        assert!(
            line.contains(&format!("{name} (not_backlog)")),
            "text for a {name} task must name its status: {line}"
        );
        assert!(
            !line.contains("waiting"),
            "a {name} task outside the backlog must not be called waiting: {line}"
        );
        assert!(
            line.contains(detail),
            "text for a {name} task must show its detail inline: {line}"
        );
    }
    let proposed_line = text
        .lines()
        .find(|line| line.starts_with(&format!("{}:", ids[0])))
        .unwrap();
    assert!(
        proposed_line.contains(&format!("orbit task update {} --approve", ids[0])),
        "a proposed task's line must name the approve command: {proposed_line}"
    );
}
