//! Agent invocation observation through the built CLI and fake provider.

use super::*;
use crate::child_guard::ChildGuard;

const AGENT_COMMAND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

const AGENT_TEST_ANSWER: &str = concat!(
    r#"{"schemaVersion":1,"status":"success","result":{"summary":"fixture answer","#,
    r#""findings":["fixture evidence"],"next_steps":["fixture action"],"#,
    r#""details":{"ok":true}},"error":null}"#,
);

fn operator_json(fixture: &Fixture, args: &[&str]) -> Value {
    let output = fixture
        .orbit()
        .env("ORBIT_OPERATOR", "1")
        .env_remove("RUST_LOG")
        .args(args)
        .timeout(AGENT_COMMAND_TIMEOUT)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

fn plant_invoke_provider(fixture: &Fixture, body: &str) {
    let executor_path = fixture.home.join(".orbit/resources/executors/codex.yaml");
    let mut executor: serde_yaml::Value =
        serde_yaml::from_str(&fs::read_to_string(&executor_path).unwrap()).unwrap();
    executor["spec"]["sandbox"] = serde_yaml::Value::String("off".to_string());
    fs::write(executor_path, serde_yaml::to_string(&executor).unwrap()).unwrap();
    let activity = fixture
        .home
        .join(".orbit/resources/activities/observation_probe.yaml");
    fs::write(
        activity,
        r#"schemaVersion: 2
kind: Activity
metadata:
  name: observation_probe
spec:
  type: agent_loop
  description: Exercise ordinary invocation observation.
  instruction: Return the fixture response envelope.
  require_completion_envelope: true
  require_response_envelope: true
  wall_clock_timeout_seconds: 30
"#,
    )
    .unwrap();
    fixture.write_job(
        "observation_probe.yaml",
        r#"schemaVersion: 2
kind: Job
metadata:
  name: observation_probe
spec:
  state: enabled
  kind: workflow
  steps:
    - id: invoke
      target: activity:observation_probe
"#,
    );
    use std::os::unix::fs::PermissionsExt;
    let path = fixture.home.join("empty-bin/codex");
    fs::write(&path, format!("#!/bin/sh\n/bin/cat > /dev/null\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn deterministic_run_show_omits_provenance_lines_and_keeps_json_evidence() {
    if !isolated_run_observation(
        "run_observation::agent_invoke::deterministic_run_show_omits_provenance_lines_and_keeps_json_evidence",
    ) {
        return;
    }
    let fixture = Fixture::init();
    let result = operator_json(
        &fixture,
        &["run", "job", "task_auto_pipeline", "--wait", "--json"],
    );
    assert_eq!(result["state"], "success", "{result}");
    let run_id = result["run_id"].as_str().unwrap();
    let shown = fixture.show_json(run_id);
    let provenance = shown["run"]["activity_provenance"]
        .as_array()
        .expect("run JSON keeps the full activity provenance list");
    assert!(!provenance.is_empty(), "{shown}");
    assert!(
        provenance.iter().all(|activity| activity["invocations"]
            .as_array()
            .is_some_and(Vec::is_empty)),
        "the empty-backlog auto pipeline must not launch an agent: {shown}"
    );

    let text = fixture.show_text(run_id);
    assert!(
        !text.contains("Agent provider/model ("),
        "a deterministic-only run should not print activity provenance: {text}"
    );
    assert!(
        !text.contains(" actual="),
        "the human view should not expose the internal actual_status field: {text}"
    );
}

fn run_logs_follow_emits_live_output_once_and_stops_at_terminal() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    let fixture = Fixture::init();
    let release = fixture.work.join("release-provider");
    test_env::create_fixture_fifo(&release).unwrap();
    let live = serde_json::json!({"type":"item.completed","item":{"type":"agent_message","text":"live fixture line"}}).to_string();
    let final_frame = serde_json::json!({"type":"item.completed","item":{"type":"agent_message","text":AGENT_TEST_ANSWER}}).to_string();
    plant_invoke_provider(
        &fixture,
        &format!(
            "printf '%s\\n' '{live}'\nprintf '%s\\n' 'live diagnostic' >&2\nread -r _ < '{}'\nprintf '%s\\n' '{final_frame}'",
            release.display()
        ),
    );
    let submitted = operator_json(&fixture, &["run", "job", "observation_probe", "--json"]);
    let run_id = submitted["run_id"].as_str().unwrap();
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_orbit"));
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    // Own the child before any assertion so every panic path reaps it.
    let mut child = ChildGuard::new(
        command
            .current_dir(&fixture.work)
            .env("HOME", &fixture.home)
            .env("USERPROFILE", &fixture.home)
            .env_remove("RUST_LOG")
            .args(["run", "logs", run_id, "--follow", "--json"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let stdout = child.stdout.take().unwrap();
    let (send, receive) = std::sync::mpsc::sync_channel(16);
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if send.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let first = receive.recv_timeout(Duration::from_secs(15));
    // Release on assertion failures too: never leave a fixture provider alive.
    let state_before_release = fixture.run_state(run_id);
    test_env::release_fixture_fifo(&release, Instant::now() + Duration::from_secs(15)).unwrap();
    let first = first.expect("--follow must emit before the provider finishes");
    let first: Value = serde_json::from_str(&first).unwrap();
    assert_eq!(first["run_id"], run_id);
    assert_eq!(
        state_before_release, "running",
        "output must stream while the provider is still running"
    );
    let mut records = vec![first];
    while let Ok(line) = receive.recv_timeout(Duration::from_secs(15)) {
        records.push(serde_json::from_str(&line).unwrap());
    }
    // Bound the exit wait and kill before joining: the reader only ends at EOF,
    // so joining first would hang on a follow that never stops.
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            reader.join().unwrap();
            panic!("--follow did not stop at terminal");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    reader.join().unwrap();
    assert!(status.success());
    assert_eq!(
        fixture.run_state(run_id),
        "success",
        "{}",
        operator_json(&fixture, &["run", "show", run_id, "--json"])
    );
    for expected in [
        &format!("{live}\n"),
        "live diagnostic\n",
        &format!("{final_frame}\n"),
    ] {
        assert_eq!(
            records
                .iter()
                .filter(|record| record["text"] == expected)
                .count(),
            1,
            "follow must emit each line once: {records:?}"
        );
    }
    // A terminal invocation is still readable with a step filter in follow mode.
    let logs = fixture
        .orbit()
        .env("ORBIT_OPERATOR", "1")
        .env_remove("RUST_LOG")
        .args([
            "run", "logs", run_id, "--follow", "--step", "invoke", "--format", "ndjson",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert!(!logs.is_empty());
    for line in String::from_utf8(logs).unwrap().lines() {
        assert_eq!(
            serde_json::from_str::<Value>(line).unwrap()["run_id"],
            run_id
        );
    }
    // A rotated or disabled live feed must not hide the retained capture.
    let feed = fixture.home.join(".orbit/state/logs/orbit-agent.jsonl");
    fs::rename(&feed, feed.with_file_name("rotated.jsonl")).unwrap();
    let fallback = fixture
        .orbit()
        .env("RUST_LOG", "warn")
        .args(["run", "logs", run_id, "--follow", "--json"])
        .timeout(AGENT_COMMAND_TIMEOUT)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let stdout = String::from_utf8(fallback)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|record| record["stream"] == "stdout")
        .map(|record| record["text"].as_str().unwrap().to_string())
        .collect::<String>();
    assert_eq!(
        stdout,
        format!("{live}\n{final_frame}\n"),
        "follow must recover the complete retained stdout when tracing is unavailable"
    );
}

#[cfg(unix)]
fn run_logs_follow_exits_cleanly_when_merged_output_reader_closes_early() {
    let fixture = Fixture::init();
    // Keep the captured stderr larger than a pipe buffer so `head` closes its
    // read end while `--follow` is still writing the retained capture.
    plant_invoke_provider(
        &fixture,
        &format!("printf '%2097152s\\n' x >&2\nprintf '%s\\n' '{AGENT_TEST_ANSWER}'"),
    );
    let submitted = fixture
        .orbit()
        .env("ORBIT_OPERATOR", "1")
        .env_remove("RUST_LOG")
        .env("ORBIT_CLI_RUNNER_OUTPUT_CAPTURE_LIMIT_BYTES", "4194304")
        .args(["run", "job", "observation_probe", "--wait", "--json"])
        .timeout(AGENT_COMMAND_TIMEOUT)
        .output()
        .unwrap();
    assert!(submitted.status.success(), "{submitted:?}");
    let submission: Value = serde_json::from_slice(&submitted.stdout).unwrap();
    let run_id = submission["run_id"].as_str().unwrap();
    assert_eq!(fixture.run_state(run_id), "success", "{submission}");

    let mut shell = Command::new("/bin/bash");
    test_env::clear_inherited_authority(|name| {
        shell.env_remove(name);
    });
    let output = shell
        .current_dir(&fixture.work)
        .env("HOME", &fixture.home)
        .env("USERPROFILE", &fixture.home)
        .env("ORBIT_CLI_RUNNER_OUTPUT_CAPTURE_LIMIT_BYTES", "4194304")
        .env("ORBIT_BINARY", env!("CARGO_BIN_EXE_orbit"))
        .env("ORBIT_RUN_ID", run_id)
        .args([
            "-o",
            "pipefail",
            "-c",
            "\"$ORBIT_BINARY\" run logs \"$ORBIT_RUN_ID\" --follow 2>&1 | head -c 1",
        ])
        .timeout(AGENT_COMMAND_TIMEOUT)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "a closed merged output pipe must end follow successfully, without a panic: {output:?}"
    );
    assert_eq!(
        output.stdout.len(),
        1,
        "the reader must receive one byte before closing: {output:?}"
    );
}

#[test]
fn agent_invocation_contracts_1() {
    if !isolated_run_observation("run_observation::agent_invoke::agent_invocation_contracts_1") {
        return;
    }
    for (name, check) in [
        (
            "run_logs_follow_emits_live_output_once_and_stops_at_terminal",
            run_logs_follow_emits_live_output_once_and_stops_at_terminal as fn(),
        ),
        #[cfg(unix)]
        (
            "run_logs_follow_exits_cleanly_when_merged_output_reader_closes_early",
            run_logs_follow_exits_cleanly_when_merged_output_reader_closes_early as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
    }
}

/// The observed missing dispatch field made effort tuning blend history.
/// Exercise the real provider argv and both public run-show boundaries.
#[test]
fn agent_effort_is_recorded_after_resolution_and_survives_configuration_changes() {
    if !isolated_run_observation(
        "run_observation::agent_invoke::agent_effort_is_recorded_after_resolution_and_survives_configuration_changes",
    ) {
        return;
    }
    let fixture = Fixture::init();
    let args_path = fixture.home.join("provider-argv");
    let frame = serde_json::json!({"type":"item.completed", "item":{"type":"agent_message", "text":AGENT_TEST_ANSWER}});
    plant_invoke_provider(
        &fixture,
        &format!(
            "printf '%s\\n' \"$@\" > '{}'\nprintf '%s\\n' '{}'\nprintf '%s\\n' '{{\"type\":\"turn.completed\",\"usage\":{{\"input_tokens\":100,\"output_tokens\":20}}}}'",
            args_path.display(),
            frame
        ),
    );
    let config_path = fixture.home.join(".orbit/config.toml");
    let original = fs::read_to_string(&config_path).unwrap();
    let mut runs = Vec::new();
    for effort in [Some("high"), Some("xhigh"), None, Some("unsupported-value")] {
        let mut config: toml_edit::DocumentMut = original.parse().unwrap();
        config["crews"]["sol"]
            .as_table_mut()
            .unwrap()
            .remove("effort");
        if let Some(effort) = effort {
            config["crews"]["sol"]["effort"] = toml_edit::value(effort);
        }
        fs::write(&config_path, config.to_string()).unwrap();
        let result = operator_json(
            &fixture,
            &[
                "run",
                "job",
                "observation_probe",
                "--input",
                "crew=sol",
                "--wait",
                "--json",
            ],
        );
        let run_id = result["run_id"].as_str().unwrap().to_string();
        let argv = fs::read_to_string(&args_path).unwrap();
        let expected = effort.filter(|effort| *effort != "unsupported-value");
        assert_eq!(
            argv.contains("model_reasoning_effort="),
            expected.is_some(),
            "record the rendered option, including omission: {argv}"
        );
        if let Some(expected) = expected {
            assert!(
                argv.contains(&format!("model_reasoning_effort=\"{expected}\"")),
                "{argv}"
            );
        }
        runs.push((run_id, expected));
    }
    // Read after the crew was changed again: historical provenance is immutable.
    for (id, effort) in &runs {
        let shown = fixture.show_json(id);
        let launches = shown["run"]["agent_executions"].as_array().unwrap();
        assert_eq!(launches.len(), 1, "{shown}");
        assert_eq!(launches[0]["usage"]["input"], 100, "{shown}");
        assert_eq!(launches[0]["usage"]["output"], 20, "{shown}");
        assert_eq!(launches[0]["usage"]["cache_read"], 0, "{shown}");
        assert_eq!(launches[0]["crew"], "sol");
        assert_eq!(launches[0]["reasoning_effort"], serde_json::json!(effort));
        let step_launches: Vec<_> = shown["steps"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|step| step["agent_executions"].as_array().unwrap())
            .collect();
        assert_eq!(step_launches.len(), 1, "{shown}");
        assert_eq!(
            step_launches[0]["reasoning_effort"],
            serde_json::json!(effort)
        );
        let mcp = operator_json(
            &fixture,
            &[
                "tool",
                "run",
                "orbit.run",
                "--input",
                &serde_json::json!({"action": "show", "id":id}).to_string(),
            ],
        );
        assert_eq!(
            mcp["agent_executions"][0]["reasoning_effort"],
            serde_json::json!(effort),
            "{mcp}"
        );
    }
    let runtime = fixture.registered_runtime();
    runtime
        .stored()
        .insert_invocation_trace_record(
            &orbit_core::test_support::fixture_store::InvocationInsertParams {
                agent_execution_id: None,
                job_run_id: "historical-effort".into(),
                activity_id: "implement_one".into(),
                agent: "codex".into(),
                provider: Some("codex".into()),
                account: None,
                model: Some("gpt-6-sol".into()),
                task_ids: vec![],
                trace: Default::default(),
            },
        )
        .unwrap();
    for (tool, input) in [(
        "orbit.agents.scorecard",
        r#"{"role":"implementers","window":"30d"}"#,
    )] {
        let card = operator_json(&fixture, &["tool", "run", tool, "--input", input]);
        let efforts: std::collections::BTreeSet<_> = card["effort_breakdown"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["reasoning_effort"].to_string())
            .collect();
        for expected in ["\"high\"", "\"xhigh\"", "null", "\"unknown\""] {
            assert!(efforts.contains(expected), "{tool}: {card}");
        }
    }
    let usage = serde_json::to_value(
        runtime
            .stored()
            .managed_execution_cost(orbit_core::runtime::run::cost::MetricsWindow::Month)
            .unwrap(),
    )
    .unwrap();
    let efforts: std::collections::BTreeSet<_> = usage["orchestration"]["buckets"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|row| row["effort_breakdown"].as_array().unwrap())
        .map(|row| row["reasoning_effort"].to_string())
        .collect();
    for expected in ["\"high\"", "\"xhigh\"", "null", "\"unknown\""] {
        assert!(efforts.contains(expected), "{usage}");
    }
}

/// A `<crew>@<effort>` reference runs its crew at that effort and is recorded
/// under its own name, so effort tuning never blends it with the crew's own
/// effort; an effort the provider cannot take is refused before dispatch.
#[test]
fn crew_effort_reference_dispatches_and_records_the_overridden_effort() {
    if !isolated_run_observation(
        "run_observation::agent_invoke::crew_effort_reference_dispatches_and_records_the_overridden_effort",
    ) {
        return;
    }
    let fixture = Fixture::init();
    let args_path = fixture.home.join("provider-argv");
    let frame = serde_json::json!({"type":"item.completed", "item":{"type":"agent_message", "text":AGENT_TEST_ANSWER}});
    plant_invoke_provider(
        &fixture,
        &format!(
            "printf '%s\\n' \"$@\" > '{}'\nprintf '%s\\n' '{}'\nprintf '%s\\n' '{{\"type\":\"turn.completed\",\"usage\":{{\"input_tokens\":100,\"output_tokens\":20}}}}'",
            args_path.display(),
            frame
        ),
    );
    let config_path = fixture.home.join(".orbit/config.toml");
    let mut config: toml_edit::DocumentMut =
        fs::read_to_string(&config_path).unwrap().parse().unwrap();
    config["crews"]["sol"]["effort"] = toml_edit::value("high");
    fs::write(&config_path, config.to_string()).unwrap();
    let dispatch = |crew: &str| {
        fixture
            .orbit()
            .env("ORBIT_OPERATOR", "1")
            .env_remove("RUST_LOG")
            .timeout(AGENT_COMMAND_TIMEOUT)
            .args([
                "run",
                "job",
                "observation_probe",
                "--input",
                &format!("crew={crew}"),
                "--wait",
                "--json",
            ])
            .output()
            .unwrap()
    };

    let output = dispatch("sol@low");
    assert!(output.status.success(), "{output:?}");
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let argv = fs::read_to_string(&args_path).unwrap();
    assert!(
        argv.contains("model_reasoning_effort=\"low\"") && !argv.contains("\"high\""),
        "the reference effort must replace the crew's own: {argv}"
    );
    let shown = fixture.show_json(result["run_id"].as_str().unwrap());
    let launch = &shown["run"]["agent_executions"][0];
    assert_eq!(launch["crew"], "sol@low", "{shown}");
    assert_eq!(launch["reasoning_effort"], "low", "{shown}");

    let refused = dispatch("sol@ultra");
    assert!(!refused.status.success());
    let refusal: Value = serde_json::from_slice(&refused.stdout).unwrap();
    let error = refusal["error"].as_str().unwrap();
    assert!(
        error.contains("sol@ultra") && error.contains("low, medium, high, xhigh, max"),
        "{refusal}"
    );
}

/// Provenance is completed-invocation evidence: when the provider reports a
/// different model than the crew requested, `run show` names the
/// provider-reported model while keeping the recorded crew and effort, and a
/// launch with no completed invocation stays `unavailable`, never `recorded`.
#[test]
fn agent_provenance_reports_provider_model_and_leaves_interrupted_launches_unavailable() {
    if !isolated_run_observation(
        "run_observation::agent_invoke::agent_provenance_reports_provider_model_and_leaves_interrupted_launches_unavailable",
    ) {
        return;
    }
    let fixture = Fixture::init();
    let reported = "gpt-6-reported";
    let frame = serde_json::json!({"type":"item.completed", "item":{"type":"agent_message", "text":AGENT_TEST_ANSWER}});
    plant_invoke_provider(
        &fixture,
        &format!(
            "printf '%s\\n' '{}'\nprintf '%s\\n' '{{\"type\":\"turn.completed\",\"usage\":{{\"input_tokens\":100,\"output_tokens\":20}}}}'\nprintf '%s\\n' '{{\"stats\":{{\"models\":{{\"{reported}\":{{}}}}}}}}'",
            frame
        ),
    );
    let config_path = fixture.home.join(".orbit/config.toml");
    let original = fs::read_to_string(&config_path).unwrap();
    let mut config: toml_edit::DocumentMut = original.parse().unwrap();
    config["crews"]["sol"]["effort"] = toml_edit::value("high");
    fs::write(&config_path, config.to_string()).unwrap();
    let result = operator_json(
        &fixture,
        &[
            "run",
            "job",
            "observation_probe",
            "--input",
            "crew=sol",
            "--wait",
            "--json",
        ],
    );
    let run_id = result["run_id"].as_str().unwrap();
    assert_eq!(result["state"], "success", "{result}");
    let shown = fixture.show_json(run_id);
    let provenance = shown["run"]["activity_provenance"].as_array().unwrap();
    let completed: Vec<_> = provenance
        .iter()
        .filter(|activity| !activity["invocations"].as_array().unwrap().is_empty())
        .collect();
    assert_eq!(completed.len(), 1, "{shown}");
    let invocation = &completed[0]["invocations"][0];
    assert_eq!(completed[0]["actual_status"], "recorded", "{shown}");
    assert_eq!(
        invocation["model"], reported,
        "provenance carries the provider-reported model, not the requested gpt-6-sol: {shown}"
    );
    assert_eq!(invocation["provider"], "codex", "{shown}");
    assert_eq!(invocation["crew"], "sol", "{shown}");
    assert_eq!(invocation["reasoning_effort"], "high", "{shown}");
    let activity_id = completed[0]["activity_id"].as_str().unwrap();
    let text = fixture.show_text(run_id);
    assert!(
        text.contains(&format!(
            "Agent provider/model ({activity_id}): codex/{reported}"
        )),
        "the human view should name the recorded provider and model: {text}"
    );
    assert!(!text.contains(" actual="), "{text}");
    let mcp = operator_json(
        &fixture,
        &[
            "tool",
            "run",
            "orbit.run",
            "--input",
            &serde_json::json!({"action": "show", "id": run_id}).to_string(),
        ],
    );
    let mcp_completed: Vec<_> = mcp["activity_provenance"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|activity| !activity["invocations"].as_array().unwrap().is_empty())
        .collect();
    assert_eq!(mcp_completed.len(), 1, "{mcp}");
    assert_eq!(mcp_completed[0]["invocations"][0], *invocation, "{mcp}");

    // Recreate a completed Antigravity lane: its model family is Gemini,
    // while both the invocation and dispatch record name Antigravity.
    let db = fixture.db();
    db.execute(
        "UPDATE invocations SET agent = 'gemini', provider = 'antigravity', model = 'gemini-reported' WHERE job_run_id = ?1",
        params![run_id],
    ).unwrap();
    db.execute(
        "UPDATE agent_executions SET provider = 'antigravity' WHERE run_id = ?1",
        params![run_id],
    )
    .unwrap();
    let shown = fixture.show_json(run_id);
    let invocation = &shown["run"]["activity_provenance"]
        .as_array()
        .unwrap()
        .iter()
        .find(|activity| !activity["invocations"].as_array().unwrap().is_empty())
        .unwrap()["invocations"][0];
    assert_eq!(invocation["provider"], "antigravity", "{shown}");
    assert_eq!(invocation["model"], "gemini-reported", "{shown}");
    assert_eq!(
        shown["run"]["agent_executions"][0]["provider"], "antigravity",
        "{shown}"
    );
    assert_eq!(
        shown["run"]["agent_executions"][0]["model"], "gemini-reported",
        "{shown}"
    );
    let mcp = operator_json(
        &fixture,
        &[
            "tool",
            "run",
            "orbit.run",
            "--input",
            &serde_json::json!({"action": "show", "id": run_id}).to_string(),
        ],
    );
    assert_eq!(
        mcp["agent_executions"][0]["provider"], "antigravity",
        "{mcp}"
    );
    assert_eq!(
        mcp["agent_executions"][0]["model"], "gemini-reported",
        "{mcp}"
    );
    assert_eq!(
        mcp["activity_provenance"]
            .as_array()
            .unwrap()
            .iter()
            .find(|activity| !activity["invocations"].as_array().unwrap().is_empty())
            .unwrap()["invocations"][0],
        *invocation,
        "{mcp}"
    );

    // A dispatch record also preserves the provider for older completion rows.
    db.execute(
        "UPDATE invocations SET provider = NULL WHERE job_run_id = ?1",
        params![run_id],
    )
    .unwrap();
    let shown = fixture.show_json(run_id);
    assert_eq!(
        shown["run"]["agent_executions"][0]["provider"], "antigravity",
        "{shown}"
    );

    // Legacy rows with neither provider nor dispatch fall back to their agent.
    db.execute(
        "UPDATE invocations SET provider = NULL, agent_execution_id = NULL WHERE job_run_id = ?1",
        params![run_id],
    )
    .unwrap();
    let shown = fixture.show_json(run_id);
    let legacy = &shown["run"]["agent_executions"][0];
    assert_eq!(legacy["provider"], "gemini", "{shown}");
    assert_eq!(legacy["reasoning_effort"], "unknown", "{shown}");

    // An interrupted launch records dispatch but no completed invocation, so
    // the activity is `unavailable`, never `recorded`.
    let interrupted = Fixture::terminal();
    let interrupted_id = "jrun-20261031-0901";
    let workspace_id = interrupted.workspace_id();
    interrupted
        .db()
        .execute(
            "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state,
                 scheduled_at, started_at, created_at)
             VALUES (?1, ?2, 'task_pr_pipeline', 1, 'running',
                 '2026-10-31T09:00:00+00:00', '2026-10-31T09:00:00+00:00',
                 '2026-10-31T09:00:00+00:00')",
            params![interrupted_id, workspace_id],
        )
        .expect("seed interrupted-launch run");
    interrupted
        .db()
        .execute(
            "INSERT INTO job_run_steps (workspace_id, run_id, step_index, target_type,
                 target_id, state, started_at)
             VALUES (?1, ?2, 0, 'activity', 'implement_one', 'running',
                 '2026-10-31T09:00:01+00:00')",
            params![workspace_id, interrupted_id],
        )
        .expect("seed started activity step");
    interrupted
        .db()
        .execute(
            "INSERT INTO agent_executions (workspace_id, run_id, activity_id, provider,
                 model, identity_json, started_at)
             VALUES (?1, ?2, 'implement_one', 'codex', 'gpt-6-sol', ?3,
                 '2026-10-31T09:00:01+00:00')",
            params![
                workspace_id,
                interrupted_id,
                serde_json::json!({"crew": "sol", "reasoning_effort": "high"}).to_string(),
            ],
        )
        .expect("seed interrupted launch");
    let shown = interrupted.show_json(interrupted_id);
    assert_eq!(
        shown["run"]["activity_provenance"],
        serde_json::json!([{
            "activity_id": "implement_one",
            "actual_status": "unavailable",
            "invocations": [],
        }]),
        "{shown}"
    );
    let text = interrupted.show_text(interrupted_id);
    assert!(
        text.contains("Agent provider/model (implement_one): evidence unavailable"),
        "an agent activity with missing invocation evidence remains visible: {text}"
    );
    assert!(!text.contains(" actual="), "{text}");

    // A direct-path run whose pinned definition shares a shipped job's name
    // keeps its own added agent step visible in plain `orbit run show`, while
    // a catalog-backed run of the same shipped job ignores the workspace copy.
    let pinned_job = r#"schemaVersion: 2
kind: Job
metadata:
  name: task_pr_pipeline
spec:
  state: enabled
  kind: workflow
  steps:
    - id: pinned_only_agent
      target: activity:agent_implement
"#;
    let workspace_jobs = interrupted.work.join(".orbit/resources/jobs");
    fs::create_dir_all(&workspace_jobs).expect("create workspace jobs dir");
    fs::write(workspace_jobs.join("task_pr_pipeline.yaml"), pinned_job)
        .expect("write workspace copy of shipped job");
    let job_runs_dir = interrupted
        .registered_runtime()
        .base()
        .paths()
        .job_runs_dir
        .clone();
    fs::create_dir_all(&job_runs_dir).expect("create job-runs dir");
    let pinned_id = "jrun-20261031-0902";
    let catalog_only_id = "jrun-20261031-0903";
    fs::write(
        job_runs_dir.join(format!("{pinned_id}.job.yaml")),
        pinned_job,
    )
    .expect("write pinned run definition snapshot");
    for run_id in [pinned_id, catalog_only_id] {
        interrupted
            .db()
            .execute(
                "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state,
                     scheduled_at, started_at, created_at)
                 VALUES (?1, ?2, 'task_pr_pipeline', 1, 'running',
                     '2026-10-31T09:00:00+00:00', '2026-10-31T09:00:00+00:00',
                     '2026-10-31T09:00:00+00:00')",
                params![run_id, workspace_id],
            )
            .expect("seed shipped-name run");
        interrupted
            .db()
            .execute(
                "INSERT INTO job_run_steps (workspace_id, run_id, step_index, target_type,
                     target_id, state, started_at)
                 VALUES (?1, ?2, 0, 'activity', 'pinned_only_agent', 'running',
                     '2026-10-31T09:00:01+00:00')",
                params![workspace_id, run_id],
            )
            .expect("seed started pinned-only activity step");
        interrupted
            .db()
            .execute(
                "INSERT INTO agent_executions (workspace_id, run_id, activity_id, provider,
                     model, identity_json, started_at)
                 VALUES (?1, ?2, 'pinned_only_agent', 'codex', 'gpt-6-sol', ?3,
                     '2026-10-31T09:00:01+00:00')",
                params![
                    workspace_id,
                    run_id,
                    serde_json::json!({"crew": "sol", "reasoning_effort": "high"}).to_string(),
                ],
            )
            .expect("seed pinned-only interrupted launch");
    }

    let pinned_json = interrupted.show_json(pinned_id);
    assert_eq!(
        pinned_json["run"]["activity_provenance"],
        serde_json::json!([{
            "activity_id": "pinned_only_agent",
            "actual_status": "unavailable",
            "invocations": [],
        }]),
        "{pinned_json}"
    );
    let pinned_text = interrupted.show_text(pinned_id);
    assert!(
        pinned_text.contains("Agent provider/model (pinned_only_agent): evidence unavailable"),
        "a started agent step from a direct-path pinned definition must remain visible: {pinned_text}"
    );
    assert!(!pinned_text.contains(" actual="), "{pinned_text}");

    let catalog_json = interrupted.show_json(catalog_only_id);
    assert_eq!(
        catalog_json["run"]["activity_provenance"],
        serde_json::json!([{
            "activity_id": "pinned_only_agent",
            "actual_status": "unavailable",
            "invocations": [],
        }]),
        "{catalog_json}"
    );
    let catalog_text = interrupted.show_text(catalog_only_id);
    assert!(
        !catalog_text.contains("Agent provider/model (pinned_only_agent):"),
        "catalog-backed lookup ignores the workspace copy of a shipped job: {catalog_text}"
    );
    let interrupted_text = interrupted.show_text(interrupted_id);
    assert!(
        interrupted_text.contains("Agent provider/model (implement_one): evidence unavailable"),
        "catalog-backed run keeps its shipped agent step visible: {interrupted_text}"
    );
}
