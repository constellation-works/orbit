//! History filters reach SQL before the page cap; task identity and timing
//! are visible through the built CLI without scraping persisted input.

use chrono::{Duration, Utc};
use orbit_core::app::run::job_run_to_json;
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_types::workflow::{ChildDispatch, DrainWorkerLimit, JobRunTrigger, PipelineState};
use serde_json::json;

use super::*;

#[test]
fn malformed_duration_since_errors_show_accepted_format_without_mutating_runs() {
    if !isolated_run_observation(
        "run_observation::run_history::malformed_duration_since_errors_show_accepted_format_without_mutating_runs",
    ) {
        return;
    }
    let fixture = Fixture::terminal();
    let before = fixture.snapshot();
    for since in ["bogus", "12", ""] {
        let args = [
            "run",
            "history",
            "--no-reconcile",
            "--since",
            since,
            "--json",
        ];
        let output = fixture.orbit().args(args).output().unwrap();
        assert!(
            !output.status.success(),
            "{args:?} accepted malformed input"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("30m"), "{args:?}: {stderr}");
        assert_eq!(fixture.snapshot(), before, "{args:?} must not mutate runs");
    }
}

/// NDJSON exposes ordered history rows, including folded rows, without the
/// JSON envelope or an empty-list sentinel.
#[test]
fn history_ndjson_streams_rows_without_envelopes() {
    if !isolated_run_observation(
        "run_observation::run_history::history_ndjson_streams_rows_without_envelopes",
    ) {
        return;
    }
    use orbit_types::workflow::RunRootCause;

    let fixture = Fixture::terminal();
    let workspace_id = fixture.workspace_id();
    let db = fixture.db();
    for (id, hours) in [
        ("jrun-stream-echo", 1),
        ("jrun-stream-other", 2),
        ("jrun-stream-root", 3),
    ] {
        let at = (Utc::now() - Duration::hours(hours)).to_rfc3339();
        db.execute(
            "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state,
                scheduled_at, started_at, finished_at, created_at)
             VALUES (?1, ?2, 'task_pr_pipeline', 1, 'failed', ?3, ?3, ?3, ?3)",
            params![id, workspace_id, at],
        )
        .unwrap();
    }
    let state = PipelineState {
        root_cause: Some(RunRootCause {
            leaf_run_id: "jrun-stream-root".into(),
            task_id: None,
            step: Some("implement".into()),
            code: Some("provider_limit".into()),
        }),
        ..PipelineState::new(
            "jrun-stream-echo".into(),
            "task_pr_pipeline".into(),
            json!({}),
        )
    };
    db.execute(
        "INSERT INTO job_run_states (workspace_id, run_id, pipeline_state_json)
         VALUES (?1, 'jrun-stream-echo', ?2)",
        params![workspace_id, serde_json::to_string(&state).unwrap()],
    )
    .unwrap();

    let future = (Utc::now() + Duration::hours(1)).to_rfc3339();
    for (flags, key, count) in [
        (vec![], "runs", 3),
        (vec!["--incidents"], "runs", 2),
        (vec!["--failures"], "failures", 2),
    ] {
        for empty in [false, true] {
            let mut args = vec![
                "run",
                "history",
                "--no-reconcile",
                "--job",
                "task_pr_pipeline",
            ];
            args.extend_from_slice(&flags);
            if empty {
                args.extend(["--since", &future]);
            }
            let doc = fixture.json(&[args.as_slice(), &["--json"]].concat());
            let rows = doc[key].as_array().unwrap();
            assert_eq!(doc.as_object().unwrap().len(), 1, "{doc}");
            assert_eq!(rows.len(), if empty { 0 } else { count }, "{doc}");
            if flags.is_empty() && !empty {
                assert_eq!(
                    rows.iter()
                        .map(|row| row["run_id"].as_str().unwrap())
                        .collect::<Vec<_>>(),
                    ["jrun-stream-echo", "jrun-stream-other", "jrun-stream-root"]
                );
            }
            let output = fixture
                .orbit()
                .args(&args)
                .args(["--format", "ndjson"])
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            let stdout = String::from_utf8(output.stdout).unwrap();
            let records = stdout
                .lines()
                .map(|line| {
                    let record: serde_json::Value = serde_json::from_str(line).unwrap();
                    assert!(record.is_object(), "{record}");
                    record
                })
                .collect::<Vec<_>>();
            assert_eq!(&records, rows, "flags={flags:?}, empty={empty}: {stdout}");
            if empty {
                assert!(stdout.is_empty(), "{stdout}");
            }
        }
    }
}

/// V2 worker diagnostics name the job; the failing YAML step comes from the
/// root's audit/checkpoint or the echo's recorded cause, even off-page.
#[test]
fn history_failures_resolves_synthetic_job_diagnostics() {
    if !isolated_run_observation(
        "run_observation::run_history::history_failures_resolves_synthetic_job_diagnostics",
    ) {
        return;
    }
    use orbit_types::workflow::{PipelineState, RunRootCause};

    const ROOT: &str = "jrun-diagnostic-root";
    let fixture = Fixture::terminal();
    let runtime = orbit_core::composition::from_roots(
        &fixture.home.join(".orbit"),
        &fixture.work.join(".orbit"),
    )
    .unwrap();
    let task_id = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Synthetic diagnostic failure".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let workspace_id = fixture.workspace_id();
    let db = fixture.db();
    for (id, hours) in [
        (ROOT, 48),
        ("jrun-diagnostic-echo", 2),
        ("jrun-diagnostic-echo2", 1),
    ] {
        let at = (Utc::now() - Duration::hours(hours)).to_rfc3339();
        let job = if id == ROOT {
            "task_pr_pipeline"
        } else {
            "task_auto_pipeline"
        };
        db.execute(
            "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state,
                scheduled_at, started_at, finished_at, created_at, resolved_crew, input_json)
             VALUES (?1, ?2, ?4, 1, 'failed', ?3, ?3, ?3, ?3, 'sol', ?5)",
            params![
                id,
                workspace_id,
                at,
                job,
                json!({"task_ids":[task_id]}).to_string()
            ],
        )
        .unwrap();
        db.execute(
            "INSERT INTO job_run_steps (workspace_id, run_id, step_index, target_type,
                target_id, state, started_at, finished_at, error_code, error_message)
             VALUES (?1, ?2, 0, 'job', ?4, 'failed', ?3, ?3,
                'provider_limit', 'provider quota exhausted')",
            params![workspace_id, id, at, job],
        )
        .unwrap();
        if id != ROOT {
            let mut state = PipelineState::new(id.into(), job.into(), json!({}));
            state.root_cause = Some(RunRootCause {
                leaf_run_id: ROOT.into(),
                task_id: Some(task_id.clone()),
                step: Some("implement_one".into()),
                code: Some("provider_limit".into()),
            });
            orbit_core::app::run::write_run_state(runtime.stored(), id, &state).unwrap();
        }
    }
    for (index, body_kind) in ["step_started", "step_finished"].into_iter().enumerate() {
        let at = (Utc::now() - Duration::hours(48) + Duration::seconds(index as i64)).to_rfc3339();
        let event_id = format!("{ROOT}-{index}");
        let payload = json!({
            "event_id": event_id, "ts": at, "step_id": "implement_one",
            "body_kind": body_kind, "outcome": "error",
            "error_message": "provider quota exhausted",
        });
        db.execute(
            "INSERT INTO v2_audit_events (workspace_id, event_id, source, schema_version,
                event_type, ts, run_id, agent_identity, payload_json)
             VALUES (?1, ?2, 'v2_envelope', 1, 'activity.progress', ?3, ?4, 'test', ?5)",
            params![workspace_id, event_id, at, ROOT, payload.to_string()],
        )
        .unwrap();
    }
    let history = |extra: &[&str]| {
        let mut args = vec![
            "run",
            "history",
            "--failures",
            "--no-reconcile",
            "--json",
            "--task",
            &task_id,
        ];
        args.extend_from_slice(extra);
        fixture.json(&args)
    };
    let assert_step = |expected: &str| {
        for extra in [vec![], vec!["--since", "24h"], vec!["--limit", "1"]] {
            let doc = history(&extra);
            assert_eq!(doc["failures"].as_array().unwrap().len(), 1, "{doc}");
            assert_eq!(doc["failures"][0]["run_id"], ROOT, "{doc}");
            assert_eq!(doc["failures"][0]["step"], expected, "{extra:?}: {doc}");
            assert_eq!(
                doc["failures"][0]["cause"],
                "provider_limit: provider quota exhausted"
            );
        }
    };
    let root_only = history(&["--job", "task_pr_pipeline"]);
    assert_eq!(
        root_only["failures"][0]["step"], "implement_one",
        "{root_only}"
    );
    assert_step("implement_one");
    let shown = fixture.json(&["run", "show", ROOT, "--no-reconcile", "--json"]);
    assert_eq!(shown["steps"][0]["target_id"], "implement_one", "{shown}");
    assert_eq!(shown["root_cause"]["step"], "implement_one", "{shown}");

    // Checkpoint evidence remains usable when the audit trail is unavailable.
    db.execute("DELETE FROM v2_audit_events WHERE run_id = ?1", [ROOT])
        .unwrap();
    let mut state = PipelineState::new(ROOT.into(), "task_pr_pipeline".into(), json!({}));
    state.record_failure_activity("failure_handoff".into(), "implement_one".into(), json!({}));
    orbit_core::app::run::write_run_state(runtime.stored(), ROOT, &state).unwrap();
    let root_only = history(&["--job", "task_pr_pipeline"]);
    assert_eq!(
        root_only["failures"][0]["step"], "implement_one",
        "{root_only}"
    );
    assert_step("implement_one");

    // Without root step evidence, an echo still supplies the real step.
    state.failure_activity_checkpoint = None;
    orbit_core::app::run::write_run_state(runtime.stored(), ROOT, &state).unwrap();
    assert_step("implement_one");
    let root_only = history(&["--job", "task_pr_pipeline"]);
    assert!(root_only["failures"][0]["step"].is_null(), "{root_only}");
}

#[test]
fn history_filters_before_limit_and_shows_tasks_and_duration() {
    if !isolated_run_observation(
        "run_observation::run_history::history_filters_before_limit_and_shows_tasks_and_duration",
    ) {
        return;
    }
    let fixture = Fixture::init();
    let runtime = orbit_core::composition::from_roots(
        &fixture.home.join(".orbit"),
        &fixture.work.join(".orbit"),
    )
    .unwrap();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "History delivery fixture".into(),
            description: "Identify the task in its delivery run.".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let task_id = task.id.to_string();
    let now = Utc::now();
    let db = fixture.db();
    for (id, state, hours, input, duration) in [
        (
            "jrun-history-old",
            "failed",
            30,
            json!({"task_ids":[task_id]}),
            Some(1200),
        ),
        (
            "jrun-history-failed",
            "failed",
            3,
            json!({"task_ids":[task_id, task_id]}),
            Some(13191607),
        ),
        (
            "jrun-history-held",
            "held",
            2,
            json!({"task_ids":[task_id]}),
            Some(250),
        ),
        (
            "jrun-history-success",
            "success",
            1,
            json!({"task_ids":[task_id]}),
            Some(2000),
        ),
        ("jrun-history-unrelated", "failed", 0, json!({}), None),
    ] {
        let at = (now - Duration::hours(hours)).to_rfc3339();
        db.execute(
            "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state,
                scheduled_at, started_at, finished_at, duration_ms, created_at, input_json)
             VALUES (?1, ?2, 'task_pr_pipeline', 1, ?3, ?4, ?4, ?4, ?5, ?4, ?6)",
            params![
                id,
                fixture.workspace_id(),
                state,
                at,
                duration,
                input.to_string()
            ],
        )
        .unwrap();
    }
    let history = |filters: &[&str]| {
        let mut args = vec!["run", "history", "--no-reconcile", "--json", "--limit", "1"];
        args.extend_from_slice(filters);
        fixture.json(&args)["runs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|run| run["run_id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    for (filters, expected) in [
        (vec!["--task", &task_id], "jrun-history-success"),
        (vec!["--state", "failed,held"], "jrun-history-unrelated"),
        (vec!["--since", "24h"], "jrun-history-unrelated"),
        (
            vec![
                "--task",
                &task_id,
                "--state",
                "failed,held",
                "--since",
                "24h",
            ],
            "jrun-history-held",
        ),
        (
            vec![
                "--task",
                &task_id,
                "--state",
                "failed",
                "--since",
                "24h",
                "--job",
                "task_pr_pipeline",
            ],
            "jrun-history-failed",
        ),
    ] {
        assert_eq!(history(&filters), [expected], "{filters:?}");
    }
    assert_eq!(history(&["--state", "held"]), ["jrun-history-held"]);
    for since in ["7d", "2000-01-01T00:00:00", "2000-01-01T00:00:00Z"] {
        assert_eq!(history(&["--since", since]), ["jrun-history-unrelated"]);
    }
    for since in ["2999-01-01T00:00:00", "2999-01-01T00:00:00Z"] {
        assert!(history(&["--since", since]).is_empty());
    }
    let future = (now + Duration::hours(1)).to_rfc3339();
    assert!(history(&["--since", &future]).is_empty());
    let filtered = fixture.json(&[
        "run",
        "history",
        "--no-reconcile",
        "--json",
        "--task",
        &task_id,
        "--state",
        "failed,held",
        "--since",
        "24h",
    ]);
    assert_eq!(filtered["runs"].as_array().unwrap().len(), 2);
    for run in filtered["runs"].as_array().unwrap() {
        assert_eq!(run["task_ids"], json!([task_id]));
    }
    assert_eq!(history(&["--task", "missing-task"]), Vec::<String>::new());
    for filters in [
        vec!["--state", "unknown"],
        vec!["--state", "failed,"],
        // The CLI keeps its concrete-only vocabulary: no state groups.
        vec!["--state", "terminal"],
        vec!["--state", "active"],
        vec!["--since", "never"],
        vec!["--limit", "0"],
    ] {
        let mut command = fixture.orbit();
        command
            .args(["run", "history", "--no-reconcile"])
            .args(filters)
            .assert()
            .failure();
    }
    for states in ["bogus", "failed,bogus"] {
        let output = fixture
            .orbit()
            .args(["run", "history", "--no-reconcile", "--state", states])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{stderr}");
        assert!(stderr.contains("invalid value 'bogus'"), "{stderr}");
        for accepted in [
            "pending",
            "running",
            "success",
            "failed",
            "timeout",
            "skipped",
            "retrying",
            "cancelled",
            "interrupted",
            "held",
        ] {
            assert!(stderr.contains(accepted), "missing {accepted}: {stderr}");
        }
    }
    let output = fixture
        .orbit()
        .args(["run", "history", "--no-reconcile", "--format", "table"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    let header = text.lines().next().unwrap();
    assert!(
        header.contains("TASK") && header.contains("DURATION"),
        "{text}"
    );
    assert!(
        !header.contains("ERROR_CODE") && !header.contains("ERROR_MESSAGE"),
        "{text}"
    );
    let row = text
        .lines()
        .find(|line| line.starts_with("jrun-history-failed "))
        .unwrap();
    let duration_start = header.find("DURATION").unwrap();
    let duration_end = header.find("ERROR").unwrap_or(header.len());
    assert!(
        row.contains(&task_id)
            && row
                .get(duration_start..duration_end)
                .unwrap_or_default()
                .trim()
                == "3h 39m 51s",
        "{text}"
    );
    let task_start = header.find("TASK").unwrap();
    let task_end = header.find("ATTEMPT").unwrap();
    let no_task = text
        .lines()
        .find(|line| line.starts_with("jrun-history-unrelated "))
        .unwrap();
    // Absent cells render `-`, never empty (`specs/table-rendering.md` §6).
    assert_eq!(
        no_task.get(task_start..task_end).unwrap().trim(),
        "-",
        "{text}"
    );
    assert_eq!(
        no_task
            .get(duration_start..duration_end)
            .unwrap_or_default()
            .trim(),
        "-",
        "{text}"
    );
    // Plain output labels its timestamp and duration columns only on request,
    // with the same columns the table shows.
    let plain = |extra: &[&str]| {
        let output = fixture
            .orbit()
            .args(["run", "history", "--no-reconcile", "--format", "plain"])
            .args(extra)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let bare = plain(&[]);
    let headed = plain(&["--header"]);
    let (plain_header, rows) = headed.split_once('\n').unwrap();
    assert_eq!(
        plain_header.split('\t').collect::<Vec<_>>(),
        header.split_whitespace().collect::<Vec<_>>(),
        "{headed}"
    );
    assert_eq!(rows, bare, "--header only prepends the header row");
    assert!(!bare.starts_with("RUN_ID"), "{bare}");
    let no_task_json =
        fixture.json(&["run", "history", "--no-reconcile", "--json", "--limit", "1"]);
    assert!(no_task_json["runs"][0]["task_ids"].is_null());
    let show = fixture
        .orbit()
        .args(["run", "show", "jrun-history-failed", "--no-reconcile"])
        .output()
        .unwrap();
    assert!(show.status.success(), "{show:?}");
    let text = String::from_utf8(show.stdout).unwrap();
    assert!(
        text.contains(&format!("Task: {task_id} — {}", task.title)),
        "{text}"
    );
    assert_eq!(
        fixture.json(&[
            "run",
            "show",
            "jrun-history-failed",
            "--no-reconcile",
            "--json"
        ])["run"]["task_ids"],
        json!([task_id])
    );
}

#[test]
fn history_error_column_names_failed_runs_at_the_end_capped() {
    if !isolated_run_observation(
        "run_observation::run_history::history_error_column_names_failed_runs_at_the_end_capped",
    ) {
        return;
    }
    use orbit_types::workflow::{PipelineState, RunRootCause};

    let fixture = Fixture::init();
    let workspace_id = fixture.workspace_id();
    let db = fixture.db();
    let at = (Utc::now() - Duration::hours(1)).to_rfc3339();
    // A child run that failed on its own, a parent that echoes it, and a held
    // run with nothing recorded, next to a success.
    for (id, state) in [
        ("jrun-error-leaf", "failed"),
        ("jrun-error-echo", "failed"),
        ("jrun-error-held", "held"),
        ("jrun-error-success", "success"),
    ] {
        db.execute(
            "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state,
                scheduled_at, started_at, finished_at, duration_ms, created_at)
             VALUES (?1, ?2, 'task_pr_pipeline', 1, ?3, ?4, ?4, ?4, 1200, ?4)",
            params![id, workspace_id, state, at],
        )
        .unwrap();
    }
    db.execute(
        "INSERT INTO job_run_steps (workspace_id, run_id, step_index, target_type, target_id,
            state, started_at, finished_at, duration_ms, exit_code, error_code, error_message)
         VALUES (?1, 'jrun-error-leaf', 0, 'activity', 'implement', 'failed', ?2, ?2, 1200, 1,
            'provider_limit',
            'provider quota exhausted\nthe claimed leaf stopped before delivery and returns to its owner')",
        params![workspace_id, at],
    )
    .unwrap();
    let echo = PipelineState {
        root_cause: Some(RunRootCause {
            leaf_run_id: "jrun-error-leaf".into(),
            task_id: None,
            step: Some("implement".into()),
            code: Some("provider_limit".into()),
        }),
        ..PipelineState::new(
            "jrun-error-echo".into(),
            "task_pr_pipeline".into(),
            json!({}),
        )
    };
    db.execute(
        "INSERT INTO job_run_states (workspace_id, run_id, pipeline_state_json)
         VALUES (?1, 'jrun-error-echo', ?2)",
        params![workspace_id, serde_json::to_string(&echo).unwrap()],
    )
    .unwrap();

    let output = fixture
        .orbit()
        .args(["run", "history", "--no-reconcile", "--format", "table"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    let header = text.lines().next().unwrap();
    assert!(header.trim_end().ends_with("DURATION  ERROR"), "{text}");
    let error_start = header.find("ERROR").unwrap();
    let row = |id: &str| {
        text.lines()
            .find(|line| line.starts_with(id))
            .unwrap_or_else(|| panic!("no row for {id} in {text}"))
    };
    assert_eq!(
        row("jrun-error-leaf").get(error_start..).unwrap().trim(),
        "provider_limit: provider quota exhausted the claimed leaf..."
    );
    assert_eq!(
        row("jrun-error-echo").get(error_start..).unwrap().trim(),
        "root cause jrun-error-leaf at implement (provider_limit)"
    );
    for id in ["jrun-error-held", "jrun-error-success"] {
        assert_eq!(
            row(id).get(error_start..).unwrap_or_default().trim(),
            "-",
            "{id} has no recorded error: {text}"
        );
    }

    // Success-only listings keep the original columns.
    let successes = fixture
        .orbit()
        .args([
            "run",
            "history",
            "--no-reconcile",
            "--format",
            "table",
            "--state",
            "success",
        ])
        .output()
        .unwrap();
    assert!(successes.status.success(), "{successes:?}");
    let text = String::from_utf8(successes.stdout).unwrap();
    assert!(!text.lines().next().unwrap().contains("ERROR"), "{text}");
}

/// An upgrade's designed pause, and the parent echoing it, leave `--failures`
/// and `--incidents` for their own count and keep their `interrupted` state in
/// the plain listing. A lost worker in the same listing stays a failure.
#[test]
fn history_failure_views_count_upgrade_pauses_apart_from_real_interruptions() {
    if !isolated_run_observation(
        "run_observation::run_history::history_failure_views_count_upgrade_pauses_apart_from_real_interruptions",
    ) {
        return;
    }
    use orbit_types::workflow::RunRootCause;

    let fixture = Fixture::terminal();
    let workspace_id = fixture.workspace_id();
    let db = fixture.db();
    let at = Utc::now().to_rfc3339();
    const PAUSED: &str = "jrun-paused-leaf";
    const LOST: &str = "jrun-lost-leaf";
    for (id, state) in [
        (PAUSED, "interrupted"),
        ("jrun-paused-echo", "failed"),
        (LOST, "interrupted"),
    ] {
        db.execute(
            "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state,
                scheduled_at, started_at, finished_at, created_at, input_json)
             VALUES (?1, ?2, 'task_pr_pipeline', 1, ?3, ?4, ?4, ?4, ?4, '{}')",
            params![id, workspace_id, state, at],
        )
        .unwrap();
    }
    for (id, code) in [(PAUSED, "upgrade_quiesce"), (LOST, "process_not_found")] {
        db.execute(
            "INSERT INTO job_run_steps (workspace_id, run_id, step_index, target_type, target_id,
                state, started_at, finished_at, error_code, error_message)
             VALUES (?1, ?2, 0, 'job', 'task_pr_pipeline', 'interrupted', ?3, ?3, ?4, 'stopped')",
            params![workspace_id, id, at, code],
        )
        .unwrap();
    }
    let state = PipelineState {
        root_cause: Some(RunRootCause {
            leaf_run_id: PAUSED.into(),
            task_id: None,
            step: None,
            code: Some("upgrade_quiesce".into()),
        }),
        ..PipelineState::new(
            "jrun-paused-echo".into(),
            "task_pr_pipeline".into(),
            json!({}),
        )
    };
    db.execute(
        "INSERT INTO job_run_states (workspace_id, run_id, pipeline_state_json)
         VALUES (?1, ?2, ?3)",
        params![
            workspace_id,
            "jrun-paused-echo",
            serde_json::to_string(&state).unwrap()
        ],
    )
    .unwrap();

    // The terminal fixture's own failed run stays listed beside these.
    let listed = |rows: &serde_json::Value| {
        rows.as_array()
            .unwrap()
            .iter()
            .map(|row| row["run_id"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    let failures = fixture.json(&["run", "history", "--no-reconcile", "--failures", "--json"]);
    let rows = listed(&failures["failures"]);
    assert!(rows.iter().any(|id| id == LOST), "{failures}");
    assert!(!rows.iter().any(|id| id == PAUSED), "{failures}");
    assert_eq!(failures["upgrade_paused"], 1, "{failures}");

    let incidents = fixture.json(&["run", "history", "--no-reconcile", "--incidents", "--json"]);
    let rows = listed(&incidents["runs"]);
    assert!(rows.iter().any(|id| id == LOST), "{incidents}");
    assert!(
        !rows
            .iter()
            .any(|id| id == PAUSED || id == "jrun-paused-echo"),
        "{incidents}"
    );
    assert_eq!(incidents["upgrade_paused"], 1, "{incidents}");

    let plain = fixture.json(&["run", "history", "--no-reconcile", "--json"]);
    let row = |id: &str| {
        plain["runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|run| run["run_id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(row(PAUSED)["state"], "interrupted", "{plain}");
    assert_eq!(row(PAUSED)["upgrade_paused"], true, "{plain}");
    assert_eq!(row("jrun-paused-echo")["upgrade_paused"], true, "{plain}");
    assert!(row(LOST).get("upgrade_paused").is_none(), "{plain}");

    let table = fixture
        .orbit()
        .args(["run", "history", "--no-reconcile", "--failures"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&table.stdout).contains("Upgrade-paused, not failures: 1"),
        "{table:?}"
    );
}

/// Three echoing runs of one task are one `--failures` row, named by the
/// root-cause run, with that run's first error line uncut. A second task's
/// own failure stays a second row. The root run itself is outside `--since`,
/// so the row has to load it rather than repeat the echo.
#[test]
fn history_failures_reports_one_row_per_task_and_root_cause() {
    if !isolated_run_observation(
        "run_observation::run_history::history_failures_reports_one_row_per_task_and_root_cause",
    ) {
        return;
    }
    use orbit_core::app::task::TaskAddParams;
    use orbit_types::workflow::{PipelineState, RunRootCause};

    let fixture = Fixture::terminal();
    let runtime = orbit_core::composition::from_roots(
        &fixture.home.join(".orbit"),
        &fixture.work.join(".orbit"),
    )
    .unwrap();
    let task = |title: &str| {
        task::add_task(
            &runtime,
            TaskAddParams {
                title: title.into(),
                description: "History failure fixture.".into(),
                ..Default::default()
            },
        )
        .unwrap()
        .id
        .to_string()
    };
    let echoed = task("echoed failure");
    let other = task("separate failure");
    let workspace_id = fixture.workspace_id();
    let db = fixture.db();
    let at = |hours: i64| (Utc::now() - Duration::hours(hours)).to_rfc3339();
    let insert = |id: &str, state: &str, hours: i64, task_id: &str, crew: Option<&str>| {
        db.execute(
            "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state,
                scheduled_at, started_at, finished_at, created_at, input_json, resolved_crew)
             VALUES (?1, ?2, 'task_pr_pipeline', 1, ?3, ?4, ?4, ?4, ?4, ?5, ?6)",
            params![
                id,
                workspace_id,
                state,
                at(hours),
                json!({"task_ids":[task_id]}).to_string(),
                crew,
            ],
        )
        .unwrap();
    };
    const ROOT: &str = "jrun-fail-root";
    const OTHER: &str = "jrun-fail-other";
    // Outside the 24h window, so a row that only echoes it must load this run.
    insert(ROOT, "failed", 48, &echoed, Some("grok"));
    insert(OTHER, "failed", 1, &other, Some("sol"));
    insert("jrun-fail-echo-c4", "failed", 2, &echoed, None);
    insert("jrun-fail-echo-held", "held", 3, &echoed, None);
    insert("jrun-fail-echo-c11", "failed", 4, &echoed, None);
    insert("jrun-fail-success", "success", 5, &echoed, None);
    let root_message = "provider quota exhausted before the claimed leaf could finish its delivery\nsecond line must not appear in the failures row";
    let other_message = "validation failed because the candidate build exceeded the elapsed budget by too many seconds\ndo not join this second line";
    for (id, target, code, message) in [
        (ROOT, "implement", "provider_limit", root_message),
        (OTHER, "validate", "validation", other_message),
    ] {
        db.execute(
            "INSERT INTO job_run_steps (workspace_id, run_id, step_index, target_type, target_id,
                state, started_at, finished_at, error_code, error_message)
             VALUES (?1, ?2, 0, 'activity', ?3, 'failed', ?4, ?4, ?5, ?6)",
            params![workspace_id, id, target, at(1), code, message],
        )
        .unwrap();
    }
    for id in [
        "jrun-fail-echo-c4",
        "jrun-fail-echo-held",
        "jrun-fail-echo-c11",
    ] {
        let state = PipelineState {
            root_cause: Some(RunRootCause {
                leaf_run_id: ROOT.into(),
                task_id: Some(echoed.clone()),
                step: Some("implement".into()),
                code: Some("provider_limit".into()),
            }),
            ..PipelineState::new(id.into(), "task_pr_pipeline".into(), json!({}))
        };
        db.execute(
            "INSERT INTO job_run_states (workspace_id, run_id, pipeline_state_json)
             VALUES (?1, ?2, ?3)",
            params![workspace_id, id, serde_json::to_string(&state).unwrap()],
        )
        .unwrap();
    }

    let root_cause = format!("provider_limit: {}", root_message.lines().next().unwrap());
    let other_cause = format!("validation: {}", other_message.lines().next().unwrap());
    assert!(
        root_cause.chars().count() > 60 && other_cause.chars().count() > 60,
        "the fixture cause must exceed the ordinary ERROR cap"
    );

    let doc = fixture.json(&[
        "run",
        "history",
        "--no-reconcile",
        "--json",
        "--since",
        "24h",
        "--failures",
    ]);
    let rows = doc["failures"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{doc}");
    assert_eq!(
        rows[0],
        json!({
            "task_id": other,
            "run_id": OTHER,
            "step": "validate",
            "crew": "sol",
            "cause": other_cause,
            "show": format!("orbit run show {OTHER}"),
        }),
        "{doc}"
    );
    assert_eq!(
        rows[1],
        json!({
            "task_id": echoed,
            "run_id": ROOT,
            "step": "implement",
            "crew": "grok",
            "cause": root_cause,
            "show": format!("orbit run show {ROOT}"),
        }),
        "{doc}"
    );

    let output = fixture
        .orbit()
        .args([
            "run",
            "history",
            "--no-reconcile",
            "--format",
            "table",
            "--since",
            "24h",
            "--failures",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    let header = text.lines().next().unwrap();
    assert_eq!(
        header.split_whitespace().collect::<Vec<_>>(),
        ["TASK", "RUN_ID", "STEP", "CREW", "CAUSE", "SHOW"],
        "{text}"
    );
    assert!(text.contains(&root_cause), "{text}");
    assert!(text.contains(&other_cause), "{text}");
    assert!(!text.contains("second line"), "{text}");
    assert!(!text.contains("do not join"), "{text}");
    assert!(!text.contains("..."), "{text}");
    for echo in [
        "jrun-fail-echo-c4",
        "jrun-fail-echo-held",
        "jrun-fail-echo-c11",
    ] {
        assert!(!text.contains(echo), "{text}");
    }
    assert!(text.contains(ROOT) && text.contains(OTHER), "{text}");

    let empty = fixture.json(&[
        "run",
        "history",
        "--no-reconcile",
        "--json",
        "--since",
        &(Utc::now() + Duration::hours(1)).to_rfc3339(),
        "--failures",
    ]);
    assert_eq!(empty["failures"], json!([]), "{empty}");
    fixture
        .orbit()
        .args(["run", "history", "--failures", "--incidents"])
        .assert()
        .failure();
}

/// History rows carry each run's pipeline state through the shared list row
/// the dashboard lists also use, and history fails rather than listing rows
/// without it when the states cannot be read.
#[test]
fn history_rows_carry_pipeline_state_and_fail_when_it_is_unreadable() {
    if !isolated_run_observation(
        "run_observation::run_history::history_rows_carry_pipeline_state_and_fail_when_it_is_unreadable",
    ) {
        return;
    }
    let fixture = Fixture::init();
    let runtime = orbit_core::composition::from_roots(
        &fixture.home.join(".orbit"),
        &fixture.work.join(".orbit"),
    )
    .unwrap();
    let now = Utc::now().to_rfc3339();
    let db = fixture.db();
    for (id, job) in [
        ("jrun-history-drain", "workspace_pull_pipeline"),
        ("jrun-history-leaf", "task_pr_pipeline"),
    ] {
        db.execute(
            "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state,
                scheduled_at, started_at, created_at)
             VALUES (?1, ?2, ?3, 1, 'running', ?4, ?4, ?4)",
            params![id, fixture.workspace_id(), job, now],
        )
        .unwrap();
    }
    let drain = orbit_core::app::run::show_job_run(&runtime, "jrun-history-drain").unwrap();
    let mut state = PipelineState::new(drain.run_id.clone(), drain.job_id.clone(), json!({}));
    state.record_child_dispatch(ChildDispatch::submitted(
        "jrun-history-leaf".into(),
        "task_pr_pipeline".into(),
        "leaf_invoke".into(),
        false,
        false,
        Utc::now(),
    ));
    state.waiting_on_locks = Some(vec!["file:src/lib.rs".into()]);
    state.trigger = Some(JobRunTrigger::cli());
    state.pull_drain.drain_worker_limit = Some(DrainWorkerLimit {
        max_active_leaf_runs: 3,
        previous_max_active_leaf_runs: 2,
        revision: 1,
        actor: "operator".into(),
        reason: None,
        updated_at: Utc::now(),
    });
    orbit_core::app::run::write_run_state(runtime.stored(), &drain.run_id, &state).unwrap();
    let expected = job_run_to_json(&drain, Some(&state));

    let history = fixture.json(&["run", "history", "--no-reconcile", "--json"]);
    let row = history["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|run| run["run_id"] == drain.run_id)
        .unwrap_or_else(|| panic!("history lists the drain: {history}"));
    for key in [
        "child_dispatches",
        "waiting_on_locks",
        "trigger",
        "drain_worker_limit",
    ] {
        assert_eq!(row[key], expected[key], "{key}");
    }
    assert_eq!(
        row["child_dispatches"][0]["child_run_id"],
        "jrun-history-leaf"
    );

    db.execute_batch("DROP TABLE job_run_states").unwrap();
    fixture
        .orbit()
        .args(["run", "history", "--no-reconcile", "--json"])
        .assert()
        .failure();
}

/// Failure analysis needs the build of each run, including after store updates;
/// reading an older run must not invent provenance from the installed binary.
#[test]
fn run_show_and_history_preserve_recorded_build() {
    if !isolated_run_observation(
        "run_observation::run_history::run_show_and_history_preserve_recorded_build",
    ) {
        return;
    }
    let fixture = Fixture::terminal();
    let runtime = fixture.runtime();
    let jobs = runtime.stored().stores().jobs();
    let run = jobs
        .insert_job_run("provenance", 1, Utc::now(), None, None)
        .unwrap();
    let shown = fixture.json(&["run", "show", &run.run_id, "--no-reconcile", "--json"]);
    assert_eq!(shown["run"]["build"]["version"], env!("CARGO_PKG_VERSION"));
    let expected_build =
        serde_json::to_value(orbit_common::process::build::current_orbit_build()).unwrap();
    assert_eq!(shown["run"]["build"], expected_build);
    if let Some(commit) = shown["run"]["build"]["source_commit"].as_str() {
        assert!(
            matches!(commit.len(), 40 | 64) && commit.bytes().all(|byte| byte.is_ascii_hexdigit())
        );
    }
    assert!(shown["run"]["build"]["dirty"].is_boolean());
    let build = shown["run"]["build"].clone();
    jobs.mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
        .unwrap();
    jobs.finalize_job_run(
        &run.run_id,
        orbit_types::workflow::JobRunState::Success,
        Utc::now(),
        None,
    )
    .unwrap();
    let history = fixture.json(&[
        "run",
        "history",
        "--job",
        "provenance",
        "--no-reconcile",
        "--json",
    ]);
    assert_eq!(history["runs"][0]["build"], build);
    let shown = fixture.json(&["run", "show", &run.run_id, "--no-reconcile", "--json"]);
    assert_eq!(shown["run"]["build"], build);

    // An old writer or legacy row has no build. Neither reads nor ordinary
    // state updates may assign the inspecting binary's build to that run.
    fixture
        .db()
        .execute(
            "UPDATE job_runs SET build_json = NULL WHERE run_id = ?1",
            [&run.run_id],
        )
        .unwrap();
    let shown = fixture.json(&["run", "show", &run.run_id, "--no-reconcile", "--json"]);
    assert!(shown["run"]["build"].is_null());
    let history = fixture.json(&[
        "run",
        "history",
        "--job",
        "provenance",
        "--no-reconcile",
        "--json",
    ]);
    assert!(history["runs"][0]["build"].is_null());
}
