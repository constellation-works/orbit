#![allow(missing_docs)]
// Tests use unwrap/expect to keep fixture setup readable.
#![allow(clippy::expect_used, clippy::unwrap_used)]

//! Isolated-HOME coverage for invalid optional crew `effort` [ORB-12720].
//!
//! A mistyped `effort = "hard"` (task complexity vocabulary) must not fail
//! `orbit task list`. The warning goes to stderr through tracing so `--json`
//! stdout stays a parseable payload.

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Output;
use tempfile::tempdir;

use crate::git_repo;

fn orbit_at_home(work: &Path, home: &Path) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(work)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("RUST_LOG");
    command
}

fn run_orbit(work: &Path, home: &Path, args: &[&str], label: &str) -> Output {
    let output = orbit_at_home(work, home)
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("run {label}: {error}"));
    assert!(
        output.status.success(),
        "{label} failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn inject_invalid_astra_effort(config_path: &Path) {
    let body = fs::read_to_string(config_path).unwrap_or_default();
    let updated = if body.contains("[crews.astra]") {
        body.replacen("[crews.astra]", "[crews.astra]\neffort = \"hard\"", 1)
    } else {
        let mut body = body;
        // A host with no agent CLI on `PATH` seeds `[workflow]` without a
        // `default_crew`, which `[crews.*]` requires.
        let has_default_crew = body
            .lines()
            .any(|line| line.trim_start().starts_with("default_crew"));
        if !has_default_crew {
            if body.contains("[workflow]") {
                body = body.replacen("[workflow]", "[workflow]\ndefault_crew = \"astra\"", 1);
            } else {
                body.push_str("\n[workflow]\ndefault_crew = \"astra\"\n");
            }
        }
        body.push_str(
            "\n[crews.astra]\nmodel = \"gpt-6-astra\"\nprovider = \"codex\"\neffort = \"hard\"\n",
        );
        body
    };
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent).expect("create config dir");
    }
    fs::write(config_path, updated).expect("write invalid optional effort");
}

#[test]
fn task_list_succeeds_when_astra_effort_is_hard() {
    let temp = tempdir().expect("fixture tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);

    run_orbit(
        &work,
        &home,
        &["workspace", "init", "--name", "effort-admission"],
        "initialize workspace",
    );

    let workspace_config = work.join(".orbit").join("config.toml");
    let global_config = home.join(".orbit").join("config.toml");
    let config_path = if workspace_config.exists() {
        workspace_config
    } else {
        global_config
    };
    inject_invalid_astra_effort(&config_path);

    let output = run_orbit(
        &work,
        &home,
        &["task", "list", "--json"],
        "task list with invalid optional effort",
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    let parsed: Value = serde_json::from_str(&stdout).unwrap_or_else(|error| {
        panic!("--json stdout must stay parseable JSON ({error}): {stdout}")
    });
    assert!(
        parsed.is_array() || parsed.get("tasks").is_some(),
        "task list JSON payload: {parsed}"
    );
    assert!(
        !stdout.contains("ignoring"),
        "--json stdout must not carry the warning: {stdout}"
    );
    assert!(
        stderr.contains("ignoring [crews.astra].effort"),
        "warning must name the ignored property on stderr: {stderr}"
    );
    assert!(
        stderr.contains("hard"),
        "warning must name the offending value: {stderr}"
    );
    assert!(
        stderr.contains("low, medium, high, xhigh, max"),
        "warning must name accepted values: {stderr}"
    );
}

fn upsert_global_crew_config(home: &Path, body: &str) {
    let config_path = home.join(".orbit").join("config.toml");
    let existing = fs::read_to_string(&config_path).unwrap_or_default();
    let mut doc: toml_edit::DocumentMut = existing.parse().expect("parse existing global config");
    let overlay: toml_edit::DocumentMut = body.parse().expect("parse overlay config");
    for (key, value) in overlay.iter() {
        if key == "crews"
            && let Some(target_crews) = doc
                .entry("crews")
                .or_insert(toml_edit::Item::Table(toml_edit::Table::new()))
                .as_table_mut()
            && let Some(overlay_crews) = value.as_table()
        {
            for (crew, entry) in overlay_crews.iter() {
                target_crews.insert(crew, entry.clone());
            }
            continue;
        }
        if key == "workflow"
            && let Some(target_wf) = doc
                .entry("workflow")
                .or_insert(toml_edit::Item::Table(toml_edit::Table::new()))
                .as_table_mut()
            && let Some(overlay_wf) = value.as_table()
        {
            for (wf_key, wf_val) in overlay_wf.iter() {
                target_wf.insert(wf_key, wf_val.clone());
            }
            continue;
        }
        doc.insert(key, value.clone());
    }
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent).expect("create global config dir");
    }
    fs::write(config_path, doc.to_string()).expect("write global config");
}

fn init_workspace_and_add_task(work: &Path, home: &Path, name: &str) -> String {
    run_orbit(
        work,
        home,
        &["workspace", "init", "--name", name],
        "initialize workspace",
    );
    orbit_core::composition::seed_identity(&home.join(".orbit")).expect("machine identity");
    let added = run_orbit(
        work,
        home,
        &[
            "tool",
            "run",
            "orbit.task.add",
            "--input",
            r#"{"title":"Crew admission check","description":"Task write must survive unrelated bad crew","complexity":"low","model":"codex"}"#,
        ],
        "add fixture task",
    );
    let task: Value = serde_json::from_slice(&added.stdout).expect("task add JSON");
    task["id"].as_str().expect("task id").to_string()
}

#[test]
fn task_update_succeeds_when_unused_antigravity_crew_has_invalid_model() {
    let temp = tempdir().expect("fixture tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);

    let task_id = init_workspace_and_add_task(&work, &home, "invalid-unused-crew-model");

    upsert_global_crew_config(
        &home,
        r#"
[workflow]
default_crew = "sol"

[crews.sol]
provider = "codex"
model = "gpt-6.2-sol"
effort = "high"

[crews.helium]
provider = "antigravity"
model = "gemini-helium-xhigh"
"#,
    );

    let input = serde_json::json!({
        "id": task_id,
        "execution_summary":
            "Outcome: success\nChanges:\n- none\nAssessment: valid sol crew write\n"
    })
    .to_string();
    let output = orbit_at_home(&work, &home)
        .env("ORBIT_RUN_ID", "jrun-fixture-sol")
        .env("ORBIT_AGENT_MODEL", "gpt-6.2-sol")
        .args(["tool", "run", "orbit.task.update", "--input", &input])
        .output()
        .expect("run task update with unrelated invalid antigravity model");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "task update on valid sol crew must not be refused for unused helium crew\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let parsed: Value = serde_json::from_str(&stdout).unwrap_or_else(|error| {
        panic!("task update stdout must stay parseable JSON ({error}): {stdout}")
    });
    assert_eq!(parsed["id"], task_id);
    assert!(
        !stdout.contains("gemini-helium-xhigh"),
        "warning must not pollute stdout JSON: {stdout}"
    );
    assert!(
        stderr.contains("[crews.helium].model") && stderr.contains("gemini-helium-xhigh"),
        "warning on stderr must name the offending crew model: {stderr}"
    );

    // Deliberate config write of the invalid Antigravity model still fails closed.
    let set_output = orbit_at_home(&work, &home)
        .args([
            "config",
            "set",
            "--global",
            "crews.helium.model",
            "gemini-helium-xhigh",
        ])
        .output()
        .expect("run config set with invalid antigravity model");
    let set_stderr = String::from_utf8_lossy(&set_output.stderr);
    assert!(
        !set_output.status.success(),
        "config set must still refuse gemini-helium-xhigh\nstdout:\n{}\nstderr:\n{set_stderr}",
        String::from_utf8_lossy(&set_output.stdout)
    );
    assert!(
        set_stderr.contains("gemini-helium-xhigh") && set_stderr.contains("Antigravity"),
        "config set refusal must name the rejected Antigravity model: {set_stderr}"
    );

    // Doctor reports the invalid crew model as a warning instead of failing admission.
    let doctor_output = orbit_at_home(&work, &home)
        .args(["doctor", "--json"])
        .output()
        .expect("run doctor with invalid antigravity model");
    let doctor_stdout = String::from_utf8_lossy(&doctor_output.stdout);
    let doctor_stderr = String::from_utf8_lossy(&doctor_output.stderr);
    assert!(
        doctor_stdout.contains("[crews.helium].model")
            && doctor_stdout.contains("gemini-helium-xhigh"),
        "doctor output must warn about invalid helium model\nstdout:\n{doctor_stdout}\nstderr:\n{doctor_stderr}"
    );

    // The CLI `orbit task update` path also succeeds on the valid crew.
    let cli_update = run_orbit(
        &work,
        &home,
        &[
            "task",
            "update",
            &task_id,
            "--execution-summary",
            "Outcome: success\nChanges:\n- none\nAssessment: cli update on valid sol crew\n",
        ],
        "cli task update with invalid unused helium crew",
    );
    let cli_stderr = String::from_utf8_lossy(&cli_update.stderr);
    assert!(
        cli_stderr.contains("[crews.helium].model"),
        "cli task update stderr must warn about invalid helium model: {cli_stderr}"
    );
}

#[test]
fn config_refusal_on_task_update_records_refusal_text_in_audit() {
    let temp = tempdir().expect("fixture tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);

    let task_id = init_workspace_and_add_task(&work, &home, "config-refusal-audit");

    let workspace_config = work.join(".orbit").join("config.toml");
    let config_path = if workspace_config.exists() {
        workspace_config
    } else {
        home.join(".orbit").join("config.toml")
    };
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent).expect("create config dir");
    }
    fs::write(
        &config_path,
        r#"
[workflow]
default_crew = "missing_crew"

[crews.sol]
provider = "codex"
model = "gpt-6.2-sol"
"#,
    )
    .expect("write invalid default_crew config");

    let run_id = "jrun-config-refusal-audit";
    let input = serde_json::json!({
        "id": task_id,
        "execution_summary": "Outcome: success\n"
    })
    .to_string();
    let output = orbit_at_home(&work, &home)
        .env("ORBIT_RUN_ID", run_id)
        .env("ORBIT_TASK_ID", &task_id)
        .args(["tool", "run", "orbit.task.update", "--input", &input])
        .output()
        .expect("run task update with invalid default_crew");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "task update must fail when default_crew is undefined\nstdout:\n{}\nstderr:\n{stderr}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        stderr.contains("missing_crew"),
        "stderr must contain config refusal text: {stderr}"
    );

    let db_path = home.join(".orbit").join("orbit.db");
    let conn = rusqlite::Connection::open(&db_path).expect("open global audit db");
    let rows: Vec<(String, Option<String>, Option<String>)> = conn
        .prepare("SELECT status, tool_name, error_message FROM audit_events WHERE job_run_id = ?1")
        .expect("prepare audit query")
        .query_map([run_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("query audit_events")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect audit rows");
    assert_eq!(
        rows.len(),
        1,
        "expected one audit row for {run_id}: {rows:?}"
    );
    let (status, tool_name, error_message) = &rows[0];
    assert_eq!(status, "failure");
    assert_eq!(tool_name.as_deref(), Some("orbit.task.update"));
    let error_message = error_message.as_deref().unwrap_or_default();
    assert!(
        error_message.contains("missing_crew"),
        "audit row must preserve Orbit refusal text: {error_message}"
    );
}
