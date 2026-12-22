#![allow(missing_docs)]
// Tests use unwrap/expect to keep fixture setup readable.
#![allow(clippy::expect_used, clippy::unwrap_used)]

//! `github.run.list` maps a `gh` workflow-resolution miss to invalid input.
//!
//! A `gh run list --workflow` value that matches more than one workflow, or
//! no workflow at all, means the caller did not identify a workflow. The tool
//! refuses it as invalid input with file-name guidance instead of reporting
//! an execution failure, and it never guesses a match. A non-string
//! `workflow` value is refused too, rather than dropped into an unfiltered
//! listing [ORB-18196].
//!
//! The same holds for the `created`, `commit` and `attempt` narrowing inputs of
//! the run tools.

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use serde_json::Value;
use std::path::PathBuf;

struct Lane {
    _temp: tempfile::TempDir,
    home: PathBuf,
    work: PathBuf,
    bin: PathBuf,
}

impl Lane {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("fixture tempdir");
        let home = temp.path().join("home");
        let work = temp.path().join("work");
        let bin = temp.path().join("bin");
        for dir in [&home, &work, &bin] {
            std::fs::create_dir_all(dir).expect("create fixture dir");
        }
        crate::git_repo::seal_lookup_boundary(&work);
        Self {
            _temp: temp,
            home,
            work,
            bin,
        }
    }

    /// A stand-in `gh` that reproduces the workflow-resolution failures
    /// without credentials or network: an ambiguous value, an unknown value,
    /// an unknown file name and numeric id reported as HTTP 404, and
    /// unrelated failures that must stay execution failures.
    fn install_gh(&self) {
        let script = r#"#!/bin/sh
args="$*"
case "$args" in
*"codeql.yml"*)
printf '[{"databaseId":7,"number":3,"workflowName":"codeql","displayTitle":"fixture","status":"completed","conclusion":"success","event":"push","headBranch":"main","headSha":"abc123","createdAt":"2026-10-24T00:00:00Z","startedAt":"2026-10-24T00:00:00Z","updatedAt":"2026-10-24T00:01:00Z","url":"https://example.invalid/run/7"}]\n'
exit 0
;;
*"codeql"*)
printf 'could not resolve to a unique workflow; found: codeql codeql.yml\n' >&2
exit 1
;;
*"Windows Compile Check"*)
printf 'could not find any workflows named Windows Compile Check\n' >&2
exit 1
;;
*"nonexistent.yml"*)
printf 'HTTP 404: Not Found (https://api.github.com/repos/o/r/actions/workflows/nonexistent.yml)\n' >&2
exit 1
;;
*"99999999"*)
printf 'HTTP 404: Not Found (https://api.github.com/repos/o/r/actions/workflows/99999999)\n' >&2
exit 1
;;
*"elsewhere-404"*)
printf 'HTTP 404: Not Found (https://api.github.com/repos/o/r/actions/runs/123)\n' >&2
exit 1
;;
*"boom"*)
printf 'HTTP 500: internal server error\n' >&2
exit 1
;;
*)
printf '[]\n'
exit 0
;;
esac
"#;
        self.write_gh(script);
    }

    fn write_gh(&self, script: &str) {
        let gh = self.bin.join("gh");
        std::fs::write(&gh, script).expect("write gh stub");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&gh).expect("stub metadata").permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&gh, permissions).expect("mark stub executable");
        }
    }

    /// A stand-in `gh` that records each argv and answers with no runs.
    fn install_recording_gh(&self) {
        self.write_gh("#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$0.calls\"\nprintf '[]\\n'\n");
    }

    fn gh_calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.bin.join("gh.calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn run_list(&self, input: &str) -> std::process::Output {
        self.run_tool("github.run.list", input)
    }

    fn run_tool(&self, tool: &str, input: &str) -> std::process::Output {
        let mut command = cargo_bin_cmd!("orbit");
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(&self.work)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("PATH", &self.bin)
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .args(["tool", "run", tool, "--input", input])
            .output()
            .expect("run the tool")
    }

    fn tool_list_json(&self) -> Value {
        let mut command = cargo_bin_cmd!("orbit");
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        let output = command
            .current_dir(&self.work)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("PATH", &self.bin)
            .args(["tool", "list", "--json"])
            .output()
            .expect("list tools");
        assert!(
            output.status.success(),
            "tool list must succeed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("tool list JSON")
    }
}

fn tool_error(output: &std::process::Output) -> Value {
    assert!(
        !output.status.success(),
        "the miss must fail: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty(),
        "tool errors stay on stderr: {output:?}"
    );
    serde_json::from_slice(&output.stderr).expect("JSON tool error")
}

#[test]
fn ambiguous_workflow_is_invalid_input_that_names_the_matches() {
    let lane = Lane::new();
    lane.install_gh();

    let error = tool_error(&lane.run_list(r#"{"workflow":"codeql"}"#));
    assert_eq!(error["code"], "invalid_input", "{error}");
    let message = error["error"].as_str().expect("error string");
    assert!(message.contains("invalid input:"), "{message}");
    assert!(!message.contains("execution failed"), "{message}");
    for phrase in [
        "workflow file name",
        "numeric workflow id",
        "job display name is not a workflow name",
    ] {
        assert!(
            message.to_lowercase().contains(phrase),
            "ambiguous message must tell callers {phrase} (ORB-18196): {message}"
        );
    }
    for name in ["codeql", "codeql.yml"] {
        assert!(message.contains(name), "{message}");
    }
    assert!(
        message.contains("does not choose one"),
        "the tool must not guess a match (ORB-18196): {message}"
    );
}

#[test]
fn unknown_workflow_is_invalid_input_not_an_execution_failure() {
    let lane = Lane::new();
    lane.install_gh();

    let error = tool_error(&lane.run_list(r#"{"workflow":"Windows Compile Check"}"#));
    assert_eq!(error["code"], "invalid_input", "{error}");
    let message = error["error"].as_str().expect("error string");
    assert!(message.contains("invalid input:"), "{message}");
    assert!(!message.contains("execution failed"), "{message}");
    for phrase in [
        "workflow file name",
        "numeric workflow id",
        "job display name is not a workflow name",
    ] {
        assert!(
            message.to_lowercase().contains(phrase),
            "unknown-workflow message must tell callers {phrase} (ORB-18196): {message}"
        );
    }
}

#[test]
fn unknown_workflow_file_404_is_invalid_input_not_an_execution_failure() {
    let lane = Lane::new();
    lane.install_gh();

    let error = tool_error(&lane.run_list(r#"{"workflow":"nonexistent.yml"}"#));
    assert_eq!(error["code"], "invalid_input", "{error}");
    let message = error["error"].as_str().expect("error string");
    assert!(message.contains("invalid input:"), "{message}");
    assert!(!message.contains("execution failed"), "{message}");
    for phrase in [
        "workflow file name",
        "numeric workflow id",
        "job display name is not a workflow name",
    ] {
        assert!(
            message.to_lowercase().contains(phrase),
            "404 file-name message must tell callers {phrase} (ORB-18223): {message}"
        );
    }
    assert!(message.contains("nonexistent.yml"), "{message}");
}

#[test]
fn unknown_workflow_id_404_is_invalid_input_not_an_execution_failure() {
    let lane = Lane::new();
    lane.install_gh();

    let error = tool_error(&lane.run_list(r#"{"workflow":"99999999"}"#));
    assert_eq!(error["code"], "invalid_input", "{error}");
    let message = error["error"].as_str().expect("error string");
    assert!(message.contains("invalid input:"), "{message}");
    assert!(!message.contains("execution failed"), "{message}");
    for phrase in [
        "workflow file name",
        "numeric workflow id",
        "job display name is not a workflow name",
    ] {
        assert!(
            message.to_lowercase().contains(phrase),
            "404 numeric-id message must tell callers {phrase} (ORB-18223): {message}"
        );
    }
    assert!(message.contains("99999999"), "{message}");
}

#[test]
fn workflow_404_outside_workflows_url_stays_an_execution_failure() {
    let lane = Lane::new();
    lane.install_gh();

    let error = tool_error(&lane.run_list(r#"{"workflow":"elsewhere-404"}"#));
    assert_eq!(error["code"], "execution_failed", "{error}");
    let message = error["error"].as_str().expect("error string");
    assert!(message.contains("execution failed:"), "{message}");
    assert!(
        message.contains("gh run list failed:"),
        "a 404 outside actions/workflows/ keeps the shared execution-error path (ORB-18223): {message}"
    );
    assert!(!message.contains("invalid input:"), "{message}");
}

#[test]
fn unrelated_gh_failure_stays_an_execution_failure() {
    let lane = Lane::new();
    lane.install_gh();

    let error = tool_error(&lane.run_list(r#"{"workflow":"boom"}"#));
    assert_eq!(error["code"], "execution_failed", "{error}");
    let message = error["error"].as_str().expect("error string");
    assert!(message.contains("execution failed:"), "{message}");
    assert!(
        message.contains("gh run list failed:"),
        "other failures keep the shared execution-error path: {message}"
    );
    assert!(!message.contains("invalid input:"), "{message}");
}

#[test]
fn workflow_parameter_points_at_file_names_not_job_names() {
    let lane = Lane::new();
    lane.install_gh();

    let listed = lane.tool_list_json();
    let tool = listed
        .as_array()
        .expect("tool list array")
        .iter()
        .find(|tool| tool["name"] == "github.run.list")
        .expect("github.run.list is listed");
    let workflow = tool["parameters"]
        .as_array()
        .expect("parameters array")
        .iter()
        .find(|param| param["name"] == "workflow")
        .expect("workflow parameter");
    let description = workflow["description"].as_str().expect("description");
    for phrase in [
        "workflow file name",
        "numeric workflow id",
        "job display name",
    ] {
        assert!(
            description.to_lowercase().contains(phrase),
            "workflow description must tell callers {phrase} (ORB-18196): {description}"
        );
    }
    assert!(
        description.to_lowercase().contains("not accepted")
            || description.to_lowercase().contains("not a workflow"),
        "workflow description must say a job name is not accepted (ORB-18196): {description}"
    );
}

#[test]
fn numeric_workflow_is_refused_instead_of_listing_every_run() {
    let lane = Lane::new();
    lane.install_gh();

    // A JSON number used to be dropped from the `gh` arguments, so the call
    // listed every run with exit 0 (ORB-18196).
    let error = tool_error(&lane.run_list(r#"{"workflow":12345}"#));
    assert_eq!(error["code"], "invalid_input", "{error}");
    let message = error["error"].as_str().expect("error string");
    assert!(message.contains("invalid input:"), "{message}");
}

#[test]
fn date_commit_and_attempt_reach_gh_beside_the_existing_inputs() {
    let lane = Lane::new();
    lane.install_recording_gh();

    for (tool, input) in [
        ("github.run.list", r#"{"branch":"main"}"#),
        (
            "github.run.list",
            r#"{"branch":"main","created":">=2026-01-01","commit":"abc123"}"#,
        ),
        ("github.run.view", r#"{"run":"7"}"#),
        ("github.run.view", r#"{"run":"7","attempt":2}"#),
    ] {
        let output = lane.run_tool(tool, input);
        assert!(output.status.success(), "{tool} {input}: {output:?}");
    }

    // The quota guard also probes `gh api rate_limit`.
    let mut calls = lane.gh_calls();
    calls.retain(|call| call.starts_with("run "));
    assert_eq!(calls.len(), 4, "{calls:?}");
    assert!(
        calls[0].starts_with("run list --branch main --limit 20 --json "),
        "{calls:?}"
    );
    assert!(
        calls[1].starts_with(
            "run list --branch main --created >=2026-01-01 --commit abc123 --limit 20 --json "
        ),
        "{calls:?}"
    );
    assert!(calls[2].starts_with("run view 7 --json "), "{calls:?}");
    assert!(
        calls[3].starts_with("run view 7 --attempt 2 --json "),
        "{calls:?}"
    );
}

#[test]
fn invalid_narrowing_inputs_are_refused_before_gh_runs() {
    let lane = Lane::new();
    lane.install_recording_gh();

    let mut cases = Vec::new();
    for key in ["created", "commit"] {
        for value in ["20260101", "true", r#"["a"]"#, r#""--web""#] {
            cases.push(("github.run.list", format!(r#"{{"{key}":{value}}}"#)));
        }
    }
    for tool in ["github.run.view", "github.run.logs"] {
        for value in ["0", "-1", "1.5", "true", r#""-1""#, r#""latest""#] {
            cases.push((tool, format!(r#"{{"run":"7","attempt":{value}}}"#)));
        }
    }
    for (tool, input) in cases {
        let error = tool_error(&lane.run_tool(tool, &input));
        assert_eq!(error["code"], "invalid_input", "{tool} {input}: {error}");
    }
    assert!(lane.gh_calls().is_empty(), "{:?}", lane.gh_calls());
}
