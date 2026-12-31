//! A drain started while another runs waits as a pending successor. Readiness
//! names what its window will do once it starts — ceiling, completion, crews,
//! window and the pass-listed names its start did not hold — and which Claude
//! crews in it start without a worker credential. Cancelling it leaves the
//! live drain alone.

use super::*;
use crate::child_guard::ChildGuard;

const LIVE: &str = "jrun-queued-live";

const QUEUED_CLAUDE: &str = "jrun-queued-claude";

const QUEUED_CODEX: &str = "jrun-queued-codex";

const FINISHED: &str = "jrun-queued-finished";

const CREDENTIALS: [&str; 2] = ["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY"];

/// Lists both Claude credentials in `execution.env.pass` and adds a Claude
/// crew beside the fixture's Codex `sol`.
fn configure_claude_crew_and_pass_list(fixture: &Fixture) {
    use toml_edit::{Array, DocumentMut, value};
    let path = fixture.home.join(".orbit/config.toml");
    let mut config: DocumentMut = fs::read_to_string(&path).unwrap().parse().unwrap();
    config["crews"]["opus"]["enabled"] = value(true);
    config["crews"]["opus"]["provider"] = value("claude");
    config["crews"]["opus"]["model"] = value("claude-opus-5-5");
    config["crews"]["opus"]["backend"] = value("cli");
    let mut pass = Array::new();
    for name in ["HOME", "PATH"].into_iter().chain(CREDENTIALS) {
        pass.push(name);
    }
    config["execution"]["env"]["pass"] = value(pass);
    fs::write(&path, config.to_string()).unwrap();
}

fn insert_drain(
    fixture: &Fixture,
    runtime: &Run,
    run_id: &str,
    state: &str,
    input: &Value,
    at: chrono::DateTime<chrono::Utc>,
    shape: impl FnOnce(&mut orbit_types::workflow::PipelineState),
) {
    let at_text = at.to_rfc3339();
    let pid = (state == "running").then(std::process::id);
    let started = (state == "running").then(|| at_text.clone());
    fixture.db().execute(
        "INSERT INTO job_runs (run_id,workspace_id,job_id,attempt,state,input_json,scheduled_at,started_at,created_at,pid) VALUES (?1,?2,'workspace_auto_pipeline',1,?3,?4,?5,?6,?5,?7)",
        params![run_id, fixture.workspace_id(), state, input.to_string(), at_text, started, pid],
    ).unwrap();
    let mut run_state = orbit_types::workflow::PipelineState::new(
        run_id.into(),
        "workspace_auto_pipeline".into(),
        input.clone(),
    );
    shape(&mut run_state);
    orbit_core::app::run::write_run_state(runtime.stored(), run_id, &run_state).unwrap();
}

#[test]
fn readiness_lists_queued_drains_with_their_window_and_credential_gap() {
    if !isolated_run_observation(
        "run_observation::queued_drains::readiness_lists_queued_drains_with_their_window_and_credential_gap",
    ) {
        return;
    }
    let fixture = Fixture::terminal();
    configure_claude_crew_and_pass_list(&fixture);
    let runtime = orbit_core::composition::from_roots(
        &fixture.home.join(".orbit"),
        &fixture.work.join(".orbit"),
    )
    .unwrap();
    let now = chrono::Utc::now();
    let deadline =
        (now + chrono::Duration::hours(3)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    insert_drain(
        &fixture,
        &runtime,
        LIVE,
        "running",
        &serde_json::json!({"for_seconds": 28800, "allowed_crews": ["opus"]}),
        now - chrono::Duration::hours(5),
        |state| {
            state.record_pipeline_output("open_window", serde_json::json!({"deadline": deadline}))
        },
    );
    let unset: Vec<String> = CREDENTIALS.iter().map(ToString::to_string).collect();
    // The 2026-10-21 shape: a second window whose start held neither Claude
    // credential while a Claude crew is in its window.
    insert_drain(
        &fixture,
        &runtime,
        QUEUED_CLAUDE,
        "pending",
        &serde_json::json!({"for_seconds": 28800, "max_active_leaf_runs": "3", "completion": "done", "allowed_crews": ["opus"]}),
        now - chrono::Duration::minutes(2),
        |state| state.env_pass_unset = unset.clone(),
    );
    // The same gap with only a Codex crew in the window is not flagged.
    insert_drain(
        &fixture,
        &runtime,
        QUEUED_CODEX,
        "pending",
        &serde_json::json!({"for_seconds": 0, "allowed_crews": ["sol"]}),
        now - chrono::Duration::minutes(1),
        |state| state.env_pass_unset = unset.clone(),
    );

    let readiness = fixture.json(&["run", "readiness", "--json"]);
    let capacity = &readiness["capacity"];
    assert_eq!(capacity["drain_run_id"], LIVE, "{capacity:#}");
    let queued = |id: &str| {
        capacity["queued_drains"]
            .as_array()
            .unwrap()
            .iter()
            .find(|drain| drain["run_id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("{id} missing from queued_drains: {capacity:#}"))
    };
    let order: Vec<&str> = capacity["queued_drains"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|drain| drain["run_id"].as_str())
        .collect();
    assert_eq!(
        order,
        [QUEUED_CLAUDE, QUEUED_CODEX],
        "queued drains are listed in the order they start: {capacity:#}"
    );
    let claude = queued(QUEUED_CLAUDE);
    assert_eq!(claude["completion"], "done", "{claude}");
    assert_eq!(claude["max_active_leaf_runs"], 3, "{claude}");
    assert_eq!(
        claude["allowed_crews"],
        serde_json::json!(["opus"]),
        "{claude}"
    );
    assert_eq!(claude["for_seconds"], 28800, "{claude}");
    assert_eq!(
        claude["env_pass_unset"],
        serde_json::json!(CREDENTIALS),
        "names only: {claude}"
    );
    assert_eq!(
        claude["uncredentialed_crews"],
        serde_json::json!(["opus"]),
        "a Claude crew with every listed credential unset is flagged: {claude}"
    );
    let codex = queued(QUEUED_CODEX);
    assert_eq!(codex["completion"], "review", "{codex}");
    assert_eq!(codex["max_active_leaf_runs"], 5, "{codex}");
    assert_eq!(codex["for_seconds"], 0, "{codex}");
    assert_eq!(
        codex["uncredentialed_crews"],
        serde_json::json!([]),
        "a window with no Claude crew needs no Claude credential: {codex}"
    );

    assert_eq!(claude["wait_reason"], "live_predecessor");
    assert_eq!(claude["blocking_run_id"], LIVE);
    assert!(claude["wait_seconds"].as_u64().unwrap() >= 120);

    let text = fixture.orbit().args(["run", "readiness"]).output().unwrap();
    assert!(text.status.success(), "{text:?}");
    let text = String::from_utf8(text.stdout).unwrap();
    // The readiness text prints the deadline in the short UTC form (the JSON
    // above keeps the full RFC 3339 `deadline`): same-day stamps are `HH:MM`.
    let deadline_at: chrono::DateTime<chrono::Utc> = deadline.parse().unwrap();
    let now = chrono::Utc::now();
    let deadline_short =
        if deadline_at.format("%Y-%m-%d").to_string() == now.format("%Y-%m-%d").to_string() {
            deadline_at.format("%H:%M").to_string()
        } else if deadline_at.format("%Y").to_string() == now.format("%Y").to_string() {
            deadline_at.format("%m-%d %H:%M").to_string()
        } else {
            deadline_at.format("%Y-%m-%d %H:%M").to_string()
        };
    assert!(
        text.contains(&format!(
            "Queued drain: {QUEUED_CLAUDE} (completion: done; ceiling: 3; crews: opus; window: 8h 0m 0s); waiting behind {LIVE} (window closes {deadline_short}); wait age:"
        )),
        "{text}"
    );
    assert!(
        text.contains("  Unset env: CLAUDE_CODE_OAUTH_TOKEN, ANTHROPIC_API_KEY."),
        "{text}"
    );
    assert!(
        text.contains("  Starts without a Claude worker credential for crews: opus."),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "Queued drain: {QUEUED_CODEX} (completion: review; ceiling: 5; crews: sol; window: single pass)"
        )),
        "{text}"
    );
    assert_eq!(
        text.matches("Starts without a Claude worker credential")
            .count(),
        1,
        "only the Claude window is flagged: {text}"
    );

    // The dashboard's queued Cancel uses this per-run cancel: it ends that
    // window alone, and the live drain keeps running.
    let cancelled = fixture.json(&["run", "cancel", QUEUED_CLAUDE, "--confirm", "--json"]);
    assert_eq!(cancelled["outcome"], "cancelled", "{cancelled}");
    assert_eq!(fixture.run_state(QUEUED_CLAUDE), "cancelled");
    assert_eq!(fixture.run_state(LIVE), "running");
    let after = fixture.json(&["run", "readiness", "--json"]);
    let remaining: Vec<&str> = after["capacity"]["queued_drains"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|drain| drain["run_id"].as_str())
        .collect();
    assert_eq!(remaining, [QUEUED_CODEX], "{after:#}");
    assert_eq!(after["capacity"]["drain_run_id"], LIVE, "{after:#}");
}

#[test]
fn readiness_distinguishes_unknown_and_stopped_launchers() {
    if !isolated_run_observation(
        "run_observation::queued_drains::readiness_distinguishes_unknown_and_stopped_launchers",
    ) {
        return;
    }
    let fixture = Fixture::terminal();
    let runtime = orbit_core::composition::from_roots(
        &fixture.home.join(".orbit"),
        &fixture.work.join(".orbit"),
    )
    .unwrap();
    insert_drain(
        &fixture,
        &runtime,
        QUEUED_CODEX,
        "pending",
        &json!({}),
        chrono::Utc::now(),
        |_| {},
    );
    let unknown = fixture.json(&["run", "readiness", "--json"]);
    assert_eq!(
        unknown["capacity"]["queued_drains"][0]["wait_reason"],
        "unknown_liveness"
    );
    assert!(unknown["capacity"]["queued_drains"][0]["blocking_run_id"].is_null());
    #[cfg(unix)]
    {
        fixture
            .db()
            .execute(
                "UPDATE job_runs SET pid = 2147483647 WHERE run_id = ?1",
                params![QUEUED_CODEX],
            )
            .unwrap();
        let stalled = fixture.json(&["run", "readiness", "--json"]);
        assert_eq!(
            stalled["capacity"]["queued_drains"][0]["wait_reason"],
            "stalled_launcher"
        );
    }
}

/// Pins the drain job's `max_active_runs`, the ceiling worker admission reads.
fn write_drain_job(fixture: &Fixture, max_active_runs: u32) {
    fixture.write_job(
        "workspace_auto_pipeline.yaml",
        &format!(
            concat!(
                "schemaVersion: 2\nkind: Job\nmetadata:\n  name: workspace_auto_pipeline\n",
                "spec:\n  state: enabled\n  kind: workflow\n  max_active_runs: {}\n  steps:\n",
                "    - id: nap\n      default_input:\n        seconds: 0\n      spec:\n",
                "        type: deterministic\n        action: sleep\n        config: {{}}\n",
            ),
            max_active_runs
        ),
    );
}

#[test]
fn readiness_reports_a_free_job_slot_and_a_pending_queue_blocker() {
    if !isolated_run_observation(
        "run_observation::queued_drains::readiness_reports_a_free_job_slot_and_a_pending_queue_blocker",
    ) {
        return;
    }
    let fixture = Fixture::terminal();
    let runtime = orbit_core::composition::from_roots(
        &fixture.home.join(".orbit"),
        &fixture.work.join(".orbit"),
    )
    .unwrap();
    let now = chrono::Utc::now();
    let claim = |run_id: &str| {
        fixture
            .db()
            .execute(
                "UPDATE job_runs SET pid = ?1 WHERE run_id = ?2",
                params![std::process::id(), run_id],
            )
            .unwrap();
    };
    let queued = |snapshot: &Value, id: &str| {
        snapshot["capacity"]["queued_drains"]
            .as_array()
            .unwrap()
            .iter()
            .find(|drain| drain["run_id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("{id} missing: {snapshot:#}"))
    };

    // A running drain and a ceiling of two: the pending successor has a free
    // slot and its live launcher starts it, so nothing blocks it.
    write_drain_job(&fixture, 2);
    insert_drain(
        &fixture,
        &runtime,
        LIVE,
        "running",
        &json!({}),
        now - chrono::Duration::minutes(5),
        |_| {},
    );
    insert_drain(
        &fixture,
        &runtime,
        QUEUED_CODEX,
        "pending",
        &json!({}),
        now - chrono::Duration::minutes(1),
        |_| {},
    );
    claim(QUEUED_CODEX);
    let snapshot = fixture.json(&["run", "readiness", "--json"]);
    let free = queued(&snapshot, QUEUED_CODEX);
    assert_eq!(free["wait_reason"], "slot_free", "{free}");
    assert!(free["blocking_run_id"].is_null(), "{free}");
    let text = fixture.orbit().args(["run", "readiness"]).output().unwrap();
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(
        text.contains("job slot free; its launcher is starting it"),
        "{text}"
    );
    assert!(
        !text.contains(&format!("waiting behind {LIVE}")),
        "a free slot is not a wait: {text}"
    );

    // A ceiling of one with both launchers alive and both runs pending: the
    // scheduler queues the later one behind the earlier one.
    fixture
        .db()
        .execute(
            "DELETE FROM job_runs WHERE run_id IN (?1, ?2)",
            params![LIVE, QUEUED_CODEX],
        )
        .unwrap();
    write_drain_job(&fixture, 1);
    insert_drain(
        &fixture,
        &runtime,
        QUEUED_CLAUDE,
        "pending",
        &json!({}),
        now - chrono::Duration::minutes(3),
        |_| {},
    );
    insert_drain(
        &fixture,
        &runtime,
        QUEUED_CODEX,
        "pending",
        &json!({}),
        now - chrono::Duration::minutes(2),
        |_| {},
    );
    claim(QUEUED_CLAUDE);
    claim(QUEUED_CODEX);
    let snapshot = fixture.json(&["run", "readiness", "--json"]);
    let head = queued(&snapshot, QUEUED_CLAUDE);
    assert_eq!(head["wait_reason"], "slot_free", "{head}");
    assert!(head["blocking_run_id"].is_null(), "{head}");
    let behind = queued(&snapshot, QUEUED_CODEX);
    assert_eq!(behind["wait_reason"], "live_predecessor", "{behind}");
    assert_eq!(behind["blocking_run_id"], QUEUED_CLAUDE, "{behind}");
}

/// The text line for one queued drain, read from the public readiness output.
fn queued_line<'a>(text: &'a str, run_id: &str) -> &'a str {
    text.lines()
        .find(|line| line.starts_with(&format!("Queued drain: {run_id} ")))
        .unwrap_or_else(|| panic!("{run_id} missing from readiness: {text}"))
}

#[test]
fn readiness_keeps_a_finished_drains_window_off_a_pending_blocker() {
    if !isolated_run_observation(
        "run_observation::queued_drains::readiness_keeps_a_finished_drains_window_off_a_pending_blocker",
    ) {
        return;
    }
    let fixture = Fixture::terminal();
    let runtime = orbit_core::composition::from_roots(
        &fixture.home.join(".orbit"),
        &fixture.work.join(".orbit"),
    )
    .unwrap();
    let now = chrono::Utc::now();
    let claim = |run_id: &str| {
        fixture
            .db()
            .execute(
                "UPDATE job_runs SET pid = ?1 WHERE run_id = ?2",
                params![std::process::id(), run_id],
            )
            .unwrap();
    };
    // A finished drain whose window closed an hour ago. No drain is live, so
    // the snapshot's `ends_at` is this drain's deadline, not the blocker's.
    let finished_deadline =
        (now - chrono::Duration::hours(1)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    write_drain_job(&fixture, 1);
    insert_drain(
        &fixture,
        &runtime,
        FINISHED,
        "success",
        &json!({"for_seconds": 28800}),
        now - chrono::Duration::hours(9),
        |state| state.record_pipeline_output("open_window", json!({"deadline": finished_deadline})),
    );
    // Two live pending launchers at a ceiling of one: the second waits behind
    // the first, which is pending and has no window deadline of its own.
    insert_drain(
        &fixture,
        &runtime,
        QUEUED_CLAUDE,
        "pending",
        &json!({}),
        now - chrono::Duration::minutes(3),
        |_| {},
    );
    insert_drain(
        &fixture,
        &runtime,
        QUEUED_CODEX,
        "pending",
        &json!({}),
        now - chrono::Duration::minutes(2),
        |_| {},
    );
    claim(QUEUED_CLAUDE);
    claim(QUEUED_CODEX);

    let snapshot = fixture.json(&["run", "readiness", "--json"]);
    let capacity = &snapshot["capacity"];
    // The mismatch is live: the snapshot carries the finished drain's deadline.
    assert!(capacity["drain_run_id"].is_null(), "{capacity:#}");
    assert_eq!(
        capacity["ends_at"],
        finished_deadline.as_str(),
        "{capacity:#}"
    );
    let behind = capacity["queued_drains"]
        .as_array()
        .unwrap()
        .iter()
        .find(|drain| drain["run_id"] == QUEUED_CODEX)
        .cloned()
        .unwrap_or_else(|| panic!("{QUEUED_CODEX} missing: {capacity:#}"));
    assert_eq!(behind["wait_reason"], "live_predecessor", "{behind}");
    assert_eq!(behind["blocking_run_id"], QUEUED_CLAUDE, "{behind}");

    let text = fixture.orbit().args(["run", "readiness"]).output().unwrap();
    assert!(text.status.success(), "{text:?}");
    let text = String::from_utf8(text.stdout).unwrap();
    let line = queued_line(&text, QUEUED_CODEX);
    assert!(
        line.contains(&format!("waiting behind {QUEUED_CLAUDE}; wait age:")),
        "{line}"
    );
    assert!(
        !text.contains(&finished_deadline),
        "a finished drain's window is not the pending blocker's: {text}"
    );
}

#[test]
fn readiness_keeps_an_unrelated_active_drains_window_off_a_pending_blocker() {
    if !isolated_run_observation(
        "run_observation::queued_drains::readiness_keeps_an_unrelated_active_drains_window_off_a_pending_blocker",
    ) {
        return;
    }
    let fixture = Fixture::terminal();
    let runtime = orbit_core::composition::from_roots(
        &fixture.home.join(".orbit"),
        &fixture.work.join(".orbit"),
    )
    .unwrap();
    let now = chrono::Utc::now();
    let claim = |run_id: &str| {
        fixture
            .db()
            .execute(
                "UPDATE job_runs SET pid = ?1 WHERE run_id = ?2",
                params![std::process::id(), run_id],
            )
            .unwrap();
    };
    // Two slots. The earliest launcher is pending and heads the queue; the
    // live drain runs behind it with its own window, and the later launcher
    // waits behind the head, not behind the live drain.
    let active_deadline =
        (now + chrono::Duration::hours(3)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    write_drain_job(&fixture, 2);
    insert_drain(
        &fixture,
        &runtime,
        QUEUED_CLAUDE,
        "pending",
        &json!({}),
        now - chrono::Duration::minutes(5),
        |_| {},
    );
    insert_drain(
        &fixture,
        &runtime,
        LIVE,
        "running",
        &json!({"for_seconds": 28800}),
        now - chrono::Duration::minutes(3),
        |state| state.record_pipeline_output("open_window", json!({"deadline": active_deadline})),
    );
    insert_drain(
        &fixture,
        &runtime,
        QUEUED_CODEX,
        "pending",
        &json!({}),
        now - chrono::Duration::minutes(1),
        |_| {},
    );
    claim(QUEUED_CLAUDE);
    claim(QUEUED_CODEX);

    let snapshot = fixture.json(&["run", "readiness", "--json"]);
    let capacity = &snapshot["capacity"];
    assert_eq!(capacity["drain_run_id"], LIVE, "{capacity:#}");
    assert_eq!(
        capacity["ends_at"],
        active_deadline.as_str(),
        "{capacity:#}"
    );
    let behind = capacity["queued_drains"]
        .as_array()
        .unwrap()
        .iter()
        .find(|drain| drain["run_id"] == QUEUED_CODEX)
        .cloned()
        .unwrap_or_else(|| panic!("{QUEUED_CODEX} missing: {capacity:#}"));
    assert_eq!(behind["wait_reason"], "live_predecessor", "{behind}");
    assert_eq!(behind["blocking_run_id"], QUEUED_CLAUDE, "{behind}");

    let text = fixture.orbit().args(["run", "readiness"]).output().unwrap();
    assert!(text.status.success(), "{text:?}");
    let text = String::from_utf8(text.stdout).unwrap();
    let line = queued_line(&text, QUEUED_CODEX);
    assert!(
        line.contains(&format!("waiting behind {QUEUED_CLAUDE}; wait age:")),
        "{line}"
    );
    assert!(
        !line.contains("window closes"),
        "the live drain's window is not the pending blocker's: {line}"
    );
}

#[test]
fn queued_worker_starts_after_predecessor_exits() {
    if !isolated_run_observation(
        "run_observation::queued_drains::queued_worker_starts_after_predecessor_exits",
    ) {
        return;
    }
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let fixture = Fixture::terminal();
    fixture.write_job(
        "workspace_auto_pipeline.yaml",
        concat!(
            "schemaVersion: 2\nkind: Job\nmetadata:\n  name: workspace_auto_pipeline\n",
            "spec:\n  state: enabled\n  kind: workflow\n  max_active_runs: 1\n  steps:\n",
            "    - id: nap\n      default_input:\n        seconds: 0\n      spec:\n",
            "        type: deterministic\n        action: sleep\n        config: {}\n",
        ),
    );
    let runtime = orbit_core::composition::from_roots(
        &fixture.home.join(".orbit"),
        &fixture.work.join(".orbit"),
    )
    .unwrap();
    insert_drain(
        &fixture,
        &runtime,
        LIVE,
        "running",
        &json!({}),
        chrono::Utc::now() - chrono::Duration::minutes(1),
        |_| {},
    );
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_orbit"));
    clear_std_authority(&mut cmd);
    cmd.args(["run", "job", "workspace_auto_pipeline", "--wait", "--json"])
        .current_dir(&fixture.work)
        .env("HOME", &fixture.home)
        .env("USERPROFILE", &fixture.home)
        .env("PATH", fixture.home.join("empty-bin"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut launcher = ChildGuard::spawn(&mut cmd).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let successor = loop {
        let row: Option<String> = fixture.db().query_row(
            "SELECT run_id FROM job_runs WHERE job_id = 'workspace_auto_pipeline' AND run_id != ?1 AND state = 'pending'",
            params![LIVE], |row| row.get(0),
        ).ok();
        if let Some(id) = row {
            break id;
        }
        assert!(
            launcher.try_wait().unwrap().is_none(),
            "launcher exited before queueing"
        );
        assert!(Instant::now() < deadline, "successor was not queued");
        std::thread::sleep(Duration::from_millis(50));
    };
    let snapshot = fixture.json(&["run", "readiness", "--json"]);
    let queued = &snapshot["capacity"]["queued_drains"][0];
    assert_eq!(queued["run_id"], successor);
    assert_eq!(queued["wait_reason"], "live_predecessor");
    assert_eq!(queued["blocking_run_id"], LIVE);
    fixture
        .db()
        .execute(
            "UPDATE job_runs SET state = 'success', finished_at = ?1 WHERE run_id = ?2",
            params![chrono::Utc::now().to_rfc3339(), LIVE],
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = launcher.try_wait().unwrap() {
            assert!(status.success(), "successor launcher failed: {status}");
            break;
        }
        assert!(Instant::now() < deadline, "successor did not finish");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(fixture.run_state(&successor), "success");
    let snapshot = fixture.json(&["run", "readiness", "--json"]);
    assert_eq!(
        snapshot["capacity"]["queued_drains"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
}
