//! `orbit run show` renders durations, step numbers, catalog layers and an
//! interrupted run's steps for a human reader, while `--json` stays exact.

use orbit_core::app::task;

use super::*;

const INTERRUPTED: &str = "jrun-20261008-0026";

const STEP_IDS: [&str; 5] = ["worktree", "prepare", "implement_one", "validate", "commit"];

/// An interrupted shipped-pipeline run: 13191607 ms long, a record holding only
/// the reconciler's run-level step, and five steps in its audit trail.
fn seed_interrupted_run(fixture: &Fixture) {
    let workspace_id = fixture.workspace_id();
    let db = fixture.db();
    db.execute(
        "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state,
             scheduled_at, started_at, finished_at, duration_ms, created_at)
         VALUES (?1, ?2, 'task_pr_pipeline', 1, 'interrupted',
             '2026-10-08T00:26:00+00:00', '2026-10-08T00:26:00+00:00',
             '2026-10-08T04:05:51+00:00', 13191607, '2026-10-08T00:26:00+00:00')",
        params![INTERRUPTED, workspace_id],
    )
    .expect("seed interrupted run");
    db.execute(
        "INSERT INTO job_run_steps (workspace_id, run_id, step_index, target_type,
             target_id, state, started_at, finished_at, duration_ms, error_code,
             error_message)
         VALUES (?1, ?2, 0, 'job', 'task_pr_pipeline', 'interrupted',
             '2026-10-08T00:26:00+00:00', '2026-10-08T04:05:51+00:00', 13191607,
             'worker_terminated', 'job run marked interrupted')",
        params![workspace_id, INTERRUPTED],
    )
    .expect("seed run-level step");
    seed_audit_steps(fixture, INTERRUPTED, &STEP_IDS);
}

fn seed_audit_only_run(fixture: &Fixture, run_id: &str) {
    seed_run_with_state(fixture, run_id, "running");
    seed_audit_steps(fixture, run_id, &STEP_IDS);
}

fn seed_audit_steps(fixture: &Fixture, run_id: &str, step_ids: &[&str]) {
    let workspace_id = fixture.workspace_id();
    let db = fixture.db();
    for (index, step_id) in step_ids.iter().enumerate() {
        let finished = index + 1 < step_ids.len();
        let mut events = vec![("step_started", index * 2)];
        if finished {
            events.push(("step_finished", index * 2 + 1));
        }
        for (body_kind, offset) in events {
            let ts = format!("2026-10-08T00:{:02}:00+00:00", 26 + offset);
            let event_id = format!("{run_id}-{step_id}-{body_kind}");
            let payload = serde_json::json!({
                "event_id": event_id,
                "body_kind": body_kind,
                "step_id": step_id,
                "outcome": "success",
                "lock_wait_ms": if index == 0 { Some(42) } else { Some(0) },
                "ts": ts,
            });
            db.execute(
                "INSERT INTO v2_audit_events (workspace_id, event_id, source, schema_version,
                     event_type, ts, run_id, agent_identity, payload_json)
                 VALUES (?1, ?2, 'v2_envelope', 1, 'activity.progress', ?3, ?4, 'test', ?5)",
                params![workspace_id, event_id, ts, run_id, payload.to_string()],
            )
            .expect("seed audit event");
        }
    }
}

fn shown(fixture: &Fixture, extra: &[&str]) -> String {
    let output = fixture
        .orbit()
        .args(["run", "show", INTERRUPTED, "--no-reconcile"])
        .args(extra)
        .output()
        .expect("spawn orbit");
    assert!(output.status.success(), "{output:?}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn seed_provider_process(
    fixture: &Fixture,
    run_id: &str,
    invocation_id: &str,
    ts: &str,
    pid: u32,
    waits: orbit_common::process::build_budget::BuildBudgetWaits,
) {
    let workspace_id = fixture.workspace_id();
    let db = fixture.db();
    for (event_id, timestamp, mut payload) in [
        (
            format!("{invocation_id}-01-process"),
            ts.to_string(),
            serde_json::json!({
                "body_kind": "cli_invocation_process",
                "provider": "claude",
                "pid": pid,
            }),
        ),
        (
            format!("{invocation_id}-02-waits"),
            ts.to_string(),
            serde_json::json!({
                "body_kind": "cli_invocation_build_budget",
                "provider": "claude",
                "count": waits.count,
                "total_ms": waits.total_ms,
                "longest_ms": waits.longest_ms,
                "queued_wall_ms": waits.queued_wall_ms,
                "deadline_extension_ms": waits.deadline_extension_ms,
            }),
        ),
        (
            format!("{invocation_id}-03-finished"),
            ts.to_string(),
            serde_json::json!({
                "body_kind": "cli_invocation_finished",
                "provider": "claude",
                "exit_code": 0,
            }),
        ),
    ] {
        payload["event_id"] = serde_json::json!(event_id);
        payload["parent_event_id"] = serde_json::json!(invocation_id);
        payload["step_id"] = serde_json::json!("implement_one");
        payload["ts"] = serde_json::json!(timestamp);
        db.execute(
            "INSERT INTO v2_audit_events (workspace_id, event_id, source, schema_version,
                event_type, ts, run_id, agent_identity, payload_json)
             VALUES (?1, ?2, 'v2_envelope', 1, 'activity.progress', ?3, ?4, 'fixture', ?5)",
            params![
                workspace_id,
                event_id,
                timestamp,
                run_id,
                payload.to_string()
            ],
        )
        .expect("seed provider process event");
    }
}

fn seed_run_with_state(fixture: &Fixture, run_id: &str, state: &str) {
    let workspace_id = fixture.workspace_id();
    fixture
        .db()
        .execute(
            "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state,
                scheduled_at, started_at, finished_at, created_at)
             VALUES (?1, ?2, 'fixture_job', 1, ?3,
                '2026-10-08T00:00:00+00:00', '2026-10-08T00:00:01+00:00',
                '2026-10-08T00:00:02+00:00', '2026-10-08T00:00:00+00:00')",
            params![run_id, workspace_id, state],
        )
        .expect("seed run");
}

fn run_show_omits_empty_build_budget_waits_and_deduplicates_per_step() {
    let fixture = Fixture::terminal();
    seed_run_with_state(&fixture, "jrun-empty-build-budget", "success");
    seed_provider_process(
        &fixture,
        "jrun-empty-build-budget",
        "empty-invocation",
        "2026-10-08T00:00:03+00:00",
        900_001,
        Default::default(),
    );
    let empty = fixture
        .orbit()
        .args(["run", "show", "jrun-empty-build-budget", "--no-reconcile"])
        .output()
        .expect("show empty waits run");
    assert!(empty.status.success(), "{empty:?}");
    let empty = String::from_utf8_lossy(&empty.stdout);
    assert!(!empty.contains("Build-budget waits"), "{empty}");
    let empty_json = fixture.json(&[
        "run",
        "show",
        "jrun-empty-build-budget",
        "--no-reconcile",
        "--json",
    ]);
    assert_eq!(
        empty_json["provider_processes"][0]["build_budget_waits"]["count"], 0,
        "{empty_json}"
    );

    seed_run_with_state(&fixture, "jrun-extended-build-budget", "success");
    seed_provider_process(
        &fixture,
        "jrun-extended-build-budget",
        "extended-invocation",
        "2026-10-08T00:00:03+00:00",
        900_003,
        orbit_common::process::build_budget::BuildBudgetWaits {
            deadline_extension_ms: 1000,
            ..Default::default()
        },
    );
    let extended = fixture
        .orbit()
        .args([
            "run",
            "show",
            "jrun-extended-build-budget",
            "--no-reconcile",
        ])
        .output()
        .expect("show deadline extension run");
    assert!(extended.status.success(), "{extended:?}");
    let extended = String::from_utf8_lossy(&extended.stdout);
    assert_eq!(
        extended
            .matches("Build-budget waits (implement_one)")
            .count(),
        1,
        "{extended}"
    );
    assert!(extended.contains("deadline extended 1.000s"), "{extended}");

    seed_run_with_state(&fixture, "jrun-repeated-build-budget", "success");
    let waits = orbit_common::process::build_budget::BuildBudgetWaits {
        count: 2,
        total_ms: 5500,
        longest_ms: 3500,
        queued_wall_ms: 5000,
        deadline_extension_ms: 4000,
    };
    for (index, invocation) in ["wait-invocation-a", "wait-invocation-b"]
        .into_iter()
        .enumerate()
    {
        seed_provider_process(
            &fixture,
            "jrun-repeated-build-budget",
            invocation,
            &format!("2026-10-08T00:00:0{}+00:00", index + 3),
            900_002 + index as u32,
            waits.clone(),
        );
    }
    let repeated = fixture
        .orbit()
        .args([
            "run",
            "show",
            "jrun-repeated-build-budget",
            "--no-reconcile",
        ])
        .output()
        .expect("show repeated waits run");
    assert!(repeated.status.success(), "{repeated:?}");
    let repeated = String::from_utf8_lossy(&repeated.stdout);
    assert_eq!(
        repeated
            .matches("Build-budget waits (implement_one)")
            .count(),
        1,
        "{repeated}"
    );
    assert!(repeated.contains("count 2; total 5.500s"), "{repeated}");
    let repeated_json = fixture.json(&[
        "run",
        "show",
        "jrun-repeated-build-budget",
        "--no-reconcile",
        "--json",
    ]);
    assert_eq!(
        repeated_json["provider_processes"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "{repeated_json}"
    );
    assert_eq!(
        repeated_json["provider_processes"][0]["build_budget_waits"]["count"], 2,
        "{repeated_json}"
    );
}

fn run_show_prints_human_durations_and_one_based_steps_in_every_human_mode() {
    let fixture = Fixture::terminal();
    seed_interrupted_run(&fixture);
    // Piped output (`auto`) renders the plain form of the table.
    for format in ["table", "auto"] {
        let text = shown(&fixture, &["--format", format]);
        assert!(text.contains("Duration: 3h 39m 51s"), "{format}: {text}");
        assert!(!text.contains("13191607"), "{format}: {text}");
        let first_row = text
            .lines()
            .find(|line| line.contains("worktree"))
            .unwrap_or_else(|| panic!("{format}: no worktree row in {text}"));
        assert_eq!(
            first_row.split_whitespace().next(),
            Some("1"),
            "{format}: {text}"
        );
    }

    let json = fixture.json(&["run", "show", INTERRUPTED, "--no-reconcile", "--json"]);
    assert_eq!(json["run"]["duration_ms"], 13_191_607);
    assert_eq!(json["steps"][0]["step_index"], 0);
    assert_eq!(json["steps"][0]["lock_wait_ms"], 42);
    assert_eq!(json["steps"][1]["lock_wait_ms"], 0);
    let table = shown(&fixture, &["--format", "table"]);
    assert!(table.contains("LOCK WAIT (ms)"), "{table}");
    let detail = shown(&fixture, &["--step", "worktree"]);
    assert!(detail.contains("Lock wait: 42ms"), "{detail}");
    let quiet = shown(&fixture, &["--step", "prepare"]);
    assert!(!quiet.contains("Lock wait:"), "{quiet}");

    // These views read the same immutable interrupted run and audit trail.
    let layers = json["catalog_layers"].as_array().unwrap();
    assert!(
        !layers.is_empty() && layers.iter().all(|layer| layer["layer"] == "shipped"),
        "the fixture must resolve only shipped references: {layers:?}"
    );

    let default_human = shown(&fixture, &[]);
    assert!(!default_human.contains("Catalog:"), "{default_human}");
    let verbose = shown(&fixture, &["--verbose"]);
    assert_eq!(
        verbose.matches("Catalog:").count(),
        layers.len(),
        "{verbose}"
    );

    assert_eq!(json["steps_source"], "audit");
    let ids = json["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| step["target_id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(ids, STEP_IDS);
    // The record keeps the reconciler's step untouched.
    assert_eq!(json["run"]["steps"][0]["error_code"], "worker_terminated");

    let text = default_human;
    let rows = STEP_IDS
        .iter()
        .map(|id| {
            text.lines()
                .find(|line| line.contains(id))
                .unwrap_or_else(|| panic!("no {id} row in {text}"))
                .split_whitespace()
                .next()
                .unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(rows, ["1", "2", "3", "4", "5"], "{text}");
}

fn run_show_numeric_step_selectors_follow_displayed_audit_steps() {
    const AUDIT_ONLY: &str = "jrun-audit-only-step-selector";
    const STORED: &str = "jrun-stored-step-selector";
    let fixture = Fixture::terminal();
    seed_audit_only_run(&fixture, AUDIT_ONLY);
    seed_interrupted_run(&fixture);

    for run_id in [AUDIT_ONLY, INTERRUPTED] {
        for (index, step_id) in [("0", "worktree"), ("2", "implement_one")] {
            let by_index = fixture.json(&[
                "run",
                "show",
                run_id,
                "--no-reconcile",
                "--step",
                index,
                "--json",
            ]);
            let by_id = fixture.json(&[
                "run",
                "show",
                run_id,
                "--no-reconcile",
                "--step",
                step_id,
                "--json",
            ]);
            assert_eq!(by_index, by_id, "run={run_id}, index={index}");
            assert_eq!(by_index["step"]["target_id"], step_id, "{by_index}");
        }

        for subcommand in ["show", "logs", "events"] {
            let invalid = fixture
                .orbit()
                .args([
                    "run",
                    subcommand,
                    run_id,
                    "--no-reconcile",
                    "--step",
                    "99",
                    "--json",
                ])
                .output()
                .expect("unknown step lookup");
            assert_eq!(invalid.status.code(), Some(1), "{subcommand}: {invalid:?}");
            let stderr = String::from_utf8_lossy(&invalid.stderr);
            let error: serde_json::Value =
                serde_json::from_str(stderr.trim()).expect("json error payload");
            assert_eq!(error["code"], "invalid_input", "{subcommand}: {error}");
            let message = error["error"].as_str().expect("error text");
            assert!(
                message.contains("step '99' does not match any step")
                    && message.contains("worktree")
                    && message.contains("implement_one")
                    && message.contains(&format!("orbit run show {run_id}")),
                "{subcommand}: {message}"
            );
        }
    }

    seed_run_with_state(&fixture, STORED, "success");
    seed_audit_steps(&fixture, STORED, &["audit_target"]);
    fixture
        .db()
        .execute(
            "INSERT INTO job_run_steps (workspace_id, run_id, step_index, target_type,
                target_id, state, started_at, finished_at)
             VALUES (?1, ?2, 0, 'activity', 'legacy_target', 'success',
                '2026-10-08T00:00:01+00:00', '2026-10-08T00:00:02+00:00')",
            params![fixture.workspace_id(), STORED],
        )
        .expect("seed legacy stored run step");
    let by_index = fixture.json(&[
        "run",
        "show",
        STORED,
        "--no-reconcile",
        "--step",
        "0",
        "--json",
    ]);
    let by_target = fixture.json(&[
        "run",
        "show",
        STORED,
        "--no-reconcile",
        "--step",
        "legacy_target",
        "--json",
    ]);
    assert_eq!(by_index, by_target, "legacy numeric selector");
    assert_eq!(
        by_target["step"]["target_id"], "legacy_target",
        "{by_target}"
    );
}

/// `orbit run show` and MCP `orbit.run` actions `show`/`list` choose and
/// reconcile an ended run's steps by one rule: the audit trail answers for a
/// run-level-only record, and the step the run died in reads as the run's
/// terminal state with an `interrupted` outcome rather than `running`.
fn every_run_view_reads_the_step_an_interrupted_run_died_in_as_interrupted() {
    let fixture = Fixture::terminal();
    seed_interrupted_run(&fixture);
    // The MCP run tools are an operator surface.
    let tool = |name: &str, input: serde_json::Value| {
        let output = fixture
            .orbit()
            .env("ORBIT_OPERATOR", "1")
            .args(["tool", "run", name, "--input", &input.to_string()])
            .output()
            .expect("spawn orbit");
        assert!(output.status.success(), "{name}: {output:?}");
        serde_json::from_slice::<serde_json::Value>(&output.stdout).expect("tool JSON")
    };

    let cli = fixture.json(&["run", "show", INTERRUPTED, "--no-reconcile", "--json"]);
    let shown = tool(
        "orbit.run",
        serde_json::json!({"action": "show", "id": INTERRUPTED }),
    );
    let listed = tool("orbit.run", serde_json::json!({"action": "list"}));
    let listed = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["run_id"] == INTERRUPTED)
        .unwrap_or_else(|| panic!("{INTERRUPTED} absent from {listed}"))
        .clone();
    for (surface, run, steps, source) in [
        ("cli", &cli["run"], &cli["steps"], &cli["steps_source"]),
        ("mcp show", &shown, &shown["steps"], &shown["steps_source"]),
        (
            "mcp list",
            &listed,
            &listed["steps"],
            &listed["steps_source"],
        ),
    ] {
        assert_eq!(source, "audit", "{surface}: {run}");
        let steps = steps.as_array().unwrap();
        let ids = steps
            .iter()
            .map(|step| step["target_id"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(ids, STEP_IDS, "{surface}");
        let died_in = steps.last().unwrap();
        assert_eq!(died_in["state"], "interrupted", "{surface}: {died_in}");
        assert_eq!(died_in["outcome"], "interrupted", "{surface}: {died_in}");
        assert_eq!(steps[0]["state"], "success", "{surface}");
        assert_eq!(steps[0]["outcome"], "success", "{surface}");
        assert_eq!(steps[0]["lock_wait_ms"], 42, "{surface}");
        // The run-level step explains the outcome on every surface.
        assert_eq!(run["error_code"], "worker_terminated", "{surface}: {run}");
        assert_eq!(
            run["error_message"], "job run marked interrupted",
            "{surface}: {run}"
        );
    }
    assert_eq!(
        shown["activity_provenance"],
        cli["run"]["activity_provenance"]
    );

    let step = fixture.json(&[
        "run",
        "show",
        INTERRUPTED,
        "--no-reconcile",
        "--step",
        "commit",
        "--json",
    ]);
    assert_eq!(step["step"]["state"], "interrupted", "{step}");
    assert_eq!(step["step"]["outcome"], "interrupted", "{step}");
}

fn run_show_names_a_sigkilled_workers_rescue_candidate() {
    const RESCUED: &str = "jrun-sigkill-rescue";
    let fixture = Fixture::terminal();
    seed_run_with_state(&fixture, RESCUED, "failed");
    let rescue_ref = format!("refs/orbit/rescue/{RESCUED}");
    let rescue_commit = "0123456789abcdef0123456789abcdef01234567";
    let checkpoint = serde_json::json!({
        "run_id": RESCUED,
        "job_id": "fixture_job",
        "initial_input": {},
        "pipeline": {
            "rescue_candidate": {
                "run_id": RESCUED,
                "rescue_ref": rescue_ref,
                "rescue_commit": rescue_commit,
                "partial_commit": rescue_commit,
            },
        },
        "updated_at": "2026-10-08T00:26:00+00:00",
    });
    fixture
        .db()
        .execute(
            "INSERT INTO job_run_states (workspace_id, run_id, pipeline_state_json)
             VALUES (?1, ?2, ?3)",
            params![fixture.workspace_id(), RESCUED, checkpoint.to_string()],
        )
        .expect("seed rescue candidate checkpoint");

    let json = fixture.json(&["run", "show", RESCUED, "--no-reconcile", "--json"]);
    assert_eq!(json["run"]["state"], "failed", "{json}");
    assert_eq!(json["rescue_candidate"]["rescue_ref"], rescue_ref, "{json}");
    assert_eq!(
        json["rescue_candidate"]["rescue_commit"], rescue_commit,
        "{json}"
    );

    let output = fixture
        .orbit()
        .args(["run", "show", RESCUED, "--no-reconcile"])
        .output()
        .expect("spawn orbit");
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains(&format!(
            "Rescue candidate: {rescue_ref} (commit {rescue_commit})"
        )),
        "{text}"
    );
}

fn run_show_lists_a_final_recovery_resume_with_its_rationale() {
    let fixture = Fixture::terminal();
    seed_interrupted_run(&fixture);
    let rationale = "Set probe.command before returning the deferral record";
    let payload = serde_json::json!({
        "event_id": "final-resume", "body_kind": "final_recovery_attempted",
        "step_id": "implement_bundle", "final_recovery_activity": "final_recovery",
        "outcome": "resume", "decision": "resume", "detail": rationale,
        "ts": "2026-10-08T04:05:00+00:00",
    });
    fixture
        .db()
        .execute(
            "INSERT INTO v2_audit_events (workspace_id, event_id, source, schema_version,
            event_type, ts, run_id, agent_identity, payload_json)
         VALUES (?1, 'final-resume', 'v2_envelope', 1, 'job.final_recovery_attempted',
            '2026-10-08T04:05:00+00:00', ?2, 'test', ?3)",
            params![fixture.workspace_id(), INTERRUPTED, payload.to_string()],
        )
        .unwrap();
    let json = fixture.json(&["run", "show", INTERRUPTED, "--no-reconcile", "--json"]);
    let attempts = json["recovery_attempts"]["items"].as_array().unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0]["outcome"], "resume");
    assert_eq!(attempts[0]["recovery_activity"], "final_recovery");
    assert_eq!(attempts[0]["decision"]["verdict"], "resume");
    assert_eq!(attempts[0]["diagnostic"], rationale);
    assert!(shown(&fixture, &[]).contains(rationale));
}

/// A persisted step recovery whose `decision` is not an object reads as
/// slotless, like a historical event: a successful recovery keeps its single
/// re-attempt. A valid object that declines it still does not.
fn run_show_reads_a_malformed_recovery_decision_as_absent() {
    let fixture = Fixture::terminal();
    seed_interrupted_run(&fixture);
    let cases = [
        (
            "array",
            serde_json::json!(["verified", "retry", "x", false]),
            true,
        ),
        ("string", serde_json::json!("declined"), true),
        (
            "object",
            serde_json::json!({"status": "verified", "verdict": "not_recovered",
                "retry_admitted": false}),
            false,
        ),
    ];
    for (index, (name, decision, _)) in cases.iter().enumerate() {
        let payload = serde_json::json!({
            "event_id": format!("recovery-{name}"), "body_kind": "step_recovery_attempted",
            "step_id": "validate", "recovery_activity": "recovery",
            "recovery_succeeded": true, "decision": decision,
            "ts": format!("2026-10-08T04:0{index}:00+00:00"),
        });
        fixture
            .db()
            .execute(
                "INSERT INTO v2_audit_events (workspace_id, event_id, source, schema_version,
                event_type, ts, run_id, agent_identity, payload_json)
             VALUES (?1, ?2, 'v2_envelope', 1, 'step.recovery_attempted',
                ?3, ?4, 'test', ?5)",
                params![
                    fixture.workspace_id(),
                    format!("recovery-{name}"),
                    format!("2026-10-08T04:0{index}:00+00:00"),
                    INTERRUPTED,
                    payload.to_string()
                ],
            )
            .unwrap();
    }
    let json = fixture.json(&["run", "show", INTERRUPTED, "--no-reconcile", "--json"]);
    let attempts = json["recovery_attempts"]["items"].as_array().unwrap();
    assert_eq!(attempts.len(), cases.len(), "{attempts:?}");
    for (name, _, admitted) in cases {
        let attempt = attempts
            .iter()
            .find(|attempt| attempt["event_id"] == format!("recovery-{name}"))
            .unwrap_or_else(|| panic!("{name}: missing in {attempts:?}"));
        assert_eq!(attempt["retry_admitted"], admitted, "{name}: {attempt}");
        assert_eq!(attempt["outcome"], "succeeded", "{name}");
        if name == "object" {
            assert_eq!(attempt["decision"]["verdict"], "not_recovered");
        } else {
            assert!(attempt["decision"].is_null(), "{name}: {attempt}");
        }
    }
}

/// [ORB-26905] Clean no-edit check repairs with an `absent` or verified
/// `not_recovered` decision record `retry_admitted: true` while preserving
/// the decision file's actual `status`, `verdict`, and `detail`; a refused
/// no-edit check or ledger write keeps `retry_admitted: false`.
fn run_show_projects_no_edit_check_repair_decisions_accurately() {
    let fixture = Fixture::terminal();
    seed_interrupted_run(&fixture);
    let cases = [
        (
            "no-edit-not-recovered",
            serde_json::json!({
                "status": "verified",
                "verdict": "not_recovered",
                "detail": "flake outside candidate",
                "retry_admitted": true,
            }),
            "verified",
            Some("not_recovered"),
            Some("flake outside candidate"),
            true,
        ),
        (
            "no-edit-absent",
            serde_json::json!({
                "status": "absent",
                "detail": "no decision was written and no change to the worktree, base or validation environment was observed since the failure",
                "retry_admitted": true,
            }),
            "absent",
            None,
            Some(
                "no decision was written and no change to the worktree, base or validation environment was observed since the failure",
            ),
            true,
        ),
        (
            "no-edit-refused",
            serde_json::json!({
                "status": "verified",
                "verdict": "not_recovered",
                "detail": "partial edit left behind",
                "retry_admitted": false,
            }),
            "verified",
            Some("not_recovered"),
            Some("partial edit left behind"),
            false,
        ),
    ];
    for (index, (name, decision, _, _, _, _)) in cases.iter().enumerate() {
        let ts = format!("2026-10-08T04:1{index}:00+00:00");
        let payload = serde_json::json!({
            "event_id": format!("recovery-{name}"),
            "body_kind": "step_recovery_attempted",
            "step_id": "complete_pr",
            "recovery_activity": "step_failure_recovery",
            "recovery_succeeded": true,
            "decision": decision,
            "ts": ts,
        });
        fixture
            .db()
            .execute(
                "INSERT INTO v2_audit_events (workspace_id, event_id, source, schema_version,
                event_type, ts, run_id, agent_identity, payload_json)
             VALUES (?1, ?2, 'v2_envelope', 1, 'step.recovery_attempted',
                ?3, ?4, 'test', ?5)",
                params![
                    fixture.workspace_id(),
                    format!("recovery-{name}"),
                    ts,
                    INTERRUPTED,
                    payload.to_string()
                ],
            )
            .unwrap();
    }
    let json = fixture.json(&["run", "show", INTERRUPTED, "--no-reconcile", "--json"]);
    let attempts = json["recovery_attempts"]["items"].as_array().unwrap();
    assert_eq!(attempts.len(), cases.len(), "{attempts:?}");
    for (name, _, status, verdict, detail, admitted) in cases {
        let attempt = attempts
            .iter()
            .find(|attempt| attempt["event_id"] == format!("recovery-{name}"))
            .unwrap_or_else(|| panic!("{name}: missing in {attempts:?}"));
        assert_eq!(attempt["retry_admitted"], admitted, "{name}: {attempt}");
        assert_eq!(attempt["outcome"], "succeeded", "{name}");
        assert_eq!(attempt["decision"]["status"], status, "{name}: {attempt}");
        match verdict {
            Some(expected) => {
                assert_eq!(
                    attempt["decision"]["verdict"], expected,
                    "{name}: {attempt}"
                )
            }
            None => assert!(
                attempt["decision"]["verdict"].is_null(),
                "{name}: {attempt}"
            ),
        }
        assert_eq!(
            attempt["decision"]["detail"].as_str(),
            detail,
            "{name}: {attempt}"
        );
    }
}

/// [ORB-16330] `orbit run show --json` names the claimed worker the way MCP
/// does, and an unreadable pipeline checkpoint is a warning with
/// `pipeline_state` null rather than a failed command.
fn run_show_keeps_worker_identity_and_degrades_on_an_unreadable_checkpoint() {
    let fixture = Fixture::terminal();
    seed_interrupted_run(&fixture);
    let workspace_id = fixture.workspace_id();
    let input = r#"{"task_id":"ORB-1"}"#;
    fixture
        .db()
        .execute(
            "UPDATE job_runs SET pid = 4242, pid_start_time = 'v1:4242', input_json = ?1
             WHERE run_id = ?2",
            params![input, INTERRUPTED],
        )
        .expect("record worker identity");
    let readable = serde_json::json!({
        "run_id": INTERRUPTED,
        "job_id": "task_pr_pipeline",
        "initial_input": {},
        "pipeline": {"marker": "readable"},
        "updated_at": "2026-10-08T00:26:00+00:00",
    });
    fixture
        .db()
        .execute(
            "INSERT INTO job_run_states (workspace_id, run_id, pipeline_state_json)
             VALUES (?1, ?2, ?3)",
            params![workspace_id, INTERRUPTED, readable.to_string()],
        )
        .expect("seed readable checkpoint");

    let shown = fixture.json(&["run", "show", INTERRUPTED, "--no-reconcile", "--json"]);
    assert_eq!(shown["run"]["pid"], 4242, "{shown}");
    assert_eq!(shown["run"]["pid_start_time"], "v1:4242", "{shown}");
    assert_eq!(shown["run"]["input"]["task_id"], "ORB-1", "{shown}");
    assert_eq!(
        shown["pipeline_state"]["pipeline"]["marker"], "readable",
        "{shown}"
    );

    fixture
        .db()
        .execute(
            "UPDATE job_run_states SET pipeline_state_json = '{' WHERE run_id = ?1",
            params![INTERRUPTED],
        )
        .expect("corrupt checkpoint");
    let output = fixture
        .orbit()
        .env_remove("RUST_LOG")
        .args(["run", "show", INTERRUPTED, "--no-reconcile", "--json"])
        .output()
        .expect("spawn orbit");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "an unreadable checkpoint must not fail run show\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stderr.contains("warning: pipeline checkpoint unreadable"),
        "run show must warn on stderr: {stderr}"
    );
    let degraded: serde_json::Value = serde_json::from_str(&stdout).expect("run show JSON");
    assert!(
        degraded["pipeline_state"].is_null(),
        "unreadable checkpoint reports pipeline_state null: {degraded}"
    );
    assert_eq!(degraded["run"]["pid"], 4242, "{degraded}");
    assert_eq!(degraded["run"]["pid_start_time"], "v1:4242", "{degraded}");
    assert_eq!(degraded["run"]["input"]["task_id"], "ORB-1", "{degraded}");
    assert_eq!(degraded["run"]["run_id"], INTERRUPTED, "{degraded}");
}

/// A skipped step's condition is not the failure a cascaded parent reports.
fn run_show_reports_the_failed_step_before_a_later_skip() {
    const SUCCESS_CHILD: &str = "jrun-20261018-skipped-root-cause-success-child";
    const CHILD: &str = "jrun-20261018-skipped-root-cause-child";
    const PARENT: &str = "jrun-20261018-skipped-root-cause-parent";
    let fixture = Fixture::terminal();
    let workspace_id = fixture.workspace_id();
    let db = fixture.db();
    for (run_id, state) in [
        (SUCCESS_CHILD, "success"),
        (CHILD, "failed"),
        (PARENT, "failed"),
    ] {
        db.execute(
            "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state,
                 input_json, scheduled_at, started_at, finished_at, created_at)
             VALUES (?1, ?2, 'fixture_job', 1, ?3, '{}',
                 '2026-10-18T00:00:00+00:00', '2026-10-18T00:00:01+00:00',
                 '2026-10-18T00:00:02+00:00', '2026-10-18T00:00:00+00:00')",
            params![run_id, workspace_id, state],
        )
        .expect("seed cascade runs");
    }
    for (event_id, step_id, body_kind, details, ts) in [
        (
            "commit-started",
            "commit_task",
            "step_started",
            serde_json::json!({ "step_id": "commit_task" }),
            "2026-10-18T00:00:01+00:00",
        ),
        (
            "commit-finished",
            "commit_task",
            "step_finished",
            serde_json::json!({
                "step_id": "commit_task",
                "outcome": "failed",
                "error_message": "task-commit lock timeout",
            }),
            "2026-10-18T00:00:02+00:00",
        ),
        (
            "ship-started",
            "ship_leaves",
            "step_started",
            serde_json::json!({ "step_id": "ship_leaves" }),
            "2026-10-18T00:00:03+00:00",
        ),
        (
            "ship-skipped",
            "ship_leaves",
            "step_skipped",
            serde_json::json!({
                "step_id": "ship_leaves",
                "reason": "ship_leaves => false",
            }),
            "2026-10-18T00:00:04+00:00",
        ),
    ] {
        let mut payload = serde_json::json!({
            "event_id": format!("{CHILD}-{event_id}"),
            "body_kind": body_kind,
            "ts": ts,
            "step_id": step_id,
        });
        if let Some(details) = details.as_object() {
            payload
                .as_object_mut()
                .expect("audit payload object")
                .extend(details.clone());
        }
        db.execute(
            "INSERT INTO v2_audit_events (workspace_id, event_id, source, schema_version,
                 event_type, ts, run_id, agent_identity, payload_json)
             VALUES (?1, ?2, 'v2_envelope', 1, 'activity.progress', ?3, ?4, 'test', ?5)",
            params![
                workspace_id,
                format!("{CHILD}-{event_id}"),
                ts,
                CHILD,
                payload.to_string()
            ],
        )
        .expect("seed cascade audit event");
    }

    let runtime = orbit_core::composition::from_roots(
        &fixture.home.join(".orbit"),
        &fixture.work.join(".orbit"),
    )
    .expect("open runtime");
    let mut parent_state = orbit_types::workflow::PipelineState::new(
        PARENT.to_string(),
        "fixture_job".to_string(),
        serde_json::json!({}),
    );
    let now = chrono::Utc::now();
    parent_state.record_child_dispatch(orbit_types::workflow::ChildDispatch::submitted(
        SUCCESS_CHILD.into(),
        "fixture_job".into(),
        "invoke_and_wait".into(),
        true,
        false,
        now,
    ));
    parent_state.record_child_dispatch(orbit_types::workflow::ChildDispatch::submitted(
        CHILD.into(),
        "fixture_job".into(),
        "invoke_and_wait".into(),
        true,
        false,
        now,
    ));
    orbit_core::app::run::write_run_state(runtime.stored(), PARENT, &parent_state)
        .expect("seed parent state");
    seed_audit_steps(&fixture, PARENT, &["dispatch_children", "pipeline_guard"]);
    seed_provider_process(
        &fixture,
        PARENT,
        "invocation-parent",
        "2026-10-18T00:00:01+00:00",
        4242,
        Default::default(),
    );
    let failure = orbit_core::test_support::fixture_engine::Dispatch::run_deterministic(
        &orbit_core::test_support::EngineHost::new(&runtime),
        "pipeline_success_guard",
        &serde_json::json!({}),
        &serde_json::json!({
            "run_id": PARENT,
            "context": "fixture child run",
            "results": [
                {
                    "status": "success",
                    "run_id": SUCCESS_CHILD,
                },
                {
                    "status": "failed",
                    "run_id": CHILD,
                    "error": "fixture child failed",
                },
            ],
        }),
        orbit_tools::ToolContext::default(),
    )
    .expect_err("the failed child makes its parent fail");
    assert!(
        failure
            .to_string()
            .contains("fixture child run did not succeed")
    );

    for child_id in [SUCCESS_CHILD, CHILD] {
        db.execute(
            "INSERT INTO job_run_states (workspace_id, run_id, pipeline_state_json)
             VALUES (?1, ?2, '{')",
            params![workspace_id, child_id],
        )
        .expect("corrupt child checkpoint");
    }

    let runs_before: Vec<(String, String)> = db
        .prepare("SELECT run_id, state FROM job_runs ORDER BY run_id")
        .expect("prepare select runs")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query runs")
        .collect::<Result<_, _>>()
        .expect("collect runs");
    let states_before: Vec<(String, String)> = db
        .prepare("SELECT run_id, pipeline_state_json FROM job_run_states ORDER BY run_id")
        .expect("prepare select states")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query states")
        .collect::<Result<_, _>>()
        .expect("collect states");

    let output = fixture
        .orbit()
        .env_remove("RUST_LOG")
        .args(["run", "show", PARENT, "--no-reconcile", "--json"])
        .output()
        .expect("show parent run with malformed descendant checkpoints");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "malformed descendant checkpoints must not fail run show\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stderr.contains(&format!(
            "warning: pipeline checkpoint unreadable for {CHILD}"
        )),
        "stderr must warn on failed child unreadable checkpoint: {stderr}"
    );
    assert!(
        stderr.contains(&format!(
            "warning: pipeline checkpoint unreadable for {SUCCESS_CHILD}"
        )),
        "stderr must warn on successful child unreadable checkpoint: {stderr}"
    );

    let json: serde_json::Value = serde_json::from_str(&stdout).expect("parse run show JSON");
    assert_eq!(json["run"]["run_id"], PARENT, "{json}");
    assert_eq!(json["run"]["state"], "failed", "{json}");
    assert!(
        !json["pipeline_state"].is_null(),
        "parent pipeline_state must remain readable: {json}"
    );
    assert_eq!(json["steps"][0]["target_id"], "dispatch_children", "{json}");
    assert_eq!(json["provider_processes"][0]["pid"], 4242, "{json}");
    assert_eq!(json["run"]["root_cause"]["leaf_run_id"], CHILD, "{json}");
    assert_eq!(json["run"]["root_cause"]["step"], "commit_task", "{json}");
    assert_eq!(json["root_cause"]["run_id"], CHILD, "{json}");
    assert_eq!(json["root_cause"]["step"], "commit_task", "{json}");

    let runs_after: Vec<(String, String)> = db
        .prepare("SELECT run_id, state FROM job_runs ORDER BY run_id")
        .expect("prepare select runs")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query runs")
        .collect::<Result<_, _>>()
        .expect("collect runs");
    let states_after: Vec<(String, String)> = db
        .prepare("SELECT run_id, pipeline_state_json FROM job_run_states ORDER BY run_id")
        .expect("prepare select states")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query states")
        .collect::<Result<_, _>>()
        .expect("collect states");
    assert_eq!(
        runs_before, runs_after,
        "--no-reconcile must leave persisted job_runs unchanged"
    );
    assert_eq!(
        states_before, states_after,
        "--no-reconcile must leave persisted job_run_states unchanged"
    );

    let human_parent = fixture
        .orbit()
        .env_remove("RUST_LOG")
        .args(["run", "show", PARENT, "--no-reconcile"])
        .output()
        .expect("show parent run in human mode");
    assert!(human_parent.status.success(), "{human_parent:?}");
    let human_parent_stdout = String::from_utf8_lossy(&human_parent.stdout);
    let human_parent_stderr = String::from_utf8_lossy(&human_parent.stderr);
    assert!(
        human_parent_stderr.contains(&format!(
            "warning: pipeline checkpoint unreadable for {CHILD}"
        )),
        "{human_parent_stderr}"
    );
    assert!(
        human_parent_stderr.contains(&format!(
            "warning: pipeline checkpoint unreadable for {SUCCESS_CHILD}"
        )),
        "{human_parent_stderr}"
    );
    assert!(
        human_parent_stdout.contains(&format!("Root cause: run={CHILD} step=commit_task")),
        "{human_parent_stdout}"
    );

    const FAILED: &str = "jrun-root-cause-logs";
    seed_run_with_state(&fixture, FAILED, "failed");
    let workspace_id = fixture.workspace_id();
    fixture
        .db()
        .execute(
            "INSERT INTO job_run_steps (workspace_id, run_id, step_index, target_type,
                target_id, state, started_at, finished_at, error_message)
             VALUES (?1, ?2, 0, 'job', 'implement_one', 'failed',
                '2026-10-18T00:00:01+00:00', '2026-10-18T00:00:03+00:00',
                'provider exited unsuccessfully')",
            params![workspace_id, FAILED],
        )
        .expect("seed failed run step");
    let human = fixture
        .orbit()
        .args(["run", "show", FAILED, "--no-reconcile"])
        .output()
        .expect("show failed run");
    assert!(human.status.success(), "{human:?}");
    let human = String::from_utf8_lossy(&human.stdout);
    assert!(
        human.contains(&format!("Root cause: run={FAILED} step=implement_one")),
        "{human}"
    );
    assert!(
        human.contains(&format!("Logs: orbit run logs {FAILED} -s implement_one")),
        "{human}"
    );

    seed_run_with_state(&fixture, "jrun-success-without-root-cause", "success");
    let success = fixture
        .orbit()
        .args([
            "run",
            "show",
            "jrun-success-without-root-cause",
            "--no-reconcile",
        ])
        .output()
        .expect("show successful run");
    assert!(success.status.success(), "{success:?}");
    let success = String::from_utf8_lossy(&success.stdout);
    assert!(!success.contains("Logs:"), "{success}");
}

/// A drain's failed-leaf warning names the root-cause run, states the task's
/// current status, and drops retry advice once that task has left `blocked`.
#[test]
fn run_show_failed_leaf_uses_root_cause_and_current_task_status() {
    if !isolated_run_observation(
        "run_observation::run_show_display::run_show_failed_leaf_uses_root_cause_and_current_task_status",
    ) {
        return;
    }
    use orbit_core::app::task::TaskAddParams;
    use orbit_types::task::{TaskComplexity, TaskStatus, TaskType};
    use orbit_types::workflow::{ChildDispatch, PipelineState};

    let fixture = Fixture::terminal();
    let runtime = orbit_core::composition::from_roots(
        &fixture.home.join(".orbit"),
        &fixture.work.join(".orbit"),
    )
    .unwrap();
    let task = |title: &str, status: TaskStatus| {
        task::add_task(
            &runtime,
            TaskAddParams {
                title: title.into(),
                description: "Drain leaf fixture.".into(),
                acceptance_criteria: vec!["The warning follows the task.".into()],
                plan: "Fixture plan.".into(),
                task_type: Some(TaskType::Bug),
                complexity: TaskComplexity::Low,
                status: Some(status),
                ..Default::default()
            },
        )
        .unwrap()
        .id
        .to_string()
    };
    let done = task("completed after the leaf failed", TaskStatus::Done);
    let readmitted = task("readmitted after the leaf failed", TaskStatus::InProgress);
    let blocked = task("still blocked on the leaf", TaskStatus::Blocked);

    let workspace_id = fixture.workspace_id();
    let db = fixture.db();
    let now = chrono::Utc::now();
    let stamp = now.to_rfc3339();
    let insert = |id: &str, job: &str, state: &str, task_id: Option<&str>| {
        let input = match task_id {
            Some(task_id) => serde_json::json!({"task_ids":[task_id]}).to_string(),
            None => "{}".to_string(),
        };
        db.execute(
            "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state, input_json,
                scheduled_at, started_at, finished_at, created_at)
             VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6, ?6, ?6, ?6)",
            params![id, workspace_id, job, state, input, stamp],
        )
        .unwrap();
    };
    let cases = [
        (
            "done",
            done.as_str(),
            "jrun-show-root-done",
            "jrun-show-leaf-done",
        ),
        (
            "readmitted",
            readmitted.as_str(),
            "jrun-show-root-readmitted",
            "jrun-show-leaf-readmitted",
        ),
        (
            "blocked",
            blocked.as_str(),
            "jrun-show-root-blocked",
            "jrun-show-leaf-blocked",
        ),
    ];
    for (_, task_id, root, leaf) in cases {
        insert(root, "task_local_pipeline", "failed", Some(task_id));
        insert(leaf, "task_auto_pipeline", "failed", Some(task_id));
        let mut state = PipelineState::new(
            leaf.into(),
            "task_auto_pipeline".into(),
            serde_json::json!({"task_ids":[task_id]}),
        );
        state.record_child_dispatch(ChildDispatch::submitted(
            root.into(),
            "task_local_pipeline".into(),
            "invoke_and_wait".into(),
            true,
            false,
            now,
        ));
        orbit_core::app::run::write_run_state(runtime.stored(), leaf, &state).unwrap();
    }
    const DRAIN: &str = "jrun-show-drain";
    insert(DRAIN, "workspace_auto_pipeline", "success", None);
    let mut drain = PipelineState::new(
        DRAIN.into(),
        "workspace_auto_pipeline".into(),
        serde_json::json!({}),
    );
    // A leaf wrapper the host manager stopped: terminal, with no task in review.
    const STOPPED: &str = "jrun-show-leaf-stopped";
    insert(STOPPED, "task_auto_pipeline", "held", Some(&blocked));
    for leaf in cases
        .map(|(_, _, _, leaf)| leaf)
        .into_iter()
        .chain([STOPPED])
    {
        drain.record_child_dispatch(ChildDispatch::submitted(
            leaf.into(),
            "task_auto_pipeline".into(),
            "invoke_detached".into(),
            false,
            false,
            now,
        ));
    }
    orbit_core::app::run::write_run_state(runtime.stored(), DRAIN, &drain).unwrap();

    let output = fixture
        .orbit()
        .args(["run", "show", DRAIN, "--no-reconcile"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    let leaf_at = |task_id: &str| {
        lines
            .iter()
            .position(|line| line.contains("Failed leaf") && line.contains(task_id))
            .unwrap_or_else(|| panic!("no failed leaf for {task_id} in {text}"))
    };
    for (task_id, root, leaf, status, retry) in [
        (
            done.as_str(),
            "jrun-show-root-done",
            "jrun-show-leaf-done",
            "(done)",
            false,
        ),
        (
            readmitted.as_str(),
            "jrun-show-root-readmitted",
            "jrun-show-leaf-readmitted",
            "(in-progress)",
            false,
        ),
        (
            blocked.as_str(),
            "jrun-show-root-blocked",
            "jrun-show-leaf-blocked",
            "(blocked)",
            true,
        ),
    ] {
        let index = leaf_at(task_id);
        let line = lines[index];
        assert!(
            line.contains(&format!("Failed leaf {root}")) && line.contains(status),
            "{line}"
        );
        assert!(!line.contains(leaf), "{line}");
        let next = lines.get(index + 1).copied().unwrap_or("");
        if retry {
            assert!(
                next.contains(&format!("orbit job resume {root}")) && !next.contains(leaf),
                "{next}\n{text}"
            );
        } else {
            assert!(!next.contains("retry:"), "{next}\n{text}");
        }
    }

    let shown = fixture.json(&["run", "show", DRAIN, "--no-reconcile", "--json"]);
    let summary = &shown["drain_summary"];
    assert_eq!(summary["running"], 0, "{summary}");
    assert_eq!(summary["held"], 1, "{summary}");
    let counts = lines.iter().find(|line| line.contains("Leaves:")).unwrap();
    assert!(
        counts.contains("running=0") && counts.contains("held=1"),
        "{counts}"
    );
    let leaves = summary["failed_leaves"].as_array().unwrap();
    assert_eq!(leaves.len(), 3, "{shown}");
    for leaf in leaves {
        let wrapper = leaf["run_id"].as_str().unwrap();
        let resume = leaf["resume_run_id"].as_str().unwrap();
        assert!(wrapper.starts_with("jrun-show-leaf-"), "{leaf}");
        assert!(resume.starts_with("jrun-show-root-"), "{leaf}");
        assert_ne!(wrapper, resume, "{leaf}");
    }
}

/// A stale `workspace_auto_pipeline` read with `--no-reconcile` must not
/// reconcile via the auto-concurrency policy readback: durable state,
/// reservations and the reported state stay as stored, in text and JSON.
/// The default read still reconciles.
fn stale_workspace_auto_no_reconcile_preserves_state_and_default_reconciles() {
    const STALE_AUTO: &str = "jrun-stale-auto-pipeline";
    let fixture = Fixture::terminal();
    let workspace_id = fixture.workspace_id();
    let orbit_dir = canonical(&fixture.work).join(".orbit");
    let db = fixture.db();
    db.execute(
        "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state,
             input_json, scheduled_at, started_at, created_at, pid)
         VALUES (?1, ?2, 'workspace_auto_pipeline', 1, 'running',
             '{\"auto_concurrency\":\"shadow\",\"auto_concurrency_source\":\"explicit\"}',
             '2026-09-20T01:00:00+00:00', '2026-09-20T01:00:01+00:00',
             '2026-09-20T01:00:00+00:00', 999999)",
        params![STALE_AUTO, workspace_id],
    )
    .expect("seed stale auto run");
    db.execute(
        "INSERT INTO task_reservations (reservation_id, workspace_orbit_dir, workspace_id, task_ids_json, files_json, actor, created_at, expires_at, owner_run_id) VALUES (?1, ?2, ?3, '[]', '[\"src/running.rs\"]', 'fixture', '2026-09-20T01:00:00+00:00', '2099-01-01T00:00:00+00:00', ?4)",
        params![
            format!("reservation-{STALE_AUTO}"),
            orbit_dir.to_string_lossy(),
            workspace_id,
            STALE_AUTO
        ],
    )
    .expect("seed auto reservation");
    drop(db);
    let before = fixture.snapshot();
    assert!(
        before
            .iter()
            .any(|row| row.starts_with(&format!("reservation-{STALE_AUTO}"))
                && row.contains("|held|")),
        "fixture must start with a held reservation: {before:?}"
    );

    let text = fixture.text(&["run", "show", STALE_AUTO, "--no-reconcile"]);
    assert!(text.contains("State: running"), "{text}");
    assert!(
        text.contains("Auto-concurrency: shadow (explicit"),
        "{text}"
    );
    assert_eq!(
        fixture.snapshot(),
        before,
        "text --no-reconcile mutated state"
    );
    assert_eq!(fixture.run_state(STALE_AUTO), "running");

    let json = fixture.json(&["run", "show", STALE_AUTO, "--no-reconcile", "--json"]);
    assert_eq!(json["run"]["state"], "running", "{json}");
    assert_eq!(json["run"]["auto_concurrency"]["mode"], "shadow", "{json}");
    assert_eq!(
        json["run"]["auto_concurrency"]["source"], "explicit",
        "{json}"
    );
    assert_eq!(
        fixture.snapshot(),
        before,
        "JSON --no-reconcile mutated state"
    );
    assert_eq!(fixture.run_state(STALE_AUTO), "running");

    // The default reconciling read retains its behavior.
    let reconciled = fixture.json(&["run", "show", STALE_AUTO, "--json"]);
    assert_eq!(reconciled["run"]["state"], "interrupted", "{reconciled}");
    assert_eq!(fixture.run_state(STALE_AUTO), "interrupted");
    let after = fixture.snapshot();
    assert!(
        after
            .iter()
            .filter(|row| row.starts_with(&format!("reservation-{STALE_AUTO}")))
            .all(|row| row.ends_with("|stale_run_reconciled")),
        "default read must release the stale reservation: {after:?}"
    );
}

/// `orbit run show` prints a leaf's terminal status once the admission pass
/// has recorded it. Before that pass the same drain prints `phase=submitted`
/// and no status. A live leaf and a finished pilot stay submitted: only a
/// terminal `task_auto_pipeline` child is recorded here.
#[test]
fn run_show_prints_a_settled_leaf_terminal_status() {
    if !isolated_run_observation(
        "run_observation::run_show_display::run_show_prints_a_settled_leaf_terminal_status",
    ) {
        return;
    }
    let fixture = Fixture::terminal();
    const DRAIN: &str = "jrun-leaf-dispatch-drain";
    const FAILED_LEAF: &str = "jrun-leaf-dispatch-failed";
    const LIVE_LEAF: &str = "jrun-leaf-dispatch-live";
    const PILOT: &str = "jrun-leaf-dispatch-pilot";
    let (_seeded, mut state) =
        fixture.seed_running(DRAIN, "workspace_auto_pipeline", serde_json::json!({}));
    let runtime = orbit_core::runtime::with_host_resource_probe(
        fixture.runtime(),
        std::sync::Arc::new(CalmHost),
    );
    let now = chrono::Utc::now();
    let stamp = now.to_rfc3339();
    let workspace_id = fixture.workspace_id();
    for (id, job, run_state) in [
        (FAILED_LEAF, "task_auto_pipeline", "failed"),
        (LIVE_LEAF, "task_auto_pipeline", "running"),
        (PILOT, "task_pilot_pipeline", "success"),
    ] {
        fixture
            .db()
            .execute(
                "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state, input_json,
                scheduled_at, started_at, finished_at, created_at, pid)
             VALUES (?1, ?2, ?3, 1, ?4, '{}', ?5, ?5, ?5, ?5, ?6)",
                params![id, workspace_id, job, run_state, stamp, std::process::id()],
            )
            .unwrap();
        dispatch(&mut state, id, job, "invoke_detached", now);
    }
    orbit_core::app::run::write_run_state(runtime.stored(), DRAIN, &state).unwrap();

    let before = fixture.show_text(DRAIN);
    let failed_before = dispatch_line(&before, FAILED_LEAF);
    assert!(
        failed_before.contains("phase=submitted") && !failed_before.contains("status="),
        "{failed_before}"
    );

    run_det(
        &runtime,
        "classify_workspace_auto_tasks",
        serde_json::json!({
            "run_id": DRAIN,
            "max_active_leaf_runs": 1,
            "approve_proposed": false,
        }),
    );

    let after = fixture.show_text(DRAIN);
    let failed = dispatch_line(&after, FAILED_LEAF);
    assert!(
        failed.contains("phase=terminal") && failed.contains("status=failed"),
        "a finished leaf stays phase=submitted with no status until the admission pass records it: {failed}\n{after}"
    );
    let live = dispatch_line(&after, LIVE_LEAF);
    assert!(
        live.contains("phase=submitted") && !live.contains("status="),
        "{live}"
    );
    let pilot = dispatch_line(&after, PILOT);
    assert!(
        pilot.contains("phase=submitted") && !pilot.contains("status="),
        "{pilot}"
    );
}

/// [ORB-23198] A leaf that ends after its drain's last admission pass is
/// recorded by the next reconciling `orbit run show` of the finished drain,
/// with no further pass. `--no-reconcile` leaves the record as it was. A live
/// leaf and a finished pilot stay submitted.
#[test]
fn run_show_settles_a_leaf_that_finished_after_the_drain_ended() {
    if !isolated_run_observation(
        "run_observation::run_show_display::run_show_settles_a_leaf_that_finished_after_the_drain_ended",
    ) {
        return;
    }
    let fixture = Fixture::terminal();
    const DRAIN: &str = "jrun-late-leaf-drain";
    const FAILED_LEAF: &str = "jrun-late-leaf-failed";
    const LIVE_LEAF: &str = "jrun-late-leaf-live";
    const PILOT: &str = "jrun-late-leaf-pilot";
    let (runtime, mut state) =
        fixture.seed_running(DRAIN, "workspace_auto_pipeline", serde_json::json!({}));
    let now = chrono::Utc::now();
    let stamp = now.to_rfc3339();
    let workspace_id = fixture.workspace_id();
    for (id, job) in [
        (FAILED_LEAF, "task_auto_pipeline"),
        (LIVE_LEAF, "task_auto_pipeline"),
        (PILOT, "task_pilot_pipeline"),
    ] {
        fixture
            .db()
            .execute(
                "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state, input_json,
                scheduled_at, started_at, created_at, pid)
             VALUES (?1, ?2, ?3, 1, 'running', '{}', ?4, ?4, ?4, ?5)",
                params![id, workspace_id, job, stamp, std::process::id()],
            )
            .unwrap();
        dispatch(&mut state, id, job, "invoke_detached", now);
    }
    orbit_core::app::run::write_run_state(runtime.stored(), DRAIN, &state).unwrap();
    // The drain ends with its leaves still live, so no admission pass ever
    // sees them finish. Then the leaf and the pilot end.
    fixture.set_run_state(DRAIN, "success");
    fixture.set_run_state(FAILED_LEAF, "failed");
    fixture.set_run_state(PILOT, "success");

    let observed = fixture.show_text(DRAIN);
    let failed_observed = dispatch_line(&observed, FAILED_LEAF);
    assert!(
        failed_observed.contains("phase=submitted") && !failed_observed.contains("status="),
        "an observe-only read records nothing: {failed_observed}"
    );

    let shown = fixture.text(&["run", "show", DRAIN]);
    let failed = dispatch_line(&shown, FAILED_LEAF);
    assert!(
        failed.contains("phase=terminal") && failed.contains("status=failed"),
        "a leaf that finished after the drain ended must be recorded terminal: {failed}\n{shown}"
    );
    let live = dispatch_line(&shown, LIVE_LEAF);
    assert!(
        live.contains("phase=submitted") && !live.contains("status="),
        "{live}"
    );
    let pilot = dispatch_line(&shown, PILOT);
    assert!(
        pilot.contains("phase=submitted") && !pilot.contains("status="),
        "{pilot}"
    );
    // The record is durable, not a rendering: an observe-only read now sees it.
    let persisted = dispatch_line(&fixture.show_text(DRAIN), FAILED_LEAF);
    assert!(
        persisted.contains("phase=terminal") && persisted.contains("status=failed"),
        "{persisted}"
    );
}

fn dispatch_line(text: &str, run_id: &str) -> String {
    text.lines()
        .find(|line| line.contains(&format!("Child {run_id} ")))
        .unwrap_or_else(|| panic!("no child line for {run_id} in {text}"))
        .to_string()
}

fn successful_wrapper_reports_held_delivery() {
    let fixture = Fixture::terminal();
    let runtime = fixture.registered_runtime();
    let task_id = fixture.add_backlog(&runtime, "Held shipment");
    const PARENT: &str = "jrun-ship-parent";
    const WRAPPER: &str = "jrun-ship-wrapper";
    const HELD: &str = "jrun-ship-held";
    const SUCCESS: &str = "jrun-ship-success";
    fixture.insert_run(PARENT, "fixture_job", "success", None, None);
    fixture.insert_run(WRAPPER, "fixture_job", "success", None, None);
    fixture.insert_run(
        HELD,
        LEAF_PR,
        "held",
        Some(&json!({"task_ids": [task_id]})),
        None,
    );
    fixture.insert_run(
        SUCCESS,
        LEAF_PR,
        "success",
        Some(&json!({"task_ids": ["TASK-2"]})),
        None,
    );
    fixture.db().execute(
        "INSERT INTO job_run_steps (workspace_id, run_id, step_index, target_type, target_id, state, error_code, error_message) VALUES (?1, ?2, 0, 'job', ?3, 'held', 'delivery_stale_branch', 'worktree setup refusing stale base: no checkout holds ''agent-main'', which is at abc')",
        params![fixture.workspace_id(), HELD, LEAF_PR],
    ).expect("seed held setup");
    for (parent, children) in [(PARENT, vec![WRAPPER, SUCCESS]), (WRAPPER, vec![HELD])] {
        let mut state = PipelineState::new(parent.into(), "fixture_job".into(), json!({}));
        for child in children {
            state.record_child_dispatch(orbit_types::workflow::ChildDispatch::submitted(
                child.into(),
                "fixture_job".into(),
                "invoke_and_wait".into(),
                true,
                false,
                chrono::Utc::now(),
            ));
        }
        fixture.store(&runtime, parent, &state);
    }
    let (json, text) = fixture.show_pair(PARENT);
    assert_eq!(json["delivery_holds"].as_array().unwrap().len(), 1);
    assert_eq!(json["delivery_holds"][0]["run_id"], HELD);
    assert_eq!(json["delivery_holds"][0]["task_ids"][0], task_id);
    assert!(text.contains("delivery_stale_branch"), "{text}");
    assert!(text.contains("reconcile"), "{text}");
    let wait_input = json!({"run_ids": [PARENT], "timeout_seconds": 0}).to_string();
    let waited = fixture.json(&["tool", "run", "orbit.pipeline.wait", "--input", &wait_input]);
    assert_eq!(waited["results"][0]["delivery_holds"][0]["run_id"], HELD);
    fixture.insert_run(
        "jrun-no-diagnostic",
        LEAF_PR,
        "held",
        Some(&json!({"task_ids": ["TASK-3"]})),
        None,
    );
    let (undocumented, _) = fixture.show_pair("jrun-no-diagnostic");
    assert_eq!(undocumented["delivery_holds"][0]["code"], "held");
    let (json, _) = fixture.show_pair(SUCCESS);
    assert!(json["delivery_holds"].as_array().unwrap().is_empty());
    let (json, _) = fixture.show_pair(WRAPPER);
    assert_eq!(json["delivery_holds"].as_array().unwrap().len(), 1);
    let clean = fixture.json(&[
        "tool",
        "run",
        "orbit.pipeline.wait",
        "--input",
        &json!({"run_ids": [SUCCESS], "timeout_seconds": 0}).to_string(),
    ]);
    assert!(
        clean["results"][0]
            .get("delivery_hold_scan_errors")
            .is_none()
    );
    assert!(clean["results"][0].get("delivery_holds").is_none());
    assert!(
        json["delivery_hold_scan_errors"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    // A readable sibling remains visible even when the wrapper's subtree cannot be scanned.
    fixture.set_run_state(SUCCESS, "held");
    fixture
        .db()
        .execute(
            "UPDATE job_run_states SET pipeline_state_json='{' WHERE workspace_id=?1 AND run_id=?2",
            params![fixture.workspace_id(), WRAPPER],
        )
        .expect("corrupt wrapper checkpoint");
    let (incomplete, text) = fixture.show_pair(PARENT);
    assert_eq!(incomplete["run"]["state"], "success");
    assert_eq!(incomplete["delivery_holds"][0]["run_id"], SUCCESS);
    assert_eq!(
        incomplete["delivery_hold_scan_errors"][0]["run_id"],
        WRAPPER
    );
    assert!(
        !incomplete["delivery_hold_scan_errors"][0]["error"]
            .as_str()
            .unwrap()
            .is_empty()
    );
    assert!(
        text.contains(&format!("Delivery hold scan incomplete for {WRAPPER}")),
        "{text}"
    );
    let waited = fixture.json(&["tool", "run", "orbit.pipeline.wait", "--input", &wait_input]);
    assert_eq!(waited["results"][0]["status"], "success");
    assert_eq!(waited["results"][0]["delivery_holds"][0]["run_id"], SUCCESS);
    assert_eq!(
        waited["results"][0]["delivery_hold_scan_errors"][0]["run_id"],
        WRAPPER
    );
    assert_eq!(
        waited["results"][0]["delivery_hold_scan_errors"][0]["error"],
        incomplete["delivery_hold_scan_errors"][0]["error"]
    );
    fixture.set_run_state(SUCCESS, "success");
    let readiness = fixture.json(&["run", "readiness", &task_id, "--json"]);
    assert_eq!(
        readiness["tasks"][0]["latest_delivery_hold"]["run_id"],
        HELD
    );
    let text = fixture.text(&["run", "readiness", &task_id]);
    assert!(text.contains("delivery_stale_branch"), "{text}");
    // The owner-base refusal is cleared by another task's later local setup,
    // but a retained candidate or a subsequent unrelated hold is not.
    fixture.db().execute(
        "UPDATE job_run_steps SET error_message=?1, started_at='2026-10-08T00:00:01+00:00', finished_at='2026-10-08T00:00:02+00:00' WHERE run_id=?2",
        params![concat!("worktree setup refusing stale base: no checkout holds ",
            "'agent-main', which is at abc"), HELD],
    ).expect("seed owner divergence");
    fixture.insert_run(
        "jrun-other-setup",
        LEAF_PR,
        "success",
        Some(
            &json!({"task_ids": ["TASK-OTHER"], "base_sync": "local", "base_branch": "agent-main"}),
        ),
        None,
    );
    fixture.db().execute(
        "INSERT INTO job_run_steps (workspace_id, run_id, step_index, target_type, target_id, state, started_at, finished_at) VALUES (?1, 'jrun-other-setup', 0, 'activity', 'worktree', 'success', '2026-10-08T00:00:03+00:00', '2026-10-08T00:00:04+00:00')",
        params![fixture.workspace_id()],
    ).expect("seed later setup");
    let readiness = fixture.json(&["run", "readiness", &task_id, "--json"]);
    assert!(
        readiness["tasks"][0]["latest_delivery_hold"].is_null(),
        "{readiness}"
    );
    fixture
        .db()
        .execute(
            "UPDATE job_run_steps SET error_message='worktree setup refusing stale branch: retained candidate' WHERE run_id=?1",
            params![HELD],
        )
        .expect("seed retained branch");
    let readiness = fixture.json(&["run", "readiness", &task_id, "--json"]);
    assert!(
        readiness["tasks"][0]["latest_delivery_hold"]["next"]
            .as_str()
            .unwrap()
            .contains("retained branch")
    );
    fixture.set_run_state(HELD, "success");
    let readiness = fixture.json(&["run", "readiness", &task_id, "--json"]);
    assert!(readiness["tasks"][0]["latest_delivery_hold"].is_null());
    fixture.insert_run(
        "jrun-later-hold",
        LEAF_PR,
        "held",
        Some(&json!({"task_ids": [task_id]})),
        None,
    );
    fixture.db().execute(
        "INSERT INTO job_run_steps (workspace_id, run_id, step_index, target_type, target_id, state, error_code, error_message) VALUES (?1, 'jrun-later-hold', 0, 'job', ?2, 'held', 'delivery_origin_unavailable', 'origin unavailable')",
        params![fixture.workspace_id(), LEAF_PR],
    ).expect("seed later unrelated hold");
    let readiness = fixture.json(&["run", "readiness", &task_id, "--json"]);
    assert_eq!(
        readiness["tasks"][0]["latest_delivery_hold"]["code"],
        "delivery_origin_unavailable"
    );
}

fn readiness_isolates_unreadable_delivery_history() {
    let fixture = Fixture::terminal();
    let runtime = fixture.registered_runtime();
    let good = fixture.add_backlog(&runtime, "Readable hold");
    let bad = fixture.add_backlog(&runtime, "Unreadable hold");
    for (run, task_id) in [
        ("jrun-readable-hold", &good),
        ("jrun-unreadable-hold", &bad),
    ] {
        fixture.insert_run(
            run,
            LEAF_PR,
            "held",
            Some(&json!({"task_ids": [task_id]})),
            None,
        );
        fixture.db().execute(
            "INSERT INTO job_run_steps (workspace_id, run_id, step_index, target_type, target_id, state, error_code, error_message) VALUES (?1, ?2, 0, 'job', ?3, 'held', 'delivery_origin_unavailable', 'origin unavailable')",
            params![fixture.workspace_id(), run, LEAF_PR],
        ).unwrap();
    }
    let before = fixture.json(&["run", "readiness", "--json"]);
    fixture
        .db()
        .execute(
            "UPDATE job_run_steps SET agent_response_json='{' WHERE run_id='jrun-unreadable-hold'",
            [],
        )
        .unwrap();
    let after = fixture.json(&["run", "readiness", "--json"]);
    let find = |value: &Value, id: &str| {
        value["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["task_id"] == id)
            .unwrap()
            .clone()
    };
    let good_after = find(&after, &good);
    let bad_after = find(&after, &bad);
    assert_eq!(
        good_after["latest_delivery_hold"]["run_id"],
        "jrun-readable-hold"
    );
    assert_eq!(bad_after["latest_delivery_hold_error"]["task_id"], bad);
    assert!(
        !bad_after["latest_delivery_hold_error"]["error"]
            .as_str()
            .unwrap()
            .is_empty()
    );
    assert!(bad_after["latest_delivery_hold"].is_null());
    for id in [&good, &bad] {
        assert_eq!(find(&before, id)["eligible"], find(&after, id)["eligible"]);
        assert_eq!(find(&before, id)["reason"], find(&after, id)["reason"]);
    }
    let text = fixture.text(&["run", "readiness"]);
    assert!(text.contains("Latest delivery hold unavailable:"), "{text}");
    assert!(text.contains("jrun-readable-hold"), "{text}");
}

/// A run that excluded backlog tasks prints each entry's recorded detail on the
/// table and the piped form, so the remedy it was refused with survives a
/// workspace whose ship mode has changed since. An entry with no recorded
/// detail falls back to its current-state readiness pointer; a run without
/// exclusions prints neither.
fn run_show_prints_each_exclusions_recorded_detail() {
    let fixture = Fixture::terminal();
    let id = "jrun-excluded-backlog";
    seed_run_with_state(&fixture, id, "success");
    let rt = fixture.runtime();
    let mut state = fixture.write_state(&rt, id, "fixture_job", json!({}));
    state.pipeline["list_backlog"] = json!({
        "excluded": [
            {
                "id": "UXS-00000",
                "reason": "pr_forge_remote_missing",
                "detail": concat!(
                    "PR delivery needs a Git remote on a forge host.\n",
                    "Switch this workspace to local delivery ",
                    "with `orbit workspace ship-mode local`.",
                ),
            },
            {
                "id": "UXS-00001",
                "reason": "delivery_job_unavailable",
                "detail": "delivery job `fixture_job` is not installed",
            },
            {"id": "UXS-00002", "reason": "pr_forge_remote_missing"},
        ],
    });
    fixture.store(&rt, id, &state);
    for format in ["table", "auto"] {
        let output = fixture
            .orbit()
            .args(["run", "show", id, "--no-reconcile", "--format", format])
            .output()
            .expect("spawn orbit");
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8_lossy(&output.stdout);
        for expected in [
            "Excluded backlog tasks (3):",
            "Excluded task UXS-00000: pr_forge_remote_missing",
            "PR delivery needs a Git remote on a forge host.",
            "Switch this workspace to local delivery with `orbit workspace ship-mode local`.",
            "Excluded task UXS-00001: delivery_job_unavailable",
            "delivery job `fixture_job` is not installed",
            "Excluded task UXS-00002: pr_forge_remote_missing",
            "current state: orbit run readiness UXS-00002 --json",
        ] {
            assert!(
                text.contains(expected),
                "{format}: missing {expected}: {text}"
            );
        }
        assert!(
            !text.contains("orbit run readiness UXS-00000")
                && !text.contains("orbit run readiness UXS-00001"),
            "{format}: an entry with a recorded detail must not point at readiness: {text}"
        );
    }

    // The readiness command names only a well-formed task ID.
    state.pipeline["list_backlog"] = json!({
        "excluded": [
            {"id": "UXS-1 extra words", "reason": "pr_forge_remote_missing"},
            {"id": "UXS-00003", "reason": "pr_forge_remote_missing"},
            {
                "id": "UXS-00004",
                "reason": "pr\u{1b}[2Kforge",
                "detail": "first\u{1b}[31m line\nsecond\u{7} line",
            },
        ],
    });
    fixture.store(&rt, id, &state);
    let text = fixture.text(&["run", "show", id, "--no-reconcile"]);
    assert!(text.contains("Excluded backlog tasks (3):"), "{text}");
    assert_eq!(text.matches("orbit run readiness").count(), 1, "{text}");
    assert!(
        text.contains("orbit run readiness UXS-00003 --json"),
        "{text}"
    );
    // Stored text cannot drive the terminal, and its line breaks are kept.
    for expected in [
        "Excluded task UXS-00004: pr\\u{1b}[2Kforge",
        "detail: first\\u{1b}[31m line\n",
        "second\\u{7} line",
    ] {
        assert!(text.contains(expected), "missing {expected}: {text}");
    }
    assert!(
        !text.contains("\u{1b}[31m") && !text.contains('\u{7}'),
        "{text:?}"
    );

    seed_run_with_state(&fixture, "jrun-no-exclusions", "success");
    let plain = fixture.text(&["run", "show", "jrun-no-exclusions", "--no-reconcile"]);
    assert!(!plain.contains("Excluded backlog tasks"), "{plain}");
    assert!(!plain.contains("orbit run readiness"), "{plain}");
}

#[test]
fn run_show_contracts() {
    if !isolated_run_observation("run_observation::run_show_display::run_show_contracts") {
        return;
    }
    for (name, check) in [
        (
            "readiness_isolates_unreadable_delivery_history",
            readiness_isolates_unreadable_delivery_history as fn(),
        ),
        (
            "successful_wrapper_reports_held_delivery",
            successful_wrapper_reports_held_delivery as fn(),
        ),
        (
            "run_show_omits_empty_build_budget_waits_and_deduplicates_per_step",
            run_show_omits_empty_build_budget_waits_and_deduplicates_per_step as fn(),
        ),
        (
            "run_show_prints_human_durations_and_one_based_steps_in_every_human_mode",
            run_show_prints_human_durations_and_one_based_steps_in_every_human_mode as fn(),
        ),
        (
            "run_show_numeric_step_selectors_follow_displayed_audit_steps",
            run_show_numeric_step_selectors_follow_displayed_audit_steps as fn(),
        ),
        (
            "every_run_view_reads_the_step_an_interrupted_run_died_in_as_interrupted",
            every_run_view_reads_the_step_an_interrupted_run_died_in_as_interrupted as fn(),
        ),
        (
            "run_show_lists_a_final_recovery_resume_with_its_rationale",
            run_show_lists_a_final_recovery_resume_with_its_rationale as fn(),
        ),
        (
            "run_show_reads_a_malformed_recovery_decision_as_absent",
            run_show_reads_a_malformed_recovery_decision_as_absent as fn(),
        ),
        (
            "run_show_projects_no_edit_check_repair_decisions_accurately",
            run_show_projects_no_edit_check_repair_decisions_accurately as fn(),
        ),
        (
            "run_show_names_a_sigkilled_workers_rescue_candidate",
            run_show_names_a_sigkilled_workers_rescue_candidate as fn(),
        ),
        (
            "run_show_keeps_worker_identity_and_degrades_on_an_unreadable_checkpoint",
            run_show_keeps_worker_identity_and_degrades_on_an_unreadable_checkpoint as fn(),
        ),
        (
            "run_show_reports_the_failed_step_before_a_later_skip",
            run_show_reports_the_failed_step_before_a_later_skip as fn(),
        ),
        (
            "run_show_prints_each_exclusions_recorded_detail",
            run_show_prints_each_exclusions_recorded_detail as fn(),
        ),
        (
            "stale_workspace_auto_no_reconcile_preserves_state_and_default_reconciles",
            stale_workspace_auto_no_reconcile_preserves_state_and_default_reconciles as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
    }
}

#[test]
fn terminal_pipeline_compression_preserves_legacy_run_observation() {
    if !isolated_run_observation(
        "run_observation::run_show_display::terminal_pipeline_compression_preserves_legacy_run_observation",
    ) {
        return;
    }
    let fixture = Fixture::terminal();
    let id = "jrun-legacy-terminal";
    fixture.insert_run(id, LEAF_PR, "success", None, None);
    let raw = include_str!(
        "../../../../orbit-types/tests/contracts/workflow/fixtures/pipeline-sparse-before-grouping.json"
    );
    let mut legacy: Value = serde_json::from_str(raw).unwrap();
    legacy["run_id"] = json!(id);
    legacy["job_id"] = json!(LEAF_PR);
    legacy["pipeline"] = json!({
        "_orbit_zstd_pipeline_v1": "ordinary legacy step output",
        "commit": {"decision": "commit", "committed": true},
        "push": {"local_sha": "abc123"},
        "pr_open": {"pr_number": "42"},
        "pilots": {"output": "large batch ".repeat(10000)}
    });
    let old = legacy.to_string();
    fixture.db().execute(
        "INSERT INTO job_run_states (workspace_id, run_id, pipeline_state_json) VALUES (?1, ?2, ?3)",
        params![fixture.workspace_id(), id, old],
    ).unwrap();
    let before = fixture.show_json(id);
    let rt = fixture.runtime();
    let loaded = fixture.load_state(&rt, id);
    assert_eq!(loaded.pipeline, legacy["pipeline"]);
    fixture.store(&rt, id, &loaded);
    let stored: String = fixture.db().query_row(
        "SELECT pipeline_state_json FROM job_run_states WHERE workspace_id = ?1 AND run_id = ?2",
        params![fixture.workspace_id(), id], |row| row.get(0),
    ).unwrap();
    assert!(
        stored.len() * 4 < old.len(),
        "terminal batch should be compressed"
    );
    let reloaded = fixture.load_state(&rt, id);
    assert_eq!(reloaded.pipeline, loaded.pipeline);
    assert_eq!(fixture.show_json(id), before);
    assert!(reloaded.published_through_pipeline());
    let mut cancelled = loaded.clone();
    assert!(cancelled.compact_for_terminal(orbit_types::workflow::JobRunState::Cancelled));
    let encoded = serde_json::to_string(&cancelled).unwrap();
    let decoded: PipelineState = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded.pipeline, loaded.pipeline);
    let mut failed = loaded.clone();
    assert!(!failed.compact_for_terminal(orbit_types::workflow::JobRunState::Failed));
    assert!(!failed.terminal_pipeline_compressed);
    let retained_commit: (String, bool) = fixture.db().query_row(
        "SELECT commit_decision, commit_committed FROM job_runs WHERE workspace_id = ?1 AND run_id = ?2",
        params![fixture.workspace_id(), id], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!(retained_commit, ("commit".to_string(), true));
}
