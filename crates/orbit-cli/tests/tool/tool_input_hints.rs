//! Exercise agent input errors through the built `orbit tool run` entry point.

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

use crate::{git_repo, tool_input_hint_cases};

#[test]
fn tool_run_input_misses_return_actionable_suggestions() {
    let root = tempfile::tempdir().expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);
    let command = || {
        let mut command = cargo_bin_cmd!("orbit");
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(&work)
            .env("HOME", &home)
            .env("USERPROFILE", &home);
        command
    };
    command()
        .args(["workspace", "init", "--name", "input-hints"])
        .assert()
        .success();

    let run_tool_refusal = |tool: &str, input: &Value| {
        let output = command()
            .args(["tool", "run", tool, "--input", &input.to_string(), "--json"])
            .assert()
            .failure()
            .get_output()
            .clone();
        assert!(output.stdout.is_empty(), "{output:?}");
        serde_json::from_slice::<Value>(&output.stderr).expect("JSON tool error")
    };
    // GitHub builtins have no MCP scope, so both stay here. The shared table
    // still feeds the MCP matrix; this loop keeps one id miss, one type miss,
    // and one search-status miss so the CLI entry point stays covered.
    for case in tool_input_hint_cases::cases()
        .iter()
        .filter(|case| cli_keeps_shared_hint_case(case))
    {
        let error = run_tool_refusal(case.tool, &case.input);
        tool_input_hint_cases::assert_hint(case, &error, "error");
        if case.tool == "orbit.search" {
            for suggestion in &case.suggestions {
                let mut corrected = case.input.clone();
                corrected["status"] = (*suggestion).into();
                command()
                    .args(["tool", "run", case.tool, "--input", &corrected.to_string()])
                    .assert()
                    .success();
            }
        }
    }

    let listed = command()
        .args(["tool", "list", "--json"])
        .assert()
        .success();
    let tools: Vec<Value> =
        serde_json::from_slice(&listed.get_output().stdout).expect("tool list JSON");
    for (tool, field, input) in [
        ("orbit.task.list", "bogus", json!({"bogus": true})),
        ("orbit.search", "verbose", json!({"verbose": true})),
        (
            "github.run.logs",
            "failed_only",
            json!({"run": "123", "failed_only": true}),
        ),
    ] {
        let schema = tools
            .iter()
            .find(|entry| entry["name"] == tool)
            .expect(tool);
        let fields = schema["parameters"]
            .as_array()
            .expect("schema parameters")
            .iter()
            .map(|param| param["name"].as_str().expect("parameter name"))
            .collect::<Vec<_>>();
        let error = run_tool_refusal(tool, &input);
        assert_eq!(error["code"], "invalid_input", "{tool}");
        assert_eq!(
            error["error"],
            format!(
                "invalid input: unknown field '{field}'. Valid values: {}",
                fields.join(", ")
            ),
            "{tool}"
        );
        assert!(error.get("did_you_mean").is_none(), "{error}");
    }
}

/// `github.ref.checks` takes `branch`. A caller who passes `ref` is pointed at
/// `branch`, not at the optional `repo` selector that edit distance would pick,
/// and the refusal stays strict: `ref` is not accepted in place of `branch`.
#[test]
fn github_ref_checks_refusal_suggests_branch_not_repo() {
    let root = tempfile::tempdir().expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);
    orbit_command(&work, &home)
        .args(["workspace", "init", "--name", "ref-checks-hint"])
        .assert()
        .success();

    for input in [
        json!({"ref": "main"}),
        json!({"ref": "main", "repo": "owner/name"}),
    ] {
        let output = orbit_command(&work, &home)
            .args([
                "tool",
                "run",
                "github.ref.checks",
                "--input",
                &input.to_string(),
                "--json",
            ])
            .assert()
            .failure()
            .get_output()
            .clone();
        assert!(output.stdout.is_empty(), "{output:?}");
        let error: Value = serde_json::from_slice(&output.stderr).expect("JSON tool error");
        assert_eq!(error["code"], "invalid_input", "{error}");
        assert_eq!(error["did_you_mean"], json!(["branch"]), "{error}");
        assert_eq!(
            error["error"], "invalid input: unknown field 'ref' (did you mean 'branch'?)",
            "{error}"
        );
    }
}

/// A commit SHA in `ref` is refused without the `branch` hint, which would
/// send the same SHA back under another key. The refusal says the tool reads a
/// branch head only and names `github.run.list` with `commit` for one commit.
#[test]
fn github_ref_checks_refusal_names_run_list_for_a_commit_sha() {
    let root = tempfile::tempdir().expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);
    orbit_command(&work, &home)
        .args(["workspace", "init", "--name", "ref-checks-sha"])
        .assert()
        .success();

    for sha in ["863e9dc06f588afa35d5c2ce57e144754c3d7e08", "863e9dc"] {
        let input = json!({"ref": sha});
        let output = orbit_command(&work, &home)
            .args([
                "tool",
                "run",
                "github.ref.checks",
                "--input",
                &input.to_string(),
                "--json",
            ])
            .assert()
            .failure()
            .get_output()
            .clone();
        assert!(output.stdout.is_empty(), "{output:?}");
        let error: Value = serde_json::from_slice(&output.stderr).expect("JSON tool error");
        assert_eq!(error["code"], "invalid_input", "{error}");
        assert!(error.get("did_you_mean").is_none(), "{error}");
        let message = error["error"].as_str().unwrap_or_default();
        assert!(message.contains("branch head"), "{error}");
        assert!(message.contains("github.run.list"), "{error}");
        assert!(message.contains("`commit`"), "{error}");
    }
}

/// `github.pr.state` takes `number`. A caller who passes `pr` or `pr_number` is
/// pointed at `number`, and the refusal stays strict: neither field is accepted
/// in place of `number`. An unrelated field gets no `number` suggestion.
#[test]
fn github_pr_state_refusal_suggests_number_for_pr_fields() {
    let root = tempfile::tempdir().expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);
    orbit_command(&work, &home)
        .args(["workspace", "init", "--name", "pr-state-hints"])
        .assert()
        .success();

    for (input, message, did_you_mean) in [
        (
            json!({"pr": "15613"}),
            "invalid input: unknown field 'pr' (did you mean 'number'?)",
            Some(json!(["number"])),
        ),
        (
            json!({"pr_number": "15613", "repo": "owner/name"}),
            "invalid input: unknown field 'pr_number' (did you mean 'number'?)",
            Some(json!(["number"])),
        ),
        (
            json!({"repository": "owner/name"}),
            "invalid input: unknown field 'repository'. Valid values: number, repo",
            None,
        ),
    ] {
        let output = orbit_command(&work, &home)
            .args([
                "tool",
                "run",
                "github.pr.state",
                "--input",
                &input.to_string(),
                "--json",
            ])
            .assert()
            .failure()
            .get_output()
            .clone();
        assert!(output.stdout.is_empty(), "{output:?}");
        let error: Value = serde_json::from_slice(&output.stderr).expect("JSON tool error");
        assert_eq!(error["code"], "invalid_input", "{error}");
        match did_you_mean {
            Some(expected) => assert_eq!(error["did_you_mean"], expected, "{error}"),
            None => assert!(error.get("did_you_mean").is_none(), "{error}"),
        }
        assert_eq!(error["error"], message, "{error}");
    }
}

/// `github.run.logs` takes `job`, and `github.run.view` reports each job's
/// numeric ID as `job_id`. A caller who passes `job_id` is pointed at `job`,
/// and the refusal stays strict: `job_id` is not accepted in place of `job`.
/// An unrelated field gets no `job` suggestion.
#[test]
fn github_run_logs_refusal_suggests_job_for_job_id() {
    let root = tempfile::tempdir().expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);
    orbit_command(&work, &home)
        .args(["workspace", "init", "--name", "run-logs-job-hints"])
        .assert()
        .success();

    let output = orbit_command(&work, &home)
        .args([
            "tool",
            "run",
            "github.run.logs",
            "--input",
            &json!({"run": "123", "job_id": "456"}).to_string(),
            "--json",
        ])
        .assert()
        .failure()
        .get_output()
        .clone();
    assert!(output.stdout.is_empty(), "{output:?}");
    let error: Value = serde_json::from_slice(&output.stderr).expect("JSON tool error");
    assert_eq!(error["code"], "invalid_input", "{error}");
    assert_eq!(error["did_you_mean"], json!(["job"]), "{error}");
    assert_eq!(
        error["error"], "invalid input: unknown field 'job_id' (did you mean 'job'?)",
        "{error}"
    );

    let output = orbit_command(&work, &home)
        .args([
            "tool",
            "run",
            "github.run.logs",
            "--input",
            &json!({"run": "123", "failed_only": true}).to_string(),
            "--json",
        ])
        .assert()
        .failure()
        .get_output()
        .clone();
    assert!(output.stdout.is_empty(), "{output:?}");
    let error: Value = serde_json::from_slice(&output.stderr).expect("JSON tool error");
    assert_eq!(error["code"], "invalid_input", "{error}");
    assert!(error.get("did_you_mean").is_none(), "{error}");
    let message = error["error"].as_str().unwrap_or_default();
    assert!(
        message.starts_with("invalid input: unknown field 'failed_only'. Valid values: run, job,"),
        "{error}"
    );
}

/// `orbit.task.list` refuses `all` by name and names the two routes that list
/// every status. The CLI `--all` flag stays a deprecated no-op: the CLI strips
/// it before the operation parses its input.
#[test]
fn task_list_all_refusal_names_status_omission_and_search() {
    let root = tempfile::tempdir().expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);
    orbit_command(&work, &home)
        .args(["workspace", "init", "--name", "task-list-all-hint"])
        .assert()
        .success();

    let input = json!({"all": true}).to_string();
    let output = orbit_command(&work, &home)
        .args([
            "tool",
            "run",
            "orbit.task.list",
            "--input",
            &input,
            "--json",
        ])
        .assert()
        .failure()
        .get_output()
        .clone();
    assert!(output.stdout.is_empty(), "{output:?}");
    let error: Value = serde_json::from_slice(&output.stderr).expect("JSON tool error");
    assert_eq!(error["code"], "invalid_input", "{error}");
    assert!(error.get("did_you_mean").is_none(), "{error}");
    let message = error["error"].as_str().expect("error string");
    assert!(message.contains("unknown field 'all'"), "{message}");
    assert!(
        message.contains("omit `status` to list every status"),
        "{message}"
    );
    assert!(
        message.contains("`orbit.search` with `all: true`"),
        "{message}"
    );

    tool_stdout_json(&work, &home, &["orbit.task.list", "--input", "{}"]);
    orbit_command(&work, &home)
        .args(["task", "list", "--all"])
        .assert()
        .success();
}

/// `orbit.task.list` filters by key or title through the bounded view. Its
/// refusal of `query` (the `orbit.search` name) and of the `q` shorthand names
/// `view: "bounded"` with `workspace` and `search`, plus `orbit.search` for
/// full-text search, instead of listing the valid fields; `q` is not suggested
/// as `query`. The bounded search route works, and an unrelated unknown field
/// keeps the generic refusal with no `query` hint.
#[test]
fn task_list_query_refusal_names_search_and_orbit_search() {
    let root = tempfile::tempdir().expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);
    orbit_command(&work, &home)
        .args(["workspace", "init", "--name", "task-list-query-hint"])
        .assert()
        .success();

    for field in ["query", "q"] {
        let input = json!({ field: "foo" }).to_string();
        let output = orbit_command(&work, &home)
            .args([
                "tool",
                "run",
                "orbit.task.list",
                "--input",
                &input,
                "--json",
            ])
            .assert()
            .failure()
            .get_output()
            .clone();
        assert!(output.stdout.is_empty(), "{output:?}");
        let error: Value = serde_json::from_slice(&output.stderr).expect("JSON tool error");
        assert_eq!(error["code"], "invalid_input", "{error}");
        assert!(error.get("did_you_mean").is_none(), "{error}");
        let message = error["error"].as_str().expect("error string");
        assert!(
            message.starts_with(&format!("invalid input: unknown field '{field}' ")),
            "{message}"
        );
        assert!(
            message.contains(
                "use `view: \"bounded\"` with `workspace` and `search` for key or title filtering"
            ),
            "{message}"
        );
        assert!(
            message.contains("`orbit.search` with `query` for full-text search"),
            "{message}"
        );
        assert!(!message.contains("Valid values"), "{message}");
    }

    tool_stdout_json(
        &work,
        &home,
        &[
            "orbit.task.list",
            "--input",
            &json!({
                "view": "bounded",
                "workspace": "task-list-query-hint",
                "search": "foo"
            })
            .to_string(),
        ],
    );

    let input = json!({"bogus": true}).to_string();
    let output = orbit_command(&work, &home)
        .args([
            "tool",
            "run",
            "orbit.task.list",
            "--input",
            &input,
            "--json",
        ])
        .assert()
        .failure()
        .get_output()
        .clone();
    assert!(output.stdout.is_empty(), "{output:?}");
    let error: Value = serde_json::from_slice(&output.stderr).expect("JSON tool error");
    assert_eq!(error["code"], "invalid_input", "{error}");
    assert!(error.get("did_you_mean").is_none(), "{error}");
    let message = error["error"].as_str().expect("error string");
    assert!(
        message.starts_with("invalid input: unknown field 'bogus'. Valid values: "),
        "{message}"
    );
    assert!(!message.contains("does not accept"), "{message}");
}

/// A populated list follows the key/title route that the `query` refusal names.
/// The bounded view with `workspace` and `search` returns the matching task and
/// excludes the nonmatching one, and the refusal names that route.
#[test]
fn task_list_query_refusal_route_filters_a_populated_list() {
    let root = tempfile::tempdir().expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);
    orbit_command(&work, &home)
        .args(["workspace", "init", "--name", "task-list-key-route"])
        .assert()
        .success();
    orbit_core::composition::seed_identity(&home.join(".orbit")).expect("machine identity");

    let mut ids = Vec::new();
    for title in ["Pinecone index refresh", "Quartz cache warmup"] {
        let added = tool_stdout_json(
            &work,
            &home,
            &[
                "orbit.task.add",
                "--input",
                &json!({
                    "title": title,
                    "description": "Fixture task for the key/title list route.",
                    "complexity": "low",
                })
                .to_string(),
            ],
        );
        ids.push(added["id"].as_str().expect("added task ID").to_string());
    }

    let refusal = run_tool(
        &work,
        &home,
        &[
            "orbit.task.list",
            "--input",
            &json!({"query": "Pinecone"}).to_string(),
            "--json",
        ],
    );
    assert!(
        refusal.contains("`view: \"bounded\"` with `workspace` and `search`"),
        "{refusal}"
    );

    let listed = tool_stdout_json(
        &work,
        &home,
        &[
            "orbit.task.list",
            "--input",
            &json!({
                "view": "bounded",
                "workspace": "task-list-key-route",
                "search": "Pinecone",
            })
            .to_string(),
        ],
    );
    assert_eq!(listed["total"], 1, "{listed}");
    assert_eq!(listed["items"][0]["id"], ids[0], "{listed}");
    assert!(!listed.to_string().contains(&ids[1]), "{listed}");
}

/// `orbit.pipeline.wait` takes `run_ids` and `timeout_seconds`. The singular
/// `run_id` that `orbit.pipeline.invoke` returns and the short `timeout_secs`
/// are refused by name, with the did-you-mean the caller needs, and a call with
/// no run field still names `run_ids`.
#[test]
fn pipeline_wait_names_run_ids_and_timeout_seconds_on_refusal() {
    let root = tempfile::tempdir().expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);
    orbit_command(&work, &home)
        .args(["workspace", "init", "--name", "pipeline-wait-hints"])
        .assert()
        .success();

    let run_id = "jrun-20261211-0000-t1";
    for (input, field, suggestion) in [
        (
            json!({"run_id": run_id, "timeout_seconds": 1}),
            "run_id",
            "run_ids",
        ),
        (
            json!({"run_ids": [run_id], "timeout_secs": 1}),
            "timeout_secs",
            "timeout_seconds",
        ),
    ] {
        let output = orbit_command(&work, &home)
            .args([
                "tool",
                "run",
                "orbit.pipeline.wait",
                "--input",
                &input.to_string(),
                "--json",
            ])
            .assert()
            .failure()
            .get_output()
            .clone();
        assert!(output.stdout.is_empty(), "{output:?}");
        let error: Value = serde_json::from_slice(&output.stderr).expect("JSON tool error");
        assert_eq!(error["code"], "invalid_input", "{error}");
        assert_eq!(error["did_you_mean"], json!([suggestion]), "{error}");
        let message = error["error"].as_str().expect("error message");
        assert_eq!(
            message,
            format!("invalid input: unknown field '{field}' (did you mean '{suggestion}'?)"),
        );
    }

    let output = orbit_command(&work, &home)
        .args([
            "tool",
            "run",
            "orbit.pipeline.wait",
            "--input",
            &json!({"timeout_seconds": 1}).to_string(),
            "--json",
        ])
        .assert()
        .failure()
        .get_output()
        .clone();
    assert!(output.stdout.is_empty(), "{output:?}");
    let error: Value = serde_json::from_slice(&output.stderr).expect("JSON tool error");
    assert_eq!(error["code"], "invalid_input", "{error}");
    assert!(error.get("did_you_mean").is_none(), "{error}");
    assert!(
        error["error"]
            .as_str()
            .is_some_and(|message| message.contains("missing `run_ids`")),
        "{error}"
    );
}

#[test]
fn artifact_list_and_read_actions_recommend_task_show() {
    let root = tempfile::tempdir().expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);
    orbit_command(&work, &home)
        .args(["workspace", "init", "--name", "artifact-action-hints"])
        .assert()
        .success();

    for action in ["list", "read"] {
        let input = serde_json::json!({"action": action}).to_string();
        let output = orbit_command(&work, &home)
            .args([
                "tool",
                "run",
                "orbit.task.artifact",
                "--input",
                &input,
                "--format",
                "json",
            ])
            .assert()
            .failure()
            .get_output()
            .clone();
        assert!(output.stdout.is_empty(), "{output:?}");
        let error: Value = serde_json::from_slice(&output.stderr).expect("JSON tool error");
        assert_eq!(error["code"], "invalid_input", "{error}");
        let message = error["error"].as_str().expect("error string");
        assert!(
            message.contains(&format!(
                "unknown `orbit.task.artifact` action `{action}`; expected one of get, put"
            )),
            "the unsupported action must remain refused with the valid actions listed: {message}"
        );
        assert!(
            message.contains("`orbit.task.show` with `fields: [\"artifacts\"]`"),
            "the refusal must show how to list task artifacts: {message}"
        );
    }
}

/// Refused friction reads (`show`, `list`, `comment`) keep the family action
/// list at `add, stats, update` and name the `orbit.search` read route. Agents retried
/// these actions when the refusal named no read route (ORB-25849).
#[test]
fn friction_read_actions_recommend_orbit_search() {
    let root = tempfile::tempdir().expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);
    orbit_command(&work, &home)
        .args(["workspace", "init", "--name", "friction-action-hints"])
        .assert()
        .success();

    for action in ["show", "list", "comment"] {
        let input = serde_json::json!({"action": action}).to_string();
        let output = orbit_command(&work, &home)
            .args([
                "tool",
                "run",
                "orbit.friction",
                "--input",
                &input,
                "--format",
                "json",
            ])
            .assert()
            .failure()
            .get_output()
            .clone();
        assert!(output.stdout.is_empty(), "{output:?}");
        let error: Value = serde_json::from_slice(&output.stderr).expect("JSON tool error");
        assert_eq!(error["code"], "invalid_input", "{error}");
        let message = error["error"].as_str().expect("error string");
        assert!(
            message.contains(&format!(
                "unknown `orbit.friction` action `{action}`; expected one of add, stats, update;"
            )),
            "the refusal must list the supported friction actions: {message}"
        );
        assert!(
            message.contains("`orbit.search` with kind `friction`"),
            "the refusal must name the search that reads friction records: {message}"
        );
        assert!(
            message.contains("friction ID") && message.contains("omit `query` to list"),
            "the refusal must say how to read one record and how to list: {message}"
        );
    }
}

/// Refused `orbit.auto_task` reads (`show`) keep the family action list at
/// `list, add, update, mint` and name the `orbit.auto_task` list read route
/// and the `orbit auto-task show` CLI. Agents retried this action when the
/// refusal named no read route (ORB-38646).
#[test]
fn auto_task_show_action_recommends_list_and_cli_show() {
    let root = tempfile::tempdir().expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);
    orbit_command(&work, &home)
        .args(["workspace", "init", "--name", "auto-task-action-hints"])
        .assert()
        .success();

    let input = serde_json::json!({"action": "show", "name": "nightly"}).to_string();
    let output = orbit_command(&work, &home)
        .args([
            "tool",
            "run",
            "orbit.auto_task",
            "--input",
            &input,
            "--format",
            "json",
        ])
        .assert()
        .failure()
        .get_output()
        .clone();
    assert!(output.stdout.is_empty(), "{output:?}");
    let error: Value = serde_json::from_slice(&output.stderr).expect("JSON tool error");
    assert_eq!(error["code"], "invalid_input", "{error}");
    let message = error["error"].as_str().expect("error string");
    assert!(
        message.contains(
            "unknown `orbit.auto_task` action `show`; expected one of list, add, update, mint;"
        ),
        "the unsupported action must remain refused with the valid actions listed: {message}"
    );
    assert!(
        message.contains("`orbit.auto_task` with `action: \"list\"`"),
        "the refusal must name the list action that reads definitions: {message}"
    );
    assert!(
        message.contains("`orbit auto-task show <name>`"),
        "the refusal must name the CLI that shows one definition: {message}"
    );

    let unrelated = serde_json::json!({"action": "bogus"}).to_string();
    let unrelated_output = orbit_command(&work, &home)
        .args([
            "tool",
            "run",
            "orbit.auto_task",
            "--input",
            &unrelated,
            "--format",
            "json",
        ])
        .assert()
        .failure()
        .get_output()
        .clone();
    let unrelated_error: Value =
        serde_json::from_slice(&unrelated_output.stderr).expect("JSON tool error");
    assert_eq!(
        unrelated_error["code"], "invalid_input",
        "{unrelated_error}"
    );
    let unrelated_message = unrelated_error["error"].as_str().expect("error string");
    assert!(
        unrelated_message.contains(
            "unknown `orbit.auto_task` action `bogus`; expected one of list, add, update, mint"
        ),
        "an unrelated unknown action must keep its existing refusal: {unrelated_message}"
    );
    assert!(
        !unrelated_message.contains("orbit auto-task show"),
        "an unrelated unknown action must not carry the show read route: {unrelated_message}"
    );

    tool_stdout_json(
        &work,
        &home,
        &["orbit.auto_task", "--input", "{\"action\":\"list\"}"],
    );
}

/// [ORB-25881] A refused friction read prescribes an `orbit.search` input that
/// must return a resolved record when queried by its ID. Each refusal is
/// followed as written: the JSON it prescribes runs with `query` set to the
/// friction ID, and the search must return that record.
#[test]
fn friction_read_hint_reads_resolved_record() {
    let root = tempfile::tempdir().expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);
    orbit_command(&work, &home)
        .args(["workspace", "init", "--name", "friction-read-hint"])
        .assert()
        .success();

    let add = json!({
        "action": "add",
        "title": "Resolved read probe",
        "body": "Filed, then resolved, to check the read route the refusal names.",
        "model": "codex",
    })
    .to_string();
    let filed = tool_stdout_json(&work, &home, &["orbit.friction", "--input", &add]);
    let filed_id = filed["id"].as_str().expect("filed friction id").to_string();
    let resolve = json!({"action": "update", "id": filed_id, "status": "resolved"}).to_string();
    tool_stdout_json(&work, &home, &["orbit.friction", "--input", &resolve]);

    let show = json!({"action": "show", "id": filed_id}).to_string();
    let inactive_show = json!({"id": filed_id, "model": "codex"}).to_string();
    let routes = [
        (
            "orbit.friction",
            run_tool(&work, &home, &["orbit.friction", "--input", &show]),
        ),
        (
            "orbit.friction.show",
            run_tool(
                &work,
                &home,
                &["orbit.friction.show", "--input", &inactive_show],
            ),
        ),
    ];
    for (route, refusal) in routes {
        let mut prescribed = prescribed_search_input(&refusal);
        prescribed["query"] = json!(filed_id);
        let searched = tool_stdout_json(
            &work,
            &home,
            &["orbit.search", "--input", &prescribed.to_string()],
        );
        let hits = searched["results"].as_array().expect("search results");
        assert!(
            hits.iter().any(|hit| hit["id"] == filed_id),
            "the search prescribed by the `{route}` refusal must return the resolved friction queried by its ID: {refusal}\n{searched}"
        );
    }
}

/// The `orbit.search` input a refusal prescribes, read from the JSON object it
/// carries. A refusal that names the search only in prose prescribes nothing
/// an agent can run.
fn prescribed_search_input(refusal: &str) -> Value {
    let start = refusal.find(r#"{"kind":"friction""#).unwrap_or_else(|| {
        panic!("the refusal must prescribe a friction search as JSON: {refusal}")
    });
    serde_json::Deserializer::from_str(&refusal[start..])
        .into_iter::<Value>()
        .next()
        .expect("the prescribed input is present")
        .expect("the prescribed input is valid JSON")
}

fn tool_stdout_json(work: &Path, home: &Path, args: &[&str]) -> Value {
    let output = orbit_command(work, home)
        .arg("tool")
        .arg("run")
        .args(args)
        .assert()
        .success()
        .get_output()
        .clone();
    serde_json::from_slice(&output.stdout).expect("JSON tool output")
}

/// Malformed `--input` and an unreadable `--input-file` fail before workspace
/// bootstrap, including from a directory that is not an Orbit workspace.
#[test]
fn tool_run_unusable_input_from_an_uninitialized_directory() {
    let root = tempfile::tempdir_in(non_workspace_parent()).expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&home).expect("fixture home");
    std::fs::create_dir_all(&work).expect("fixture work");
    let missing = root.path().join("missing-input.json");

    let json_error = run_tool(&work, &home, &["orbit.task.show", "--input", "not-json"]);
    assert!(
        json_error.contains("invalid JSON input"),
        "the error must identify the invalid JSON: {json_error}"
    );
    assert_input_error_precedes_bootstrap(&json_error);

    let file_error = run_tool(
        &work,
        &home,
        &[
            "orbit.task.list",
            "--input-file",
            missing.to_str().expect("missing path"),
        ],
    );
    assert!(
        file_error.contains("cannot read input file"),
        "the error must name the unreadable input file: {file_error}"
    );
    assert!(
        file_error.contains(&missing.display().to_string()),
        "the error must include the missing path: {file_error}"
    );
    assert_input_error_precedes_bootstrap(&file_error);
}

/// A checkout with a pending layout migration stays unmigrated when tool input
/// is already unusable. A later well-formed call still opens the runtime.
#[test]
fn tool_run_unusable_input_does_not_migrate_a_pending_layout() {
    let root = tempfile::tempdir_in(non_workspace_parent()).expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);
    let mut init = orbit_command(&work, &home);
    init.args(["workspace", "init", "--name", "unusable-input"])
        .assert()
        .success();

    // The first open stamps the layout and records this home as the
    // workspace's authority. Rewind to version 1 so a later runtime open has
    // a pending migration to apply.
    orbit_command(&work, &home)
        .args(["task", "list"])
        .assert()
        .success();
    let marker = work.join(".orbit/state/layout.version");
    std::fs::write(&marker, "1\n").expect("rewind layout marker");

    let json_error = run_tool(&work, &home, &["orbit.task.show", "--input", "not-json"]);
    assert!(json_error.contains("invalid JSON input"), "{json_error}");
    assert_input_error_precedes_bootstrap(&json_error);
    assert_eq!(
        std::fs::read_to_string(&marker).expect("marker after invalid JSON"),
        "1\n",
        "invalid JSON must not apply the pending layout migration"
    );

    let missing = root.path().join("missing-input.json");
    let file_error = run_tool(
        &work,
        &home,
        &[
            "orbit.task.list",
            "--input-file",
            missing.to_str().expect("missing path"),
        ],
    );
    assert!(
        file_error.contains("cannot read input file"),
        "{file_error}"
    );
    assert_input_error_precedes_bootstrap(&file_error);
    assert_eq!(
        std::fs::read_to_string(&marker).expect("marker after missing input file"),
        "1\n",
        "an unreadable input file must not apply the pending layout migration"
    );

    let mut listed = orbit_command(&work, &home);
    listed
        .args(["tool", "run", "orbit.task.list", "--input", "{}"])
        .assert()
        .success();
    assert_ne!(
        std::fs::read_to_string(&marker).expect("marker after a well-formed call"),
        "1\n",
        "a well-formed call must still open the runtime and apply the pending migration"
    );
}

fn cli_keeps_shared_hint_case(case: &crate::tool_input_hint_cases::HintCase) -> bool {
    if !case.tool.starts_with("orbit.") {
        return true;
    }
    if case.tool == "orbit.task.show"
        && case.input.get("taskId").is_some()
        && case.input.get("name").is_none()
    {
        return true;
    }
    if case.tool == "orbit.task.add" && case.suggestions.as_slice() == ["type"] {
        return true;
    }
    case.tool == "orbit.search"
        && case.input.get("status").and_then(Value::as_str) == Some("rejected")
}

fn non_workspace_parent() -> PathBuf {
    // A managed run points TMPDIR at the checkout, and walk-up from there finds
    // that checkout's workspace. `/tmp` is not an ancestor of this repo.
    PathBuf::from("/tmp")
}

fn orbit_command(work: &Path, home: &Path) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(work)
        .env("HOME", home)
        .env("USERPROFILE", home);
    command
}

fn run_tool(work: &Path, home: &Path, args: &[&str]) -> String {
    let mut command = orbit_command(work, home);
    let output = command
        .arg("tool")
        .arg("run")
        .args(args)
        .assert()
        .failure()
        .get_output()
        .clone();
    assert!(
        output.stdout.is_empty(),
        "tool errors stay on stderr: {output:?}"
    );
    let error: Value = serde_json::from_slice(&output.stderr).expect("JSON tool error");
    error["error"].as_str().expect("error string").to_string()
}

fn assert_input_error_precedes_bootstrap(error: &str) {
    let lowered = error.to_ascii_lowercase();
    assert!(
        !lowered.contains("orbit init"),
        "workspace bootstrap must not replace the input error: {error}"
    );
    assert!(
        !lowered.contains("no workspace") && !lowered.contains("no initialized"),
        "workspace bootstrap must not replace the input error: {error}"
    );
}

#[test]
fn unknown_task_tools_suggest_visible_registered_tools_without_aliasing() {
    let root = tempfile::tempdir().expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);
    orbit_command(&work, &home)
        .args(["workspace", "init", "--name", "unknown-tool-hints"])
        .assert()
        .success();
    for (name, hint) in [
        ("orbit.task.get", Some("orbit.task.show")),
        (
            "orbit.task.artifact.list",
            Some("orbit.task.show with field: \"artifacts\""),
        ),
        ("orbit.workflow.run.get", None),
        ("orbit.auto_task.get", None),
        ("orbit.definitely.missing", None),
    ] {
        let output = orbit_command(&work, &home)
            .env("ORBIT_TASK_ACTOR_KIND", "agent")
            .env("ORBIT_AGENT_NAME", "codex")
            .args(["tool", "run", name, "--input", "{}", "--format", "json"])
            .assert()
            .failure()
            .get_output()
            .clone();
        let error: Value = serde_json::from_slice(&output.stderr)
            .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stderr)));
        assert_eq!(error["code"], "tool_not_found", "{error}");
        let expected = match hint {
            Some(hint) => format!("tool not found: {name} (did you mean {hint}?)"),
            None => format!(
                "tool not found: {name}; see `orbit tool list` or MCP `tools/list` for valid tool names"
            ),
        };
        assert_eq!(error["error"], expected);
    }
    // The name itself may pass the activity policy, but its replacement may not.
    let output = orbit_command(&work, &home)
        .env("ORBIT_TASK_ACTOR_KIND", "agent")
        .env("ORBIT_AGENT_NAME", "codex")
        .env("ORBIT_ACTIVITY_TOOLS", "orbit.task.get")
        .args([
            "tool",
            "run",
            "orbit.task.get",
            "--input",
            "{}",
            "--format",
            "json",
        ])
        .assert()
        .failure()
        .get_output()
        .clone();
    let error: Value = serde_json::from_slice(&output.stderr)
        .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stderr)));
    assert_eq!(
        error["error"],
        "tool not found: orbit.task.get; see `orbit tool list` or MCP `tools/list` for valid tool names"
    );
}

/// [ORB-37698] An MCP-advertised spelling (`orbit_task_list`) is refused, and the
/// hint names the canonical tool it stands for. A `*_list` name never draws a
/// `*.show` hint, because its `*.list` tool is registered.
#[test]
fn advertised_tool_names_are_refused_with_their_canonical_tool() {
    let root = tempfile::tempdir().expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);
    orbit_command(&work, &home)
        .args(["workspace", "init", "--name", "advertised-tool-names"])
        .assert()
        .success();

    for (advertised, canonical) in [
        ("orbit_task_list", "orbit.task.list"),
        ("orbit_experiment_list", "orbit.experiment.list"),
        ("orbit_notice_list", "orbit.notice.list"),
        ("orbit_resident_list", "orbit.resident.list"),
        ("orbit_task_show", "orbit.task.show"),
    ] {
        let message = run_tool(&work, &home, &[advertised, "--input", "{}"]);
        assert_eq!(
            message,
            format!("tool not found: {advertised} (did you mean {canonical}?)"),
        );
    }

    // Every builtin the agent role advertises, spelled the way MCP advertises
    // it, names itself. Operator-only tools stay outside this loop.
    let listed = orbit_command(&work, &home)
        .args(["tool", "list", "--role", "agent", "--json"])
        .assert()
        .success();
    let surface: Value =
        serde_json::from_slice(&listed.get_output().stdout).expect("tool list JSON");
    let tools = surface["tools"].as_array().expect("agent role tools");
    assert!(!tools.is_empty(), "the agent role advertises builtins");
    for canonical in tools
        .iter()
        .filter_map(|entry| entry["name"].as_str())
        .filter(|name| name.starts_with("orbit."))
    {
        let advertised = orbit_types::tool::mcp_advertised_tool_name(canonical);
        let message = run_tool(&work, &home, &[advertised.as_str(), "--input", "{}"]);
        assert_eq!(
            message,
            format!("tool not found: {advertised} (did you mean {canonical}?)"),
        );
    }
}

#[test]
fn search_refuses_unknown_keys_with_did_you_mean_and_omits_friction_without_friction_kind() {
    let root = tempfile::tempdir().expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);
    orbit_command(&work, &home)
        .args(["workspace", "init", "--name", "search-input-hints"])
        .assert()
        .success();

    for input in [json!({ "q": "x" }), json!({ "q": "x", "model": "codex" })] {
        let output = orbit_command(&work, &home)
            .args([
                "tool",
                "run",
                "orbit.search",
                "--input",
                &input.to_string(),
                "--format",
                "json",
            ])
            .assert()
            .failure()
            .get_output()
            .clone();
        assert!(output.stdout.is_empty(), "{output:?}");
        let error: Value = serde_json::from_slice(&output.stderr).expect("JSON tool error");
        assert_eq!(error["code"], "invalid_input", "{error}");
        assert_eq!(error["did_you_mean"], json!(["query"]), "{error}");
        let message = error["error"].as_str().expect("error string");
        assert!(
            message.contains("'q'") && message.contains("did you mean 'query'"),
            "unknown key `q` must be named with a `query` suggestion: {error}"
        );
        assert!(
            !message.contains("friction"),
            "refusal for `{input}` must not mention friction: {error}"
        );
    }

    for input in [json!({}), json!({ "kind": "task" })] {
        let output = orbit_command(&work, &home)
            .args([
                "tool",
                "run",
                "orbit.search",
                "--input",
                &input.to_string(),
                "--format",
                "json",
            ])
            .assert()
            .failure()
            .get_output()
            .clone();
        assert!(output.stdout.is_empty(), "{output:?}");
        let error: Value = serde_json::from_slice(&output.stderr).expect("JSON tool error");
        assert_eq!(error["code"], "invalid_input", "{error}");
        let message = error["error"].as_str().expect("error string");
        assert!(
            message.contains("query") && message.contains("tag"),
            "missing-query refusal should name supported fields: {error}"
        );
        assert!(
            !message.contains("friction"),
            "missing-query refusal without kind: friction must not mention friction: {error}"
        );
    }
}

#[test]
fn tool_run_accepts_task_id_alias_and_refuses_conflicting_ids() {
    let root = tempfile::tempdir().expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    let elsewhere = root.path().join("elsewhere");
    std::fs::create_dir_all(&home).expect("fixture home");
    std::fs::create_dir_all(&elsewhere).expect("elsewhere dir");
    git_repo::init(&work);
    orbit_command(&work, &home)
        .args(["workspace", "init", "--name", "tool-run-task-id-alias"])
        .assert()
        .success();
    orbit_core::composition::seed_identity(&home.join(".orbit")).expect("machine identity");

    let created = tool_stdout_json(
        &work,
        &home,
        &[
            "orbit.task.add",
            "--input",
            &json!({
                "title": "CLI task_id alias fixture",
                "description": "Verify orbit tool run accepts task_id",
                "complexity": "low",
                "model": "codex",
            })
            .to_string(),
        ],
    );
    let task_id = created["id"].as_str().expect("created task id").to_string();

    // `orbit.task.show` with `task_id` resolves the task owner even from outside
    // the checkout and matches `id`.
    let shown_by_id = tool_stdout_json(
        &elsewhere,
        &home,
        &[
            "orbit.task.show",
            "--input",
            &json!({"id": task_id}).to_string(),
        ],
    );
    let shown_by_task_id = tool_stdout_json(
        &elsewhere,
        &home,
        &[
            "orbit.task.show",
            "--input",
            &json!({"task_id": task_id}).to_string(),
        ],
    );
    assert_eq!(shown_by_task_id, shown_by_id);

    // `orbit.task.update` with `task_id` updates identically to `id`.
    let updated = tool_stdout_json(
        &work,
        &home,
        &[
            "orbit.task.update",
            "--input",
            &json!({"task_id": task_id, "priority": "high", "model": "codex"}).to_string(),
        ],
    );
    assert_eq!(updated["id"], task_id);
    assert_eq!(updated["priority"], "high");

    // Differing `id` and `task_id` are refused, naming both.
    let conflict = run_tool(
        &elsewhere,
        &home,
        &[
            "orbit.task.show",
            "--input",
            &json!({"id": task_id, "task_id": "ORB-99999999"}).to_string(),
            "--format",
            "json",
        ],
    );
    assert!(
        conflict.contains("id") && conflict.contains("task_id"),
        "conflict refusal must name both `id` and `task_id`: {conflict}"
    );
}

#[test]
fn tool_run_refuses_unknown_fields() {
    let root = tempfile::tempdir().expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);
    orbit_command(&work, &home)
        .args(["workspace", "init", "--name", "tool-run-unknown-fields"])
        .assert()
        .success();

    let run_operator_refusal = |tool: &str, input: &Value| {
        let output = orbit_command(&work, &home)
            .env("ORBIT_OPERATOR", "1")
            .args(["tool", "run", tool, "--input", &input.to_string(), "--json"])
            .assert()
            .failure()
            .get_output()
            .clone();
        assert!(output.stdout.is_empty(), "{tool}: {output:?}");
        serde_json::from_slice::<Value>(&output.stderr).expect("JSON tool error")
    };

    // `orbit.run` action `list` with `task` refuses and suggests `task_id`.
    let run_list =
        run_operator_refusal("orbit.run", &json!({"action": "list", "task": "UXS-99999"}));
    assert_eq!(run_list["code"], "invalid_input", "{run_list}");
    assert_eq!(run_list["did_you_mean"], json!(["task_id"]), "{run_list}");
    let run_list_err = run_list["error"].as_str().expect("error string");
    assert!(
        run_list_err.contains("'task'") && run_list_err.contains("did you mean 'task_id'"),
        "{run_list_err}"
    );

    // `orbit.run` action `show` with `run_id` refuses and suggests `id`.
    let run_show = run_operator_refusal(
        "orbit.run",
        &json!({"action": "show", "run_id": "jrun-missing"}),
    );
    assert_eq!(run_show["code"], "invalid_input", "{run_show}");
    assert_eq!(run_show["did_you_mean"], json!(["id"]), "{run_show}");
    let run_show_err = run_show["error"].as_str().expect("error string");
    assert!(
        run_show_err.contains("'run_id'") && run_show_err.contains("did you mean 'id'"),
        "{run_show_err}"
    );

    // Every switched noun refuses `bogus_field` through `orbit tool run`.
    for (tool, input) in [
        ("orbit.run", json!({"action": "list", "bogus_field": 1})),
        (
            "orbit.decision",
            json!({"action": "list", "bogus_field": 1}),
        ),
        (
            "orbit.auto_task",
            json!({"action": "list", "bogus_field": 1}),
        ),
        ("orbit.notice.list", json!({"bogus_field": 1})),
        ("orbit.agents.ci_failures", json!({"bogus_field": 1})),
        ("orbit.experiment.list", json!({"bogus_field": 1})),
        ("orbit.resident.list", json!({"bogus_field": 1})),
        (
            "orbit.friction",
            json!({"action": "stats", "bogus_field": 1}),
        ),
    ] {
        let error = run_operator_refusal(tool, &input);
        assert_eq!(error["code"], "invalid_input", "{tool}: {error}");
        let message = error["error"].as_str().expect("error string");
        assert!(
            message.contains("unknown field 'bogus_field'"),
            "{tool} must refuse `bogus_field`: {message}"
        );
    }

    // Warn-mode `orbit.codebase` action `related` runs, names the public tool in
    // both stderr and JSON result `warnings`, and audits the ignored field.
    let warn_output = orbit_command(&work, &home)
        .args([
            "tool",
            "run",
            "orbit.codebase",
            "--input",
            &json!({"action": "related", "path": "src/lib.rs", "bogus_field": 1}).to_string(),
        ])
        .assert()
        .success()
        .get_output()
        .clone();
    let stderr_text = String::from_utf8_lossy(&warn_output.stderr);
    assert!(
        stderr_text.contains(
            "`orbit.codebase` action `related` ignored unknown input field `bogus_field`"
        ),
        "stderr warning must name the public tool: {stderr_text}"
    );
    let body: Value = serde_json::from_slice(&warn_output.stdout).expect("JSON related output");
    let warnings = body["warnings"]
        .as_array()
        .expect("warn-mode result must carry warnings");
    assert!(
        warnings.iter().any(|warning| {
            warning.as_str().is_some_and(|text| {
                text.contains("`orbit.codebase` action `related`") && text.contains("`bogus_field`")
            })
        }),
        "result warnings must name public tool and ignored field: {body}"
    );

    let audit = orbit_command(&work, &home)
        .args(["audit", "list", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let audit: Value = serde_json::from_slice(&audit).expect("JSON audit rows");
    let rows = audit
        .as_array()
        .expect("audit rows")
        .iter()
        .filter(|row| row["command"] == "tool_input")
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 1, "one audit row per unknown field: {audit}");
    assert_eq!(rows[0]["tool_name"], "orbit.codebase.related");
}

/// [ORB-38647] `orbit.automation.explain` takes `subject`, not `task_id`.
/// A `task_id` call stays refused under strict validation but names
/// `subject`, while the documented `definition`/`subject` spelling succeeds.
/// Earlier `task_id` synonyms keep priority: tools declaring `id`, `task`,
/// or `linked_task` still suggest those first.
#[test]
fn automation_explain_task_id_suggests_subject() {
    let root = tempfile::tempdir().expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    std::fs::create_dir_all(&home).expect("fixture home");
    git_repo::init(&work);
    orbit_command(&work, &home)
        .args([
            "init",
            "--non-interactive",
            "--machine-name",
            "automation-explain-hint",
            "--task-prefix",
            "AEH",
        ])
        .assert()
        .success();
    orbit_command(&work, &home)
        .args(["workspace", "init", "--name", "automation-explain-hint"])
        .assert()
        .success();

    // Without `definition`, the refusal stays `invalid_input` but names the
    // accepted forms and how to discover auto-tasks [ORB-39660].
    let output = orbit_command(&work, &home)
        .args([
            "tool",
            "run",
            "orbit.automation.explain",
            "--input",
            &json!({"subject": "AEH-1"}).to_string(),
            "--json",
        ])
        .assert()
        .failure()
        .get_output()
        .clone();
    assert!(output.stdout.is_empty(), "{output:?}");
    let error: Value = serde_json::from_slice(&output.stderr).expect("JSON tool error");
    assert_eq!(error["code"], "invalid_input", "{error}");
    let message = error["error"].as_str().expect("error string");
    for token in [
        "routine:<name>",
        "auto-task:<name>",
        "job:<name>",
        "orbit.auto_task",
        "\"list\"",
    ] {
        assert!(
            message.contains(token),
            "missing-definition hint must name {token}: {message}"
        );
    }

    // One task subject and one task-scope condition to explain.
    let created = tool_stdout_json(
        &work,
        &home,
        &[
            "orbit.task.add",
            "--input",
            &json!({
                "title": "Automation explain fixture",
                "description": "Verify task_id suggests subject",
                "complexity": "low",
                "model": "codex",
            })
            .to_string(),
        ],
    );
    let task_id = created["id"].as_str().expect("created task id").to_string();

    tool_stdout_json(
        &work,
        &home,
        &[
            "orbit.auto_task",
            "--input",
            &json!({
                "action": "add",
                "name": "explain-hint",
                "description": "condition fixture",
                "schedule": {"condition": {"scope": "task", "when": "'explain-hint' in task.tags"}},
                "template": {
                    "title": "Follow up {{subject.key}}",
                    "description": "Filed for {{subject.task.title}}",
                },
                "dedupe": "always",
                "model": "codex",
            })
            .to_string(),
        ],
    );

    // `task_id` is refused, naming `subject`.
    let input = json!({"definition": "explain-hint", "task_id": task_id.clone()}).to_string();
    let output = orbit_command(&work, &home)
        .args([
            "tool",
            "run",
            "orbit.automation.explain",
            "--input",
            &input,
            "--json",
        ])
        .assert()
        .failure()
        .get_output()
        .clone();
    assert!(output.stdout.is_empty(), "{output:?}");
    let error: Value = serde_json::from_slice(&output.stderr).expect("JSON tool error");
    assert_eq!(error["code"], "invalid_input", "{error}");
    assert_eq!(error["did_you_mean"], json!(["subject"]), "{error}");
    assert_eq!(
        error["error"], "invalid input: unknown field 'task_id' (did you mean 'subject'?)",
        "{error}"
    );

    // The documented spelling succeeds and explains the task subject.
    let explained = tool_stdout_json(
        &work,
        &home,
        &[
            "orbit.automation.explain",
            "--input",
            &json!({"definition": "explain-hint", "subject": task_id.clone()}).to_string(),
        ],
    );
    assert_eq!(explained["subject"]["key"], task_id, "{explained}");

    // Earlier synonyms keep priority over the appended `subject`.
    for (tool, input, suggestion) in [
        (
            "orbit.notice.show",
            json!({"task_id": task_id.clone()}),
            "id",
        ),
        (
            "orbit.agents.ci_failures",
            json!({"task_id": task_id.clone()}),
            "task",
        ),
        (
            "orbit.notice.list",
            json!({"task_id": task_id.clone()}),
            "linked_task",
        ),
    ] {
        let output = orbit_command(&work, &home)
            .args(["tool", "run", tool, "--input", &input.to_string(), "--json"])
            .assert()
            .failure()
            .get_output()
            .clone();
        assert!(output.stdout.is_empty(), "{tool}: {output:?}");
        let error: Value = serde_json::from_slice(&output.stderr).expect("JSON tool error");
        assert_eq!(error["code"], "invalid_input", "{tool}: {error}");
        assert_eq!(
            error["did_you_mean"],
            json!([suggestion]),
            "{tool}: {error}"
        );
        let message = error["error"].as_str().expect("error string");
        assert!(
            message.contains("'task_id'")
                && message.contains(&format!("did you mean '{suggestion}'")),
            "{tool} must keep suggesting '{suggestion}' for `task_id`: {message}"
        );
    }
}

/// `orbit.attention` accepts `workspace` as a string or array filter and
/// routes both through `RuntimeNeed::HostReadOnly`, never failing at
/// `SelectedWorkspace` bootstrap or treating a string filter differently.
#[test]
fn orbit_attention_string_workspace_routes_through_host_read_only() {
    let root = tempfile::tempdir_in(non_workspace_parent()).expect("fixture");
    let home = root.path().join("home");
    let work = root.path().join("work");
    let elsewhere = root.path().join("elsewhere");
    std::fs::create_dir_all(&home).expect("fixture home");
    std::fs::create_dir_all(&elsewhere).expect("fixture elsewhere");
    git_repo::init(&work);
    orbit_command(&work, &home)
        .args(["workspace", "init", "--name", "attention-ws"])
        .assert()
        .success();

    for (dir, selector) in [
        (&work, "missing-remote"),
        (&work, "attention-ws"),
        (&elsewhere, "missing-remote"),
    ] {
        let string_out = orbit_command(dir, &home)
            .env("ORBIT_OPERATOR", "1")
            .args([
                "tool",
                "run",
                "orbit.attention",
                "--input",
                &json!({"workspace": selector}).to_string(),
            ])
            .output()
            .expect("run orbit.attention with string workspace");
        let array_out = orbit_command(dir, &home)
            .env("ORBIT_OPERATOR", "1")
            .args([
                "tool",
                "run",
                "orbit.attention",
                "--input",
                &json!({"workspace": [selector]}).to_string(),
            ])
            .output()
            .expect("run orbit.attention with array workspace");

        assert_eq!(
            string_out.status.code(),
            array_out.status.code(),
            "string and array workspace filters must exit identically for {selector} in {}\nstring stderr: {}\narray stderr: {}",
            dir.display(),
            String::from_utf8_lossy(&string_out.stderr),
            String::from_utf8_lossy(&array_out.stderr),
        );
        if string_out.status.success() {
            let mut string_json: Value =
                serde_json::from_slice(&string_out.stdout).expect("string workspace JSON");
            let mut array_json: Value =
                serde_json::from_slice(&array_out.stdout).expect("array workspace JSON");
            for field in ["generated_at", "cursor"] {
                string_json.as_object_mut().expect("object").remove(field);
                array_json.as_object_mut().expect("object").remove(field);
            }
            assert_eq!(
                string_json,
                array_json,
                "string and array workspace filters must route identically for {selector} in {}",
                dir.display(),
            );
        } else {
            assert_eq!(
                string_out.stderr,
                array_out.stderr,
                "string and array workspace filters must report the same refusal for {selector} in {}",
                dir.display(),
            );
        }
    }
    assert!(
        !elsewhere.join(".orbit").exists(),
        "HostReadOnly attention run must not initialize an unregistered cwd"
    );
}
