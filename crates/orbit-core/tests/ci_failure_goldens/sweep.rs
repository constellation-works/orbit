//! Whole CI-failure sweeps: host-owned collection through a substitute `gh`,
//! then filing, against a workspace whose `origin` is a local bare remote.
//!
//! `PATH` is process-global, so each test body re-runs in an isolated child of
//! this binary with the substitute first on `PATH`. The substitute answers
//! from files the child writes under `$HOME/gh-state` (the substitute runs under a
//! cleared environment, so `HOME` is the only channel); the child also gets
//! `ORBIT_FAKE_GH_STATE` pointing there for its own use.

use chrono::{DateTime, Duration, Utc};
use orbit_core::app::audit::audit_failure_incidents;
use orbit_core::app::run::write_run_state;
use orbit_core::app::task;
use orbit_core::runtime::{Run, with_ci_failure_time};
use orbit_core::test_support::{
    EngineHost, ci_sweep_resolution, has_ci_sweep_resolution, refuse_resolved_ci_repair,
};
use orbit_engine::Dispatch;
use orbit_engine::RunLifecycle;
use orbit_tools::ToolContext;
use orbit_types::task::{
    Task, TaskArtifact, TaskEventRowV2, TaskRelation, TaskRelationType, TaskStatus,
};
use orbit_types::telemetry::incident::FailureIncidentQuery;
use orbit_types::workflow::{JobRun, PipelineState};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

use super::{
    CI_FAILURE_KEY_TAG_PREFIX, CiFailureIdentity, CiFailureSource, NO_DIAGNOSTIC_LOG,
    TaskAddParams, TaskDecision, add_task, add_titled, assert_filed, comments, evidence_input,
    failure, file, file_input, file_one, filed_id, filed_key, get_task, history, isolated,
    operator_commits, patch_task, record_landing, sandbox_at, set_status, sha, task_status,
    with_job,
};

/// Re-run the enclosing test, named `name`, in an isolated child and return
/// from the parent. The child runs the body.
macro_rules! isolate {
    ($name:literal) => {
        if !isolated(concat!("sweep::", $name)) {
            return;
        }
    };
}

/// [`isolate!`] with the substitute `gh` first on the child's `PATH`.
macro_rules! isolate_with_fake_gh {
    ($name:literal) => {
        if !isolated_with_fake_gh(concat!("sweep::", $name)) {
            return;
        }
    };
}

/// Assert each `"dotted.path" => value` holds in `out`, naming `case` on failure.
macro_rules! assert_fields {
    ($case:expr, $out:expr, $($path:literal => $want:expr),+ $(,)?) => {
        $(assert_eq!(at($out, $path), &json!($want), "{}: {}: {:#}", $case, $path, $out);)+
    };
}

const CHILD_ENV: &str = "ORBIT_TEST_CI_SWEEP_CHILD";

const STATE_ENV: &str = "ORBIT_FAKE_GH_STATE";

const FAKE_GH: &str = r#"#!/bin/sh
set -eu
# gh runs under a cleared environment: only HOME reaches it.
state=$HOME/gh-state
printf '%s\n' "$*" >> "$state/calls"
# `rate-limited` holds a reset epoch: every API read is GitHub's primary
# rate-limit answer until the test removes it.
if [ "$1" != auth ] && [ -f "$state/rate-limited" ]; then
  echo "HTTP 403: API rate limit exceeded for user ID 270255973." >&2
  printf 'X-RateLimit-Remaining: 0\nX-RateLimit-Reset: %s\n' "$(cat "$state/rate-limited")" >&2
  exit 1
fi
case "$1 ${2:-}" in
  "auth status") exit 0 ;;
  "repo view") cat "$state/repo.json" ;;
  "pr list") printf '[]\n' ;;
  "run list") cat "$state/runs.json" ;;
  "run view")
    case "$*" in
      *--log*) cat "$state/run-$3.log" ;;
      *) cat "$state/run-$3.json" ;;
    esac
    ;;
  "api --method") printf '{"jobs":[]}\n' ;;
  *)
    echo "fake gh: unsupported call: $*" >&2
    exit 2
    ;;
esac
"#;

pub(crate) const JOB_NAME: &str = "Check / Clippy / Test";

pub(crate) const FAILED_STEP: &str = "Test";

const DECLARED_DOWNLOAD_CONFIG: &str = "[workflow]\nci_infrastructure_signatures = \
     [\"ci-download: outcome=failed class=transient\"]\n";

const DOWNLOAD_SIGNATURE: &str = "ci-download: outcome=failed class=transient";

const DOWNLOAD_LINE: &str =
    "ci-download: outcome=failed class=transient attempts=9 total_seconds=57.1 budget_seconds=60.0";

/// The timestamp gh stamps on a display line, and its second-resolution form.
const GH_TIME: &str = "2026-10-10T06:37:01.0000000Z";

const PLAIN_TIME: &str = "2026-10-10T06:37:01Z";

/// Job-log lines that recur across scenarios; `{checkout}` is the workspace head.
const CHECKOUT: &str = "HEAD is now at {checkout} Merge into agent-main";

const EXIT_101: &str = "##[error]Process completed with exit code 101.";

const EXIT_1: &str = "##[error]Process completed with exit code 1.";

const ASSERT_FAILED: &str = "assertion `left == right` failed";

/// The merge commit the helper checkout lands, distinct from any workspace head
/// these tests build.
const HELPER_MERGE_COMMIT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

const HELPER_MERGE_PARENT: &str = "cccccccccccccccccccccccccccccccccccccccc";

const RESOLUTION_CONFIG: &str = "[workflow]\nbase_branch = \"agent-main\"\n";

const COVERAGE_RUN: u64 = 48_666_297_911;

/// A workspace whose `origin` holds `agent-main` and `main` at one commit.
pub(crate) struct Workspace {
    _root: TempDir,
    pub(crate) repo: PathBuf,
    pub(crate) head: String,
    pub(crate) runtime: Run,
    pub(crate) state: PathBuf,
    runs: Vec<Value>,
}

impl Workspace {
    pub(crate) fn new() -> Self {
        Self::with_config("")
    }

    pub(crate) fn with_config(config: &str) -> Self {
        Self::open(config, false)
    }

    /// Golden collection copies one migrated store instead of migrating again.
    pub(crate) fn seeded() -> Self {
        Self::open("", true)
    }

    fn open(config: &str, seeded: bool) -> Self {
        let root = TempDir::new().unwrap();
        let global = root.path().join("home/.orbit");
        let repo = root.path().join("repo");
        let origin = root.path().join("origin.git");
        std::fs::create_dir_all(&global).unwrap();
        if seeded {
            super::seed_migrated_store(&global);
        }
        std::fs::create_dir_all(repo.join(".orbit")).unwrap();
        std::fs::create_dir_all(&origin).unwrap();
        std::fs::write(repo.join(".orbit/config.toml"), config).unwrap();
        let head = super::commit_chain(&repo, 1).remove(0);
        git(&origin, &["init", "-q", "--bare"]);
        git(
            &repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(
            &repo,
            &[
                "push",
                "-q",
                "origin",
                "HEAD:refs/heads/agent-main",
                "HEAD:refs/heads/main",
            ],
        );
        let runtime = orbit_core::composition::from_roots(&global, &repo.join(".orbit")).unwrap();
        let state = PathBuf::from(std::env::var_os(STATE_ENV).expect("fake gh state"));
        write_json(
            &state.join("repo.json"),
            &json!({"name": "orbit", "nameWithOwner": "acme/orbit",
                    "defaultBranchRef": {"name": "main"}}),
        );
        Self {
            _root: root,
            repo,
            head,
            runtime,
            state,
            runs: Vec::new(),
        }
    }

    /// One scheduled sweep: a fresh job run identity, collection, then filing.
    pub(crate) fn sweep(&self) -> (Value, Result<Value, String>) {
        let job_run = self.new_job_run();
        let collected = orbit_engine::execute_deterministic_action(
            &EngineHost::new(&self.runtime),
            "collect_ci_evidence",
            &json!({}),
            &json!({
                "workspace_path": self.repo,
                "integration_branch": "agent-main",
                "max_investigated_runs": 6,
                "investigation_cursor": 0,
                "job_run_id": job_run.run_id,
            }),
            false,
            &HashMap::new(),
            None,
        )
        .expect("collect CI evidence");
        let evidence = collected["ci_evidence"].clone();
        let filed = EngineHost::new(&self.runtime)
            .run_deterministic(
                "file_ci_failure_tasks",
                &json!({}),
                // The activity dispatcher adds the run identity in production.
                &json!({"ci_evidence": evidence, "job_run_id": job_run.run_id}),
                ToolContext::default(),
            )
            .map_err(|error| error.to_string());
        self.record_sweep(job_run, collected, filed.as_ref().ok());
        (evidence, filed)
    }

    /// A fresh scheduled-sweep job run identity.
    fn new_job_run(&self) -> JobRun {
        let input = json!({"integration_branch": "agent-main"});
        EngineHost::new(&self.runtime)
            .insert_job_run(
                "ci_failure_sweep_pipeline",
                1,
                Utc::now(),
                Some(input),
                None,
            )
            .unwrap()
    }

    /// Persist a sweep's collected evidence, and its filing, as the job run's state.
    fn record_sweep(&self, job_run: JobRun, collected: Value, filed: Option<&Value>) {
        let input = job_run.input.unwrap();
        let mut state = PipelineState::new(job_run.run_id.clone(), job_run.job_id, input);
        state.record_pipeline_output("collect", collected);
        if let Some(output) = filed {
            state.record_pipeline_output("file", output.clone());
        }
        write_run_state(self.runtime.stored(), &job_run.run_id, &state).unwrap();
    }

    /// Publish one more completed red push run of `CI` on agent-main whose
    /// single failed job serves `log` for every log read.
    pub(crate) fn push_red_run(&mut self, run_id: u64, job_id: u64, log: &str) {
        let head = self.head.clone();
        self.publish_red_run("agent-main", "push", &head, run_id, &[job_id], log);
    }

    /// Push `branch` to origin at the workspace head and publish a red
    /// pull-request run on it.
    fn push_branch_run(&mut self, branch: &str, run_id: u64, job_ids: &[u64], log: &str) {
        let refspec = format!("HEAD:refs/heads/{branch}");
        git(&self.repo, &["push", "-q", "origin", &refspec]);
        let head = self.head.clone();
        self.publish_red_run(branch, "pull_request", &head, run_id, job_ids, log);
    }

    /// GitHub's dependency updater has neither a repository checkout nor a
    /// bindable repository diagnostic, even when its job exits unsuccessfully.
    fn dependabot_update(&mut self, run_id: u64, status: &str, branch: &str) {
        let run = json!({
            "databaseId": run_id, "workflowName": "Dependabot Updates",
            "displayTitle": "cargo in /desktop for glib - Update #1",
            "status": status, "conclusion": if status == "completed" { json!("failure") } else { Value::Null },
            "event": "dynamic", "headBranch": branch, "headSha": self.head,
            "createdAt": "2026-10-10T07:00:00Z", "updatedAt": "2026-10-10T07:01:00Z",
            "url": format!("https://github.com/acme/orbit/actions/runs/{run_id}"),
        });
        let mut view = run.clone();
        view["jobs"] = json!([{
            "databaseId": run_id * 10, "name": "Dependabot", "status": "completed",
            "conclusion": "failure", "steps": [
                {"number": 1, "name": "Update dependencies", "status": "completed", "conclusion": "failure"}
            ],
        }]);
        let log = "Dependabot\tUpdate dependencies\tsecurity_update_not_possible\n";
        self.store_run(run, &view, log);
    }

    /// Serve `run` as the newest run, with its `view` and `log`.
    fn store_run(&mut self, run: Value, view: &Value, log: &str) {
        let id = &run["databaseId"];
        write_json(&self.state.join(format!("run-{id}.json")), view);
        std::fs::write(self.state.join(format!("run-{id}.log")), log).unwrap();
        self.runs.insert(0, run);
        write_json(&self.state.join("runs.json"), &json!(self.runs));
    }

    /// Publish a completed red `CI` run, newer than every earlier one, whose
    /// failed jobs each serve `log` for every log read.
    fn publish_red_run(
        &mut self,
        branch: &str,
        event: &str,
        head_sha: &str,
        run_id: u64,
        job_ids: &[u64],
        log: &str,
    ) {
        let created_at = format!("2026-10-10T06:{:02}:00Z", self.runs.len() % 60);
        let url = format!("https://github.com/acme/orbit/actions/runs/{run_id}");
        let run = json!({
            "databaseId": run_id, "number": run_id, "workflowName": "CI",
            "displayTitle": format!("CI on {branch}"), "status": "completed",
            "conclusion": "failure", "event": event, "headBranch": branch,
            "headSha": head_sha, "createdAt": created_at, "startedAt": created_at,
            "updatedAt": created_at, "url": url,
        });
        let mut view = run.clone();
        view["jobs"] = job_ids
            .iter()
            .enumerate()
            .map(|(index, job_id)| {
                let name = match index {
                    0 => JOB_NAME.to_string(),
                    _ => format!("{JOB_NAME} {index}"),
                };
                json!({
                    "databaseId": job_id, "name": name,
                    "status": "completed", "conclusion": "failure",
                    "startedAt": created_at, "completedAt": created_at,
                    "steps": [
                        {"number": 1, "name": "Set up job", "status": "completed", "conclusion": "success"},
                        {"number": 2, "name": "Run actions/checkout@v4", "status": "completed", "conclusion": "success"},
                        {"number": 3, "name": FAILED_STEP, "status": "completed", "conclusion": "failure"},
                    ],
                })
            })
            .collect();
        self.store_run(run, &view, &log.replace("{checkout}", &self.head));
    }

    fn push_job_result(&mut self, run_id: u64, conclusion: &str) {
        self.push_red_run(run_id, run_id * 10, "");
        self.runs[0]["conclusion"] = json!("success");
        write_json(&self.state.join("runs.json"), &json!(self.runs));
        let path = self.state.join(format!("run-{run_id}.json"));
        let mut view: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        view["conclusion"] = json!("success");
        view["jobs"][0]["conclusion"] = json!(conclusion);
        view["jobs"][0]["steps"][2]["conclusion"] = json!(conclusion);
        write_json(&path, &view);
    }
}

/// Where a run's `created_at` falls, in seconds from its Done owner's `updated_at`.
enum Created {
    After(i64),
    Missing,
    Raw(&'static str),
}

/// Run `test` in a child whose `PATH` starts with the substitute `gh`.
/// Returns true inside that child.
pub(crate) fn isolated_with_fake_gh(test: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;

    if std::env::var_os(CHILD_ENV).is_some() {
        return true;
    }
    let sandbox = TempDir::new().unwrap();
    let bin = sandbox.path().join("bin");
    let state = sandbox.path().join("gh-state");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    let gh = bin.join("gh");
    std::fs::write(&gh, FAKE_GH).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let primer = TempDir::new().unwrap();
    std::fs::create_dir_all(primer.path().join("gh-state")).unwrap();
    orbit_common::test_env::prime_executable(
        std::process::Command::new(&gh)
            .args(["auth", "status"])
            .env("HOME", primer.path()),
    );
    let mut path = vec![bin];
    path.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    orbit_common::test_env::clear_inherited_authority(|key| {
        command.env_remove(key);
    });
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy();
        if name.starts_with("GIT_") || name.starts_with("GH_") {
            command.env_remove(name.as_ref());
        }
    }
    command
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(CHILD_ENV, "1")
        .env(STATE_ENV, &state)
        .env("PATH", std::env::join_paths(path).unwrap())
        .env_remove("GITHUB_TOKEN")
        .env_remove("GITHUB_ENTERPRISE_TOKEN")
        .env("HOME", sandbox.path())
        .env("USERPROFILE", sandbox.path())
        .current_dir(sandbox.path());
    let logs = TempDir::new().unwrap();
    let output = orbit_common::test_env::run_child_test(&mut command, test, logs.path());
    orbit_common::test_env::assert_child_test_passed(
        test,
        output.status,
        output.stdout,
        output.stderr,
    );
    false
}

fn write_json(path: &Path, value: &Value) {
    std::fs::write(path, serde_json::to_string(value).unwrap()).unwrap();
}

fn git(dir: &Path, args: &[&str]) {
    let mut command = crate::git_test_support::command();
    let output = command.args(args).current_dir(dir).output().unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
}

/// One gh display line for the failing job, which gh could not attribute to
/// a step.
pub(crate) fn unattributed(payload: &str) -> String {
    format!("{JOB_NAME}\tUNKNOWN STEP\t{GH_TIME} {payload}\n")
}

/// One gh display line of `step` carrying `payload`.
fn gh_line(step: &str, payload: &str) -> String {
    format!("{JOB_NAME}\t{step}\t{GH_TIME} {payload}\n")
}

/// A job log of `lines` on the failing step, each stamped with `time`.
fn log_of<S: AsRef<str>>(time: &str, lines: &[S]) -> String {
    lines
        .iter()
        .map(|line| format!("{JOB_NAME}\t{FAILED_STEP}\t{time} {}\n", line.as_ref()))
        .collect()
}

fn ci_log<S: AsRef<str>>(lines: &[S]) -> String {
    log_of(GH_TIME, lines)
}

/// A job log whose `test` panics with a failed assertion, after the checkout
/// line when `with_checkout` is set.
fn panicked_log(test: &str, with_checkout: bool) -> String {
    let panicked = format!("thread '{test}' panicked at src/lib.rs:9:5:");
    let body = [
        "##[group]Run cargo test",
        "##[endgroup]",
        &panicked,
        ASSERT_FAILED,
        "error: test failed",
        EXIT_101,
    ];
    let checkout: &[&str] = if with_checkout { &[CHECKOUT] } else { &[] };
    ci_log(&[checkout, &body[..]].concat())
}

/// A job log no diagnostic can be bound to: two commands exit nonzero, so
/// neither is the job's unique failure, and the display is truncated.
fn unbindable_log() -> String {
    let mut log = unattributed(CHECKOUT);
    for (command, code) in [
        ("cargo clippy --workspace", 101),
        ("cargo test --workspace", 101),
    ] {
        log.push_str(&unattributed(&format!("##[group]Run {command}")));
        log.push_str(&unattributed("##[endgroup]"));
        log.push_str(&unattributed("error: could not compile `orbit-core`").repeat(200));
        log.push_str(&unattributed(&format!(
            "##[error]Process completed with exit code {code}."
        )));
    }
    log
}

pub(crate) fn open_sweep_tasks(runtime: &Run) -> Vec<Task> {
    task::list_tasks(runtime.stored())
        .unwrap()
        .into_iter()
        .filter(|task| task.tags.iter().any(|tag| tag == "ci-failure-sweep"))
        .filter(|task| task.status == TaskStatus::Proposed)
        .collect()
}

fn assert_status(runtime: &Run, id: &str, status: TaskStatus) {
    assert_eq!(task_status(runtime, id), status, "{id}");
}

/// The open sweep tasks, which must number `count`.
fn expect_open_tasks(case: &str, runtime: &Run, count: usize, out: &Value) -> Vec<Task> {
    let tasks = open_sweep_tasks(runtime);
    assert_eq!(tasks.len(), count, "{case}: {out:#}");
    tasks
}

/// The value at a dotted path such as `audit.infrastructure` or `deferred.0.run_id`.
fn at<'a>(value: &'a Value, path: &str) -> &'a Value {
    path.split('.')
        .fold(value, |value, key| match key.parse::<usize>() {
            Ok(index) => &value[index],
            Err(_) => &value[key],
        })
}

/// The (job id, operation) pair of every reason a sweep deferred.
fn deferred_operations(out: &Value) -> Vec<(Value, Value)> {
    out["deferred"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|entry| entry["reasons"].as_array().unwrap())
        .map(|reason| (reason["job_id"].clone(), reason["operation"].clone()))
        .collect()
}

/// Every deferring sweep lists under Incidents as deferred, none as unexpected.
fn assert_deferred_incidents(runtime: &Run, sweeps: u64) {
    let incidents =
        audit_failure_incidents(runtime.stored(), &FailureIncidentQuery::default()).unwrap();
    assert_eq!(
        incidents.affected_runs_by_class.get("deferred"),
        Some(&sweeps),
        "{:?}",
        incidents.incidents
    );
    assert_eq!(incidents.affected_runs_by_class.get("unexpected"), None);
}

/// The payload of a retryable sweep failure.
fn retryable_sweep_error(filed: Result<Value, String>, why: &str) -> Value {
    let message = filed.expect_err(why);
    let (_, payload) = message
        .split_once("ci_failure_sweep retryable: ")
        .unwrap_or_else(|| panic!("expected a retryable sweep error, got {message}"));
    serde_json::from_str(payload).expect(&message)
}

/// An escalated task's generated criteria must admit the diagnosed-owner
/// outcome, which closes the escalation as covered without a local
/// reproduction, and require reproduction only for a repair made here.
/// ORB-34701 shipped an unconditional reproduction criterion that no test
/// read, so this matches two phrases of the generated text on purpose (see
/// ORB-34886).
fn assert_escalation_admits_both_outcomes(task: &Task) {
    let criteria = &task.acceptance_criteria;
    assert!(
        criteria
            .iter()
            .any(|criterion| criterion.contains("diagnosed CI-failure task owns it")),
        "the diagnosed-owner outcome must close the escalation: {criteria:?}"
    );
    let reproducing: Vec<&String> = criteria
        .iter()
        .filter(|criterion| criterion.contains("reproduc"))
        .collect();
    assert!(
        reproducing.len() == 1 && reproducing[0].contains("repaired here"),
        "only a repair made here may require reproducing the failing command: {criteria:?}"
    );
}

/// A workspace whose filed `agent-main` compiler repair sits in the backlog.
fn backlogged_repair() -> (Workspace, String, String) {
    let mut workspace = Workspace::with_config(RESOLUTION_CONFIG);
    let log = log_of(
        PLAIN_TIME,
        &[
            CHECKOUT,
            "##[group]Run cargo test",
            "##[endgroup]",
            "error[E0063]: missing field `actor`",
            "   --> src/lib.rs:9:5",
            EXIT_101,
        ],
    );
    workspace.push_red_run(8100, 9200, &log);
    let filed = workspace.sweep().1.unwrap();
    let id = filed_id(&filed, 0).to_string();
    set_status(&workspace.runtime, &id, TaskStatus::Backlog);
    (workspace, id, log)
}

#[test]
fn admission_archives_repair_only_after_consecutive_passing_base_jobs() {
    isolate_with_fake_gh!("admission_archives_repair_only_after_consecutive_passing_base_jobs");
    let (mut workspace, id, log) = backlogged_repair();
    for (run, conclusion) in [(8101, "success"), (8102, "skipped"), (8103, "success")] {
        workspace.push_job_result(run, conclusion);
    }
    workspace.sweep().1.unwrap();
    let admission = |rt: &Run| {
        EngineHost::new(rt)
            .run_deterministic(
                "list_backlog_tasks",
                &json!({}),
                &json!({}),
                ToolContext::default(),
            )
            .unwrap()
    };
    admission(&workspace.runtime);
    assert_status(&workspace.runtime, &id, TaskStatus::Backlog);

    workspace.push_job_result(8104, "success");
    workspace.sweep().1.unwrap();
    let output = admission(&workspace.runtime);
    assert!(
        !output["task_ids"].as_array().unwrap().contains(&json!(id)),
        "{output}"
    );
    assert_status(&workspace.runtime, &id, TaskStatus::Archived);
    let evidence = comments(&workspace.runtime, &id).pop().unwrap().message;
    for expected in [
        JOB_NAME,
        &workspace.head,
        "run 8103",
        "run 8104",
        "resolved elsewhere",
    ] {
        assert!(evidence.contains(expected), "{evidence}");
    }
    let history = task::get_task_history(workspace.runtime.stored(), &id).unwrap();
    assert_eq!(
        history.last().unwrap().event,
        "ci_failure_resolved_elsewhere"
    );
    admission(&workspace.runtime);
    let archived = comments(&workspace.runtime, &id)
        .iter()
        .filter(|comment| comment.message.contains("Archived as resolved elsewhere"))
        .count();
    assert_eq!(archived, 1);

    // A recurrence after green is a new repair, even within the window for
    // suppressing findings an operator has archived.
    workspace.push_red_run(8106, 9206, &log);
    let recur = workspace.sweep().1.unwrap();
    assert_filed(&recur, 1, "the named job failed again");
    assert_ne!(filed_id(&recur, 0), id);
}

#[test]
fn newer_ci_evidence_cannot_resolve_backlog_repairs() {
    isolate_with_fake_gh!("newer_ci_evidence_cannot_resolve_backlog_repairs");
    let (mut workspace, id, _) = backlogged_repair();
    for run in 8101..=8103 {
        workspace.push_job_result(run, "success");
    }
    let (mut evidence, filed) = workspace.sweep();
    filed.unwrap();
    assert_fields!("collected evidence", &evidence, "schema_version" => 2, "collected" => true);
    assert!(
        !evidence["base_job_runs"]["workflows"]
            .as_object()
            .unwrap()
            .is_empty()
    );

    let persist = |evidence: &Value| {
        let job = workspace.new_job_run();
        workspace.record_sweep(job, json!({"ci_evidence": evidence}), None);
    };
    let stored = workspace.runtime.stored();
    evidence["schema_version"] = json!(3);
    persist(&evidence);
    let candidate = get_task(&workspace.runtime, &id);
    assert!(!has_ci_sweep_resolution(stored).unwrap());
    assert!(ci_sweep_resolution(stored, &candidate).unwrap().is_none());
    assert!(refuse_resolved_ci_repair(stored, &id).is_ok());
    assert_status(&workspace.runtime, &id, TaskStatus::Backlog);

    evidence["schema_version"] = json!(2);
    persist(&evidence);
    assert!(has_ci_sweep_resolution(stored).unwrap());
    assert!(ci_sweep_resolution(stored, &candidate).unwrap().is_some());
    assert_status(&workspace.runtime, &id, TaskStatus::Archived);
    assert!(refuse_resolved_ci_repair(stored, &id).is_err());
}

/// A repair filed before typed checks existed — its identity carries
/// `sources` but no `checks`, and only its brief text names the job — is left
/// open by the sweep even when the base is green. The typed repair filed from
/// the same evidence archives, so the difference is the missing checks.
#[test]
fn repair_without_typed_checks_stays_open_when_base_is_green() {
    isolate_with_fake_gh!("repair_without_typed_checks_stays_open_when_base_is_green");
    let (mut workspace, id, _) = backlogged_repair();
    let original = get_task(&workspace.runtime, &id);
    let identity = CiFailureIdentity::from_history(&history(&workspace.runtime, &id))
        .unwrap()
        .unwrap();
    assert!(!identity.checks.is_empty(), "the filed repair is typed");
    let untyped = task::add_task(
        &workspace.runtime,
        TaskAddParams {
            title: original.title.clone(),
            description: original.description.clone(),
            tags: vec![
                "ci-failure-sweep".into(),
                format!("{CI_FAILURE_KEY_TAG_PREFIX}{}", identity.failure_key),
            ],
            status: Some(TaskStatus::Backlog),
            creation_decision: Some(TaskDecision::CiFailureIdentity(CiFailureIdentity {
                failure_key: identity.failure_key.clone(),
                compiler_cause_digest: None,
                open_compiler_set: None,
                checks: Vec::new(),
                signature: None,
                excerpt_signature: None,
                tested_commit: workspace.head.clone(),
                sources: vec![CiFailureSource {
                    run_id: "8100".into(),
                    job_id: "9200".into(),
                    checkout: workspace.head.clone(),
                }],
            })),
            system_created: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        CiFailureIdentity::from_history(&history(&workspace.runtime, &untyped.id))
            .unwrap()
            .unwrap()
            .checks
            .is_empty()
    );

    for run in 8101..=8103 {
        workspace.push_job_result(run, "success");
    }
    workspace.sweep().1.unwrap();
    let stored = workspace.runtime.stored();
    let candidate = get_task(&workspace.runtime, &untyped.id);
    assert!(ci_sweep_resolution(stored, &candidate).unwrap().is_none());
    assert!(refuse_resolved_ci_repair(stored, &untyped.id).is_ok());
    assert_status(&workspace.runtime, &untyped.id, TaskStatus::Backlog);

    // Control: the same green evidence retires the typed repair.
    let typed = get_task(&workspace.runtime, &id);
    assert!(ci_sweep_resolution(stored, &typed).unwrap().is_some());
    assert_status(&workspace.runtime, &id, TaskStatus::Archived);
    assert_status(&workspace.runtime, &untyped.id, TaskStatus::Backlog);
}

/// Publish a red run whose view lists no jobs. Returns the view's path and
/// the complete view, which restores it.
fn publish_run_without_jobs(
    workspace: &mut Workspace,
    run_id: u64,
    job_id: u64,
    log: &str,
) -> (PathBuf, String) {
    workspace.push_red_run(run_id, job_id, log);
    let path = workspace.state.join(format!("run-{run_id}.json"));
    let complete = std::fs::read_to_string(&path).unwrap();
    let mut empty: Value = serde_json::from_str(&complete).unwrap();
    empty["jobs"] = json!([]);
    write_json(&path, &empty);
    (path, complete)
}

#[test]
fn missing_failed_jobs_are_held_then_escalated_or_filed_when_available() {
    isolate_with_fake_gh!("missing_failed_jobs_are_held_then_escalated_or_filed_when_available");
    let mut workspace = Workspace::new();
    publish_run_without_jobs(&mut workspace, 8100, 9200, &unbindable_log());
    for sweep in 1..=2 {
        let case = format!("sweep {sweep}");
        let (evidence, filed) = workspace.sweep();
        assert!(
            evidence["retryable_errors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|error| {
                    error["stage"] == "registration"
                        && error["operation"] == "run_view"
                        && error["gap"] == "no_failed_jobs"
                        && error["message"] == "failed run returned no failed jobs"
                }),
            "{case}: {evidence:#}"
        );
        let filed = filed.expect("missing jobs should hold the sweep");
        assert_fields!(&case, &filed, "outcome" => "deferred", "filed_count" => 0);
        expect_open_tasks(&case, &workspace.runtime, 0, &filed);
    }
    assert_deferred_incidents(&workspace.runtime, 2);
    let (evidence, filed) = workspace.sweep();
    assert_fields!(
        "third sweep", &evidence,
        "landing_evidence_incomplete.0.consecutive_sweeps" => 3,
    );
    let filed = filed.unwrap();
    assert_eq!(filed["evidence_incomplete"].as_array().unwrap().len(), 1);
    let tasks = expect_open_tasks("third sweep", &workspace.runtime, 1, &filed);
    assert!(
        tasks[0]
            .tags
            .iter()
            .any(|tag| tag == "ci-evidence-incomplete")
    );
    assert_escalation_admits_both_outcomes(&tasks[0]);

    let mut recovered = Workspace::new();
    let log = panicked_log("regression", true);
    let (path, complete) = publish_run_without_jobs(&mut recovered, 8101, 9201, &log);
    assert_eq!(recovered.sweep().1.unwrap()["outcome"], "deferred");
    std::fs::write(path, complete).unwrap();
    let filed = recovered.sweep().1.unwrap();
    assert_fields!("recovered", &filed, "filed_count" => 1);
}

#[test]
fn ci_dynamic_dependabot_updates_are_audited_without_retrying() {
    isolate_with_fake_gh!("ci_dynamic_dependabot_updates_are_audited_without_retrying");
    let mut workspace = Workspace::new();
    workspace.dependabot_update(8_200, "completed", "agent-main");
    let (evidence, filed) = workspace.sweep();
    assert_fields!("managed updater only", &evidence, "outcome_hint" => "no_current_failure");
    let output = filed.expect("the only red run is a managed updater");
    assert_fields!("managed updater only", &output, "outcome" => "no_current_failure");
    // Mixed-state jobs and unscanned branches must also be excluded before
    // probes or investigation spend their budgets.
    workspace.dependabot_update(8_201, "in_progress", "agent-main");
    workspace.dependabot_update(8_202, "completed", "updater/unknown");
    let (evidence, filed) = workspace.sweep();
    assert_fields!(
        "mixed states", &evidence,
        "outcome_hint" => "no_current_failure", "current_failures" => json!([]),
        "branch_failures" => json!([]), "deferred" => json!([]), "in_flight" => json!([]),
        "retryable_errors" => json!([]), "truncation.current_failures_investigation_attempted" => 0,
        "truncation.retired_refs" => json!([]), "truncation.unverified_refs" => json!([]),
    );
    let output = filed.expect("updater failures must not make filing retryable");
    assert_fields!("mixed states", &output, "outcome" => "no_current_failure");
    let skipped = output["audit"]["skipped_runs"].as_array().unwrap();
    assert_eq!(skipped.len(), 3, "{output:#}");
    for run_id in [8_200, 8_201, 8_202] {
        let entry = skipped.iter().find(|run| run["run_id"] == run_id).unwrap();
        assert_eq!(entry["reason"], "github_managed_dependabot_update");
        assert!(!entry["evidence"].as_str().unwrap().is_empty());
    }
    let calls = std::fs::read_to_string(workspace.state.join("calls")).unwrap();
    assert!(
        !calls.lines().any(|call| call.starts_with("run view ")),
        "{calls}"
    );
    expect_open_tasks("mixed states", &workspace.runtime, 0, &output);
}

#[test]
fn ci_dependabot_updates_do_not_hide_repository_or_dependabot_pr_failures() {
    isolate_with_fake_gh!("ci_dependabot_updates_do_not_hide_repository_or_dependabot_pr_failures");
    let mut workspace = Workspace::new();
    let log = panicked_log("repository_regression", true);
    workspace.push_red_run(8_210, 9_210, &log);
    let branch = "dependabot/cargo/example-1.2.3";
    workspace.push_branch_run(branch, 8_211, &[9_211], &log);
    workspace.dependabot_update(8_212, "completed", "agent-main");

    let (evidence, filed) = workspace.sweep();
    assert_fields!("evidence", &evidence, "outcome_hint" => "current_failures");
    let current = evidence["current_failures"].as_array().unwrap();
    assert_eq!(current.len(), 2, "{evidence:#}");
    assert!(current.iter().any(|run| run["run_id"] == 8_210));
    assert!(current.iter().any(|run| run["run_id"] == 8_211
        && run["event"] == "pull_request"
        && run["head_branch"] == branch));
    let output = filed.expect("the repository failure is filed despite the updater failure");
    assert_fields!(
        "filing", &output,
        "outcome" => "current_failures", "audit.skipped_runs.0.run_id" => 8_212,
    );
    let tasks = expect_open_tasks("filing", &workspace.runtime, 1, &output);
    for run_id in [8_210, 8_211] {
        let description = &tasks[0].description;
        assert!(
            description.contains(&format!("/actions/runs/{run_id}")),
            "{description}"
        );
    }
}

/// B4/W4: agent-main stays red on a new push every sweep and its evidence can
/// never be completed: no diagnostic can be bound, or a bindable diagnostic's
/// log contains no checkout SHA (collection's `registration`/`checkout_evidence`
/// gap). Gaps keyed by run never repeat, so before escalation every sweep failed
/// retryable and nothing was ever filed. Below the escalation threshold a sweep
/// now succeeds as `deferred` [ORB-15517] instead of failing, never filed against
/// a guessed checkout and never a clean result; the third sweep escalates it.
#[test]
fn ci_agent_main_red_with_incomplete_evidence_defers_then_escalates() {
    isolate_with_fake_gh!("ci_agent_main_red_with_incomplete_evidence_defers_then_escalates");
    // (case, log, first run id, the evidence gap the escalated task names)
    let missing_sha = panicked_log("missing_checkout_regression", false);
    // Hand-aligned table.
    #[rustfmt::skip]
    let rows = [
        ("unbindable diagnostic", unbindable_log(), 8_000, "job_log_truncated"),
        ("missing checkout SHA", missing_sha, 8_300, "checkout_evidence"),
    ];
    for (case, log, base, gap) in rows {
        let mut workspace = Workspace::new();
        for sweep in 1..=2u64 {
            workspace.push_red_run(base + sweep, base + 1_100 + sweep, &log);
            let (evidence, filed) = workspace.sweep();
            assert_fields!(case, &evidence, "outcome_hint" => "retryable_error");
            if gap == "checkout_evidence" {
                assert!(
                    evidence["retryable_errors"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|error| {
                            error["stage"] == "registration"
                                && error["operation"] == gap
                                && error["message"].as_str().is_some_and(|message| {
                                    message.contains("no actual checkout SHA")
                                })
                        }),
                    "{case}: the reproduction reaches the registration checkout path: {evidence:#}"
                );
            }
            let output = filed.expect("a run-scoped evidence gap defers instead of failing");
            assert_fields!(
                case, &output,
                "outcome" => "deferred", "deferred_count" => 1, "filed_count" => 0,
                "deferred.0.run_id" => base + sweep,
            );
            expect_open_tasks(case, &workspace.runtime, 0, &output);
        }
        assert_deferred_incidents(&workspace.runtime, 2);

        workspace.push_red_run(base + 3, base + 1_103, &log);
        let (evidence, filed) = workspace.sweep();
        let output = filed.expect("the third sweep escalates instead of retrying");
        assert_fields!(
            case, &evidence,
            "retryable_errors" => json!([]),
            "summary.landing_evidence_incomplete_run_ids" => json!([base + 3]),
        );
        assert_fields!(
            case, &output,
            "outcome" => "current_failures", "evidence_incomplete.0.outcome" => "filed",
        );
        let tasks = expect_open_tasks(case, &workspace.runtime, 1, &output);
        let task = &tasks[0];
        assert_eq!(
            task.id, output["evidence_incomplete"][0]["task_id"],
            "{case}"
        );
        assert_escalation_admits_both_outcomes(task);
        let run_url = format!("https://github.com/acme/orbit/actions/runs/{}", base + 3);
        for needle in [run_url.as_str(), gap] {
            let description = &task.description;
            assert!(
                description.contains(needle),
                "{case}: the escalated task names {needle}: {description}"
            );
        }

        workspace.push_red_run(base + 4, base + 1_104, &log);
        let output = workspace
            .sweep()
            .1
            .expect("a later sweep keeps the escalation");
        assert_fields!(
            case, &output,
            "evidence_incomplete.0.outcome" => "existing",
            "evidence_incomplete.0.task_id" => task.id,
        );
        expect_open_tasks(case, &workspace.runtime, 1, &output);
    }
}

/// Acceptance: the missing-checkout reproduction also holds when the sweep's
/// investigation budget is exhausted. Seven red runs against a budget of six
/// leave one run listed but not investigated (`investigation_budget`) beside
/// the investigated runs' `checkout_evidence` gaps. Both are run-scoped, so the
/// sweep defers rather than fails, files nothing and opens no task.
#[test]
fn ci_missing_checkout_sha_with_exhausted_budget_defers_without_filing() {
    isolate_with_fake_gh!("ci_missing_checkout_sha_with_exhausted_budget_defers_without_filing");
    let log = panicked_log("missing_checkout_regression", false);
    // Red runs of one workflow on one branch supersede each other, so each
    // extra current failure needs its own pushed branch.
    let mut workspace = Workspace::new();
    workspace.push_red_run(8_400, 9_500, &log);
    for run in 1..7u64 {
        let branch = format!("task/{}-budget", 8_400 + run);
        workspace.push_branch_run(&branch, 8_400 + run, &[9_500 + run], &log);
    }
    let (evidence, filed) = workspace.sweep();
    assert!(
        evidence["retryable_errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|error| error["operation"] == json!("investigation_budget")),
        "the investigation budget must be exhausted: {evidence:#}"
    );
    let output = filed.expect("an exhausted budget and a missing SHA defer instead of failing");
    assert_fields!("exhausted budget", &output, "outcome" => "deferred", "filed_count" => 0);
    assert!(
        deferred_operations(&output)
            .iter()
            .any(|(_, operation)| operation == "checkout_evidence"),
        "the missing checkout SHA is held as a deferred reason: {output:#}"
    );
    expect_open_tasks("exhausted budget", &workspace.runtime, 0, &output);
}

/// Sweep one red `agent-main` run of `log` in a workspace configured with `config`.
fn sweep_red_run(config: &str, run_id: u64, job_id: u64, log: &str) -> (Workspace, Value, Value) {
    let mut workspace = Workspace::with_config(config);
    workspace.push_red_run(run_id, job_id, log);
    let (evidence, filed) = workspace.sweep();
    (workspace, evidence, filed.unwrap())
}

/// The failed download shard is held as declared infrastructure, filing nothing.
fn assert_infrastructure_held(filed: &Value, run_id: u64, job_id: u64) {
    assert_fields!(
        "declared signature", filed,
        "filed_count" => 0, "pilot_candidate_count" => 0, "outcome" => "current_failures",
        "audit.infrastructure" => 1, "infrastructure.0.run_id" => run_id,
        "infrastructure.0.job_id" => job_id, "infrastructure.0.signature" => DOWNLOAD_SIGNATURE,
    );
}

/// A declared infrastructure signature holds the failed download as
/// infrastructure and files no task, whether the signature ends the log or sits
/// mid-log in a complete diagnostic beyond the bounded display.
#[test]
fn declared_infrastructure_signature_files_no_sweep_task() {
    isolate_with_fake_gh!("declared_infrastructure_signature_files_no_sweep_task");
    let (group, endgroup) = (
        "##[group]Run scripts/ci-download-verified.sh",
        "##[endgroup]",
    );
    let ends_the_log = ci_log(&[
        CHECKOUT,
        group,
        endgroup,
        "curl: (22) The requested URL returned error: 504",
        DOWNLOAD_LINE,
        EXIT_1,
    ]);
    let filler = |lines: std::ops::Range<u32>| {
        lines.map(|i| format!("ordinary output line {i:03} {}", "x".repeat(100)))
    };
    let mut lines = vec![CHECKOUT.to_string(), group.into(), endgroup.into()];
    lines.extend(filler(0..100));
    lines.push(DOWNLOAD_LINE.into());
    lines.extend(filler(100..200));
    lines.push(EXIT_1.into());
    for (case, log, run_id, job_id) in [
        ("signature ends the log", ends_the_log, 8_200, 9_300),
        ("signature beyond the display", ci_log(&lines), 8_201, 9_301),
    ] {
        let (_, evidence, filed) = sweep_red_run("", run_id, job_id, &log);
        assert_fields!(case, &filed, "filed_count" => 1);
        if case == "signature beyond the display" {
            let current = evidence["current_failures"].as_array().unwrap();
            assert_eq!(current.len(), 1, "{evidence:#}");
            let excerpt = current[0]["log_excerpt"].as_str().unwrap();
            assert!(
                !excerpt.contains("ci-download: outcome=failed"),
                "bounded display must omit the middle signature: {evidence:#}"
            );
            let unit = current[0]["diagnostic_unit"]["text"].as_str().unwrap();
            assert!(
                unit.contains("ci-download: outcome=failed"),
                "complete diagnostic must retain the signature: {evidence:#}"
            );
        }
        let (declared, _, filed) = sweep_red_run(DECLARED_DOWNLOAD_CONFIG, run_id, job_id, &log);
        assert_infrastructure_held(&filed, run_id, job_id);
        expect_open_tasks(case, &declared.runtime, 0, &filed);
    }
}

/// A failed run of `CI` at `checkout` whose failed job is `job_id`, with `log`
/// as its stored diagnostic text.
fn crafted_job_run(checkout: &str, job_id: u64, log: &str) -> Value {
    let mut failure = failure(log, 0, checkout);
    failure["run_id"] = json!(8_200);
    failure["job_id"] = json!(job_id);
    failure["log_job_id"] = json!(job_id);
    failure["checkout_identity"]["provenance"]["job_id"] = json!(job_id);
    failure["failed_jobs"][0]["job_id"] = json!(job_id);
    failure["url"] = json!("https://github.com/acme/orbit/actions/runs/8200");
    failure
}

/// The `dependency_failed` record a waiter prints for the job it awaited.
fn dependency_evidence(run_id: u64, awaited_job: u64, name: &str) -> String {
    format!(
        "orbit-dependency-evidence:{}",
        json!({
            "schema_version": 1, "kind": "dependency_failed", "run_id": run_id,
            "dependencies": [{
                "job_id": awaited_job, "job_name": name, "status": "completed",
                "conclusion": "failure", "step": null,
            }],
        })
    )
}

/// The complete log of a waiter that awaited one failed job.
fn waiter_log(run_id: u64, awaited_job: u64, name: &str) -> String {
    let record = dependency_evidence(run_id, awaited_job, name);
    format!("{record}\nci-await-api: listings=1 not_modified=0 paginated=false\n")
}

/// The declared download shard (job 9300) and the dependency waiter (job 9301)
/// that awaits it, as the two failures of run 8200. `waiter_unit` is the
/// waiter's complete diagnostic when the collector stored one.
fn shard_and_waiter_runs(
    checkout: &str,
    waiter_log: &str,
    waiter_unit: Option<Value>,
) -> Vec<Value> {
    let shard = crafted_job_run(checkout, 9_300, &format!("{DOWNLOAD_LINE}\n"));
    let mut waiter = crafted_job_run(checkout, 9_301, waiter_log);
    if let Some(unit) = waiter_unit {
        waiter["diagnostic_unit"] = unit;
    }
    vec![shard, waiter]
}

/// A dependency waiter beside the declared download shard either folds into
/// the shard's infrastructure or, for its own specific failure, keeps its own filing.
#[test]
fn dependency_waiter_beside_infrastructure_shard_folds_or_keeps_its_own_filing() {
    isolate!("dependency_waiter_beside_infrastructure_shard_folds_or_keeps_its_own_filing");
    let record = dependency_evidence(8_200, 9_300, "Test shard 1/3");
    // The collector's complete runner command: the echoed command with its
    // `shell:` and `env:` parameters, the waiter's output, then the trailer.
    let command = [
        "##[group]Run python3 scripts/ci-await-jobs.py --run-id 8200 --jobs 'Test shard 1/3' 'Test shard 2/3'",
        "python3 scripts/ci-await-jobs.py --run-id 8200 --jobs 'Test shard 1/3' 'Test shard 2/3'",
        "shell: /bin/bash -e {0}",
        "env:",
        "  GITHUB_REPOSITORY: acme/orbit",
        "##[endgroup]",
        "ci-await: Test shard 2/3 succeeded started=2026-11-08T14:00:00Z completed=2026-11-08T14:05:00Z elapsed_s=300",
        record.as_str(),
        "ci-await: Test shard 1/3 concluded failure: https://github.com/acme/orbit/actions/runs/8200/job/9300",
        "ci-await-api: listings=3 not_modified=1 paginated=false",
        EXIT_1,
    ]
    .join("\n");
    let command_unit = json!({
        "kind": "runner_command", "complete": true, "job_id": 9_301,
        "step": "Run CI", "text": command,
    });
    let annotated = [
        record.as_str(),
        "ci-await-api: listings=1 not_modified=0 paginated=false",
        "##[error]Test shard 1/3 uploaded a digest that does not match its rerun",
        EXIT_1,
    ]
    .join("\n");
    let timed_out = [
        record.as_str(),
        "ci-await: timed out after 2400 s waiting for Test shard 1/3 (job listing still running at the deadline, killed)",
        "ci-await-api: listings=9 not_modified=0 paginated=true",
        EXIT_1,
    ]
    .join("\n");
    let plain = waiter_log(8_200, 9_300, "Test shard 1/3");
    // (case, waiter log, complete diagnostic, folds into the shard's infrastructure)
    for (case, log, unit, folds) in [
        ("plain waiter", plain, None, true),
        ("echoed runner command", command, Some(command_unit), true),
        ("specific error annotation", annotated, None, false),
        ("ci-await timeout", timed_out, None, false),
    ] {
        let (_root, runtime, commits) = operator_commits(DECLARED_DOWNLOAD_CONFIG, 1);
        let filed = file(&runtime, shard_and_waiter_runs(&commits[0], &log, unit));
        if folds {
            assert_fields!(
                case, &filed,
                "filed_count" => 0, "pilot_candidate_count" => 0, "audit.infrastructure" => 2,
            );
            let waiter = filed["infrastructure"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["job_id"] == json!(9_301))
                .unwrap_or_else(|| {
                    panic!("{case}: the waiter is folded infrastructure: {filed:#}")
                });
            assert_fields!(
                case, waiter,
                "signature" => DOWNLOAD_SIGNATURE, "dependency_job_ids" => json!([9_300]),
            );
            expect_open_tasks(case, &runtime, 0, &filed);
        } else {
            // The shard folds into infrastructure; the waiter keeps its own filed task.
            assert_fields!(
                case, &filed,
                "filed_count" => 1, "folded_count" => 0, "audit.infrastructure" => 1,
                "infrastructure.0.job_id" => 9_300,
            );
            expect_open_tasks(case, &runtime, 1, &filed);
        }
    }
}

/// A job awaiting `awaited` (job id and name) that failed with the waiter's log.
fn awaiting_job(
    checkout: &str,
    job_id: u64,
    awaited: (u64, &str),
    name: &str,
    step: &str,
) -> Value {
    let mut waiter = crafted_job_run(checkout, job_id, &waiter_log(8_200, awaited.0, awaited.1));
    waiter["failed_jobs"][0]["name"] = json!(name);
    waiter["failed_jobs"][0]["failed_steps"][0]["name"] = json!(step);
    waiter
}

/// Run 8200 under a bounded `max_job_log_reads`: the shard `Test partition 9`
/// (job 9300) failed and either was read or was not. The aggregate waiter
/// (job 9301) was read and names it. With `chain`, a second waiter (9302)
/// awaits the first and precedes it in the snapshot, so single-pass deferral
/// would leak it alone.
fn waiters_beside_shard(checkout: &str, chain: bool, shard_collected: bool) -> Value {
    let mut shard = crafted_job_run(
        checkout,
        9_300,
        "FAIL [ 0.123s] suite::partition_nine_test\nthread 'partition_nine_test' panicked at src/lib.rs:9:1:\nboom\n",
    );
    shard["failed_jobs"][0]["name"] = json!("Test partition 9");
    if !shard_collected {
        shard["investigated"] = json!(false);
        shard["evidence_state"] = json!("deferred");
        shard["log_excerpt"] = json!("");
    }
    let shard_name = "Test partition 9";
    let runs = if chain {
        let mid = "Check / Clippy / Test / Await the middle aggregate";
        let mid_job = awaiting_job(
            checkout,
            9_301,
            (9_300, shard_name),
            mid,
            "Await the middle aggregate",
        );
        let outer = "Check / Clippy / Test / Await the outer aggregate";
        let outer_job = awaiting_job(
            checkout,
            9_302,
            (9_301, mid),
            outer,
            "Await the outer aggregate",
        );
        vec![outer_job, mid_job, shard]
    } else {
        let step = "Await the test build and nextest shards";
        let waiter = awaiting_job(
            checkout,
            9_301,
            (9_300, shard_name),
            "Check / Clippy / Test",
            step,
        );
        vec![shard, waiter]
    };
    let errors = if shard_collected {
        json!([])
    } else {
        json!([{
            "stage": "investigation", "operation": "job_log_budget", "run_id": 8_200,
            "job_id": 9_300, "retryable": true,
            "message": "job evidence was not collected because max_job_log_reads was exhausted",
        }])
    };
    json!({"runs": runs, "retryable_errors": errors})
}

fn file_waiter_beside_shard(runtime: &Run, fixture: &Value) -> Value {
    let runs = fixture["runs"].as_array().unwrap().clone();
    let extra = json!({"retryable_errors": fixture["retryable_errors"].clone()});
    file_input(runtime, evidence_input(runs, extra)).expect("file CI")
}

fn bind_runner_command(job: &mut Value) {
    let log = job["log_excerpt"].as_str().unwrap();
    job["diagnostic_unit"] = json!({
        "kind": "runner_command",
        "complete": true,
        "text": log,
        "returned_bytes": log.len(),
        "step_attribution": "unattributed",
        "job_id": job["job_id"],
        "step": job["failed_jobs"][0]["failed_steps"][0]["name"],
    });
}

fn no_diagnostic_shard(runs: &mut [Value]) {
    let shard = runs.iter_mut().find(|job| job["job_id"] == 9_300).unwrap();
    shard["log_excerpt"] = json!(NO_DIAGNOSTIC_LOG);
    bind_runner_command(shard);
}

#[test]
fn dependency_waiters_fold_when_their_leaf_has_no_diagnostic() {
    isolate!("dependency_waiters_fold_when_their_leaf_has_no_diagnostic");
    let (_root, runtime, commits) = operator_commits("", 1);
    for (chain, bound_waiter) in [(false, false), (false, true), (true, true)] {
        let mut fixture = waiters_beside_shard(&commits[0], chain, true);
        let runs = fixture["runs"].as_array_mut().unwrap();
        no_diagnostic_shard(runs);
        if bound_waiter {
            for waiter in runs.iter_mut().filter(|job| job["job_id"] != 9_300) {
                bind_runner_command(waiter);
            }
        }
        let filed = file_waiter_beside_shard(&runtime, &fixture);
        assert_fields!(
            "no-diagnostic leaf", &filed,
            "outcome" => "current_failures", "filed_count" => 0, "pilot_candidate_count" => 0,
            "deferred_count" => 0, "no_diagnostic.0.job_id" => 9_300,
            "audit.no_diagnostic" => 1, "folded_count" => 1 + usize::from(chain),
        );
        let folded = filed["folded"].as_array().unwrap();
        for waiter in fixture["runs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|job| job["job_id"] != 9_300)
        {
            let job_name = &waiter["failed_jobs"][0]["name"];
            let dependency = if waiter["job_id"] == 9_302 {
                fixture["runs"][1]["failed_jobs"][0]["name"]
                    .as_str()
                    .unwrap()
            } else {
                "Test partition 9"
            };
            let entry = folded
                .iter()
                .find(|entry| entry["job"] == *job_name)
                .unwrap();
            assert_eq!(entry["dependency_jobs"], json!([dependency]), "{filed}");
            assert_eq!(entry["folded_into_jobs"], json!([dependency]), "{filed}");
            assert_eq!(entry["reason"], "dependency_leaf_no_diagnostic", "{filed}");
            assert_eq!(entry["covered_by_task_id"], "", "{filed}");
        }
        expect_open_tasks("no-diagnostic leaf", &runtime, 0, &filed);
    }
}

#[test]
fn dependency_waiters_keep_actionable_evidence_beside_a_no_diagnostic_leaf() {
    isolate!("dependency_waiters_keep_actionable_evidence_beside_a_no_diagnostic_leaf");
    let (_root, runtime, commits) = operator_commits("", 1);
    let mut fixture = waiters_beside_shard(&commits[0], false, true);
    let runs = fixture["runs"].as_array_mut().unwrap();
    no_diagnostic_shard(runs);
    let mut own_failure = awaiting_job(
        &commits[0],
        9_302,
        (9_300, "Test partition 9"),
        "Own failure waiter",
        "Await shard",
    );
    own_failure["log_excerpt"] = json!(format!(
        "{}\n##[error]The waiter's local validation failed\n",
        own_failure["log_excerpt"].as_str().unwrap(),
    ));
    bind_runner_command(&mut own_failure);
    let waiter = &mut runs[1];
    waiter["log_excerpt"] = json!(format!(
        "{}\n{}\n",
        waiter["log_excerpt"].as_str().unwrap(),
        dependency_evidence(8_200, 9_303, "Concrete failure"),
    ));
    bind_runner_command(waiter);
    runs.push(own_failure);
    runs.push(with_job(
        crafted_job_run(&commits[0], 9_303, "error: concrete sibling failure\n"),
        "Concrete failure",
    ));
    let filed = file_waiter_beside_shard(&runtime, &fixture);
    assert_fields!(
        "actionable siblings", &filed,
        "filed_count" => 3, "pilot_candidate_count" => 3, "deferred_count" => 0,
        "no_diagnostic.0.job_id" => 9_300,
    );
    let candidates = filed["pilot_candidates"].as_array().unwrap();
    for job in [
        "Check / Clippy / Test",
        "Own failure waiter",
        "Concrete failure",
    ] {
        assert!(
            candidates.iter().any(|candidate| candidate["job"] == job),
            "{filed}"
        );
    }
    expect_open_tasks("actionable siblings", &runtime, 3, &filed);
}

#[test]
fn dependency_waiters_defer_until_their_shard_log_is_collected() {
    isolate!("dependency_waiters_defer_until_their_shard_log_is_collected");
    // (case, chained, shard collected, pending waiters, folded waiters, open tasks)
    // Hand-aligned table.
    #[rustfmt::skip]
    let rows = [
        ("waiter, shard uncollected", false, false, &[9_301][..], 0, 0),
        ("waiter, shard collected",   false, true,  &[][..], 1, 1),
        ("chain, leaf uncollected",   true,  false, &[9_301, 9_302][..], 0, 0),
        ("chain, leaf collected",     true,  true,  &[][..], 2, 1),
    ];
    for (case, chain, collected, pending, folded, open) in rows {
        let (_root, runtime, commits) = operator_commits("", 1);
        let fixture = waiters_beside_shard(&commits[0], chain, collected);
        let filed = file_waiter_beside_shard(&runtime, &fixture);
        if pending.is_empty() {
            assert_fields!(
                case, &filed,
                "filed_count" => 1, "folded_count" => folded, "deferred_count" => 0,
            );
        } else {
            let deferred = pending.len() + 1;
            assert_fields!(
                case, &filed,
                "outcome" => "deferred", "filed_count" => 0, "pilot_candidate_count" => 0,
                "deferred_count" => deferred,
            );
        }
        let operations = deferred_operations(&filed);
        for job in pending {
            let reason = (json!(job), json!("dependency_log_pending"));
            assert!(operations.contains(&reason), "{case}: {filed:#}");
        }
        expect_open_tasks(case, &runtime, open, &filed);
    }
    // Same-workspace transition: the chain defers while the leaf shard log is
    // missing, then files once the same workspace collects that leaf evidence.
    let (_root, runtime, commits) = operator_commits("", 1);
    let deferred_fixture = waiters_beside_shard(&commits[0], true, false);
    let deferred = file_waiter_beside_shard(&runtime, &deferred_fixture);
    assert_fields!(
        "chain deferred", &deferred,
        "outcome" => "deferred", "filed_count" => 0, "pilot_candidate_count" => 0,
        "deferred_count" => 3,
    );
    let operations = deferred_operations(&deferred);
    for job in [9_301, 9_302] {
        let reason = (json!(job), json!("dependency_log_pending"));
        assert!(operations.contains(&reason), "chain deferred: {deferred:#}");
    }
    expect_open_tasks("chain deferred", &runtime, 0, &deferred);
    let collected_fixture = waiters_beside_shard(&commits[0], true, true);
    let collected = file_waiter_beside_shard(&runtime, &collected_fixture);
    assert_fields!(
        "chain deferred-to-collected", &collected,
        "filed_count" => 1, "folded_count" => 2, "deferred_count" => 0,
    );
    expect_open_tasks("chain deferred-to-collected", &runtime, 1, &collected);
}

#[test]
fn dependency_waiter_beside_escalated_incomplete_leaf_does_not_file_waiter_or_defer() {
    isolate!("dependency_waiter_beside_escalated_incomplete_leaf_does_not_file_waiter_or_defer");
    let (_root, runtime, commits) = operator_commits("", 1);
    let fixture = waiters_beside_shard(&commits[0], true, false);
    let runs = fixture["runs"].as_array().unwrap();
    let (outer, mid) = (runs[0].clone(), runs[1].clone());
    let mut escalated_leaf = runs[2].clone();
    escalated_leaf["consecutive_sweeps"] = json!(3);
    escalated_leaf["evidence_gaps"] = json!([{
        "stage": "investigation", "operation": "job_log_budget", "run_id": 8_200,
        "job_id": 9_300, "retryable": false, "persistent": true, "consecutive_sweeps": 3,
        "message": "job evidence was not collected because max_job_log_reads was exhausted",
    }]);
    let escalated = json!({
        "persistently_incomplete": [escalated_leaf.clone()],
        "landing_evidence_incomplete": [escalated_leaf.clone()],
    });
    let sweep = |runtime: &Run, runs: Vec<Value>, extra: &Value| {
        file_input(runtime, evidence_input(runs, extra.clone())).expect("sweep")
    };

    let filed = sweep(&runtime, vec![outer.clone(), mid.clone()], &escalated);
    assert_fields!(
        "first sweep", &filed,
        "outcome" => "current_failures", "filed_count" => 0, "pilot_candidate_count" => 0,
        "pilot_candidates" => json!([]), "deferred_count" => 0, "folded_count" => 2,
        "evidence_incomplete.0.outcome" => "filed",
    );
    let escalation_id = filed["evidence_incomplete"][0]["task_id"].as_str().unwrap();
    let tasks = expect_open_tasks("first sweep", &runtime, 1, &filed);
    assert_eq!(tasks[0].id, escalation_id);
    assert!(
        tasks[0]
            .tags
            .iter()
            .any(|tag| tag == "ci-evidence-incomplete")
    );
    for folded in filed["folded"].as_array().unwrap() {
        assert_eq!(folded["covered_by_task_id"], json!(escalation_id));
    }

    // A later sweep with the same persistent leaf reuses the escalation owner
    // and keeps the sweep non-deferred without filing a waiter task.
    let repeated = sweep(&runtime, vec![outer, mid.clone()], &escalated);
    assert_fields!(
        "repeat sweep", &repeated,
        "outcome" => "current_failures", "filed_count" => 0, "pilot_candidate_count" => 0,
        "deferred_count" => 0, "evidence_incomplete.0.outcome" => "existing",
    );
    expect_open_tasks("repeat sweep", &runtime, 1, &repeated);

    // Even when a leaf appears only in `persistently_incomplete` beside an
    // unrelated complete failure, the waiter still does not file alone.
    let (_root, runtime, commits) = operator_commits("", 1);
    let other_failure = crafted_job_run(
        &commits[0],
        9_400,
        "thread 'unrelated_test' panicked at src/lib.rs:5:1:\nbroke\n",
    );
    let mut leaf_only = escalated_leaf;
    leaf_only["run_id"] = json!(8_201);
    let mut waiter_only = mid;
    waiter_only["run_id"] = json!(8_201);
    waiter_only["actual_checkout_shas"] = json!([commits[0]]);
    waiter_only["event_reported_head_sha"] = json!(commits[0]);
    let extra = json!({"persistently_incomplete": [leaf_only]});
    let mixed = sweep(&runtime, vec![waiter_only, other_failure], &extra);
    assert_fields!(
        "mixed snapshot", &mixed,
        "outcome" => "current_failures", "filed_count" => 1, "pilot_candidate_count" => 1,
        "deferred_count" => 0, "folded_count" => 1, "pilot_candidates.0.job" => "build",
    );
    expect_open_tasks("mixed snapshot", &runtime, 1, &mixed);
}

/// B4: newer red runs on task branches origin has since deleted outnumber the
/// agent-main failure and carry more failed jobs than the job-log budget, so a
/// slot or log read spent on them would starve agent-main.
#[test]
fn ci_retired_ref_candidates_do_not_starve_an_agent_main_failure() {
    isolate_with_fake_gh!("ci_retired_ref_candidates_do_not_starve_an_agent_main_failure");
    let mut workspace = Workspace::new();
    let log = ci_log(&[
        CHECKOUT,
        "##[group]Run cargo nextest run --workspace",
        "##[endgroup]",
        "        FAIL [   0.120s] orbit-core::ci_failure_goldens sweep::landing_red",
        "thread 'sweep::landing_red' panicked at crates/orbit-core/tests/sweep.rs:9:5:",
        ASSERT_FAILED,
        "error: test run failed",
        EXIT_101,
    ]);
    workspace.push_red_run(8_100, 9_200, &log);
    let retired_runs = [8_101, 8_102, 8_103, 8_104];
    for run_id in retired_runs {
        workspace.publish_red_run(
            &format!("task/{run_id}-retired"),
            "pull_request",
            &sha('3'),
            run_id,
            &[run_id * 10, run_id * 10 + 1],
            &log,
        );
    }

    let (evidence, filed) = workspace.sweep();

    assert_fields!("evidence", &evidence, "retryable_errors" => json!([]));
    let current = evidence["current_failures"].as_array().unwrap();
    assert_eq!(current.len(), 1, "{evidence:#}");
    assert_fields!(
        "current failure", &current[0],
        "run_id" => 8_100, "investigated" => true, "diagnostic_unit.job_id" => 9_200,
    );
    let stale = evidence["stale_or_superseded"].as_array().unwrap();
    assert_eq!(stale.len(), retired_runs.len(), "{stale:#?}");
    assert!(
        stale
            .iter()
            .all(|entry| entry["reason"] == json!("ref_no_longer_exists")),
        "{stale:#?}"
    );
    let calls = std::fs::read_to_string(workspace.state.join("calls")).unwrap();
    let log_reads: Vec<&str> = calls
        .lines()
        .filter(|call| call.contains("--log"))
        .collect();
    assert!(
        log_reads
            .iter()
            .all(|call| call.starts_with("run view 8100 ")),
        "no job-log read is spent on a retired ref: {log_reads:?}"
    );
    assert!(!log_reads.is_empty(), "{calls}");
    let output = filed.expect("the agent-main failure is filed");
    assert_fields!("filing", &output, "outcome" => "current_failures");
    expect_open_tasks("filing", &workspace.runtime, 1, &output);
}

/// A pull-request job log with the workspace checkout of `pr_head` and a second
/// checkout of [`HELPER_MERGE_COMMIT`]. When `helper_nested` is set, the second
/// checkout is the sparse helper under the workspace directory; otherwise both
/// checkouts populate the workspace root and genuinely disagree.
fn two_checkout_log(pr_head: &str, helper_nested: bool) -> String {
    let workspace_dir = "/home/runner/work/orbit/orbit";
    let helper_dir = if helper_nested {
        "/home/runner/work/orbit/orbit/.orbit/tmp/workflow-ci"
    } else {
        workspace_dir
    };
    let mut log = String::new();
    for (step, directory, sha) in [
        ("Run actions/checkout@v4", workspace_dir, pr_head),
        (
            "Check out workflow CI helpers",
            helper_dir,
            HELPER_MERGE_COMMIT,
        ),
    ] {
        if helper_nested && directory != workspace_dir {
            log.push_str(&gh_line(step, "  path: .orbit/tmp/workflow-ci"));
        }
        let subject = if sha == HELPER_MERGE_COMMIT {
            format!("Merge {pr_head} into {HELPER_MERGE_PARENT}")
        } else {
            "pr head".to_string()
        };
        for payload in [
            format!("Working directory is '{directory}'"),
            format!("[command]/usr/bin/git init {directory}"),
            "##[group]Checking out the ref".to_string(),
            format!("[command]/usr/bin/git checkout --progress --force {sha}"),
            format!("HEAD is now at {} {subject}", &sha[..7]),
            "[command]/usr/bin/git log -1 --format=%H".to_string(),
            sha.to_string(),
        ] {
            log.push_str(&gh_line(step, &payload));
        }
    }
    log + &panicked_log("repository_regression", false)
}

fn failure_by_run(evidence: &Value, run_id: u64) -> &Value {
    ["current_failures", "branch_failures"]
        .into_iter()
        .find_map(|key| {
            evidence[key]
                .as_array()
                .and_then(|runs| runs.iter().find(|run| run["run_id"] == run_id))
        })
        .unwrap_or_else(|| panic!("run {run_id} was not investigated: {evidence:#}"))
}

/// The PR-head checkout plus the nested helper checkout of the merge commit is
/// one observed identity, the PR head. Filing must not record
/// `job_evidence_identity` for that job.
#[test]
fn ci_pull_request_helper_checkout_is_admitted_as_the_workspace_head() {
    isolate_with_fake_gh!("ci_pull_request_helper_checkout_is_admitted_as_the_workspace_head");
    let mut workspace = Workspace::new();
    let pr_head = workspace.head.clone();
    let log = two_checkout_log(&pr_head, true);
    workspace.push_branch_run("feature/helper-checkout", 8_300, &[9_300], &log);

    let (evidence, filed) = workspace.sweep();
    assert_fields!(
        "checkout identity", failure_by_run(&evidence, 8_300),
        "checkout_identity.state" => "observed", "actual_checkout_shas" => json!([pr_head]),
        "checkout_identity.observed_shas" => json!([pr_head]),
    );
    let output = filed.expect("the helper checkout must not block filing");
    let rendered = serde_json::to_string(&output).unwrap();
    assert!(!rendered.contains("job_evidence_identity"), "{output:#}");
    let tasks = expect_open_tasks("filing", &workspace.runtime, 1, &output);
    let description = &tasks[0].description;
    let checked_out = |sha: &str| format!("Commit the runner actually checked out: `{sha}`");
    assert!(
        description.contains(&checked_out(&pr_head)),
        "{description}"
    );
    assert!(
        !description.contains(&checked_out(HELPER_MERGE_COMMIT)),
        "{description}"
    );
}

/// Workspace checkouts whose revisions disagree stay ambiguous, and filing
/// still reports the retryable identity gap: two checkouts of the workspace
/// root naming different commits, and a later run step that returns to the
/// workspace without announcing its directory after a nested helper checkout.
#[test]
fn ci_ambiguous_workspace_checkouts_stay_unobserved() {
    isolate_with_fake_gh!("ci_ambiguous_workspace_checkouts_stay_unobserved");
    for (case, run_id, other_sha) in [
        ("disagreeing roots", 8_301, HELPER_MERGE_COMMIT),
        ("revision change after helper", 8_302, HELPER_MERGE_PARENT),
    ] {
        let mut workspace = Workspace::new();
        let head = workspace.head.clone();
        let log = if other_sha == HELPER_MERGE_COMMIT {
            two_checkout_log(&head, false)
        } else {
            let log = two_checkout_log(&head, true);
            let test_start = gh_line(FAILED_STEP, "##[group]Run cargo test");
            let change = [
                "##[group]Run git checkout",
                "##[endgroup]",
                &format!("[command]/usr/bin/git checkout --progress --force {other_sha}"),
                "HEAD is now at ccccccc another revision",
            ]
            .map(|line| gh_line("Change revision", line))
            .concat();
            log.replace(&test_start, &format!("{change}{test_start}"))
        };
        workspace.push_red_run(run_id, run_id + 1_000, &log);

        let (evidence, filed) = workspace.sweep();
        assert_fields!(
            case, failure_by_run(&evidence, run_id),
            "checkout_identity.state" => "ambiguous",
            "actual_checkout_shas" => json!([head, other_sha]),
        );
        let output = retryable_sweep_error(filed, "ambiguous workspace checkouts stay retryable");
        let reason = output["errors"]
            .as_array()
            .and_then(|errors| {
                errors
                    .iter()
                    .find(|error| error["operation"] == "job_evidence_identity")
            })
            .unwrap_or_else(|| panic!("{case}: missing job_evidence_identity: {output:#}"));
        assert_fields!(case, reason, "stage" => "registration", "retryable" => true);
        let text = reason["message"].as_str().unwrap();
        for expected in [
            "state=ambiguous",
            "checkout_sha_count=2",
            "checkout_sha_count_is_one=false",
        ] {
            assert!(text.contains(expected), "{case}: {output:#}");
        }
        expect_open_tasks(case, &workspace.runtime, 0, &output);
    }
}

/// A run whose display is truncated while its source log is complete.
fn truncated_run(checkout: &str, job_id: u64, unit: Value) -> Value {
    let mut run = crafted_job_run(checkout, job_id, "truncated display");
    run["log_truncated"] = json!(true);
    run["log_source_complete"] = json!(true);
    run["diagnostic_unit"] = unit;
    run
}

/// Filing intake decodes `diagnostic_unit` once and preserves compatibility
/// (absent v1 units, absent/valid v2 units, region reporting) while refusing
/// malformed or misattributed v2 regions and misattributed truncated commands.
#[test]
fn diagnostic_unit_compatibility_and_refusal_cases() {
    isolate!("diagnostic_unit_compatibility_and_refusal_cases");
    let (_root, runtime, commits) = operator_commits("", 1);
    let checkout = &commits[0];
    let panicked = |test: &str| format!("thread '{test}' panicked at src/lib.rs:5:1:\nboom\n");
    let assert_refused = |case: &str, runs: Vec<Value>, extra: Value, message: &str| {
        let err = file_input(&runtime, evidence_input(runs, extra))
            .expect_err("the snapshot must not file")
            .to_string();
        assert!(err.contains(message), "case {case}: {err}");
    };

    // Valid schema-2 `runner_failure_regions` with a cut block files with the
    // exact region-accounting note and suppresses compiler cross-job proof.
    let region_text = concat!(
        "##[group]Run cargo test\n##[endgroup]\n",
        "error[E0063]: missing field `id`\n  --> src/lib.rs:9:5\n",
        "[... output block cut; 12 bytes not retained ...]\n",
        "##[error]Process completed with exit code 101.\n",
    );
    let valid_regions = json!({
        "kind": "runner_failure_regions",
        "complete": false,
        "command_complete": true,
        "selection_complete": true,
        "text": region_text,
        "returned_bytes": region_text.len(),
        "command_bytes": 10_000,
        "retained_source_bytes": 400,
        "omitted_bytes": 9_600,
        "assertion_payload_omitted_bytes": 120,
        "failure_anchor_count": 3,
        "job_id": 9_601,
        "step": "Run CI",
    });
    let filed = file(
        &runtime,
        vec![truncated_run(checkout, 9_601, valid_regions.clone())],
    );
    assert_fields!("valid regions", &filed, "filed_count" => 1);
    let tasks = expect_open_tasks("valid regions", &runtime, 1, &filed);
    let description = &tasks[0].description;
    for expected in [
        "9600 of 10000 source bytes omitted, including 120 assertion payload bytes. All 3 recognized failure anchors",
        "A block cut short of its end is marked in the text",
    ] {
        assert!(description.contains(expected), "{description}");
    }
    assert!(
        !description.contains("Compiler cause identity:"),
        "partial failure regions must not claim an exhaustive compiler cause: {description}"
    );

    // A legacy version-1 snapshot without `diagnostic_unit` keeps the legacy
    // recollection refusal rather than failing decode or looking like bad regions.
    let mut legacy = crafted_job_run(checkout, 9_600, &panicked("legacy_case"));
    legacy.as_object_mut().unwrap().remove("diagnostic_unit");
    assert_refused(
        "legacy v1",
        vec![legacy],
        json!({"schema_version": 1}),
        "legacy run-scoped evidence has no verified job binding",
    );

    // Malformed or misattributed v2 `runner_failure_regions` must be rejected
    // even when `log_truncated` is false and `log_excerpt` has a concrete diagnostic.
    // Hand-aligned table.
    #[rustfmt::skip]
    let rows = [
        ("contradictory omission sum", "command_bytes",                   json!(9_999)),
        ("incomplete selection",       "selection_complete",              json!(false)),
        ("assertions exceed omitted",  "assertion_payload_omitted_bytes", json!(9_601)),
        ("wrong job_id",               "job_id",                          json!(9_999)),
        ("mismatched step",            "step",                            json!("Other Step")),
    ];
    for (case, field, value) in rows {
        let mut bad_run = crafted_job_run(
            checkout,
            9_601,
            &panicked("fallback_must_not_hide_bad_regions"),
        );
        bad_run["log_truncated"] = json!(false);
        bad_run["log_source_complete"] = json!(true);
        bad_run["diagnostic_unit"] = valid_regions.clone();
        bad_run["diagnostic_unit"][field] = value;
        let message =
            "failure regions have invalid completeness, omission accounting or attribution";
        assert_refused(case, vec![bad_run], json!({}), message);
    }

    // A mismatched step on a `runner_command` cannot rescue a truncated excerpt.
    let wrong_step = json!({
        "kind": "runner_command", "complete": true, "job_id": 9_602,
        "step": "Wrong Step", "text": "error: test failed\n",
    });
    assert_refused(
        "mismatched runner_command step",
        vec![truncated_run(checkout, 9_602, wrong_step)],
        json!({}),
        "job diagnostic evidence is missing or truncated",
    );
}

/// A `Coverage` run on `agent-main` whose job log budget ran out three sweeps
/// in a row, so its evidence is incomplete. `created_at` and the reported
/// heads are left out when `None`.
fn incomplete_landing_run(
    run_id: u64,
    created_at: Option<&str>,
    event_reported_head_sha: Option<&str>,
    reported_head_sha: Option<&str>,
) -> Value {
    let mut entry = json!({
        "run_id": run_id,
        "job_id": run_id * 10,
        "workflow": "Coverage",
        "event": "schedule",
        "head_branch": "agent-main",
        "ref_kind": "integration",
        "url": format!("https://github.com/acme/orbit/actions/runs/{run_id}"),
        "consecutive_sweeps": 3,
        "failed_jobs": [{"job_id": run_id * 10, "name": "coverage", "conclusion": "failure"}],
        "evidence_gaps": [{
            "stage": "investigation",
            "operation": "job_log_budget",
            "run_id": run_id,
            "job_id": run_id * 10,
            "consecutive_sweeps": 3,
            "message": "job evidence was not collected because max_job_log_reads was exhausted",
        }],
    });
    for (key, value) in [
        ("created_at", created_at),
        ("event_reported_head_sha", event_reported_head_sha),
        ("reported_head_sha", reported_head_sha),
    ] {
        if let Some(value) = value {
            entry[key] = json!(value);
        }
    }
    entry
}

/// File a sweep whose only evidence is `runs` with incomplete landing evidence.
fn file_landing(runtime: &Run, runs: Vec<Value>) -> Value {
    let input = evidence_input(Vec::new(), json!({"landing_evidence_incomplete": runs}));
    file_input(runtime, input).expect("landing sweep")
}

/// A workspace whose first incomplete `Coverage` run escalated to a task that
/// is now Done.
fn escalated_done(
    run_id: u64,
    event_head: Option<&str>,
    reported_head: Option<&str>,
) -> (TempDir, Run, Vec<String>, Task) {
    let (root, runtime, commits) = operator_commits("", 1);
    let first = incomplete_landing_run(
        run_id,
        Some("2026-10-10T06:00:00Z"),
        event_head,
        reported_head,
    );
    let initial = file_landing(&runtime, vec![first]);
    assert_fields!(
        "initial escalation", &initial,
        "outcome" => "current_failures", "evidence_incomplete.0.outcome" => "filed",
    );
    let id = initial["evidence_incomplete"][0]["task_id"]
        .as_str()
        .unwrap();
    set_status(&runtime, id, TaskStatus::Done);
    let done = get_task(&runtime, id);
    (root, runtime, commits, done)
}

/// A sweep past the Done task `old` escalated a new open task instead of
/// reusing it.
fn assert_new_escalation(case: &str, runtime: &Run, out: &Value, old: &Task) {
    assert_fields!(case, out, "evidence_incomplete.0.outcome" => "filed");
    let new_id = out["evidence_incomplete"][0]["task_id"].as_str().unwrap();
    assert_ne!(new_id, old.id, "{case}: {out:#}");
    let open = expect_open_tasks(case, runtime, 1, out);
    assert_eq!(open[0].id, new_id, "{case}: {out:#}");
}

#[test]
fn landing_evidence_incomplete_suppresses_done_pre_repair_and_files_newer() {
    isolate!("landing_evidence_incomplete_suppresses_done_pre_repair_and_files_newer");
    let head = sha('1');

    // 1. Pre-repair run (`created_at < done.updated_at`) is suppressed as
    // `repaired_pending_rerun` and renders `event_reported_head_sha` on the initial task.
    let (_root, runtime, commits, done_task) = escalated_done(COVERAGE_RUN, Some(&head), None);
    assert!(
        done_task
            .description
            .contains(&format!("reported head `{head}`")),
        "expected event_reported_head_sha in escalated description:\n{}",
        done_task.description
    );
    let pre_repair = (done_task.updated_at - Duration::minutes(5)).to_rfc3339();
    let leaf = incomplete_landing_run(COVERAGE_RUN, Some(&pre_repair), Some(&head), None);
    let suppressed = file_landing(&runtime, vec![leaf.clone()]);
    assert_fields!(
        "pre-repair run", &suppressed,
        "outcome" => "current_failures", "filed_count" => 0, "pilot_candidate_count" => 0,
        "audit.tasks_created" => 0, "evidence_incomplete.0.outcome" => "repaired_pending_rerun",
        "evidence_incomplete.0.task_id" => done_task.id,
        "audit.evidence_incomplete_task_ids" => json!([done_task.id]),
    );
    assert!(
        suppressed["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("suppressed pending a newer run")),
        "{suppressed:#}"
    );
    expect_open_tasks("pre-repair run", &runtime, 0, &suppressed);

    // 1b. A dependency waiter whose escalated leaf was suppressed as
    // `repaired_pending_rerun` must fold onto that Done task rather than filing
    // as an ownerless failure.
    let log = waiter_log(COVERAGE_RUN, COVERAGE_RUN * 10, "coverage");
    let mut waiter = crafted_job_run(&commits[0], 9_901, &log);
    waiter["run_id"] = json!(COVERAGE_RUN);
    waiter["workflow"] = json!("Coverage");
    waiter["created_at"] = json!(&pre_repair);
    let extra =
        json!({"persistently_incomplete": [leaf.clone()], "landing_evidence_incomplete": [leaf]});
    let input = evidence_input(vec![waiter], extra);
    let waiter_out = file_input(&runtime, input).expect("waiter beside repaired leaf");
    assert_fields!(
        "waiter beside repaired leaf", &waiter_out,
        "outcome" => "current_failures", "filed_count" => 0, "folded_count" => 1,
        "folded.0.covered_by_task_id" => done_task.id,
    );
    expect_open_tasks("waiter beside repaired leaf", &runtime, 0, &waiter_out);

    // 2. Fallback to `reported_head_sha` when `event_reported_head_sha` is absent.
    let fallback = sha('2');
    let (_root, _runtime, _commits, fallback_task) =
        escalated_done(COVERAGE_RUN, None, Some(&fallback));
    let description = &fallback_task.description;
    assert!(
        description.contains(&format!("reported head `{fallback}`")),
        "{description}"
    );

    // 3. Newer runs (`created_at == updated_at`, `created_at > updated_at`),
    // missing/unparseable `created_at`, and groups mixing pre- and post-repair runs
    // must still escalate and file a new task.
    // Hand-aligned table.
    #[rustfmt::skip]
    let rows = [
        ("created_at_equal_to_updated_at", vec![Created::After(0)]),
        ("created_at_after_updated_at",    vec![Created::After(1)]),
        ("missing_created_at",             vec![Created::Missing]),
        ("unparseable_created_at",         vec![Created::Raw("not-a-timestamp")]),
        ("mixed_pre_and_post_repair_runs", vec![Created::After(-300), Created::After(5)]),
    ];
    for (case, runs) in rows {
        let (_root, runtime, _commits, done) = escalated_done(COVERAGE_RUN, Some(&head), None);
        let runs = runs
            .iter()
            .zip(1..)
            .map(|(created, offset)| {
                let created_at = match created {
                    Created::After(seconds) => {
                        let at = done.updated_at + Duration::seconds(*seconds);
                        Some(at.to_rfc3339())
                    }
                    Created::Missing => None,
                    Created::Raw(raw) => Some(raw.to_string()),
                };
                let event_head = sha(char::from_digit(offset + 2, 10).unwrap());
                let run_id = COVERAGE_RUN + u64::from(offset);
                incomplete_landing_run(run_id, created_at.as_deref(), Some(&event_head), None)
            })
            .collect();
        let filed = file_landing(&runtime, runs);
        assert_new_escalation(case, &runtime, &filed, &done);
    }
}

fn find_task_events_log(root: &Path, task_id: &str) -> PathBuf {
    let mut stack = vec![root.join("tasks/workspaces")];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if path.file_name().and_then(|name| name.to_str()) == Some(task_id) {
                let candidate = path.join("events.jsonl");
                if candidate.is_file() {
                    return candidate;
                }
            }
            stack.push(path);
        }
    }
    panic!("events.jsonl for {task_id} under {root:?}");
}

fn corrupt_task_artifact_blob(runtime: &Run, task_id: &str) {
    let manifest = task::get_task_artifact_manifest(runtime.stored(), task_id)
        .expect("artifact manifest remains readable");
    assert_eq!(manifest.len(), 1, "expected the fixture artifact");
    let events = find_task_events_log(&runtime.base().global_root(), task_id);
    let bundle = events.parent().expect("task bundle directory");
    let payload = bundle.join("artifacts").join(&manifest[0].blob);
    assert!(
        payload.is_file(),
        "fixture payload must exist before removal"
    );
    std::fs::remove_file(&payload).expect("remove fixture artifact payload");
    assert!(
        matches!(
            task::get_task(runtime.stored(), task_id),
            Err(orbit_common::OrbitError::TaskBundleCorrupt { .. })
        ),
        "strict task reads must reject the missing payload"
    );
    assert!(
        task::list_task_metadata(runtime.stored())
            .expect("metadata remains readable")
            .iter()
            .any(|row| row.id == task_id),
        "metadata listing must retain the task"
    );
}

fn set_done_completion_time(global_root: &Path, task_id: &str, completed_at: DateTime<Utc>) {
    let events_path = find_task_events_log(global_root, task_id);
    let raw = std::fs::read_to_string(&events_path).unwrap();
    let mut updated = String::new();
    let mut saw_done = false;
    for line in raw.lines() {
        let mut row: TaskEventRowV2 = serde_json::from_str(line).unwrap();
        if row.to_status == Some(TaskStatus::Done) {
            row.at = completed_at;
            saw_done = true;
        } else {
            row.at = completed_at - Duration::minutes(10);
        }
        updated.push_str(&serde_json::to_string(&row).unwrap());
        updated.push('\n');
    }
    assert!(saw_done, "no Done transition in {events_path:?}: {raw}");
    std::fs::write(events_path, updated).unwrap();
}

#[test]
fn landing_evidence_incomplete_uses_done_completion_time_across_comments() {
    isolate!("landing_evidence_incomplete_uses_done_completion_time_across_comments");

    let t0 = DateTime::parse_from_rfc3339("2026-10-10T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let setup_commented_done = || {
        let (root, runtime, _commits, done) = escalated_done(48_666_298_001, Some(&sha('1')), None);
        set_done_completion_time(&runtime.base().global_root(), &done.id, t0);
        patch_task(&runtime, &done.id, |p| {
            p.comment = Some("operator note after completion".into());
        });
        let done_task = get_task(&runtime, &done.id);
        assert_eq!(done_task.status, TaskStatus::Done);
        assert!(
            done_task.updated_at > t0,
            "comment must advance updated_at ({}) past T0 ({t0})",
            done_task.updated_at
        );
        let recorded_done_at = history(&runtime, &done.id)
            .into_iter()
            .rev()
            .find(|entry| entry.to_status == Some(TaskStatus::Done))
            .unwrap()
            .at;
        assert_eq!(recorded_done_at, t0);
        (root, runtime, done_task)
    };

    let run_sweep = |runtime: &Run, now: DateTime<Utc>, run_id, created_at: DateTime<Utc>| {
        let timed_rt = with_ci_failure_time(runtime.clone(), now);
        let created_at = created_at.to_rfc3339();
        let run = incomplete_landing_run(run_id, Some(&created_at), Some(&sha('2')), None);
        file_landing(&timed_rt, vec![run])
    };

    // Pre-repair runs (`created_at < T0`) within the 30-day lookback are still
    // suppressed as `repaired_pending_rerun` even after a comment advances
    // `updated_at`, including right at the 30-day boundary. Runs created at T0 or
    // strictly after T0 (still before `updated_at`), and pre-repair runs once T0
    // falls outside the lookback despite a recent comment keeping `updated_at`
    // within 30 days, must file a new escalation.
    let (minutes, days) = (Duration::minutes, Duration::days);
    let expired = days(30) + Duration::seconds(1);
    // (case, sweep clock and run `created_at` after T0, run id, suppressed)
    // Hand-aligned table.
    #[rustfmt::skip]
    let rows = [
        ("within_lookback",                        days(1),  minutes(-5), 48_666_298_002, true),
        ("at_lookback_boundary",                   days(30), minutes(-5), 48_666_298_003, true),
        ("created_at_t0",                          days(1),  minutes(0),  48_666_298_004, false),
        ("created_after_t0_before_comment",        days(1),  minutes(5),  48_666_298_005, false),
        ("expired_lookback_despite_recent_comment", expired, minutes(-5), 48_666_298_006, false),
    ];
    for (case, now, created, run_id, suppressed) in rows {
        let (_root, runtime, done_task) = setup_commented_done();
        let now = t0 + now;
        if case.starts_with("expired") {
            assert!(
                done_task.updated_at >= now - days(30),
                "updated_at ({}) must remain inside the 30-day window relative to {now}",
                done_task.updated_at
            );
        }
        let out = run_sweep(&runtime, now, run_id, t0 + created);
        if suppressed {
            assert_fields!(
                case, &out,
                "evidence_incomplete.0.outcome" => "repaired_pending_rerun",
                "evidence_incomplete.0.task_id" => done_task.id, "filed_count" => 0,
            );
            expect_open_tasks(case, &runtime, 0, &out);
        } else {
            assert_new_escalation(case, &runtime, &out, &done_task);
        }
    }
}

fn corrupt_task_events_log(runtime: &Run, task_id: &str) {
    let events_path = find_task_events_log(&runtime.base().global_root(), task_id);
    let mut damaged = b"{not valid jsonl\n".to_vec();
    damaged.extend_from_slice(&std::fs::read(&events_path).unwrap());
    std::fs::write(events_path, damaged).unwrap();
    assert!(
        task::get_task_history(runtime.stored(), task_id).is_err(),
        "damaged events.jsonl must fail history reads"
    );
    let metadata = task::list_task_metadata(runtime.stored()).expect("metadata remains readable");
    assert!(
        metadata
            .iter()
            .any(|row| row.id == task_id && row.status == TaskStatus::Done),
        "metadata listing must retain the Done row"
    );
}

/// Corrupt Done task `id`'s event log, leaving its metadata readable, and
/// return a runtime whose clock is just past the task's 30-day lookback.
fn expired_with_unreadable_history(runtime: &Run, id: &str) -> Run {
    let updated_at = get_task(runtime, id).updated_at;
    corrupt_task_events_log(runtime, id);
    let now = updated_at + Duration::days(30) + Duration::seconds(1);
    with_ci_failure_time(runtime.clone(), now)
}

#[test]
fn landing_evidence_incomplete_ignores_expired_done_task_with_unreadable_history() {
    isolate!("landing_evidence_incomplete_ignores_expired_done_task_with_unreadable_history");
    let (_root, runtime, commits, done_task) =
        escalated_done(48_666_298_011, Some(&sha('1')), None);
    let timed_rt = expired_with_unreadable_history(&runtime, &done_task.id);
    let pre_repair_ts = (done_task.updated_at - Duration::minutes(5)).to_rfc3339();
    let input = evidence_input(
        vec![failure(&sandbox_at(277, 25), 0, &commits[0])],
        json!({
            "landing_evidence_incomplete": [incomplete_landing_run(
                48_666_298_012,
                Some(&pre_repair_ts),
                Some(&sha('2')),
                None,
            )]
        }),
    );

    let out = file_input(&timed_rt, input)
        .expect("expired repair with unreadable history must not abort filing");
    assert_fields!(
        "filing", &out,
        "outcome" => "current_failures", "evidence_incomplete.0.outcome" => "filed",
        "filed_count" => 1, "filed.0.workflow" => "CI",
    );
    let new_escalation_id = out["evidence_incomplete"][0]["task_id"].as_str().unwrap();
    assert_ne!(new_escalation_id, done_task.id, "{out:#}");
    let diagnosed_id = out["filed"][0]["task_id"].as_str().unwrap();
    let open_proposed: Vec<_> = task::list_task_metadata(runtime.stored())
        .expect("metadata listing after filing")
        .into_iter()
        .filter(|task| task.tags.iter().any(|tag| tag == "ci-failure-sweep"))
        .filter(|task| task.status == TaskStatus::Proposed)
        .collect();
    assert_eq!(open_proposed.len(), 2, "{out:#}");
    for id in [new_escalation_id, diagnosed_id] {
        assert!(open_proposed.iter().any(|task| task.id == id), "{out:#}");
        assert_status(&runtime, id, TaskStatus::Proposed);
    }
}

/// An expired Done repair has readable metadata and unreadable events.jsonl.
/// Exact key: the new snapshot shares its failure_key. Legacy key: the repair
/// carries the failure's per-job legacy key while the new snapshot carries a
/// distinct test-scoped failure_key. Superseding owner: a Rejected repair's
/// expired Done replacement does not keep it from filing again.
#[test]
fn ci_filing_ignores_expired_done_owner_with_unreadable_history() {
    isolate!("ci_filing_ignores_expired_done_owner_with_unreadable_history");
    // (case, log, the new snapshot keeps the failure_key, the Done task replaces a rejected one)
    // Hand-aligned table.
    #[rustfmt::skip]
    let rows = [
        ("exact key",         sandbox_at(277, 25),                    true,  false),
        ("legacy key",        "assertion failed: a == b\n".to_string(), false, false),
        ("superseding owner", sandbox_at(277, 25),                    true,  true),
    ];
    for (case, log, same_key, superseding) in rows {
        let (_root, runtime, commits) = operator_commits("", 1);
        let first = file_one(&runtime, &log, 0, &commits[0]);
        assert_filed(&first, 1, case);
        let first_id = filed_id(&first, 0).to_string();
        let key = filed_key(&first, 0).to_string();
        let mut done_id = first_id.clone();
        if superseding {
            set_status(&runtime, &first_id, TaskStatus::Rejected);
            done_id = add_titled(&runtime, "Replacement repair").id;
            patch_task(&runtime, &done_id, |p| {
                p.relations = Some(vec![TaskRelation {
                    relation_type: TaskRelationType::Supersedes,
                    target: first_id.clone(),
                    regression: None,
                }]);
            });
        }
        set_status(&runtime, &done_id, TaskStatus::Done);
        let timed = expired_with_unreadable_history(&runtime, &done_id);

        let mut run = failure(&log, 1, &commits[0]);
        if case == "legacy key" {
            run["failed_tests"] = json!(["legacy_key_case"]);
        }
        let out = file(&timed, vec![run]);
        assert_filed(&out, 1, case);
        assert_eq!(
            out["filed"][0]["failure_key"] == json!(key),
            same_key,
            "{case}: {out:#}"
        );
        let new_id = filed_id(&out, 0);
        assert_ne!(new_id, first_id, "{case}: {out:#}");
        assert_status(&runtime, new_id, TaskStatus::Proposed);
    }
}

#[test]
fn large_set_material_coverage_ignores_unrelated_expired_done_task_with_unreadable_history() {
    isolate!(
        "large_set_material_coverage_ignores_unrelated_expired_done_task_with_unreadable_history"
    );

    let (_root, runtime, commits) = operator_commits("", 3);
    let expired = add_titled(&runtime, "Unrelated expired repair");
    set_status(&runtime, &expired.id, TaskStatus::Done);
    let expired = get_task(&runtime, &expired.id);

    // `find_covering_task_at` has a single metadata-first path for every set
    // size after its 2,048-task `list_tasks()` fallback was removed, so a small
    // live set guards against an unconditional unfiltered listing without the
    // cost of seeding 2,048 fixtures (a reintroduced size-gated fallback would
    // not be caught here). Keep unrelated live tasks alongside the eligible
    // material-coverage owner (without the exact-key tag).
    for i in 0..3 {
        add_titled(&runtime, &format!("Live backlog item {i}"));
    }
    let material_owner = add_task(
        &runtime,
        "Existing build assertion owner",
        "Covered in workflow CI failing job build failing step Run CI with normalized_error_signature assertion failed large set probe",
        "",
        vec![],
        false,
    );
    let recent_done_log = "error: recently repaired large-set failure";
    let mut recent_run = failure(recent_done_log, 0, &commits[0]);
    recent_run["current_ref_head_sha"] = json!(sha('2'));
    let recent_filed = file(&runtime, vec![recent_run]);
    assert_filed(&recent_filed, 1, "recent_done_initial");
    let recent_done_id = filed_id(&recent_filed, 0).to_string();
    set_status(&runtime, &recent_done_id, TaskStatus::Done);
    record_landing(&runtime, &recent_done_id, &commits[0], &commits[1]);
    let recent_done = get_task(&runtime, &recent_done_id);

    // Corrupt the expired task only after seeding the eligible recent repair,
    // then advance the sweep clock so `expired` is outside the 30-day window
    // while `recent_done` remains inside it.
    corrupt_task_events_log(&runtime, &expired.id);
    let now = expired.updated_at + Duration::days(30) + Duration::nanoseconds(1);
    assert!(recent_done.updated_at >= now - Duration::days(30));
    let timed_rt = with_ci_failure_time(runtime.clone(), now);

    // 1. A brand-new diagnosed failure must file without failing on the
    // excluded expired Done task's unreadable history.
    let fresh_out = file_one(&timed_rt, &sandbox_at(277, 25), 1, &commits[2]);
    assert_filed(&fresh_out, 1, "large_set_fresh_failure");
    assert_ne!(filed_id(&fresh_out, 0), expired.id);

    // 2. An eligible open task still matches via material coverage.
    let material_out = file_one(
        &timed_rt,
        "assertion failed: large set probe\n",
        2,
        &commits[2],
    );
    assert_filed(&material_out, 0, "large_set_material_coverage");
    assert_fields!(
        "open owner", &material_out,
        "skipped_existing.0.task_id" => material_owner.id,
        "skipped_existing.0.match_kind" => "material_coverage",
    );

    // 3. An eligible recent Done repair still holds pre-fix failures via
    // completed-fingerprint material coverage and LandedRepairs.
    let mut completed_run = failure(recent_done_log, 3, &commits[0]);
    completed_run["current_ref_head_sha"] = json!(sha('3'));
    let completed_out = file(&timed_rt, vec![completed_run]);
    assert_filed(&completed_out, 0, "large_set_recent_completed_coverage");
    assert_fields!(
        "recent completed", &completed_out,
        "skipped_existing.0.task_id" => recent_done_id,
        "skipped_existing.0.match_kind" => "material_coverage",
    );

    let mut repair_run = with_job(failure(recent_done_log, 4, &commits[0]), "Coverage");
    repair_run["current_ref_head_sha"] = json!(sha('4'));
    let repair_out = file(&timed_rt, vec![repair_run]);
    assert_filed(&repair_out, 0, "large_set_recent_repair");
    assert_fields!(
        "recent repair", &repair_out,
        "pending_supersession.0.task_id" => recent_done_id,
    );
}

#[test]
fn recent_unrelated_done_missing_artifact_does_not_abort_covering_scan() {
    isolate!("recent_unrelated_done_missing_artifact_does_not_abort_covering_scan");

    let (_root, runtime, commits) = operator_commits("", 2);
    let unrelated = add_titled(&runtime, "Unrelated completed task with missing artifact");
    patch_task(&runtime, &unrelated.id, |params| {
        params.upsert_artifacts = vec![TaskArtifact::from_text(
            "fixture-missing-blob.log",
            "unrelated artifact payload",
        )];
    });
    set_status(&runtime, &unrelated.id, TaskStatus::Done);
    corrupt_task_artifact_blob(&runtime, &unrelated.id);

    let material_owner = add_task(
        &runtime,
        "Existing material coverage owner",
        "Covered in workflow CI failing job build failing step Run CI with normalized_error_signature assertion failed missing blob coverage probe",
        "",
        vec![],
        false,
    );

    let unrelated_failure = file_one(&runtime, &sandbox_at(277, 25), 0, &commits[0]);
    assert_filed(&unrelated_failure, 1, "unrelated_missing_blob_candidate");
    assert_ne!(filed_id(&unrelated_failure, 0), unrelated.id);

    let matching = file_one(
        &runtime,
        "assertion failed: missing blob coverage probe\n",
        1,
        &commits[1],
    );
    assert_filed(&matching, 0, "missing_blob_material_coverage_match");
    assert_fields!(
        "valid material owner alongside unrelated missing blob", &matching,
        "skipped_existing.0.task_id" => material_owner.id,
        "skipped_existing.0.match_kind" => "material_coverage",
    );
}

/// A repeated sweep hands its reused proposed owner to a pilot even when the
/// owner carries `no-diff-expected` or its alias `no-diff-needed`; only
/// `no-pilot` (including mixed tags) suppresses the pilot candidate.
#[test]
fn reused_owner_tagged_no_diff_remains_a_pilot_candidate_unless_no_pilot() {
    isolate!("reused_owner_tagged_no_diff_remains_a_pilot_candidate_unless_no_pilot");
    let (_root, runtime, commits) = operator_commits("", 1);
    let failure = crafted_job_run(
        &commits[0],
        9_500,
        "thread 'exempt_test' panicked at src/lib.rs:5:1:\nbroke\n",
    );
    let first = file(&runtime, vec![failure.clone()]);
    assert_fields!("first filing", &first, "filed_count" => 1, "pilot_candidate_count" => 1);
    let owner = first["filed"][0]["task_id"].as_str().unwrap().to_string();

    let reused = file(&runtime, vec![failure.clone()]);
    assert_fields!(
        "reused owner", &reused,
        "filed_count" => 0, "pilot_candidate_count" => 1, "pilot_candidates.0.task_id" => owner,
    );

    for tag in ["no-diff-expected", "no-diff-needed"] {
        let mut tags = task::get_task(runtime.stored(), &owner).unwrap().tags;
        tags.retain(|existing| !existing.starts_with("no-diff-") && existing != "no-pilot");
        tags.push(tag.to_string());
        patch_task(&runtime, &owner, |p| p.tags = Some(tags));
        let candidate = file(&runtime, vec![failure.clone()]);
        assert_fields!(
            tag, &candidate,
            "filed_count" => 0, "pilot_candidate_count" => 1, "pilot_candidates.0.task_id" => owner,
            "skipped_existing.0.task_id" => owner,
        );
    }

    for blocked_tags in [vec!["no-pilot"], vec!["no-diff-expected", "no-pilot"]] {
        let mut tags = task::get_task(runtime.stored(), &owner).unwrap().tags;
        tags.retain(|existing| !existing.starts_with("no-diff-") && existing != "no-pilot");
        tags.extend(blocked_tags.iter().map(|tag| (*tag).to_string()));
        patch_task(&runtime, &owner, |p| p.tags = Some(tags));
        let skipped = file(&runtime, vec![failure.clone()]);
        assert_fields!(
            "no-pilot", &skipped,
            "filed_count" => 0, "pilot_candidate_count" => 0, "pilot_candidates" => json!([]),
            "skipped_existing.0.task_id" => owner,
        );
    }
}
