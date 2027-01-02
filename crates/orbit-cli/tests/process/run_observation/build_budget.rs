//! Admission capacity and durable wait metrics through the built CLI.

use orbit_types::workflow::PipelineState;

use super::*;

/// Marks a checkout as one whose builds wait for host slots.
fn ship_admission_wrapper(work: &Path) {
    fs::create_dir_all(work.join("scripts")).unwrap();
    fs::write(work.join("scripts/build-budget.py"), "").unwrap();
}

/// Inserts one running local and one running pull drain, each resized to `ceiling`.
fn seed_running_drains(fixture: &Fixture, ceiling: u32) {
    let runtime = orbit_core::composition::from_roots(
        &fixture.home.join(".orbit"),
        &fixture.work.join(".orbit"),
    )
    .unwrap();
    let now = chrono::Utc::now().to_rfc3339();
    for (run, job) in [
        ("jrun-budget-local", "workspace_auto_pipeline"),
        ("jrun-budget-pull", "workspace_pull_pipeline"),
    ] {
        fixture.db().execute("INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state, scheduled_at, started_at, created_at, pid, input_json) VALUES (?1,?2,?3,1,'running',?4,?4,?4,?5,?6)", params![run,fixture.workspace_id(),job,now,std::process::id(),r#"{"max_active_leaf_runs":8}"#]).unwrap();
        let mut state = PipelineState::new(
            run.into(),
            job.into(),
            serde_json::json!({"max_active_leaf_runs":8}),
        );
        state.set_drain_worker_limit(ceiling, 8, "fixture".into(), None, None);
        orbit_core::app::run::write_run_state(runtime.stored(), run, &state).unwrap();
    }
}

fn readiness_and_doctor_warn_for_local_and_pull_drain_capacity() {
    let fixture = Fixture::init();
    ship_admission_wrapper(&fixture.work);
    let budget = fixture.home.join(".orbit/cache/build-budget");
    fs::create_dir_all(&budget).unwrap();
    fs::write(budget.join("slots"), "2\n").unwrap();
    seed_running_drains(&fixture, 3);
    let snapshot = fixture.json(&["run", "readiness", "--json"]);
    let warnings = snapshot["capacity"]["build_budget_warnings"]
        .as_array()
        .unwrap();
    assert_eq!(warnings.len(), 2, "{snapshot}");
    for warning in warnings {
        assert!(
            ["jrun-budget-local", "jrun-budget-pull"]
                .contains(&warning["run_id"].as_str().unwrap()),
            "{warning}"
        );
        assert_eq!(warning["concurrency"], 3, "effective resized ceiling wins");
        assert_eq!(warning["build_slots"], 2);
        assert_eq!(
            warning["settings_file"],
            budget.join("slots").display().to_string()
        );
    }
    let text = fixture.orbit().args(["run", "readiness"]).output().unwrap();
    assert!(text.status.success(), "{text:?}");
    let text = String::from_utf8_lossy(&text.stdout);
    for value in [
        "3",
        "2",
        "ORBIT_BUILD_SLOTS",
        budget.join("slots").to_str().unwrap(),
    ] {
        assert!(text.contains(value), "operator capacity and remedy: {text}");
    }
    let doctor = fixture.orbit().args(["doctor", "--json"]).output().unwrap();
    let rows: Value = serde_json::from_slice(&doctor.stdout).unwrap();
    let warnings = rows
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["check"] == "build-budget")
        .collect::<Vec<_>>();
    assert_eq!(warnings.len(), 2);
    for warning in warnings {
        assert_eq!(warning["status"], "warning");
        assert!(warning["message"].as_str().unwrap().contains("3"));
        assert!(warning["message"].as_str().unwrap().contains("2"));
        assert!(
            warning["remediation"]
                .as_str()
                .unwrap()
                .contains("ORBIT_BUILD_SLOTS")
        );
        assert!(
            warning["remediation"]
                .as_str()
                .unwrap()
                .contains(budget.join("slots").to_str().unwrap())
        );
    }
    // Explicit slot settings beat the host file; equality and bypass do not warn.
    for (name, value) in [("ORBIT_BUILD_SLOTS", "3"), ("ORBIT_BUILD_BUDGET", "0")] {
        let output = fixture
            .orbit()
            .env(name, value)
            .args(["run", "readiness", "--json"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let snapshot: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            snapshot["capacity"]["build_budget_warnings"],
            serde_json::json!([])
        );
        assert_eq!(
            snapshot["capacity"]["build_budget_error"],
            serde_json::Value::Null
        );
    }
}

// APFS refuses a name that is not valid UTF-8, so only Linux can host this one.
#[cfg(target_os = "linux")]
fn readiness_warns_when_the_settings_path_is_not_utf8() {
    use std::os::unix::ffi::OsStrExt;

    let fixture = Fixture::init();
    ship_admission_wrapper(&fixture.work);
    let budget = fixture
        .home
        .join(std::ffi::OsStr::from_bytes(b"build-budget-\xff"));
    fs::create_dir_all(&budget).unwrap();
    fs::write(budget.join("slots"), "2\n").unwrap();
    seed_running_drains(&fixture, 3);
    let settings_file = budget.join("slots").display().to_string();
    let readiness = |args: &[&str]| {
        let output = fixture
            .orbit()
            .env("ORBIT_BUILD_BUDGET_DIR", &budget)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        output.stdout
    };
    let snapshot: Value =
        serde_json::from_slice(&readiness(&["run", "readiness", "--json"])).unwrap();
    let warnings = snapshot["capacity"]["build_budget_warnings"]
        .as_array()
        .unwrap();
    assert_eq!(warnings.len(), 2, "{snapshot}");
    for warning in warnings {
        assert_eq!(warning["settings_file"], settings_file);
    }
    let text = readiness(&["run", "readiness"]);
    let text = String::from_utf8_lossy(&text);
    assert!(text.contains("Build-budget warning"), "{text}");
    assert!(text.contains(&settings_file), "{text}");
}

fn readiness_and_doctor_stay_silent_for_a_checkout_outside_the_admission_wrapper() {
    // Without the wrapper, builds never wait for a slot, so the default two
    // slots govern none of them and a concurrency of four is not a mismatch.
    let fixture = Fixture::init();
    seed_running_drains(&fixture, 4);
    let snapshot = fixture.json(&["run", "readiness", "--json"]);
    assert_eq!(
        snapshot["capacity"]["build_budget_warnings"],
        serde_json::json!([]),
        "{snapshot}"
    );
    assert_eq!(snapshot["capacity"]["build_budget_error"], Value::Null);
    let text = fixture.orbit().args(["run", "readiness"]).output().unwrap();
    assert!(text.status.success(), "{text:?}");
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(!text.contains("Build-budget warning"), "{text}");
    let doctor = fixture.orbit().args(["doctor", "--json"]).output().unwrap();
    let rows: Value = serde_json::from_slice(&doctor.stdout).unwrap();
    let build_budget = rows
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["check"] == "build-budget")
        .collect::<Vec<_>>();
    assert_eq!(build_budget.len(), 1, "{rows}");
    assert_eq!(build_budget[0]["status"], "ok");
    // The same drains warn once the checkout ships the wrapper, so the silence
    // above comes from the checkout rather than from drains being missed.
    ship_admission_wrapper(&fixture.work);
    let snapshot = fixture.json(&["run", "readiness", "--json"]);
    let warnings = snapshot["capacity"]["build_budget_warnings"]
        .as_array()
        .unwrap();
    assert_eq!(warnings.len(), 2, "{snapshot}");
    for warning in warnings {
        assert_eq!(warning["concurrency"], 4);
        assert_eq!(warning["build_slots"], 2);
    }
}

// Symbolic links are created with a Unix-only API.
#[cfg(unix)]
fn readiness_stays_silent_when_the_wrapper_link_resolves_outside_the_checkout() {
    // A link into another directory is not a wrapper the checkout ships. Swapping
    // it for a regular file shows the same drains do warn, so the silence comes
    // from the containment check rather than from drains being missed.
    let fixture = Fixture::init();
    let outside = fixture.home.join("elsewhere-build-budget.py");
    fs::write(&outside, "").unwrap();
    fs::create_dir_all(fixture.work.join("scripts")).unwrap();
    let wrapper = fixture.work.join("scripts/build-budget.py");
    std::os::unix::fs::symlink(&outside, &wrapper).unwrap();
    seed_running_drains(&fixture, 4);
    let snapshot = fixture.json(&["run", "readiness", "--json"]);
    assert_eq!(
        snapshot["capacity"]["build_budget_warnings"],
        serde_json::json!([]),
        "{snapshot}"
    );
    fs::remove_file(&wrapper).unwrap();
    fs::write(&wrapper, "").unwrap();
    let snapshot = fixture.json(&["run", "readiness", "--json"]);
    let warnings = snapshot["capacity"]["build_budget_warnings"]
        .as_array()
        .unwrap();
    assert_eq!(warnings.len(), 2, "{snapshot}");
}

fn invalid_build_slots_setting_surfaces_as_advisory_in_readiness_and_doctor() {
    let fixture = Fixture::init();
    let output = fixture
        .orbit()
        .env("ORBIT_BUILD_SLOTS", "invalid")
        .args(["run", "readiness", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let snapshot: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        snapshot["capacity"]["build_budget_warnings"],
        serde_json::json!([])
    );
    let error = snapshot["capacity"]["build_budget_error"]
        .as_str()
        .expect("build_budget_error string");
    assert!(
        error.contains("ORBIT_BUILD_SLOTS"),
        "error names invalid setting: {error}"
    );
    assert!(snapshot["capacity"]["free_slots"].is_number());
    assert!(snapshot["capacity"]["max_active_leaf_runs"].is_number());

    let text = fixture
        .orbit()
        .env("ORBIT_BUILD_SLOTS", "invalid")
        .args(["run", "readiness"])
        .output()
        .unwrap();
    assert!(text.status.success(), "{text:?}");
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(
        text.contains(error),
        "text output surfaces setting error: {text}"
    );

    let doctor = fixture
        .orbit()
        .env("ORBIT_BUILD_SLOTS", "invalid")
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    let rows: Value = serde_json::from_slice(&doctor.stdout).unwrap();
    let warnings = rows
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["check"] == "build-budget")
        .collect::<Vec<_>>();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0]["status"], "warning");
    assert!(
        warnings[0]["message"]
            .as_str()
            .unwrap()
            .contains("ORBIT_BUILD_SLOTS")
    );
}

fn leaf_show_retains_failed_attempt_and_live_wait_statistics() {
    let fixture = Fixture::init();
    let workspace = fixture.workspace_id();
    let run = "jrun-budget-leaf";
    let now = chrono::Utc::now().to_rfc3339();
    let db = fixture.db();
    db.execute("INSERT INTO job_runs (run_id,workspace_id,job_id,attempt,state,scheduled_at,started_at,finished_at,created_at) VALUES (?1,?2,'task_claimed_pr_pipeline',1,'failed',?3,?3,?3,?3)",params![run,workspace,now]).unwrap();
    let events = [
        serde_json::json!({"body_kind":"step_started", "step_id":"implement_one"}),
        serde_json::json!({"body_kind":"cli_invocation_process", "provider":"claude", "pid":999999}),
        serde_json::json!({"body_kind":"cli_invocation_build_budget", "provider":"claude", "count":1,"total_ms":3000,"longest_ms":3000,"queued_wall_ms":3000,"deadline_extension_ms":3000}),
        serde_json::json!({"body_kind":"cli_invocation_build_budget", "provider":"claude", "count":2,"total_ms":5500,"longest_ms":3500,"queued_wall_ms":5000,"deadline_extension_ms":4000}),
        serde_json::json!({"body_kind":"cli_invocation_finished", "provider":"claude", "timed_out":true,"duration_ms":8000}),
    ];
    for (index, mut event) in events.into_iter().enumerate() {
        let id = format!("budget-event-{index}");
        event["event_id"] = serde_json::json!(id);
        event["ts"] = serde_json::json!(now);
        event["step_id"] = serde_json::json!("implement_one");
        db.execute("INSERT INTO v2_audit_events (workspace_id,event_id,source,schema_version,event_type,ts,run_id,agent_identity,payload_json) VALUES (?1,?2,'v2_envelope',1,'activity.progress',?3,?4,'fixture',?5)",params![workspace,id,now,run,event.to_string()]).unwrap();
    }
    let shown = fixture.json(&["run", "show", run, "--no-reconcile", "--json"]);
    let process = &shown["provider_processes"][0];
    assert_eq!(process["timed_out"], true);
    let waits = &process["build_budget_waits"];
    assert_eq!(
        waits["count"], 2,
        "cumulative snapshots do not double count: {shown}"
    );
    assert_eq!(waits["total_ms"], 5500);
    assert_eq!(waits["longest_ms"], 3500);
    assert_eq!(waits["queued_wall_ms"], 5000);
    assert_eq!(waits["deadline_extension_ms"], 4000);
    let output = fixture
        .orbit()
        .args(["run", "show", run, "--no-reconcile"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    for value in ["count 2", "total 5.500s", "longest 3.500s"] {
        assert!(text.contains(value), "leaf wait diagnostics: {text}");
    }
}

#[test]
fn build_capacity_contracts() {
    if !isolated_run_observation("run_observation::build_budget::build_capacity_contracts") {
        return;
    }
    for (name, check) in [
        (
            "readiness_and_doctor_warn_for_local_and_pull_drain_capacity",
            readiness_and_doctor_warn_for_local_and_pull_drain_capacity as fn(),
        ),
        #[cfg(target_os = "linux")]
        (
            "readiness_warns_when_the_settings_path_is_not_utf8",
            readiness_warns_when_the_settings_path_is_not_utf8 as fn(),
        ),
        (
            "readiness_and_doctor_stay_silent_for_a_checkout_outside_the_admission_wrapper",
            readiness_and_doctor_stay_silent_for_a_checkout_outside_the_admission_wrapper as fn(),
        ),
        #[cfg(unix)]
        (
            "readiness_stays_silent_when_the_wrapper_link_resolves_outside_the_checkout",
            readiness_stays_silent_when_the_wrapper_link_resolves_outside_the_checkout as fn(),
        ),
        (
            "invalid_build_slots_setting_surfaces_as_advisory_in_readiness_and_doctor",
            invalid_build_slots_setting_surfaces_as_advisory_in_readiness_and_doctor as fn(),
        ),
        (
            "leaf_show_retains_failed_attempt_and_live_wait_statistics",
            leaf_show_retains_failed_attempt_and_live_wait_statistics as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
    }
}
