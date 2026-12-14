//! Whole CI-failure sweeps: host-owned collection through a substitute `gh`,
//! then filing, against a workspace whose `origin` is a local bare remote.
//!
//! `PATH` is process-global, so each test body re-runs in an isolated child of
//! this binary with the substitute first on `PATH`. The substitute answers
//! from files the child writes under `$HOME/gh-state` (the substitute runs under a
//! cleared environment, so `HOME` is the only channel); the child also gets
//! `ORBIT_FAKE_GH_STATE` pointing there for its own use.

use orbit_core::app::task;
use orbit_core::runtime::Run;
use orbit_engine::Dispatch;
use orbit_engine::RunLifecycle;
use orbit_tools::ToolContext;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::PipelineState;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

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

/// The merge commit the helper checkout lands, distinct from any workspace head
/// these tests build.
const HELPER_MERGE_COMMIT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

const HELPER_MERGE_PARENT: &str = "cccccccccccccccccccccccccccccccccccccccc";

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

    /// Publish one more completed red push run of `CI` on agent-main whose
    /// single failed job serves `log` for every log read.
    pub(crate) fn push_red_run(&mut self, run_id: u64, job_id: u64, log: &str) {
        let head = self.head.clone();
        self.publish_red_run("agent-main", "push", &head, run_id, &[job_id], log);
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
        write_json(&self.state.join(format!("run-{run_id}.json")), &view);
        std::fs::write(
            self.state.join(format!("run-{run_id}.log")),
            "Dependabot\tUpdate dependencies\tsecurity_update_not_possible\n",
        )
        .unwrap();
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
        write_json(&self.state.join(format!("run-{run_id}.json")), &view);
        std::fs::write(
            self.state.join(format!("run-{run_id}.log")),
            log.replace("{checkout}", &self.head),
        )
        .unwrap();
        self.runs.insert(0, run);
        write_json(&self.state.join("runs.json"), &json!(self.runs));
    }

    /// One scheduled sweep: a fresh job run identity, collection, then filing.
    pub(crate) fn sweep(&self) -> (Value, Result<Value, String>) {
        let job_run = orbit_core::test_support::EngineHost::new(&self.runtime)
            .insert_job_run(
                "ci_failure_sweep_pipeline",
                1,
                chrono::Utc::now(),
                Some(json!({"integration_branch": "agent-main"})),
                None,
            )
            .unwrap();
        let collected = orbit_engine::execute_deterministic_action(
            &orbit_core::test_support::EngineHost::new(&self.runtime),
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
        let filed = orbit_core::test_support::EngineHost::new(&self.runtime)
            .run_deterministic(
                "file_ci_failure_tasks",
                &json!({}),
                // The activity dispatcher adds the run identity in production.
                &json!({"ci_evidence": evidence, "job_run_id": job_run.run_id}),
                ToolContext::default(),
            )
            .map_err(|error| error.to_string());
        let mut state = PipelineState::new(
            job_run.run_id.clone(),
            job_run.job_id,
            job_run.input.unwrap(),
        );
        state.record_pipeline_output("collect", collected);
        if let Ok(output) = &filed {
            state.record_pipeline_output("file", output.clone());
        }
        orbit_core::app::run::write_run_state(self.runtime.stored(), &job_run.run_id, &state)
            .unwrap();
        (evidence, filed)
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

#[test]
fn admission_archives_repair_only_after_consecutive_passing_base_jobs() {
    if !isolated_with_fake_gh(
        "sweep::admission_archives_repair_only_after_consecutive_passing_base_jobs",
    ) {
        return;
    }
    let mut workspace = Workspace::with_config(
        "[workflow]\nbase_branch = \"agent-main\"\nci_sweep_resolution_runs = 3\n",
    );
    let log = [
        "HEAD is now at {checkout} Merge into agent-main",
        "##[group]Run cargo test",
        "##[endgroup]",
        "error[E0063]: missing field `actor`",
        "   --> src/lib.rs:9:5",
        "##[error]Process completed with exit code 101.",
    ]
    .map(|line| format!("{JOB_NAME}\t{FAILED_STEP}\t2026-10-10T06:37:01Z {line}\n"))
    .concat();
    workspace.push_red_run(8100, 9200, &log);
    let (_, filed) = workspace.sweep();
    let filed = filed.unwrap();
    let id = super::filed_id(&filed, 0);
    super::set_status(&workspace.runtime, id, TaskStatus::Backlog);

    workspace.push_job_result(8101, "success");
    workspace.push_job_result(8102, "skipped");
    workspace.push_job_result(8103, "success");
    workspace.push_job_result(8104, "success");
    workspace.sweep().1.unwrap();
    let admission = |rt: &Run| {
        orbit_core::test_support::EngineHost::new(rt)
            .run_deterministic(
                "list_backlog_tasks",
                &json!({}),
                &json!({}),
                ToolContext::default(),
            )
            .unwrap()
    };
    admission(&workspace.runtime);
    assert_eq!(
        super::get_task(&workspace.runtime, id).status,
        TaskStatus::Backlog
    );

    workspace.push_job_result(8105, "success");
    workspace.sweep().1.unwrap();
    let output = admission(&workspace.runtime);
    assert!(
        !output["task_ids"].as_array().unwrap().contains(&json!(id)),
        "{output}"
    );
    assert_eq!(
        super::get_task(&workspace.runtime, id).status,
        TaskStatus::Archived
    );
    let evidence = super::comments(&workspace.runtime, id)
        .pop()
        .unwrap()
        .message;
    for expected in [
        JOB_NAME,
        &workspace.head,
        "run 8103",
        "run 8104",
        "run 8105",
        "resolved elsewhere",
    ] {
        assert!(evidence.contains(expected), "{evidence}");
    }
    assert_eq!(
        task::get_task_history(workspace.runtime.stored(), id)
            .unwrap()
            .last()
            .unwrap()
            .event,
        "ci_failure_resolved_elsewhere"
    );
    admission(&workspace.runtime);
    assert_eq!(
        super::comments(&workspace.runtime, id)
            .iter()
            .filter(|comment| comment.message.contains("Archived as resolved elsewhere"))
            .count(),
        1
    );

    // A recurrence after green is a new repair, even within the window for
    // suppressing findings an operator has archived.
    workspace.push_red_run(8106, 9206, &log);
    let recur = workspace.sweep().1.unwrap();
    super::assert_filed(&recur, 1, "the named job failed again");
    assert_ne!(super::filed_id(&recur, 0), id);
}

#[test]
fn newer_ci_evidence_cannot_resolve_backlog_repairs() {
    if !isolated_with_fake_gh("sweep::newer_ci_evidence_cannot_resolve_backlog_repairs") {
        return;
    }
    let mut workspace = Workspace::with_config(
        "[workflow]\nbase_branch = \"agent-main\"\nci_sweep_resolution_runs = 3\n",
    );
    let log = [
        "HEAD is now at {checkout} Merge into agent-main",
        "##[group]Run cargo test",
        "##[endgroup]",
        "error[E0063]: missing field `actor`",
        "   --> src/lib.rs:9:5",
        "##[error]Process completed with exit code 101.",
    ]
    .map(|line| format!("{JOB_NAME}\t{FAILED_STEP}\t2026-10-10T06:37:01Z {line}\n"))
    .concat();
    workspace.push_red_run(8100, 9200, &log);
    let (_, filed) = workspace.sweep();
    let filed = filed.unwrap();
    let id = super::filed_id(&filed, 0);
    super::set_status(&workspace.runtime, id, TaskStatus::Backlog);
    for run in 8101..=8103 {
        workspace.push_job_result(run, "success");
    }
    let (mut evidence, filed) = workspace.sweep();
    filed.unwrap();
    assert_eq!(evidence["schema_version"], 2);
    assert_eq!(evidence["collected"], true);
    assert!(
        !evidence["base_job_runs"]["workflows"]
            .as_object()
            .unwrap()
            .is_empty()
    );

    let persist = |evidence: &Value| {
        let job = orbit_core::test_support::EngineHost::new(&workspace.runtime)
            .insert_job_run(
                "ci_failure_sweep_pipeline",
                1,
                chrono::Utc::now(),
                Some(json!({"integration_branch": "agent-main"})),
                None,
            )
            .unwrap();
        let mut state = PipelineState::new(job.run_id.clone(), job.job_id, job.input.unwrap());
        state.record_pipeline_output("collect", json!({"ci_evidence": evidence}));
        orbit_core::app::run::write_run_state(workspace.runtime.stored(), &job.run_id, &state)
            .unwrap();
    };
    evidence["schema_version"] = json!(3);
    persist(&evidence);
    let candidate = super::get_task(&workspace.runtime, id);
    assert!(
        !orbit_core::test_support::has_ci_sweep_resolution(workspace.runtime.stored()).unwrap()
    );
    assert!(
        orbit_core::test_support::ci_sweep_resolution(workspace.runtime.stored(), &candidate)
            .unwrap()
            .is_none()
    );
    assert!(
        orbit_core::test_support::refuse_resolved_ci_repair(workspace.runtime.stored(), id).is_ok()
    );
    assert_eq!(
        super::task_status(&workspace.runtime, id),
        TaskStatus::Backlog
    );

    evidence["schema_version"] = json!(2);
    persist(&evidence);
    assert!(orbit_core::test_support::has_ci_sweep_resolution(workspace.runtime.stored()).unwrap());
    assert!(
        orbit_core::test_support::ci_sweep_resolution(workspace.runtime.stored(), &candidate)
            .unwrap()
            .is_some()
    );
    assert_eq!(
        super::task_status(&workspace.runtime, id),
        TaskStatus::Archived
    );
    assert!(
        orbit_core::test_support::refuse_resolved_ci_repair(workspace.runtime.stored(), id)
            .is_err()
    );
}

#[test]
fn missing_failed_jobs_are_held_then_escalated_or_filed_when_available() {
    if !isolated_with_fake_gh(
        "sweep::missing_failed_jobs_are_held_then_escalated_or_filed_when_available",
    ) {
        return;
    }
    let mut workspace = Workspace::new();
    workspace.push_red_run(8100, 9200, &unbindable_log());
    let view_path = workspace.state.join("run-8100.json");
    let complete_view = std::fs::read_to_string(&view_path).unwrap();
    let mut empty_view: Value = serde_json::from_str(&complete_view).unwrap();
    empty_view["jobs"] = json!([]);
    write_json(&view_path, &empty_view);

    for _ in 0..2 {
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
            "{evidence:#}"
        );
        let filed = filed.expect("missing jobs should hold the sweep");
        assert_eq!(filed["outcome"], "deferred", "{filed:#}");
        assert_eq!(filed["filed_count"], 0, "{filed:#}");
        assert!(open_sweep_tasks(&workspace.runtime).is_empty());
    }
    let incidents = orbit_core::app::audit::audit_failure_incidents(
        workspace.runtime.stored(),
        &orbit_types::telemetry::incident::FailureIncidentQuery::default(),
    )
    .unwrap();
    assert_eq!(incidents.affected_runs_by_class.get("deferred"), Some(&2));
    assert_eq!(incidents.affected_runs_by_class.get("unexpected"), None);
    let (evidence, filed) = workspace.sweep();
    assert_eq!(
        evidence["landing_evidence_incomplete"][0]["consecutive_sweeps"], 3,
        "{evidence:#}"
    );
    let filed = filed.unwrap();
    assert_eq!(
        filed["evidence_incomplete"].as_array().unwrap().len(),
        1,
        "{filed:#}"
    );
    let tasks = open_sweep_tasks(&workspace.runtime);
    assert_eq!(tasks.len(), 1);
    assert!(
        tasks[0]
            .tags
            .iter()
            .any(|tag| tag == "ci-evidence-incomplete")
    );
    assert_escalation_admits_both_outcomes(&tasks[0]);

    let mut recovered = Workspace::new();
    let log = [
        "HEAD is now at {checkout} Merge into agent-main",
        "##[group]Run cargo test",
        "##[endgroup]",
        "thread 'regression' panicked at src/lib.rs:9:5:",
        "assertion `left == right` failed",
        "error: test failed",
        "##[error]Process completed with exit code 101.",
    ]
    .map(|line| format!("{JOB_NAME}\t{FAILED_STEP}\t2026-10-10T06:37:01.0000000Z {line}\n"))
    .concat();
    recovered.push_red_run(8101, 9201, &log);
    let path = recovered.state.join("run-8101.json");
    let complete = std::fs::read_to_string(&path).unwrap();
    let mut empty: Value = serde_json::from_str(&complete).unwrap();
    empty["jobs"] = json!([]);
    write_json(&path, &empty);
    assert_eq!(recovered.sweep().1.unwrap()["outcome"], "deferred");
    std::fs::write(path, complete).unwrap();
    let (_, filed) = recovered.sweep();
    let filed = filed.unwrap();
    assert_eq!(filed["filed_count"], 1, "{filed:#}");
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
    format!("{JOB_NAME}\tUNKNOWN STEP\t2026-10-10T06:37:01.0000000Z {payload}\n")
}

/// A job log no diagnostic can be bound to: two commands exit nonzero, so
/// neither is the job's unique failure, and the display is truncated.
fn unbindable_log() -> String {
    let mut log = unattributed("HEAD is now at {checkout} Merge into agent-main");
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

pub(crate) fn open_sweep_tasks(runtime: &Run) -> Vec<orbit_types::task::Task> {
    task::list_tasks(runtime.stored())
        .unwrap()
        .into_iter()
        .filter(|task| task.tags.iter().any(|tag| tag == "ci-failure-sweep"))
        .filter(|task| task.status == orbit_types::task::TaskStatus::Proposed)
        .collect()
}

/// An escalated task's generated criteria must admit the diagnosed-owner
/// outcome, which closes the escalation as covered without a local
/// reproduction, and require reproduction only for a repair made here.
/// ORB-34701 shipped an unconditional reproduction criterion that no test
/// read, so this matches two phrases of the generated text on purpose (see
/// ORB-34886).
fn assert_escalation_admits_both_outcomes(task: &orbit_types::task::Task) {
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

#[test]
fn ci_dynamic_dependabot_updates_are_audited_without_retrying() {
    if !isolated_with_fake_gh("sweep::ci_dynamic_dependabot_updates_are_audited_without_retrying") {
        return;
    }
    let mut workspace = Workspace::new();
    workspace.dependabot_update(8_200, "completed", "agent-main");
    let (evidence, filed) = workspace.sweep();
    assert_eq!(
        evidence["outcome_hint"], "no_current_failure",
        "{evidence:#}"
    );
    assert_eq!(
        filed.expect("the only red run is a managed updater")["outcome"],
        "no_current_failure"
    );
    // Mixed-state jobs and unscanned branches must also be excluded before
    // probes or investigation spend their budgets.
    workspace.dependabot_update(8_201, "in_progress", "agent-main");
    workspace.dependabot_update(8_202, "completed", "updater/unknown");
    let (evidence, filed) = workspace.sweep();
    assert_eq!(
        evidence["outcome_hint"], "no_current_failure",
        "{evidence:#}"
    );
    for key in [
        "current_failures",
        "branch_failures",
        "deferred",
        "in_flight",
        "retryable_errors",
    ] {
        assert_eq!(evidence[key], json!([]), "{key}: {evidence:#}");
    }
    assert_eq!(
        evidence["truncation"]["current_failures_investigation_attempted"],
        0
    );
    assert_eq!(evidence["truncation"]["retired_refs"], json!([]));
    assert_eq!(evidence["truncation"]["unverified_refs"], json!([]));
    let output = filed.expect("updater failures must not make filing retryable");
    assert_eq!(output["outcome"], "no_current_failure");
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
    assert!(open_sweep_tasks(&workspace.runtime).is_empty());
}

#[test]
fn ci_dependabot_updates_do_not_hide_repository_or_dependabot_pr_failures() {
    if !isolated_with_fake_gh(
        "sweep::ci_dependabot_updates_do_not_hide_repository_or_dependabot_pr_failures",
    ) {
        return;
    }
    let mut workspace = Workspace::new();
    let log = [
        "HEAD is now at {checkout} Merge into agent-main",
        "##[group]Run cargo test",
        "##[endgroup]",
        "thread 'repository_regression' panicked at src/lib.rs:9:5:",
        "assertion `left == right` failed",
        "error: test failed",
        "##[error]Process completed with exit code 101.",
    ]
    .map(|line| format!("{JOB_NAME}\t{FAILED_STEP}\t2026-10-10T06:37:01Z {line}\n"))
    .concat();
    workspace.push_red_run(8_210, 9_210, &log);
    let branch = "dependabot/cargo/example-1.2.3";
    git(
        &workspace.repo,
        &["push", "-q", "origin", &format!("HEAD:refs/heads/{branch}")],
    );
    let head = workspace.head.clone();
    workspace.publish_red_run(branch, "pull_request", &head, 8_211, &[9_211], &log);
    workspace.dependabot_update(8_212, "completed", "agent-main");

    let (evidence, filed) = workspace.sweep();
    assert_eq!(evidence["outcome_hint"], "current_failures", "{evidence:#}");
    let current = evidence["current_failures"].as_array().unwrap();
    assert_eq!(current.len(), 2, "{evidence:#}");
    assert!(current.iter().any(|run| run["run_id"] == 8_210));
    assert!(current.iter().any(|run| run["run_id"] == 8_211
        && run["event"] == "pull_request"
        && run["head_branch"] == branch));
    let output = filed.expect("the repository failure is filed despite the updater failure");
    assert_eq!(output["outcome"], "current_failures", "{output:#}");
    let tasks = open_sweep_tasks(&workspace.runtime);
    assert_eq!(tasks.len(), 1, "{output:#}");
    for run_id in [8_210, 8_211] {
        assert!(
            tasks[0]
                .description
                .contains(&format!("/actions/runs/{run_id}")),
            "{}",
            tasks[0].description
        );
    }
    assert_eq!(output["audit"]["skipped_runs"][0]["run_id"], 8_212);
}

/// B4/W4: agent-main stays red on a new push every sweep and no diagnostic
/// can be bound. Gaps keyed by run never repeat, so before escalation every
/// sweep failed retryable and nothing was ever filed. Below the escalation
/// threshold a sweep now succeeds as `deferred` [ORB-15517] instead of failing.
#[test]
fn ci_agent_main_red_for_three_sweeps_always_has_an_open_task() {
    if !isolated_with_fake_gh("sweep::ci_agent_main_red_for_three_sweeps_always_has_an_open_task") {
        return;
    }
    let mut workspace = Workspace::new();
    for sweep in 1..=2u64 {
        workspace.push_red_run(8_000 + sweep, 9_100 + sweep, &unbindable_log());
        let (evidence, filed) = workspace.sweep();
        assert_eq!(evidence["outcome_hint"], json!("retryable_error"));
        let output = filed.expect("a run-scoped evidence gap defers instead of failing");
        assert_eq!(output["outcome"], json!("deferred"), "{output:#}");
        assert_eq!(output["deferred_count"], json!(1), "{output:#}");
        assert_eq!(
            output["deferred"][0]["run_id"],
            json!(8_000 + sweep),
            "{output:#}"
        );
        assert!(open_sweep_tasks(&workspace.runtime).is_empty());
    }
    let incidents = orbit_core::app::audit::audit_failure_incidents(
        workspace.runtime.stored(),
        &orbit_types::telemetry::incident::FailureIncidentQuery::default(),
    )
    .unwrap();
    assert_eq!(
        incidents.affected_runs_by_class.get("deferred"),
        Some(&2),
        "both deferring sweeps list under Incidents as deferred: {:?}",
        incidents.incidents
    );
    assert_eq!(incidents.affected_runs_by_class.get("unexpected"), None);

    workspace.push_red_run(8_003, 9_103, &unbindable_log());
    let (evidence, filed) = workspace.sweep();
    let output = filed.expect("the third sweep escalates instead of retrying");
    assert_eq!(evidence["retryable_errors"], json!([]));
    assert_eq!(
        evidence["summary"]["landing_evidence_incomplete_run_ids"],
        json!([8_003])
    );
    assert_eq!(output["outcome"], json!("current_failures"));
    assert_eq!(output["evidence_incomplete"][0]["outcome"], json!("filed"));
    let tasks = open_sweep_tasks(&workspace.runtime);
    assert_eq!(tasks.len(), 1, "{output:#}");
    let task = &tasks[0];
    assert_eq!(task.id, output["evidence_incomplete"][0]["task_id"]);
    assert_escalation_admits_both_outcomes(task);
    assert!(
        task.description
            .contains("https://github.com/acme/orbit/actions/runs/8003"),
        "the escalated task links the failing run: {}",
        task.description
    );
    assert!(
        task.description.contains("job_log_truncated"),
        "the escalated task names its evidence gap: {}",
        task.description
    );

    workspace.push_red_run(8_004, 9_104, &unbindable_log());
    let (_, filed) = workspace.sweep();
    let output = filed.expect("a later sweep keeps the escalation");
    assert_eq!(
        output["evidence_incomplete"][0]["outcome"],
        json!("existing")
    );
    assert_eq!(output["evidence_incomplete"][0]["task_id"], json!(task.id));
    assert_eq!(open_sweep_tasks(&workspace.runtime).len(), 1);
}

/// A bindable diagnostic whose log contains no checkout SHA reaches
/// collection's `registration`/`checkout_evidence` gap. That run-scoped gap
/// is bounded by collection's landing-gap streak, so below the escalation
/// threshold the sweep is held as `deferred` — never filed against a guessed
/// checkout and never a clean result — and the third sweep escalates it.
#[test]
fn ci_missing_checkout_sha_defers_then_escalates_on_landing_branch() {
    if !isolated_with_fake_gh(
        "sweep::ci_missing_checkout_sha_defers_then_escalates_on_landing_branch",
    ) {
        return;
    }
    let attributed = |payload: &str| {
        format!("{JOB_NAME}\t{FAILED_STEP}\t2026-10-10T06:37:01.0000000Z {payload}\n")
    };
    let log = [
        "##[group]Run cargo test",
        "##[endgroup]",
        "thread 'missing_checkout_regression' panicked at src/lib.rs:9:5:",
        "assertion `left == right` failed",
        "error: test failed",
        "##[error]Process completed with exit code 101.",
    ]
    .map(attributed)
    .concat();
    let mut workspace = Workspace::new();
    for sweep in 1..=2u64 {
        workspace.push_red_run(8_300 + sweep, 9_400 + sweep, &log);
        let (evidence, filed) = workspace.sweep();
        assert_eq!(
            evidence["outcome_hint"],
            json!("retryable_error"),
            "{evidence:#}"
        );
        assert!(
            evidence["retryable_errors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|error| {
                    error["stage"] == json!("registration")
                        && error["operation"] == json!("checkout_evidence")
                        && error["message"]
                            .as_str()
                            .is_some_and(|message| message.contains("no actual checkout SHA"))
                }),
            "the reproduction reaches the registration checkout path: {evidence:#}"
        );
        let output = filed.expect("a missing checkout SHA defers instead of failing the sweep");
        assert_eq!(output["outcome"], json!("deferred"), "{output:#}");
        assert_ne!(output["outcome"], json!("no_current_failure"), "{output:#}");
        assert_eq!(output["deferred_count"], json!(1), "{output:#}");
        assert_eq!(
            output["deferred"][0]["run_id"],
            json!(8_300 + sweep),
            "{output:#}"
        );
        assert_eq!(output["filed_count"], json!(0), "{output:#}");
        assert!(
            open_sweep_tasks(&workspace.runtime).is_empty(),
            "{output:#}"
        );
    }
    let incidents = orbit_core::app::audit::audit_failure_incidents(
        workspace.runtime.stored(),
        &orbit_types::telemetry::incident::FailureIncidentQuery::default(),
    )
    .unwrap();
    assert_eq!(
        incidents.affected_runs_by_class.get("deferred"),
        Some(&2),
        "both deferring sweeps list under Incidents as deferred: {:?}",
        incidents.incidents
    );

    workspace.push_red_run(8_303, 9_403, &log);
    let (evidence, filed) = workspace.sweep();
    let output = filed.expect("the third sweep escalates instead of deferring again");
    assert_eq!(
        evidence["summary"]["landing_evidence_incomplete_run_ids"],
        json!([8_303]),
        "{evidence:#}"
    );
    assert_eq!(output["outcome"], json!("current_failures"), "{output:#}");
    assert_eq!(
        output["evidence_incomplete"][0]["outcome"],
        json!("filed"),
        "{output:#}"
    );
    let tasks = open_sweep_tasks(&workspace.runtime);
    assert_eq!(tasks.len(), 1, "{output:#}");
    assert!(
        tasks[0].description.contains("checkout_evidence"),
        "the escalated task names its checkout-evidence gap: {}",
        tasks[0].description
    );
}

/// Acceptance: the missing-checkout reproduction also holds when the sweep's
/// investigation budget is exhausted. Seven red runs against a budget of six
/// leave one run listed but not investigated (`investigation_budget`) beside
/// the investigated runs' `checkout_evidence` gaps. Both are run-scoped, so the
/// sweep defers rather than fails, files nothing and opens no task.
#[test]
fn ci_missing_checkout_sha_with_exhausted_budget_defers_without_filing() {
    if !isolated_with_fake_gh(
        "sweep::ci_missing_checkout_sha_with_exhausted_budget_defers_without_filing",
    ) {
        return;
    }
    let log = [
        "##[group]Run cargo test",
        "##[endgroup]",
        "thread 'missing_checkout_regression' panicked at src/lib.rs:9:5:",
        "assertion `left == right` failed",
        "error: test failed",
        "##[error]Process completed with exit code 101.",
    ]
    .map(|payload| format!("{JOB_NAME}\t{FAILED_STEP}\t2026-10-10T06:37:01.0000000Z {payload}\n"))
    .concat();
    // Red runs of one workflow on one branch supersede each other, so each
    // extra current failure needs its own pushed branch.
    let mut workspace = Workspace::new();
    workspace.push_red_run(8_400, 9_500, &log);
    let head = workspace.head.clone();
    for run in 1..7u64 {
        let branch = format!("task/{}-budget", 8_400 + run);
        git(
            &workspace.repo,
            &["push", "-q", "origin", &format!("HEAD:refs/heads/{branch}")],
        );
        workspace.publish_red_run(
            &branch,
            "pull_request",
            &head,
            8_400 + run,
            &[9_500 + run],
            &log,
        );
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
    assert_eq!(output["outcome"], json!("deferred"), "{output:#}");
    assert_eq!(output["filed_count"], json!(0), "{output:#}");
    let reasons: Vec<&Value> = output["deferred"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|entry| entry["reasons"].as_array().unwrap())
        .collect();
    assert!(
        reasons
            .iter()
            .any(|reason| reason["operation"] == json!("checkout_evidence")),
        "the missing checkout SHA is held as a deferred reason: {output:#}"
    );
    assert!(
        open_sweep_tasks(&workspace.runtime).is_empty(),
        "{output:#}"
    );
}

/// B4: newer red runs on task branches origin has since deleted outnumber the
/// agent-main failure and carry more failed jobs than the job-log budget, so a
/// slot or log read spent on them would starve agent-main.
#[test]
fn declared_infrastructure_signature_files_no_sweep_task() {
    if !isolated_with_fake_gh("sweep::declared_infrastructure_signature_files_no_sweep_task") {
        return;
    }
    let attributed = |payload: &str| {
        format!("{JOB_NAME}\t{FAILED_STEP}\t2026-10-10T06:37:01.0000000Z {payload}\n")
    };
    let log = [
        "HEAD is now at {checkout} Merge into agent-main",
        "##[group]Run scripts/ci-download-verified.sh",
        "##[endgroup]",
        "curl: (22) The requested URL returned error: 504",
        "ci-download: outcome=failed class=transient attempts=9 total_seconds=57.1 budget_seconds=60.0",
        "##[error]Process completed with exit code 1.",
    ]
    .map(attributed)
    .concat();

    let mut undeclared = Workspace::new();
    undeclared.push_red_run(8_200, 9_300, &log);
    let (_, filed) = undeclared.sweep();
    assert_eq!(filed.unwrap()["filed_count"], json!(1));

    let mut declared = Workspace::with_config(
        "[workflow]\nci_infrastructure_signatures = \
         [\"ci-download: outcome=failed class=transient\"]\n",
    );
    declared.push_red_run(8_200, 9_300, &log);
    let (_, filed) = declared.sweep();
    let filed = filed.unwrap();
    assert_eq!(filed["filed_count"], json!(0), "{filed:#}");
    assert_eq!(filed["pilot_candidate_count"], json!(0), "{filed:#}");
    assert_eq!(filed["outcome"], json!("current_failures"), "{filed:#}");
    assert_eq!(filed["audit"]["infrastructure"], json!(1), "{filed:#}");
    let held = &filed["infrastructure"][0];
    assert_eq!(held["run_id"], json!(8_200), "{filed:#}");
    assert_eq!(held["job_id"], json!(9_300), "{filed:#}");
    assert_eq!(
        held["signature"],
        json!("ci-download: outcome=failed class=transient"),
        "{filed:#}"
    );
}

#[test]
fn dependency_waiter_folded_into_infrastructure_shard_files_no_sweep_task() {
    if !super::isolated(
        "sweep::dependency_waiter_folded_into_infrastructure_shard_files_no_sweep_task",
    ) {
        return;
    }
    let (_root, runtime, commits) = super::operator_commits(
        "[workflow]\nci_infrastructure_signatures = \
         [\"ci-download: outcome=failed class=transient\"]\n",
        1,
    );
    let checkout = commits[0].clone();
    let crafted = |job_id: u64, log: &str| crafted_job_run(&checkout, job_id, log);
    let shard = crafted(
        9_300,
        "ci-download: outcome=failed class=transient attempts=9 total_seconds=57.1 budget_seconds=60.0\n",
    );
    let record = json!({
        "schema_version": 1, "kind": "dependency_failed", "run_id": 8_200,
        "dependencies": [{"job_id": 9_300, "job_name": "Test shard 1/3", "status": "completed", "conclusion": "failure", "step": null}],
    });
    let waiter = crafted(
        9_301,
        &format!(
            "orbit-dependency-evidence:{record}\nci-await-api: listings=1 not_modified=0 paginated=false\n"
        ),
    );
    let filed = super::file(&runtime, vec![shard, waiter]);
    assert_eq!(filed["filed_count"], json!(0), "{filed:#}");
    assert_eq!(filed["pilot_candidate_count"], json!(0), "{filed:#}");
    assert_eq!(filed["audit"]["infrastructure"], json!(2), "{filed:#}");
    let waiter_entry = filed["infrastructure"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["job_id"] == json!(9_301))
        .expect("the waiter is reported as folded infrastructure");
    assert_eq!(
        waiter_entry["signature"],
        json!("ci-download: outcome=failed class=transient"),
        "{filed:#}"
    );
    assert_eq!(
        waiter_entry["dependency_job_ids"],
        json!([9_300]),
        "{filed:#}"
    );
    assert!(open_sweep_tasks(&runtime).is_empty());
}

/// A failed run of `CI` at `checkout` whose failed job is `job_id`, with `log`
/// as its stored diagnostic text.
fn crafted_job_run(checkout: &str, job_id: u64, log: &str) -> Value {
    let mut failure = super::failure(log, 0, checkout);
    failure["run_id"] = json!(8_200);
    failure["job_id"] = json!(job_id);
    failure["log_job_id"] = json!(job_id);
    failure["checkout_identity"]["provenance"]["job_id"] = json!(job_id);
    failure["failed_jobs"][0]["job_id"] = json!(job_id);
    failure["url"] = json!("https://github.com/acme/orbit/actions/runs/8200");
    failure
}

/// The declared download shard (job 9300) and the dependency waiter (job 9301)
/// that awaits it, as the two failures of run 8200. `waiter_unit` is the
/// waiter's complete diagnostic when the collector stored one.
fn shard_and_waiter_runs(
    checkout: &str,
    waiter_log: &str,
    waiter_unit: Option<Value>,
) -> Vec<Value> {
    let shard = crafted_job_run(
        checkout,
        9_300,
        "ci-download: outcome=failed class=transient attempts=9 total_seconds=57.1 budget_seconds=60.0\n",
    );
    let mut waiter = crafted_job_run(checkout, 9_301, waiter_log);
    if let Some(unit) = waiter_unit {
        waiter["diagnostic_unit"] = unit;
    }
    vec![shard, waiter]
}

/// The `dependency_failed` record the waiter prints for the shard it awaited.
fn shard_dependency_record() -> String {
    format!(
        "orbit-dependency-evidence:{}",
        json!({
            "schema_version": 1, "kind": "dependency_failed", "run_id": 8_200,
            "dependencies": [{"job_id": 9_300, "job_name": "Test shard 1/3", "status": "completed", "conclusion": "failure", "step": null}],
        })
    )
}

/// The shard folds into infrastructure; the waiter keeps its own filed task.
fn assert_waiter_filed_beside_infrastructure_shard(runtime: &Run, filed: &Value) {
    assert_eq!(filed["filed_count"], json!(1), "{filed:#}");
    assert_eq!(filed["folded_count"], json!(0), "{filed:#}");
    assert_eq!(filed["audit"]["infrastructure"], json!(1), "{filed:#}");
    assert_eq!(
        filed["infrastructure"][0]["job_id"],
        json!(9_300),
        "{filed:#}"
    );
    assert_eq!(open_sweep_tasks(runtime).len(), 1, "{filed:#}");
}

#[test]
fn dependency_waiter_echoing_its_runner_command_folds_into_infrastructure() {
    if !super::isolated(
        "sweep::dependency_waiter_echoing_its_runner_command_folds_into_infrastructure",
    ) {
        return;
    }
    let (_root, runtime, commits) = super::operator_commits(DECLARED_DOWNLOAD_CONFIG, 1);
    let record = shard_dependency_record();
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
        "##[error]Process completed with exit code 1.",
    ]
    .join("\n");
    let waiter_unit = json!({
        "kind": "runner_command", "complete": true, "job_id": 9_301,
        "step": "Run CI", "text": command,
    });
    let filed = super::file(
        &runtime,
        shard_and_waiter_runs(&commits[0], &command, Some(waiter_unit)),
    );
    assert_eq!(filed["filed_count"], json!(0), "{filed:#}");
    assert_eq!(filed["pilot_candidate_count"], json!(0), "{filed:#}");
    assert_eq!(filed["audit"]["infrastructure"], json!(2), "{filed:#}");
    let waiter_entry = filed["infrastructure"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["job_id"] == json!(9_301))
        .expect("the waiter is reported as folded infrastructure");
    assert_eq!(
        waiter_entry["signature"],
        json!("ci-download: outcome=failed class=transient"),
        "{filed:#}"
    );
    assert_eq!(
        waiter_entry["dependency_job_ids"],
        json!([9_300]),
        "{filed:#}"
    );
    assert!(open_sweep_tasks(&runtime).is_empty());
}

/// Run 8200 under a bounded `max_job_log_reads`: the aggregate waiter (job
/// 9301) was read and names `Test partition 9` (job 9300), whose log was not.
fn waiter_beside_uncollected_shard(checkout: &str, shard_collected: bool) -> Value {
    let record = json!({
        "schema_version": 1, "kind": "dependency_failed", "run_id": 8_200,
        "dependencies": [{
            "job_id": 9_300, "job_name": "Test partition 9", "status": "completed",
            "conclusion": "failure", "step": null,
        }],
    });
    let mut waiter = crafted_job_run(
        checkout,
        9_301,
        &format!(
            "orbit-dependency-evidence:{record}\nci-await-api: listings=1 not_modified=0 paginated=false\n"
        ),
    );
    waiter["failed_jobs"][0]["name"] = json!("Check / Clippy / Test");
    waiter["failed_jobs"][0]["failed_steps"][0]["name"] =
        json!("Await the test build and nextest shards");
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
    let errors = if shard_collected {
        json!([])
    } else {
        json!([{
            "stage": "investigation", "operation": "job_log_budget", "run_id": 8_200,
            "job_id": 9_300, "retryable": true,
            "message": "job evidence was not collected because max_job_log_reads was exhausted",
        }])
    };
    json!({"runs": [shard, waiter], "retryable_errors": errors})
}

fn file_waiter_beside_shard(runtime: &Run, fixture: &Value) -> Value {
    let runs = fixture["runs"].as_array().unwrap().clone();
    let input = super::evidence_input(
        runs,
        json!({"retryable_errors": fixture["retryable_errors"].clone()}),
    );
    super::file_input(runtime, input).expect("file CI")
}

#[test]
fn dependency_waiter_is_deferred_while_its_failed_shard_log_is_uncollected() {
    if !super::isolated(
        "sweep::dependency_waiter_is_deferred_while_its_failed_shard_log_is_uncollected",
    ) {
        return;
    }
    let (_root, runtime, commits) = super::operator_commits("", 1);
    let fixture = waiter_beside_uncollected_shard(&commits[0], false);
    let filed = file_waiter_beside_shard(&runtime, &fixture);
    assert_eq!(filed["outcome"], json!("deferred"), "{filed:#}");
    assert_eq!(filed["filed_count"], json!(0), "{filed:#}");
    assert_eq!(filed["pilot_candidate_count"], json!(0), "{filed:#}");
    assert_eq!(filed["deferred_count"], json!(2), "{filed:#}");
    let operations: Vec<_> = filed["deferred"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|entry| entry["reasons"].as_array().unwrap())
        .map(|reason| (reason["job_id"].clone(), reason["operation"].clone()))
        .collect();
    assert!(
        operations.contains(&(json!(9_301), json!("dependency_log_pending"))),
        "{filed:#}"
    );
    assert!(open_sweep_tasks(&runtime).is_empty());
}

#[test]
fn dependency_waiter_folds_into_its_shard_once_the_shard_log_is_collected() {
    if !super::isolated(
        "sweep::dependency_waiter_folds_into_its_shard_once_the_shard_log_is_collected",
    ) {
        return;
    }
    let (_root, runtime, commits) = super::operator_commits("", 1);
    let fixture = waiter_beside_uncollected_shard(&commits[0], true);
    let filed = file_waiter_beside_shard(&runtime, &fixture);
    assert_eq!(filed["filed_count"], json!(1), "{filed:#}");
    assert_eq!(filed["folded_count"], json!(1), "{filed:#}");
    assert_eq!(filed["deferred_count"], json!(0), "{filed:#}");
    assert_eq!(open_sweep_tasks(&runtime).len(), 1, "{filed:#}");
}

/// Run 8200 with a transitive waiter chain (`outer -> mid -> shard`) where
/// `outer` precedes `mid` in the snapshot so single-pass deferral would leak
/// `outer` alone.
fn chained_waiters_beside_shard(checkout: &str, shard_collected: bool) -> Value {
    let mid_record = json!({
        "schema_version": 1, "kind": "dependency_failed", "run_id": 8_200,
        "dependencies": [{
            "job_id": 9_300, "job_name": "Test partition 9", "status": "completed",
            "conclusion": "failure", "step": null,
        }],
    });
    let outer_record = json!({
        "schema_version": 1, "kind": "dependency_failed", "run_id": 8_200,
        "dependencies": [{
            "job_id": 9_301, "job_name": "Check / Clippy / Test / Await the middle aggregate",
            "status": "completed", "conclusion": "failure", "step": null,
        }],
    });
    let mut mid = crafted_job_run(
        checkout,
        9_301,
        &format!(
            "orbit-dependency-evidence:{mid_record}\nci-await-api: listings=1 not_modified=0 paginated=false\n"
        ),
    );
    mid["failed_jobs"][0]["name"] = json!("Check / Clippy / Test / Await the middle aggregate");
    mid["failed_jobs"][0]["failed_steps"][0]["name"] = json!("Await the middle aggregate");
    let mut outer = crafted_job_run(
        checkout,
        9_302,
        &format!(
            "orbit-dependency-evidence:{outer_record}\nci-await-api: listings=1 not_modified=0 paginated=false\n"
        ),
    );
    outer["failed_jobs"][0]["name"] = json!("Check / Clippy / Test / Await the outer aggregate");
    outer["failed_jobs"][0]["failed_steps"][0]["name"] = json!("Await the outer aggregate");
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
    let errors = if shard_collected {
        json!([])
    } else {
        json!([{
            "stage": "investigation", "operation": "job_log_budget", "run_id": 8_200,
            "job_id": 9_300, "retryable": true,
            "message": "job evidence was not collected because max_job_log_reads was exhausted",
        }])
    };
    json!({"runs": [outer, mid, shard], "retryable_errors": errors})
}

#[test]
fn dependency_waiter_chain_is_deferred_while_its_leaf_shard_is_uncollected() {
    if !super::isolated(
        "sweep::dependency_waiter_chain_is_deferred_while_its_leaf_shard_is_uncollected",
    ) {
        return;
    }
    let (_root, runtime, commits) = super::operator_commits("", 1);
    let deferred_fixture = chained_waiters_beside_shard(&commits[0], false);
    let deferred = file_waiter_beside_shard(&runtime, &deferred_fixture);
    assert_eq!(deferred["outcome"], json!("deferred"), "{deferred:#}");
    assert_eq!(deferred["filed_count"], json!(0), "{deferred:#}");
    assert_eq!(deferred["pilot_candidate_count"], json!(0), "{deferred:#}");
    assert_eq!(deferred["deferred_count"], json!(3), "{deferred:#}");
    let operations: Vec<_> = deferred["deferred"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|entry| entry["reasons"].as_array().unwrap())
        .map(|reason| (reason["job_id"].clone(), reason["operation"].clone()))
        .collect();
    assert!(
        operations.contains(&(json!(9_301), json!("dependency_log_pending")))
            && operations.contains(&(json!(9_302), json!("dependency_log_pending"))),
        "{deferred:#}"
    );
    assert!(open_sweep_tasks(&runtime).is_empty());

    let collected_fixture = chained_waiters_beside_shard(&commits[0], true);
    let collected = file_waiter_beside_shard(&runtime, &collected_fixture);
    assert_eq!(collected["filed_count"], json!(1), "{collected:#}");
    assert_eq!(collected["folded_count"], json!(2), "{collected:#}");
    assert_eq!(collected["deferred_count"], json!(0), "{collected:#}");
    assert_eq!(open_sweep_tasks(&runtime).len(), 1, "{collected:#}");
}

#[test]
fn dependency_waiter_beside_escalated_incomplete_leaf_does_not_file_waiter_or_defer() {
    if !super::isolated(
        "sweep::dependency_waiter_beside_escalated_incomplete_leaf_does_not_file_waiter_or_defer",
    ) {
        return;
    }
    let (_root, runtime, commits) = super::operator_commits("", 1);
    let fixture = chained_waiters_beside_shard(&commits[0], false);
    let runs = fixture["runs"].as_array().unwrap();
    let outer = runs[0].clone();
    let mid = runs[1].clone();
    let mut escalated_leaf = runs[2].clone();
    escalated_leaf["consecutive_sweeps"] = json!(3);
    escalated_leaf["evidence_gaps"] = json!([{
        "stage": "investigation",
        "operation": "job_log_budget",
        "run_id": 8_200,
        "job_id": 9_300,
        "retryable": false,
        "persistent": true,
        "consecutive_sweeps": 3,
        "message": "job evidence was not collected because max_job_log_reads was exhausted",
    }]);

    let input = super::evidence_input(
        vec![outer.clone(), mid.clone()],
        json!({
            "persistently_incomplete": [escalated_leaf.clone()],
            "landing_evidence_incomplete": [escalated_leaf.clone()],
        }),
    );
    let filed = super::file_input(&runtime, input).expect("escalated leaf should not fail");
    assert_eq!(filed["outcome"], json!("current_failures"), "{filed:#}");
    assert_eq!(filed["filed_count"], json!(0), "{filed:#}");
    assert_eq!(filed["pilot_candidate_count"], json!(0), "{filed:#}");
    assert_eq!(filed["pilot_candidates"], json!([]), "{filed:#}");
    assert_eq!(filed["deferred_count"], json!(0), "{filed:#}");
    assert_eq!(filed["folded_count"], json!(2), "{filed:#}");
    assert_eq!(
        filed["evidence_incomplete"][0]["outcome"],
        json!("filed"),
        "{filed:#}"
    );
    let escalation_id = filed["evidence_incomplete"][0]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let tasks = open_sweep_tasks(&runtime);
    assert_eq!(tasks.len(), 1, "{filed:#}");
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
    let repeat_input = super::evidence_input(
        vec![outer.clone(), mid.clone()],
        json!({
            "persistently_incomplete": [escalated_leaf.clone()],
            "landing_evidence_incomplete": [escalated_leaf.clone()],
        }),
    );
    let repeated = super::file_input(&runtime, repeat_input).expect("repeat sweep");
    assert_eq!(
        repeated["outcome"],
        json!("current_failures"),
        "{repeated:#}"
    );
    assert_eq!(repeated["filed_count"], json!(0), "{repeated:#}");
    assert_eq!(repeated["pilot_candidate_count"], json!(0), "{repeated:#}");
    assert_eq!(repeated["deferred_count"], json!(0), "{repeated:#}");
    assert_eq!(
        repeated["evidence_incomplete"][0]["outcome"],
        json!("existing"),
        "{repeated:#}"
    );
    assert_eq!(open_sweep_tasks(&runtime).len(), 1, "{repeated:#}");

    // Even when a leaf appears only in `persistently_incomplete` beside an
    // unrelated complete failure, the waiter still does not file alone.
    let (_root2, runtime2, commits2) = super::operator_commits("", 1);
    let other_failure = crafted_job_run(
        &commits2[0],
        9_400,
        "thread 'unrelated_test' panicked at src/lib.rs:5:1:\nbroke\n",
    );
    let mut leaf_only = escalated_leaf;
    leaf_only["run_id"] = json!(8_201);
    let mut waiter_only = mid;
    waiter_only["run_id"] = json!(8_201);
    waiter_only["actual_checkout_shas"] = json!([commits2[0]]);
    waiter_only["event_reported_head_sha"] = json!(commits2[0]);
    let mixed_input = super::evidence_input(
        vec![waiter_only, other_failure],
        json!({
            "persistently_incomplete": [leaf_only],
        }),
    );
    let mixed = super::file_input(&runtime2, mixed_input).expect("mixed snapshot");
    assert_eq!(mixed["outcome"], json!("current_failures"), "{mixed:#}");
    assert_eq!(mixed["filed_count"], json!(1), "{mixed:#}");
    assert_eq!(mixed["pilot_candidate_count"], json!(1), "{mixed:#}");
    assert_eq!(mixed["deferred_count"], json!(0), "{mixed:#}");
    assert_eq!(mixed["folded_count"], json!(1), "{mixed:#}");
    assert_eq!(
        mixed["pilot_candidates"][0]["job"],
        json!("build"),
        "{mixed:#}"
    );
    assert_eq!(open_sweep_tasks(&runtime2).len(), 1, "{mixed:#}");
}

#[test]
fn dependency_waiter_with_a_specific_error_annotation_keeps_its_own_filing() {
    if !super::isolated(
        "sweep::dependency_waiter_with_a_specific_error_annotation_keeps_its_own_filing",
    ) {
        return;
    }
    let (_root, runtime, commits) = super::operator_commits(DECLARED_DOWNLOAD_CONFIG, 1);
    let record = shard_dependency_record();
    let waiter_log = [
        record.as_str(),
        "ci-await-api: listings=1 not_modified=0 paginated=false",
        "##[error]Test shard 1/3 uploaded a digest that does not match its rerun",
        "##[error]Process completed with exit code 1.",
    ]
    .join("\n");
    let filed = super::file(
        &runtime,
        shard_and_waiter_runs(&commits[0], &waiter_log, None),
    );
    assert_waiter_filed_beside_infrastructure_shard(&runtime, &filed);
}

#[test]
fn dependency_waiter_with_a_ci_await_timeout_keeps_its_own_filing() {
    if !super::isolated("sweep::dependency_waiter_with_a_ci_await_timeout_keeps_its_own_filing") {
        return;
    }
    let (_root, runtime, commits) = super::operator_commits(DECLARED_DOWNLOAD_CONFIG, 1);
    let record = shard_dependency_record();
    let waiter_log = [
        record.as_str(),
        "ci-await: timed out after 2400 s waiting for Test shard 1/3 (job listing still running at the deadline, killed)",
        "ci-await-api: listings=9 not_modified=0 paginated=true",
        "##[error]Process completed with exit code 1.",
    ]
    .join("\n");
    let filed = super::file(
        &runtime,
        shard_and_waiter_runs(&commits[0], &waiter_log, None),
    );
    assert_waiter_filed_beside_infrastructure_shard(&runtime, &filed);
}

#[test]
fn declared_infrastructure_signature_in_complete_diagnostic_suppresses_truncated_display() {
    if !isolated_with_fake_gh(
        "sweep::declared_infrastructure_signature_in_complete_diagnostic_suppresses_truncated_display",
    ) {
        return;
    }
    let attributed = |payload: &str| {
        format!("{JOB_NAME}\t{FAILED_STEP}\t2026-10-10T06:37:01.0000000Z {payload}\n")
    };
    let mut log = String::new();
    log.push_str(&attributed(
        "HEAD is now at {checkout} Merge into agent-main",
    ));
    log.push_str(&attributed("##[group]Run scripts/ci-download-verified.sh"));
    log.push_str(&attributed("##[endgroup]"));
    for i in 0..100 {
        log.push_str(&attributed(&format!(
            "ordinary output line {i:03} {}",
            "x".repeat(100)
        )));
    }
    log.push_str(&attributed(
        "ci-download: outcome=failed class=transient attempts=9 total_seconds=57.1 budget_seconds=60.0",
    ));
    for i in 100..200 {
        log.push_str(&attributed(&format!(
            "ordinary output line {i:03} {}",
            "x".repeat(100)
        )));
    }
    log.push_str(&attributed("##[error]Process completed with exit code 1."));

    let mut undeclared = Workspace::new();
    undeclared.push_red_run(8_201, 9_301, &log);
    let (evidence, filed) = undeclared.sweep();
    let current = evidence["current_failures"].as_array().unwrap();
    assert_eq!(current.len(), 1, "{evidence:#}");
    assert!(
        !current[0]["log_excerpt"]
            .as_str()
            .unwrap()
            .contains("ci-download: outcome=failed"),
        "bounded display must omit the middle signature: {evidence:#}"
    );
    assert!(
        current[0]["diagnostic_unit"]["text"]
            .as_str()
            .unwrap()
            .contains("ci-download: outcome=failed"),
        "complete diagnostic must retain the signature: {evidence:#}"
    );
    assert_eq!(filed.unwrap()["filed_count"], json!(1));

    let mut declared = Workspace::with_config(
        "[workflow]\nci_infrastructure_signatures = \
         [\"ci-download: outcome=failed class=transient\"]\n",
    );
    declared.push_red_run(8_201, 9_301, &log);
    let (_, filed) = declared.sweep();
    let filed = filed.unwrap();
    assert_eq!(filed["filed_count"], json!(0), "{filed:#}");
    assert_eq!(filed["pilot_candidate_count"], json!(0), "{filed:#}");
    assert_eq!(filed["outcome"], json!("current_failures"), "{filed:#}");
    assert_eq!(filed["audit"]["infrastructure"], json!(1), "{filed:#}");
    let held = &filed["infrastructure"][0];
    assert_eq!(held["run_id"], json!(8_201), "{filed:#}");
    assert_eq!(held["job_id"], json!(9_301), "{filed:#}");
    assert_eq!(
        held["signature"],
        json!("ci-download: outcome=failed class=transient"),
        "{filed:#}"
    );
    assert!(open_sweep_tasks(&declared.runtime).is_empty());
}

#[test]
fn ci_retired_ref_candidates_do_not_starve_an_agent_main_failure() {
    if !isolated_with_fake_gh(
        "sweep::ci_retired_ref_candidates_do_not_starve_an_agent_main_failure",
    ) {
        return;
    }
    let mut workspace = Workspace::new();
    let attributed = |payload: &str| {
        format!("{JOB_NAME}\t{FAILED_STEP}\t2026-10-10T06:37:01.0000000Z {payload}\n")
    };
    let log = [
        "HEAD is now at {checkout} Merge into agent-main",
        "##[group]Run cargo nextest run --workspace",
        "##[endgroup]",
        "        FAIL [   0.120s] orbit-core::ci_failure_goldens sweep::landing_red",
        "thread 'sweep::landing_red' panicked at crates/orbit-core/tests/sweep.rs:9:5:",
        "assertion `left == right` failed",
        "error: test run failed",
        "##[error]Process completed with exit code 101.",
    ]
    .map(attributed)
    .concat();
    workspace.push_red_run(8_100, 9_200, &log);
    let retired_runs = [8_101, 8_102, 8_103, 8_104];
    for run_id in retired_runs {
        workspace.publish_red_run(
            &format!("task/{run_id}-retired"),
            "pull_request",
            "3333333333333333333333333333333333333333",
            run_id,
            &[run_id * 10, run_id * 10 + 1],
            &log,
        );
    }

    let (evidence, filed) = workspace.sweep();

    assert_eq!(evidence["retryable_errors"], json!([]), "{evidence:#}");
    let current = evidence["current_failures"].as_array().unwrap();
    assert_eq!(current.len(), 1, "{evidence:#}");
    assert_eq!(current[0]["run_id"], json!(8_100));
    assert_eq!(current[0]["investigated"], json!(true));
    assert_eq!(current[0]["diagnostic_unit"]["job_id"], json!(9_200));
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
    assert_eq!(output["outcome"], json!("current_failures"), "{output:#}");
    assert_eq!(open_sweep_tasks(&workspace.runtime).len(), 1);
}

fn gh_line(step: &str, payload: &str) -> String {
    format!("{JOB_NAME}\t{step}\t2026-10-10T06:37:01.0000000Z {payload}\n")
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
        log.push_str(&gh_line(
            step,
            &format!("Working directory is '{directory}'"),
        ));
        log.push_str(&gh_line(
            step,
            &format!("[command]/usr/bin/git init {directory}"),
        ));
        log.push_str(&gh_line(step, "##[group]Checking out the ref"));
        log.push_str(&gh_line(
            step,
            &format!("[command]/usr/bin/git checkout --progress --force {sha}"),
        ));
        let subject = if sha == HELPER_MERGE_COMMIT {
            format!("Merge {pr_head} into {HELPER_MERGE_PARENT}")
        } else {
            "pr head".to_string()
        };
        log.push_str(&gh_line(
            step,
            &format!("HEAD is now at {} {subject}", &sha[..7]),
        ));
        log.push_str(&gh_line(step, "[command]/usr/bin/git log -1 --format=%H"));
        log.push_str(&gh_line(step, sha));
    }
    for line in [
        "##[group]Run cargo test",
        "##[endgroup]",
        "thread 'repository_regression' panicked at src/lib.rs:9:5:",
        "assertion `left == right` failed",
        "error: test failed",
        "##[error]Process completed with exit code 101.",
    ] {
        log.push_str(&gh_line(FAILED_STEP, line));
    }
    log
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
    if !isolated_with_fake_gh(
        "sweep::ci_pull_request_helper_checkout_is_admitted_as_the_workspace_head",
    ) {
        return;
    }
    let mut workspace = Workspace::new();
    let pr_head = workspace.head.clone();
    git(
        &workspace.repo,
        &[
            "push",
            "-q",
            "origin",
            "HEAD:refs/heads/feature/helper-checkout",
        ],
    );
    let log = two_checkout_log(&pr_head, true);
    workspace.publish_red_run(
        "feature/helper-checkout",
        "pull_request",
        &pr_head,
        8_300,
        &[9_300],
        &log,
    );

    let (evidence, filed) = workspace.sweep();
    let failure = failure_by_run(&evidence, 8_300);
    assert_eq!(
        failure["checkout_identity"]["state"],
        json!("observed"),
        "{failure:#}"
    );
    assert_eq!(
        failure["actual_checkout_shas"],
        json!([pr_head]),
        "{failure:#}"
    );
    assert_eq!(
        failure["checkout_identity"]["observed_shas"],
        json!([pr_head]),
        "{failure:#}"
    );
    let output = filed.expect("the helper checkout must not block filing");
    let rendered = serde_json::to_string(&output).unwrap();
    assert!(!rendered.contains("job_evidence_identity"), "{output:#}");
    let tasks = open_sweep_tasks(&workspace.runtime);
    assert_eq!(tasks.len(), 1, "{output:#}");
    let checked_out = format!("Commit the runner actually checked out: `{pr_head}`");
    assert!(
        tasks[0].description.contains(&checked_out),
        "{}",
        tasks[0].description
    );
    assert!(
        !tasks[0].description.contains(&format!(
            "Commit the runner actually checked out: `{HELPER_MERGE_COMMIT}`"
        )),
        "{}",
        tasks[0].description
    );
}

/// Two checkouts of the workspace root that name different commits stay
/// ambiguous, and filing still reports the retryable identity gap.
#[test]
fn ci_disagreeing_workspace_checkouts_stay_unobserved() {
    if !isolated_with_fake_gh("sweep::ci_disagreeing_workspace_checkouts_stay_unobserved") {
        return;
    }
    let mut workspace = Workspace::new();
    let head = workspace.head.clone();
    let log = two_checkout_log(&head, false);
    workspace.push_red_run(8_301, 9_301, &log);

    let (evidence, filed) = workspace.sweep();
    let failure = failure_by_run(&evidence, 8_301);
    assert_eq!(
        failure["checkout_identity"]["state"],
        json!("ambiguous"),
        "{failure:#}"
    );
    assert_eq!(
        failure["actual_checkout_shas"],
        json!([head, HELPER_MERGE_COMMIT]),
        "{failure:#}"
    );
    let message = filed.expect_err("disagreeing workspace checkouts stay retryable");
    let (_, payload) = message
        .split_once("ci_failure_sweep retryable: ")
        .unwrap_or_else(|| panic!("expected a retryable sweep error, got {message}"));
    let output: Value = serde_json::from_str(payload).expect(&message);
    let reason = output["errors"]
        .as_array()
        .and_then(|errors| {
            errors
                .iter()
                .find(|error| error["operation"] == "job_evidence_identity")
        })
        .unwrap_or_else(|| panic!("missing job_evidence_identity: {output:#}"));
    assert_eq!(reason["stage"], json!("registration"), "{output:#}");
    assert_eq!(reason["retryable"], json!(true), "{output:#}");
    let text = reason["message"].as_str().unwrap();
    assert!(
        text.contains("state=ambiguous")
            && text.contains("checkout_sha_count=2")
            && text.contains("checkout_sha_count_is_one=false"),
        "{output:#}"
    );
}

/// A later run step returns to the workspace without announcing its directory.
/// Its revision must survive the preceding nested helper checkout and prevent
/// the sweep from attributing the failure to the first workspace head.
#[test]
fn ci_workspace_checkout_after_helper_stays_unobserved() {
    if !isolated_with_fake_gh("sweep::ci_workspace_checkout_after_helper_stays_unobserved") {
        return;
    }
    let mut workspace = Workspace::new();
    let head = workspace.head.clone();
    let later_head = "cccccccccccccccccccccccccccccccccccccccc";
    let mut log = two_checkout_log(&head, true);
    let test_start = gh_line(FAILED_STEP, "##[group]Run cargo test");
    let checkout = [
        "##[group]Run git checkout",
        "##[endgroup]",
        &format!("[command]/usr/bin/git checkout --progress --force {later_head}"),
        "HEAD is now at ccccccc another revision",
    ]
    .into_iter()
    .map(|line| gh_line("Change revision", line))
    .collect::<String>();
    log = log.replace(&test_start, &format!("{checkout}{test_start}"));
    workspace.push_red_run(8_302, 9_302, &log);

    let (evidence, filed) = workspace.sweep();
    let failure = failure_by_run(&evidence, 8_302);
    assert_eq!(
        failure["checkout_identity"]["state"],
        json!("ambiguous"),
        "{failure:#}"
    );
    assert_eq!(
        failure["actual_checkout_shas"],
        json!([head, later_head]),
        "{failure:#}"
    );
    let message = filed.expect_err("the later workspace revision must prevent admission");
    let (_, payload) = message
        .split_once("ci_failure_sweep retryable: ")
        .unwrap_or_else(|| panic!("expected a retryable sweep error, got {message}"));
    let output: Value = serde_json::from_str(payload).expect(&message);
    assert!(
        output["errors"].as_array().unwrap().iter().any(|error| {
            error["operation"] == "job_evidence_identity" && error["retryable"] == true
        }),
        "{output:#}"
    );
    assert!(open_sweep_tasks(&workspace.runtime).is_empty());
}

/// Filing intake decodes `diagnostic_unit` once and preserves compatibility
/// (absent v1 units, absent/valid v2 units, region reporting) while refusing
/// malformed or misattributed v2 regions and misattributed truncated commands.
#[test]
fn diagnostic_unit_compatibility_and_refusal_cases() {
    if !super::isolated("sweep::diagnostic_unit_compatibility_and_refusal_cases") {
        return;
    }
    let (_root, runtime, commits) = super::operator_commits("", 1);
    let checkout = commits[0].clone();

    // 1. Legacy version-1 snapshot without `diagnostic_unit` keeps the legacy
    // recollection refusal rather than failing decode or looking like bad regions.
    let mut legacy = crafted_job_run(
        &checkout,
        9_600,
        "thread 'legacy_case' panicked at src/lib.rs:5:1:\nboom\n",
    );
    legacy.as_object_mut().unwrap().remove("diagnostic_unit");
    let v1_input = super::evidence_input(vec![legacy], json!({"schema_version": 1}));
    let v1_err = super::file_input(&runtime, v1_input)
        .expect_err("legacy v1 snapshot requires recollection")
        .to_string();
    assert!(
        v1_err.contains("legacy run-scoped evidence has no verified job binding"),
        "{v1_err}"
    );

    // 2. Valid schema-2 `runner_failure_regions` with a cut block files with
    // the exact region-accounting note and suppresses compiler cross-job proof.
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
    let mut regions_run = crafted_job_run(&checkout, 9_601, "truncated display");
    regions_run["log_truncated"] = json!(true);
    regions_run["log_source_complete"] = json!(true);
    regions_run["diagnostic_unit"] = valid_regions.clone();
    let filed = super::file(&runtime, vec![regions_run]);
    assert_eq!(filed["filed_count"], json!(1), "{filed:#}");
    let tasks = open_sweep_tasks(&runtime);
    assert_eq!(tasks.len(), 1);
    assert!(
        tasks[0].description.contains(
            "9600 of 10000 source bytes omitted, including 120 assertion payload bytes. All 3 recognized failure anchors"
        ),
        "{}",
        tasks[0].description
    );
    assert!(
        tasks[0]
            .description
            .contains("A block cut short of its end is marked in the text"),
        "{}",
        tasks[0].description
    );
    assert!(
        !tasks[0].description.contains("Compiler cause identity:"),
        "partial failure regions must not claim an exhaustive compiler cause: {}",
        tasks[0].description
    );

    // 3. Refusal cases: malformed or misattributed v2 `runner_failure_regions`
    // must be rejected even when `log_truncated` is false and `log_excerpt` has
    // a concrete diagnostic.
    for (label, mutate) in [
        (
            "contradictory omission sum",
            Box::new(|u: &mut Value| u["command_bytes"] = json!(9_999)) as Box<dyn Fn(&mut Value)>,
        ),
        (
            "incomplete selection",
            Box::new(|u| u["selection_complete"] = json!(false)),
        ),
        (
            "assertions exceed omitted",
            Box::new(|u| u["assertion_payload_omitted_bytes"] = json!(9_601)),
        ),
        ("wrong job_id", Box::new(|u| u["job_id"] = json!(9_999))),
        (
            "mismatched step",
            Box::new(|u| u["step"] = json!("Other Step")),
        ),
    ] {
        let mut bad_unit = valid_regions.clone();
        mutate(&mut bad_unit);
        let mut bad_run = crafted_job_run(
            &checkout,
            9_601,
            "thread 'fallback_must_not_hide_bad_regions' panicked at src/lib.rs:5:1:\nboom\n",
        );
        bad_run["log_truncated"] = json!(false);
        bad_run["log_source_complete"] = json!(true);
        bad_run["diagnostic_unit"] = bad_unit;
        let err = super::file_input(&runtime, super::evidence_input(vec![bad_run], json!({})))
            .expect_err(&format!("case {label} must not file"))
            .to_string();
        assert!(
            err.contains(
                "failure regions have invalid completeness, omission accounting or attribution"
            ),
            "case {label}: {err}"
        );
    }

    // 4. Mismatched step on a `runner_command` cannot rescue a truncated excerpt.
    let mut bad_cmd_run = crafted_job_run(&checkout, 9_602, "truncated display");
    bad_cmd_run["log_truncated"] = json!(true);
    bad_cmd_run["log_source_complete"] = json!(true);
    bad_cmd_run["diagnostic_unit"] = json!({
        "kind": "runner_command",
        "complete": true,
        "job_id": 9_602,
        "step": "Wrong Step",
        "text": "error: test failed\n",
    });
    let cmd_err = super::file_input(
        &runtime,
        super::evidence_input(vec![bad_cmd_run], json!({})),
    )
    .expect_err("mismatched runner_command step must not count as complete evidence")
    .to_string();
    assert!(
        cmd_err.contains("job diagnostic evidence is missing or truncated"),
        "{cmd_err}"
    );
}

fn incomplete_landing_run(
    run_id: u64,
    workflow: &str,
    created_at: Option<&str>,
    event_reported_head_sha: Option<&str>,
    reported_head_sha: Option<&str>,
) -> Value {
    let mut entry = json!({
        "run_id": run_id,
        "job_id": run_id * 10,
        "workflow": workflow,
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
    if let Some(ts) = created_at {
        entry["created_at"] = json!(ts);
    }
    if let Some(sha) = event_reported_head_sha {
        entry["event_reported_head_sha"] = json!(sha);
    }
    if let Some(sha) = reported_head_sha {
        entry["reported_head_sha"] = json!(sha);
    }
    entry
}

#[test]
fn landing_evidence_incomplete_suppresses_done_pre_repair_and_files_newer() {
    if !super::isolated(
        "sweep::landing_evidence_incomplete_suppresses_done_pre_repair_and_files_newer",
    ) {
        return;
    }

    let setup_done_escalation = |event_head: Option<&str>, fallback_head: Option<&str>| {
        let (root, runtime, commits) = super::operator_commits("", 1);
        let first_run = incomplete_landing_run(
            48_666_297_911,
            "Coverage",
            Some("2026-10-10T06:00:00Z"),
            event_head,
            fallback_head,
        );
        let initial_input = super::evidence_input(
            Vec::new(),
            json!({ "landing_evidence_incomplete": [first_run] }),
        );
        let initial = super::file_input(&runtime, initial_input).expect("initial escalation");
        assert_eq!(initial["outcome"], json!("current_failures"), "{initial:#}");
        assert_eq!(
            initial["evidence_incomplete"][0]["outcome"],
            json!("filed"),
            "{initial:#}"
        );
        let escalation_id = initial["evidence_incomplete"][0]["task_id"]
            .as_str()
            .unwrap()
            .to_string();
        super::set_status(&runtime, &escalation_id, TaskStatus::Done);
        let done_task = super::get_task(&runtime, &escalation_id);
        (root, runtime, commits, done_task)
    };

    // 1. Pre-repair run (`created_at < done.updated_at`) is suppressed as
    // `repaired_pending_rerun` and renders `event_reported_head_sha` on the initial task.
    let (_root, runtime, commits, done_task) =
        setup_done_escalation(Some("1111111111111111111111111111111111111111"), None);
    let _ = commits;
    assert!(
        done_task
            .description
            .contains("reported head `1111111111111111111111111111111111111111`"),
        "expected event_reported_head_sha in escalated description:\n{}",
        done_task.description
    );
    let pre_repair_ts = (done_task.updated_at - chrono::Duration::minutes(5)).to_rfc3339();
    let suppressed_input = super::evidence_input(
        Vec::new(),
        json!({
            "landing_evidence_incomplete": [incomplete_landing_run(
                48_666_297_911,
                "Coverage",
                Some(&pre_repair_ts),
                Some("1111111111111111111111111111111111111111"),
                None,
            )]
        }),
    );
    let suppressed = super::file_input(&runtime, suppressed_input).expect("suppressed sweep");
    assert_eq!(
        suppressed["outcome"],
        json!("current_failures"),
        "{suppressed:#}"
    );
    assert_eq!(suppressed["filed_count"], json!(0), "{suppressed:#}");
    assert_eq!(
        suppressed["pilot_candidate_count"],
        json!(0),
        "{suppressed:#}"
    );
    assert_eq!(
        suppressed["audit"]["tasks_created"],
        json!(0),
        "{suppressed:#}"
    );
    assert_eq!(
        suppressed["evidence_incomplete"][0]["outcome"],
        json!("repaired_pending_rerun"),
        "{suppressed:#}"
    );
    assert_eq!(
        suppressed["evidence_incomplete"][0]["task_id"],
        json!(done_task.id),
        "{suppressed:#}"
    );
    assert_eq!(
        suppressed["audit"]["evidence_incomplete_task_ids"],
        json!([done_task.id]),
        "{suppressed:#}"
    );
    assert!(
        suppressed["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("suppressed pending a newer run")),
        "{suppressed:#}"
    );
    assert!(open_sweep_tasks(&runtime).is_empty(), "{suppressed:#}");

    // 1b. A dependency waiter whose escalated leaf was suppressed as
    // `repaired_pending_rerun` must fold onto that Done task rather than filing
    // as an ownerless failure.
    let waiter_record = json!({
        "schema_version": 1,
        "kind": "dependency_failed",
        "run_id": 48_666_297_911u64,
        "dependencies": [{
            "job_id": 48_666_297_911u64 * 10,
            "job_name": "coverage",
            "status": "completed",
            "conclusion": "failure",
            "step": null,
        }],
    });
    let mut waiter = crafted_job_run(
        &commits[0],
        9_901,
        &format!(
            "orbit-dependency-evidence:{waiter_record}\nci-await-api: listings=1 not_modified=0 paginated=false\n"
        ),
    );
    waiter["run_id"] = json!(48_666_297_911u64);
    waiter["workflow"] = json!("Coverage");
    waiter["created_at"] = json!(&pre_repair_ts);
    let leaf = incomplete_landing_run(
        48_666_297_911,
        "Coverage",
        Some(&pre_repair_ts),
        Some("1111111111111111111111111111111111111111"),
        None,
    );
    let waiter_input = super::evidence_input(
        vec![waiter],
        json!({
            "persistently_incomplete": [leaf.clone()],
            "landing_evidence_incomplete": [leaf],
        }),
    );
    let waiter_out =
        super::file_input(&runtime, waiter_input).expect("waiter beside repaired leaf");
    assert_eq!(
        waiter_out["outcome"],
        json!("current_failures"),
        "{waiter_out:#}"
    );
    assert_eq!(waiter_out["filed_count"], json!(0), "{waiter_out:#}");
    assert_eq!(waiter_out["folded_count"], json!(1), "{waiter_out:#}");
    assert_eq!(
        waiter_out["folded"][0]["covered_by_task_id"],
        json!(done_task.id),
        "{waiter_out:#}"
    );
    assert!(open_sweep_tasks(&runtime).is_empty(), "{waiter_out:#}");

    // 2. Fallback to `reported_head_sha` when `event_reported_head_sha` is absent.
    let (_root_fb, _runtime_fb, _commits_fb, fallback_task) =
        setup_done_escalation(None, Some("2222222222222222222222222222222222222222"));
    assert!(
        fallback_task
            .description
            .contains("reported head `2222222222222222222222222222222222222222`"),
        "expected reported_head_sha fallback in escalated description:\n{}",
        fallback_task.description
    );

    // 3. Newer runs (`created_at == updated_at`, `created_at > updated_at`),
    // missing/unparseable `created_at`, and groups mixing pre- and post-repair runs
    // must still escalate and file a new task.
    for (case, runs_for_done) in [
        (
            "created_at_equal_to_updated_at",
            Box::new(|updated_at: chrono::DateTime<chrono::Utc>| {
                vec![incomplete_landing_run(
                    48_666_297_912,
                    "Coverage",
                    Some(&updated_at.to_rfc3339()),
                    Some("3333333333333333333333333333333333333333"),
                    None,
                )]
            }) as Box<dyn Fn(chrono::DateTime<chrono::Utc>) -> Vec<Value>>,
        ),
        (
            "created_at_after_updated_at",
            Box::new(|updated_at| {
                let after = (updated_at + chrono::Duration::seconds(1)).to_rfc3339();
                vec![incomplete_landing_run(
                    48_666_297_913,
                    "Coverage",
                    Some(&after),
                    Some("4444444444444444444444444444444444444444"),
                    None,
                )]
            }),
        ),
        (
            "missing_created_at",
            Box::new(|_| {
                vec![incomplete_landing_run(
                    48_666_297_914,
                    "Coverage",
                    None,
                    Some("5555555555555555555555555555555555555555"),
                    None,
                )]
            }),
        ),
        (
            "unparseable_created_at",
            Box::new(|_| {
                vec![incomplete_landing_run(
                    48_666_297_915,
                    "Coverage",
                    Some("not-a-timestamp"),
                    Some("6666666666666666666666666666666666666666"),
                    None,
                )]
            }),
        ),
        (
            "mixed_pre_and_post_repair_runs",
            Box::new(|updated_at| {
                let before = (updated_at - chrono::Duration::minutes(5)).to_rfc3339();
                let after = (updated_at + chrono::Duration::seconds(5)).to_rfc3339();
                vec![
                    incomplete_landing_run(
                        48_666_297_916,
                        "Coverage",
                        Some(&before),
                        Some("7777777777777777777777777777777777777777"),
                        None,
                    ),
                    incomplete_landing_run(
                        48_666_297_917,
                        "Coverage",
                        Some(&after),
                        Some("8888888888888888888888888888888888888888"),
                        None,
                    ),
                ]
            }),
        ),
    ] {
        let (_root_case, runtime_case, _commits_case, done_case) =
            setup_done_escalation(Some("1111111111111111111111111111111111111111"), None);
        let input = super::evidence_input(
            Vec::new(),
            json!({ "landing_evidence_incomplete": runs_for_done(done_case.updated_at) }),
        );
        let filed = super::file_input(&runtime_case, input).expect("re-escalation should succeed");
        assert_eq!(
            filed["evidence_incomplete"][0]["outcome"],
            json!("filed"),
            "case {case}: {filed:#}"
        );
        let new_task_id = filed["evidence_incomplete"][0]["task_id"].as_str().unwrap();
        assert_ne!(new_task_id, done_case.id, "case {case}: {filed:#}");
        let open = open_sweep_tasks(&runtime_case);
        assert_eq!(open.len(), 1, "case {case}: {filed:#}");
        assert_eq!(open[0].id, new_task_id, "case {case}: {filed:#}");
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

fn set_done_completion_time(
    global_root: &Path,
    task_id: &str,
    completed_at: chrono::DateTime<chrono::Utc>,
) {
    let events_path = find_task_events_log(global_root, task_id);
    let raw = std::fs::read_to_string(&events_path).unwrap();
    let mut updated = String::new();
    let mut saw_done = false;
    for line in raw.lines() {
        let mut row: orbit_types::task::TaskEventRowV2 = serde_json::from_str(line).unwrap();
        if row.to_status == Some(TaskStatus::Done) {
            row.at = completed_at;
            saw_done = true;
        } else {
            row.at = completed_at - chrono::Duration::minutes(10);
        }
        updated.push_str(&serde_json::to_string(&row).unwrap());
        updated.push('\n');
    }
    assert!(saw_done, "no Done transition in {events_path:?}: {raw}");
    std::fs::write(events_path, updated).unwrap();
}

#[test]
fn landing_evidence_incomplete_uses_done_completion_time_across_comments() {
    if !super::isolated(
        "sweep::landing_evidence_incomplete_uses_done_completion_time_across_comments",
    ) {
        return;
    }

    let t0 = chrono::DateTime::parse_from_rfc3339("2026-10-10T10:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let setup_commented_done = || {
        let (root, runtime, _commits) = super::operator_commits("", 1);
        let first_run = incomplete_landing_run(
            48_666_298_001,
            "Coverage",
            Some("2026-10-10T06:00:00Z"),
            Some("1111111111111111111111111111111111111111"),
            None,
        );
        let initial_input = super::evidence_input(
            Vec::new(),
            json!({ "landing_evidence_incomplete": [first_run] }),
        );
        let initial = super::file_input(&runtime, initial_input).expect("initial escalation");
        assert_eq!(
            initial["evidence_incomplete"][0]["outcome"],
            json!("filed"),
            "{initial:#}"
        );
        let escalation_id = initial["evidence_incomplete"][0]["task_id"]
            .as_str()
            .unwrap()
            .to_string();
        super::set_status(&runtime, &escalation_id, TaskStatus::Done);
        set_done_completion_time(&runtime.base().global_root(), &escalation_id, t0);
        super::patch_task(&runtime, &escalation_id, |p| {
            p.comment = Some("operator note after completion".into());
        });
        let done_task = super::get_task(&runtime, &escalation_id);
        assert_eq!(done_task.status, TaskStatus::Done);
        assert!(
            done_task.updated_at > t0,
            "comment must advance updated_at ({}) past T0 ({t0})",
            done_task.updated_at
        );
        let recorded_done_at = super::history(&runtime, &escalation_id)
            .into_iter()
            .rev()
            .find(|entry| entry.to_status == Some(TaskStatus::Done))
            .unwrap()
            .at;
        assert_eq!(recorded_done_at, t0);
        (root, runtime, done_task)
    };

    let run_sweep = |runtime: &Run,
                     now: chrono::DateTime<chrono::Utc>,
                     run_id: u64,
                     run_created_at: chrono::DateTime<chrono::Utc>| {
        let timed_rt = orbit_core::runtime::with_ci_failure_time(runtime.clone(), now);
        let ts = run_created_at.to_rfc3339();
        let input = super::evidence_input(
            Vec::new(),
            json!({
                "landing_evidence_incomplete": [incomplete_landing_run(
                    run_id,
                    "Coverage",
                    Some(&ts),
                    Some("2222222222222222222222222222222222222222"),
                    None,
                )]
            }),
        );
        super::file_input(&timed_rt, input).expect("CI filing activity")
    };

    // 1. Pre-repair run (`created_at < T0`) within the 30-day lookback is still
    // suppressed as `repaired_pending_rerun` even after a comment advances `updated_at`,
    // including right at the 30-day boundary.
    for (case, now, run_id) in [
        (
            "within_lookback",
            t0 + chrono::Duration::days(1),
            48_666_298_002,
        ),
        (
            "at_lookback_boundary",
            t0 + chrono::Duration::days(30),
            48_666_298_003,
        ),
    ] {
        let (_root, runtime, done_task) = setup_commented_done();
        let out = run_sweep(&runtime, now, run_id, t0 - chrono::Duration::minutes(5));
        assert_eq!(
            out["evidence_incomplete"][0]["outcome"],
            json!("repaired_pending_rerun"),
            "case {case}: {out:#}"
        );
        assert_eq!(
            out["evidence_incomplete"][0]["task_id"],
            json!(done_task.id),
            "case {case}: {out:#}"
        );
        assert_eq!(out["filed_count"], json!(0), "case {case}: {out:#}");
        assert!(
            open_sweep_tasks(&runtime).is_empty(),
            "case {case}: {out:#}"
        );
    }

    // 2. Runs created at T0 or strictly after T0 (still before `updated_at`), and
    // pre-repair runs once T0 falls outside the 30-day lookback despite a recent
    // comment keeping `updated_at` within 30 days, must file a new escalation.
    for (case, now, run_id, run_created_at) in [
        (
            "created_at_t0",
            t0 + chrono::Duration::days(1),
            48_666_298_004,
            t0,
        ),
        (
            "created_after_t0_before_comment",
            t0 + chrono::Duration::days(1),
            48_666_298_005,
            t0 + chrono::Duration::minutes(5),
        ),
        (
            "expired_lookback_despite_recent_comment",
            t0 + chrono::Duration::days(30) + chrono::Duration::seconds(1),
            48_666_298_006,
            t0 - chrono::Duration::minutes(5),
        ),
    ] {
        let (_root, runtime, done_task) = setup_commented_done();
        if case == "expired_lookback_despite_recent_comment" {
            assert!(
                done_task.updated_at >= now - chrono::Duration::days(30),
                "updated_at ({}) must remain inside the 30-day window relative to {now}",
                done_task.updated_at
            );
        }
        let out = run_sweep(&runtime, now, run_id, run_created_at);
        assert_eq!(
            out["evidence_incomplete"][0]["outcome"],
            json!("filed"),
            "case {case}: {out:#}"
        );
        let new_task_id = out["evidence_incomplete"][0]["task_id"].as_str().unwrap();
        assert_ne!(new_task_id, done_task.id, "case {case}: {out:#}");
        let open = open_sweep_tasks(&runtime);
        assert_eq!(open.len(), 1, "case {case}: {out:#}");
        assert_eq!(open[0].id, new_task_id, "case {case}: {out:#}");
    }
}

#[test]
fn landing_evidence_incomplete_ignores_expired_done_task_with_unreadable_history() {
    if !super::isolated(
        "sweep::landing_evidence_incomplete_ignores_expired_done_task_with_unreadable_history",
    ) {
        return;
    }

    let (_root, runtime, commits) = super::operator_commits("", 1);
    let first_run = incomplete_landing_run(
        48_666_298_011,
        "Coverage",
        Some("2026-10-10T06:00:00Z"),
        Some("1111111111111111111111111111111111111111"),
        None,
    );
    let initial_input = super::evidence_input(
        Vec::new(),
        json!({ "landing_evidence_incomplete": [first_run] }),
    );
    let initial = super::file_input(&runtime, initial_input).expect("initial escalation");
    let escalation_id = initial["evidence_incomplete"][0]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    super::set_status(&runtime, &escalation_id, TaskStatus::Done);
    let done_task = super::get_task(&runtime, &escalation_id);

    // Corrupt the expired repair's event log while leaving its metadata readable.
    corrupt_task_events_log(&runtime, &escalation_id);

    let now = done_task.updated_at + chrono::Duration::days(30) + chrono::Duration::seconds(1);
    let timed_rt = orbit_core::runtime::with_ci_failure_time(runtime.clone(), now);
    let pre_repair_ts = (done_task.updated_at - chrono::Duration::minutes(5)).to_rfc3339();
    let input = super::evidence_input(
        vec![super::failure(&super::sandbox_at(277, 25), 0, &commits[0])],
        json!({
            "landing_evidence_incomplete": [incomplete_landing_run(
                48_666_298_012,
                "Coverage",
                Some(&pre_repair_ts),
                Some("2222222222222222222222222222222222222222"),
                None,
            )]
        }),
    );

    let out = super::file_input(&timed_rt, input)
        .expect("expired repair with unreadable history must not abort filing");
    assert_eq!(out["outcome"], json!("current_failures"), "{out:#}");
    assert_eq!(
        out["evidence_incomplete"][0]["outcome"],
        json!("filed"),
        "{out:#}"
    );
    let new_escalation_id = out["evidence_incomplete"][0]["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(new_escalation_id, done_task.id, "{out:#}");
    assert_eq!(out["filed_count"], json!(1), "{out:#}");
    assert_eq!(out["filed"][0]["workflow"], json!("CI"), "{out:#}");
    let diagnosed_id = out["filed"][0]["task_id"].as_str().unwrap().to_string();
    let open_proposed: Vec<_> = task::list_task_metadata(runtime.stored())
        .expect("metadata listing after filing")
        .into_iter()
        .filter(|task| task.tags.iter().any(|tag| tag == "ci-failure-sweep"))
        .filter(|task| task.status == TaskStatus::Proposed)
        .collect();
    assert_eq!(open_proposed.len(), 2, "{out:#}");
    assert!(
        open_proposed
            .iter()
            .any(|task| task.id == new_escalation_id),
        "{out:#}"
    );
    assert!(
        open_proposed.iter().any(|task| task.id == diagnosed_id),
        "{out:#}"
    );
    assert_eq!(
        super::get_task(&runtime, &new_escalation_id).status,
        TaskStatus::Proposed
    );
    assert_eq!(
        super::get_task(&runtime, &diagnosed_id).status,
        TaskStatus::Proposed
    );
}

fn corrupt_task_events_log(runtime: &Run, task_id: &str) {
    let events_path = find_task_events_log(&runtime.base().global_root(), task_id);
    let mut damaged = b"{not valid jsonl\n".to_vec();
    damaged.extend_from_slice(&std::fs::read(&events_path).unwrap());
    std::fs::write(&events_path, damaged).unwrap();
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

#[test]
fn ci_filing_ignores_expired_superseding_owner_with_unreadable_history() {
    if !super::isolated(
        "sweep::ci_filing_ignores_expired_superseding_owner_with_unreadable_history",
    ) {
        return;
    }

    let (_root, runtime, commits) = super::operator_commits("", 1);
    let log = super::sandbox_at(277, 25);
    let first = super::file_one(&runtime, &log, 0, &commits[0]);
    super::assert_filed(&first, 1, "initial_failure");
    let rejected_id = super::filed_id(&first, 0).to_string();
    let key = super::filed_key(&first, 0).to_string();
    super::set_status(&runtime, &rejected_id, TaskStatus::Rejected);
    let owner = super::add_titled(&runtime, "Replacement repair");
    super::patch_task(&runtime, &owner.id, |p| {
        p.relations = Some(vec![orbit_types::task::TaskRelation {
            relation_type: orbit_types::task::TaskRelationType::Supersedes,
            target: rejected_id.clone(),
            regression: None,
        }]);
    });
    super::set_status(&runtime, &owner.id, TaskStatus::Done);
    let done = super::get_task(&runtime, &owner.id);
    corrupt_task_events_log(&runtime, &owner.id);

    let now = done.updated_at + chrono::Duration::days(30) + chrono::Duration::seconds(1);
    let timed = orbit_core::runtime::with_ci_failure_time(runtime.clone(), now);
    let result = super::file_one(&timed, &log, 1, &commits[0]);
    super::assert_filed(&result, 1, "expired_superseding_owner");
    assert_eq!(result["filed"][0]["failure_key"], json!(key));
    assert_ne!(super::filed_id(&result, 0), rejected_id);
    assert_eq!(
        super::get_task(&runtime, super::filed_id(&result, 0)).status,
        TaskStatus::Proposed
    );
}

#[test]
fn ci_filing_ignores_expired_done_task_with_exact_or_legacy_key_and_unreadable_history() {
    if !super::isolated(
        "sweep::ci_filing_ignores_expired_done_task_with_exact_or_legacy_key_and_unreadable_history",
    ) {
        return;
    }

    // 1. Exact-key case: an expired Done compiler repair sharing the same
    // failure_key has readable metadata and unreadable events.jsonl.
    let (_root, runtime, commits) = super::operator_commits("", 1);
    let log = super::sandbox_at(277, 25);
    let first = super::file_one(&runtime, &log, 0, &commits[0]);
    super::assert_filed(&first, 1, "exact_key_initial");
    let expired_exact_id = super::filed_id(&first, 0).to_string();
    let exact_key = super::filed_key(&first, 0).to_string();
    super::set_status(&runtime, &expired_exact_id, TaskStatus::Done);
    let expired_exact = super::get_task(&runtime, &expired_exact_id);
    corrupt_task_events_log(&runtime, &expired_exact_id);

    let now = expired_exact.updated_at + chrono::Duration::days(30) + chrono::Duration::seconds(1);
    let timed_rt = orbit_core::runtime::with_ci_failure_time(runtime.clone(), now);
    let exact_out = super::file_one(&timed_rt, &log, 1, &commits[0]);
    super::assert_filed(&exact_out, 1, "exact_key_expired_done");
    assert_eq!(exact_out["filed"][0]["failure_key"], json!(exact_key));
    let new_exact_id = super::filed_id(&exact_out, 0);
    assert_ne!(new_exact_id, expired_exact_id);
    assert_eq!(
        super::get_task(&runtime, new_exact_id).status,
        TaskStatus::Proposed
    );

    // 2. Legacy-key case: an expired Done task carries the failure's per-job
    // legacy key while the new snapshot carries a distinct test-scoped failure_key.
    let (_root2, runtime2, commits2) = super::operator_commits("", 1);
    let legacy_log = "assertion failed: a == b\n";
    let legacy_first = super::file_one(&runtime2, legacy_log, 0, &commits2[0]);
    super::assert_filed(&legacy_first, 1, "legacy_key_initial");
    let expired_legacy_id = super::filed_id(&legacy_first, 0).to_string();
    let legacy_key = super::filed_key(&legacy_first, 0).to_string();
    super::set_status(&runtime2, &expired_legacy_id, TaskStatus::Done);
    let expired_legacy = super::get_task(&runtime2, &expired_legacy_id);
    corrupt_task_events_log(&runtime2, &expired_legacy_id);

    let now2 =
        expired_legacy.updated_at + chrono::Duration::days(30) + chrono::Duration::seconds(1);
    let timed_rt2 = orbit_core::runtime::with_ci_failure_time(runtime2.clone(), now2);
    let mut test_run = super::failure(legacy_log, 1, &commits2[0]);
    test_run["failed_tests"] = json!(["legacy_key_case"]);
    let legacy_out = super::file(&timed_rt2, vec![test_run]);
    super::assert_filed(&legacy_out, 1, "legacy_key_expired_done");
    assert_ne!(legacy_out["filed"][0]["failure_key"], json!(legacy_key));
    let new_legacy_id = super::filed_id(&legacy_out, 0);
    assert_ne!(new_legacy_id, expired_legacy_id);
    assert_eq!(
        super::get_task(&runtime2, new_legacy_id).status,
        TaskStatus::Proposed
    );
}

#[test]
fn large_set_material_coverage_ignores_unrelated_expired_done_task_with_unreadable_history() {
    if !super::isolated(
        "sweep::large_set_material_coverage_ignores_unrelated_expired_done_task_with_unreadable_history",
    ) {
        return;
    }

    let (_root, runtime, commits) = super::operator_commits("", 3);
    let expired = super::add_titled(&runtime, "Unrelated expired repair");
    super::set_status(&runtime, &expired.id, TaskStatus::Done);
    let expired = super::get_task(&runtime, &expired.id);

    // Push the live/recent selection past the 2,048 boundary while also seeding
    // an eligible open material-coverage owner (without the exact-key tag).
    for i in 0..2_048 {
        super::add_titled(&runtime, &format!("Live backlog item {i}"));
    }
    let material_owner = super::add_task(
        &runtime,
        "Existing build assertion owner",
        "Covered in workflow CI failing job build failing step Run CI with normalized_error_signature assertion failed large set probe",
        "",
        vec![],
        false,
    );
    let recent_done_log = "error: recently repaired large-set failure";
    let mut recent_run = super::failure(recent_done_log, 0, &commits[0]);
    recent_run["current_ref_head_sha"] = json!(super::sha('2'));
    let recent_filed = super::file(&runtime, vec![recent_run]);
    super::assert_filed(&recent_filed, 1, "recent_done_initial");
    let recent_done_id = super::filed_id(&recent_filed, 0).to_string();
    super::set_status(&runtime, &recent_done_id, TaskStatus::Done);
    super::record_landing(&runtime, &recent_done_id, &commits[0], &commits[1]);
    let recent_done = super::get_task(&runtime, &recent_done_id);

    // Corrupt the expired task only after seeding the eligible recent repair,
    // then advance the sweep clock so `expired` is outside the 30-day window
    // while `recent_done` remains inside it.
    corrupt_task_events_log(&runtime, &expired.id);
    let now = expired.updated_at + chrono::Duration::days(30) + chrono::Duration::nanoseconds(1);
    assert!(recent_done.updated_at >= now - chrono::Duration::days(30));
    let timed_rt = orbit_core::runtime::with_ci_failure_time(runtime.clone(), now);

    // 1. A brand-new diagnosed failure must file without failing on the
    // excluded expired Done task's unreadable history.
    let fresh_out = super::file_one(&timed_rt, &super::sandbox_at(277, 25), 1, &commits[2]);
    super::assert_filed(&fresh_out, 1, "large_set_fresh_failure");
    let fresh_id = super::filed_id(&fresh_out, 0);
    assert_ne!(fresh_id, expired.id);

    // 2. An eligible open task still matches via material coverage across > 2,048 tasks.
    let material_out = super::file_one(
        &timed_rt,
        "assertion failed: large set probe\n",
        2,
        &commits[2],
    );
    super::assert_filed(&material_out, 0, "large_set_material_coverage");
    assert_eq!(
        material_out["skipped_existing"][0]["task_id"],
        json!(material_owner.id)
    );
    assert_eq!(
        material_out["skipped_existing"][0]["match_kind"],
        json!("material_coverage")
    );

    // 3. An eligible recent Done repair still holds pre-fix failures via
    // completed-fingerprint material coverage and LandedRepairs.
    let mut completed_run = super::failure(recent_done_log, 3, &commits[0]);
    completed_run["current_ref_head_sha"] = json!(super::sha('3'));
    let completed_out = super::file(&timed_rt, vec![completed_run]);
    super::assert_filed(&completed_out, 0, "large_set_recent_completed_coverage");
    assert_eq!(
        completed_out["skipped_existing"][0]["task_id"],
        json!(recent_done_id)
    );
    assert_eq!(
        completed_out["skipped_existing"][0]["match_kind"],
        json!("material_coverage")
    );

    let mut repair_run =
        super::with_job(super::failure(recent_done_log, 4, &commits[0]), "Coverage");
    repair_run["current_ref_head_sha"] = json!(super::sha('4'));
    let repair_out = super::file(&timed_rt, vec![repair_run]);
    super::assert_filed(&repair_out, 0, "large_set_recent_repair");
    assert_eq!(
        repair_out["pending_supersession"][0]["task_id"],
        json!(recent_done_id)
    );
}

/// A repeated sweep hands its reused proposed owner to a pilot, unless the
/// owner already carries a no-diff tag: its result lies outside the
/// repository, so the pilot job would only skip it.
#[test]
fn reused_owner_tagged_no_diff_is_not_a_pilot_candidate() {
    if !super::isolated("sweep::reused_owner_tagged_no_diff_is_not_a_pilot_candidate") {
        return;
    }
    let (_root, runtime, commits) = super::operator_commits("", 1);
    let failure = crafted_job_run(
        &commits[0],
        9_500,
        "thread 'exempt_test' panicked at src/lib.rs:5:1:\nbroke\n",
    );
    let first = super::file(&runtime, vec![failure.clone()]);
    assert_eq!(first["filed_count"], json!(1), "{first:#}");
    assert_eq!(first["pilot_candidate_count"], json!(1), "{first:#}");
    let owner = first["filed"][0]["task_id"].as_str().unwrap().to_string();

    let reused = super::file(&runtime, vec![failure.clone()]);
    assert_eq!(reused["filed_count"], json!(0), "{reused:#}");
    assert_eq!(reused["pilot_candidate_count"], json!(1), "{reused:#}");
    assert_eq!(reused["pilot_candidates"][0]["task_id"], json!(owner));

    for tag in ["no-diff-expected", "no-diff-needed"] {
        let mut tags = task::get_task(runtime.stored(), &owner).unwrap().tags;
        tags.retain(|existing| !existing.starts_with("no-diff-"));
        tags.push(tag.to_string());
        task::update_task_as_human(
            &runtime,
            &owner,
            task::TaskUpdateParams {
                tags: Some(tags),
                ..Default::default()
            },
            "human:fixture".into(),
        )
        .unwrap();
        let exempt = super::file(&runtime, vec![failure.clone()]);
        assert_eq!(exempt["filed_count"], json!(0), "{tag}: {exempt:#}");
        assert_eq!(
            exempt["pilot_candidate_count"],
            json!(0),
            "{tag}: {exempt:#}"
        );
        assert_eq!(exempt["pilot_candidates"], json!([]), "{tag}: {exempt:#}");
        assert_eq!(
            exempt["skipped_existing"][0]["task_id"],
            json!(owner),
            "{tag}: the owner is still reused: {exempt:#}"
        );
    }
}
