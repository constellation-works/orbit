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
//! the run tools. A `gh` base-repository refusal without `repo` is likewise
//! invalid input, naming the directory `gh` ran in (ORB-45097). Each
//! repo-optional command prints that refusal in its own shape. A checkout
//! with no git remotes at all refuses with `no git remotes found` instead of
//! the configured-non-GitHub-remote sentence, in the same per-command shapes
//! (ORB-45131). A `gh run` prefix around a network, credential or quota
//! failure is not that refusal and keeps the original execution or throttle
//! error.

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use serde_json::Value;
use std::path::PathBuf;

/// The sentence every `gh` command prints when no git remote points at a known
/// GitHub host. Real `gh` wraps the login advice in backticks.
const NO_GITHUB_REMOTE: &str = concat!(
    "none of the git remotes configured for this repository point to a known GitHub host. ",
    "To tell gh about a new GitHub host, please use `gh auth login`"
);

/// The cause every `gh` command prints when the checkout has no git remotes
/// at all, in the same per-command wrappers as [`NO_GITHUB_REMOTE`].
const NO_GIT_REMOTES: &str = "no git remotes found";

/// Repo-optional tools and the input that reaches `gh` with `repo` omitted.
const REPO_OPTIONAL_TOOLS: &[(&str, &str)] = &[
    ("github.run.list", "{}"),
    ("github.run.view", r#"{"run":"7"}"#),
    ("github.run.logs", r#"{"run":"7"}"#),
    ("github.pr.list", "{}"),
    ("github.pr.state", r#"{"number":"3"}"#),
    ("github.pr.delivery", r#"{"number":"3"}"#),
    ("github.ref.checks", r#"{"branch":"main"}"#),
    ("github.tag.list", "{}"),
];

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

    /// A stand-in `gh` that refuses every read with one stderr line, while
    /// answering the quota guard's rate-limit probe so admission proceeds.
    fn install_refusing_gh(&self, refusal: &str) {
        let script = r##"#!/bin/sh
args="$*"
case "$args" in
*rate_limit*)
printf '{"resources":{"core":{"limit":5000,"remaining":4999,"reset":4102444800},"graphql":{"limit":5000,"remaining":4999,"reset":4102444800},"search":{"limit":30,"remaining":30,"reset":4102444800},"integration_manifest":{"limit":5000,"remaining":5000,"reset":4102444800},"code_scanning_upload":{"limit":500,"remaining":500,"reset":4102444800}}}\n'
exit 0
;;
*)
printf '%s\n' __QUOTED_REFUSAL__ >&2
exit 1
;;
esac
"##
        .replace("__QUOTED_REFUSAL__", &shell_single_quoted(refusal));
        self.write_gh(&script);
    }

    /// Like [`Self::install_refusing_gh`], but only `gh run list` and `gh run view`
    /// print `refusal`. Other commands, including the log tool's metadata read,
    /// fail with a non-throttle 404 so a rate-limit answer on the run command is
    /// the error the tool returns instead of a later local-quota refusal.
    fn install_run_command_refusal(&self, refusal: &str) {
        let script = r##"#!/bin/sh
args="$*"
case "$args" in
*rate_limit*)
printf '{"resources":{"core":{"limit":5000,"remaining":4999,"reset":4102444800},"graphql":{"limit":5000,"remaining":4999,"reset":4102444800},"search":{"limit":30,"remaining":30,"reset":4102444800},"integration_manifest":{"limit":5000,"remaining":5000,"reset":4102444800},"code_scanning_upload":{"limit":500,"remaining":500,"reset":4102444800}}}\n'
exit 0
;;
*"run list"*|*"run view"*)
printf '%s\n' __QUOTED_REFUSAL__ >&2
exit 1
;;
*)
printf 'HTTP 404: Not Found (https://api.github.com/repos/o/r)\n' >&2
exit 1
;;
esac
"##
        .replace("__QUOTED_REFUSAL__", &shell_single_quoted(refusal));
        self.write_gh(&script);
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

/// The stderr `gh` 2.108 prints for `tool` when the checkout has no git remotes.
fn no_remotes_stderr(tool: &str) -> String {
    match tool {
        "github.pr.list" | "github.pr.state" => NO_GIT_REMOTES.to_string(),
        "github.tag.list" => format!("unable to expand placeholder in path: {NO_GIT_REMOTES}"),
        "github.ref.checks" | "github.pr.delivery" => {
            format!("error parsing \"owner\" value: {NO_GIT_REMOTES}")
        }
        "github.run.list" | "github.run.view" | "github.run.logs" => {
            format!("failed to determine base repo: {NO_GIT_REMOTES}")
        }
        other => panic!("no zero-remotes stderr shape for {other}"),
    }
}

/// The stderr `gh` 2.108 prints for `tool` when the checkout has no GitHub remote.
fn non_github_remote_stderr(tool: &str) -> String {
    match tool {
        "github.pr.list" | "github.pr.state" => NO_GITHUB_REMOTE.to_string(),
        "github.tag.list" => format!("unable to expand placeholder in path: {NO_GITHUB_REMOTE}"),
        "github.ref.checks" | "github.pr.delivery" => {
            format!("error parsing \"owner\" value: {NO_GITHUB_REMOTE}")
        }
        "github.run.list" | "github.run.view" | "github.run.logs" => {
            format!("failed to determine base repo: {NO_GITHUB_REMOTE}")
        }
        other => panic!("no non-GitHub-remote stderr shape for {other}"),
    }
}

/// A POSIX single-quoted word. Backticks, double quotes and `$` stay literal,
/// which the refusal text needs.
fn shell_single_quoted(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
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

fn assert_base_repo_invalid_input(lane: &Lane, output: &std::process::Output) -> String {
    let error = tool_error(output);
    assert_eq!(error["code"], "invalid_input", "{error}");
    let message = error["error"].as_str().expect("error string").to_string();
    assert!(message.contains("invalid input:"), "{message}");
    assert!(!message.contains("execution failed"), "{message}");
    assert!(
        message.contains(&lane.work.to_string_lossy().into_owned()),
        "message must name the directory gh ran in: {message}"
    );
    assert!(
        message.contains("repo") && message.contains("owner/name"),
        "message must tell the caller to pass `repo` as owner/name: {message}"
    );
    assert!(
        !message.contains("gh auth login"),
        "message must not advise gh auth login: {message}"
    );
    message
}

#[test]
fn base_repo_refusal_uses_each_commands_real_non_github_remote_stderr() {
    let lane = Lane::new();
    for (tool, input) in REPO_OPTIONAL_TOOLS {
        lane.install_refusing_gh(&non_github_remote_stderr(tool));
        assert_base_repo_invalid_input(&lane, &lane.run_tool(tool, input));
    }
}

#[test]
fn base_repo_refusal_uses_each_commands_real_zero_remotes_stderr() {
    let lane = Lane::new();
    for (tool, input) in REPO_OPTIONAL_TOOLS {
        lane.install_refusing_gh(&no_remotes_stderr(tool));
        assert_base_repo_invalid_input(&lane, &lane.run_tool(tool, input));
    }
}

/// With both `job` and `attempt`, the first `gh` call is the job-membership
/// metadata read, so its refusal is the one the tool must recognize.
#[test]
fn run_logs_with_job_and_attempt_reports_the_base_repo_refusal() {
    let lane = Lane::new();
    for cause in [NO_GITHUB_REMOTE, NO_GIT_REMOTES] {
        lane.install_refusing_gh(&format!("unable to expand placeholder in path: {cause}"));
        assert_base_repo_invalid_input(
            &lane,
            &lane.run_tool("github.run.logs", r#"{"run":"7","job":"42","attempt":1}"#),
        );
    }
}

#[test]
fn run_logs_with_job_and_attempt_keeps_other_metadata_failures() {
    let lane = Lane::new();
    let not_found = "HTTP 404: Not Found";
    let refusal = format!("unable to expand placeholder in path: {NO_GITHUB_REMOTE}");
    for (stderr, input) in [
        (not_found, r#"{"run":"7","job":"42","attempt":1}"#),
        (
            refusal.as_str(),
            r#"{"repo":"owner/name","run":"7","job":"42","attempt":1}"#,
        ),
    ] {
        lane.install_refusing_gh(stderr);
        let error = tool_error(&lane.run_tool("github.run.logs", input));
        assert_eq!(error["code"], "execution_failed", "{input}: {error}");
        let message = error["error"].as_str().expect("error string");
        assert!(
            message.contains("could not verify that job 42 belongs to attempt 1 of run 7"),
            "{input}: {message}"
        );
        assert!(
            message.contains(stderr),
            "{input} must keep gh's cause: {message}"
        );
    }
}

/// Without both `job` and `attempt`, the metadata read only probes the log
/// cache: its failure is dropped and the plain log read's own error surfaces.
#[test]
fn run_logs_cache_probe_failure_falls_back_to_the_plain_read() {
    let lane = Lane::new();
    lane.install_run_command_refusal("HTTP 410: log expired");
    for input in [r#"{"run":"7"}"#, r#"{"run":"7","job":"42"}"#] {
        let error = tool_error(&lane.run_tool("github.run.logs", input));
        assert_eq!(error["code"], "execution_failed", "{input}: {error}");
        let message = error["error"].as_str().expect("error string");
        assert!(
            message.contains("gh run view --log failed: HTTP 410: log expired"),
            "{input}: {message}"
        );
    }
}

#[test]
fn zero_remotes_with_explicit_repo_stays_an_execution_failure() {
    let lane = Lane::new();
    let refusal = no_remotes_stderr("github.run.list");
    lane.install_refusing_gh(&refusal);

    let error = tool_error(&lane.run_tool("github.run.list", r#"{"repo":"owner/name"}"#));
    assert_eq!(error["code"], "execution_failed", "{error}");
    let message = error["error"].as_str().expect("error string");
    assert!(
        message.contains("failed to determine base repo"),
        "an explicit repo keeps gh's own failure text: {message}"
    );
    assert!(
        message.contains(NO_GIT_REMOTES),
        "an explicit repo keeps gh's zero-remotes cause: {message}"
    );
    assert!(!message.contains("invalid input:"), "{message}");
}

#[test]
fn base_repo_refusal_with_explicit_repo_stays_an_execution_failure() {
    let lane = Lane::new();
    let refusal = non_github_remote_stderr("github.run.list");
    lane.install_refusing_gh(&refusal);

    let error = tool_error(&lane.run_tool("github.run.list", r#"{"repo":"owner/name"}"#));
    assert_eq!(error["code"], "execution_failed", "{error}");
    let message = error["error"].as_str().expect("error string");
    assert!(
        message.contains("failed to determine base repo"),
        "an explicit repo keeps gh's own failure text: {message}"
    );
    assert!(!message.contains("invalid input:"), "{message}");
}

#[test]
fn wrapped_base_repo_prefix_keeps_non_remote_failures() {
    let cases = [
        (
            "network",
            concat!(
                "failed to determine base repo: Post \"https://api.github.com/graphql\": ",
                "proxyconnect tcp: dial tcp 127.0.0.1:1: connect: connection refused"
            ),
            "proxyconnect tcp",
        ),
        (
            "unauthorized",
            "failed to determine base repo: HTTP 401: Bad credentials (https://api.github.com/graphql)",
            "Bad credentials",
        ),
        (
            "rate limit",
            "failed to determine base repo: GraphQL: API rate limit already exceeded for user ID 270255973.",
            "API rate limit already exceeded",
        ),
    ];
    for (tool, input) in [
        ("github.run.list", "{}"),
        ("github.run.view", r#"{"run":"7"}"#),
        ("github.run.logs", r#"{"run":"7"}"#),
    ] {
        for (label, stderr, needle) in cases {
            let lane = Lane::new();
            // `github.run.logs` reads run metadata before the log. A rate-limit
            // answer on that read is discarded, then the host quota guard
            // refuses the log read. The run command itself must carry the
            // wrapped failure so the tool reports gh's text.
            if tool == "github.run.logs" {
                lane.install_run_command_refusal(stderr);
            } else {
                lane.install_refusing_gh(stderr);
            }
            let error = tool_error(&lane.run_tool(tool, input));
            assert_eq!(
                error["code"], "execution_failed",
                "{tool} {label} must keep the original failure: {error}"
            );
            let message = error["error"].as_str().expect("error string");
            assert!(
                message.contains(needle),
                "{tool} {label} must keep gh's diagnostic: {message}"
            );
            assert!(
                message.contains("failed to determine base repo"),
                "{tool} {label}: {message}"
            );
            assert!(
                !message.contains("invalid input:"),
                "{tool} {label}: {message}"
            );
            assert!(
                !message.contains("none of its git remotes point to a known GitHub host"),
                "{tool} {label} must not be remapped to the missing-remote error: {message}"
            );
        }
    }
}

#[test]
fn run_logs_keeps_a_typed_throttle_that_also_names_the_remote_refusal() {
    let lane = Lane::new();
    let stderr = format!(
        "{}\nGraphQL: API rate limit already exceeded for user ID 270255973.",
        non_github_remote_stderr("github.run.logs")
    );
    lane.install_run_command_refusal(&stderr);

    let error = tool_error(&lane.run_tool("github.run.logs", r#"{"run":"7"}"#));
    assert_eq!(error["code"], "execution_failed", "{error}");
    let message = error["error"].as_str().expect("error string");
    assert!(
        message.contains("API rate limit already exceeded"),
        "a typed throttle must keep its diagnostic: {message}"
    );
    assert!(
        !message.contains("invalid input:"),
        "a typed throttle must not be rewritten as invalid input: {message}"
    );
}

#[test]
fn missing_login_advice_stays_an_execution_failure() {
    let lane = Lane::new();
    lane.install_refusing_gh("To get started with GitHub CLI, please run:  gh auth login");

    let error = tool_error(&lane.run_tool("github.run.list", "{}"));
    assert_eq!(error["code"], "execution_failed", "{error}");
    let message = error["error"].as_str().expect("error string");
    assert!(
        message.contains("gh auth login"),
        "a missing login still advises the login step: {message}"
    );
    assert!(!message.contains("invalid input:"), "{message}");
}

#[test]
fn quota_throttle_text_stays_an_execution_failure() {
    let lane = Lane::new();
    lane.install_refusing_gh("GraphQL: API rate limit already exceeded for user ID 270255973.");

    let error = tool_error(&lane.run_tool("github.run.list", "{}"));
    assert_eq!(error["code"], "execution_failed", "{error}");
    let message = error["error"].as_str().expect("error string");
    assert!(
        message.contains("API rate limit already exceeded"),
        "a quota answer keeps gh's text for the throttle path: {message}"
    );
    assert!(!message.contains("invalid input:"), "{message}");
}
