//! Regression tests for fencing a live worker once its job run turns
//! terminal (`interrupted`, `cancelled`, etc.).
//!
//! Covers:
//! 1. A late step result (success or failure) returned after stale-run
//!    reconciliation marks the run `interrupted` and an operator requeues the
//!    task (`--discard-candidate`) leaves the task, remote branches and pull
//!    requests unchanged and does not undo the requeue.
//! 2. Direct host, VCS action, private VCS operation and managed-run tool
//!    mutations refuse work for a terminal run (`interrupted` and `cancelled`).
//! 3. Live, non-terminal runs keep their normal delivery and failure-handoff
//!    behavior.
//! 4. A `pr_open` quota hold is announced on the delivery's tasks, not the
//!    job input's, and only for a run that settled `held`, not for one a cancel
//!    settled first.
#![cfg(unix)]

mod local_git;

use chrono::Utc;
use orbit_common::Env;
use orbit_core::app::task::{self, OperatorRequeueDisposition, TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::{JobRuns, Run};
use orbit_core::test_support::{EngineHost, with_runtime_env};
use orbit_engine::{
    HostEnvironment, RunLifecycle, TaskActivityUpdate, TaskAutomationUpdate,
    execute_deterministic_action,
};
use orbit_types::resource::ExecutorResource;
use orbit_types::task::{GITHUB_PR_EXTERNAL_REF_SYSTEM, TaskStatus};
use orbit_types::workflow::{ExecutorSandboxKind, JobRunState, PipelineState};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;

const JOB_NAME: &str = "terminal_fence_pr_fixture";

const FAKE_PR_URL: &str = "https://github.com/owner/repository/pull/42";

const REMOTE_URL: &str = "https://github.com/owner/repository.git";

#[derive(Clone, Copy)]
enum ProviderOutcome {
    LateSuccess,
    LateFailure,
}

struct FenceFixture {
    _root: TempDir,
    global: PathBuf,
    runtime: Run,
    jobs: Arc<JobRuns>,
    repo: PathBuf,
    remote: PathBuf,
    gh_calls: PathBuf,
    task_id: String,
    env: Env,
}

impl FenceFixture {
    fn new(provider_script: Option<&str>) -> Self {
        let root = TempDir::new_in(bulk_root()).unwrap();
        let global = root.path().join("home/.orbit");
        let repo = root.path().join("repo");
        let remote = root.path().join("origin.git");
        let bin = root.path().join("bin");
        let state = root.path().join("state");
        let jobs_dir = global.join("resources/jobs");
        let activities_dir = global.join("resources/activities");
        for dir in [
            &global,
            &repo,
            &remote,
            &bin,
            &state,
            &jobs_dir,
            &activities_dir,
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let assets_activities = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/activities");
        for activity in [
            "worktree_setup.yaml",
            "agent_implement.yaml",
            "git_commit.yaml",
            "pr_prepare.yaml",
            "git_push.yaml",
            "pr_open.yaml",
            "pr_promote.yaml",
            "pr_failure_handoff.yaml",
        ] {
            std::fs::copy(
                assets_activities.join(activity),
                activities_dir.join(activity),
            )
            .unwrap();
        }
        std::fs::create_dir_all(repo.join(".orbit")).unwrap();

        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "fixture@example.com"]);
        git(&repo, &["config", "user.name", "Fixture"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        git(&repo, &["config", "maintenance.auto", "false"]);
        std::fs::write(repo.join(".gitignore"), ".orbit/\n").unwrap();
        std::fs::write(repo.join("source.txt"), "base\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "base"]);

        git(&remote, &["init", "--bare", "-q"]);
        git(&remote, &["config", "maintenance.auto", "false"]);
        git(&repo, &["remote", "add", "origin", REMOTE_URL]);
        git(
            &repo,
            &[
                "config",
                &format!("url.{}.insteadOf", remote.display()),
                REMOTE_URL,
            ],
        );
        git(&repo, &["push", "-q", "origin", "main"]);

        let gh_calls = state.join("gh-calls");
        std::fs::write(&gh_calls, "").unwrap();
        let gh = bin.join("gh");
        let gh_script = format!(
            r#"#!/bin/sh
state='{state}'
printf '%s\n' "$*" >> "$state/gh-calls"
case "$1 ${{2:-}}" in
  "auth status") exit 0 ;;
  "pr list") printf '[]\n' ;;
  "pr create") printf '{pr_url}\n' ;;
  "pr view") printf '{{"number":42,"url":"{pr_url}","state":"OPEN","title":"Fixture PR","body":"body","headRefName":"orbit/test","baseRefName":"main","isDraft":false,"mergeable":"MERGEABLE","mergeStateStatus":"CLEAN"}}\n' ;;
  *) echo "fake gh: unsupported call: $*" >&2; exit 2 ;;
esac
"#,
            state = state.display(),
            pr_url = FAKE_PR_URL,
        );
        std::fs::write(&gh, gh_script).unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();

        std::fs::write(
            repo.join(".orbit/config.toml"),
            r#"[workflow]
default_crew = "fixture"
task_delivery_mode = "pr"

[workflow.review]
enabled = false

[workflow.pr]
enabled = true
draft = false
required_sections = []

[workflow.purpose_crews]
final_recovery = []
step_recovery = []

[crews.fixture]
provider = "codex"
model = "fixture-model"
"#,
        )
        .unwrap();

        install_fixture_job(&jobs_dir.join(format!("{JOB_NAME}.yaml")));

        let mut env_entries: Vec<(String, String)> = Env::capture()
            .utf8_vars()
            .filter(|(k, _)| *k != "PATH")
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let mut paths = vec![bin];
        paths.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        env_entries.push((
            "PATH".to_string(),
            std::env::join_paths(paths)
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        ));
        let env = Env::from_vars(env_entries);

        let runtime = with_runtime_env(
            orbit_core::composition::from_roots(&global, &repo.join(".orbit")).unwrap(),
            env.clone(),
        );

        if let Some(script) = provider_script {
            let provider = root.path().join("codex");
            std::fs::write(&provider, script).unwrap();
            std::fs::set_permissions(&provider, std::fs::Permissions::from_mode(0o755)).unwrap();
            let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
            let mut executor: ExecutorResource = serde_yaml::from_str(
                &std::fs::read_to_string(assets.join("executors/codex.yaml")).unwrap(),
            )
            .unwrap();
            executor.spec.command = Some(provider.display().to_string());
            executor.spec.sandbox = Some(ExecutorSandboxKind::Off);
            runtime
                .stored()
                .upsert_executor_def(&executor.spec.into_executor_def(executor.metadata.name))
                .unwrap();
        }

        let jobs = JobRuns::shared(
            runtime.stored().sqlite_store().unwrap(),
            runtime.base().workspace_id().unwrap(),
        );
        let task_id = task::add_task(
            &runtime,
            TaskAddParams {
                title: "Fence late worker writes".into(),
                description: "Verify a terminal run cannot mutate tasks or remotes.".into(),
                acceptance_criteria: vec!["Late worker mutations are refused.".into()],
                plan: "Edit source.txt.".into(),
                context_files: vec!["file:source.txt".into()],
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        // Pre-populate a valid execution summary so git_commit / pr_open on
        // the live control path pass the durable delivery gate without needing
        // the fake provider to invoke the orbit binary.
        task::update_task_with_identity(
            &runtime,
            &task_id,
            TaskUpdateParams {
                execution_summary: Some("Updated source.txt and verified behavior.".into()),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();

        Self {
            _root: root,
            global,
            runtime,
            jobs,
            repo,
            remote,
            gh_calls,
            task_id,
            env,
        }
    }

    fn remote_refs(&self) -> Vec<String> {
        let out = git(&self.remote, &["for-each-ref", "--format=%(refname)"]);
        out.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    }

    fn gh_call_log(&self) -> Vec<String> {
        std::fs::read_to_string(&self.gh_calls)
            .unwrap()
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    }

    fn queue_pipeline_run(&self) -> String {
        self.queue_run(json!({
            "task_ids": [self.task_id],
            "base_branch": "main",
            "base_sync": "remote",
        }))
    }

    /// Make the job deliver `input.delivery_task_ids`, as a custom workflow
    /// may, and queue a run whose `task_ids` names `job_task_id` instead.
    fn queue_split_task_set_run(&self, job_task_id: &str, source_repair: bool) -> String {
        let job = self.global.join(format!("resources/jobs/{JOB_NAME}.yaml"));
        let yaml = std::fs::read_to_string(&job).unwrap();
        std::fs::write(
            &job,
            yaml.replace("input.task_ids", "input.delivery_task_ids"),
        )
        .unwrap();
        let mut input = json!({
            "task_ids": [job_task_id],
            "delivery_task_ids": [self.task_id],
            "base_branch": "main",
            "base_sync": "remote",
        });
        if source_repair {
            input[orbit_types::workflow::SOURCE_REPAIR_KEY] = json!({});
        }
        self.queue_run(input)
    }

    fn queue_run(&self, input: Value) -> String {
        let run = self
            .jobs
            .insert_job_run(JOB_NAME, 1, Utc::now(), Some(input), None)
            .unwrap();
        let state = PipelineState::new(run.run_id.clone(), JOB_NAME.to_string(), json!({}));
        self.jobs.write_run_state(&run.run_id, &state).unwrap();
        run.run_id
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = crate::git_test_support::command()
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().into()
}

fn bulk_root() -> PathBuf {
    let dir = orbit_common::test_env::bulk_write_temp_dir();
    std::fs::canonicalize(&dir).unwrap_or(dir)
}

fn install_fixture_job(path: &Path) {
    let yaml = format!(
        r#"schemaVersion: 2
kind: Job
metadata:
  name: {JOB_NAME}
spec:
  state: enabled
  owns_task_worktree: true
  failure_activity: pr_failure_handoff
  default_input:
    task_ids: []
    base_branch: main
    base_sync: remote
  steps:
    - id: worktree
      target: activity:worktree_setup
      default_input:
        task_ids: "{{{{ input.task_ids }}}}"
        base: "{{{{ input.base_branch }}}}"
        base_sync: "{{{{ input.base_sync }}}}"
    - id: implement_bundle
      loop:
        items: "{{{{ input.task_ids }}}}"
        max_iterations: 1
        steps:
          - id: implement_one
            target: activity:agent_implement
            default_input:
              task_id: "{{{{ item }}}}"
              workspace_path: "{{{{ steps.worktree.output.workspace_path }}}}"
              repo_root: "{{{{ steps.worktree.output.workspace_path }}}}"
              base_sha: "{{{{ steps.worktree.output.base_sha }}}}"
    - id: commit
      target: activity:git_commit
      default_input:
        job_run_id: "{{{{ steps.worktree.output.job_run_id }}}}"
        scope: all
        workspace_path: "{{{{ steps.worktree.output.workspace_path }}}}"
        base_ref: "{{{{ steps.worktree.output.base_ref }}}}"
        base_sha: "{{{{ steps.worktree.output.base_sha }}}}"
    - id: prepare_branch
      target: activity:pr_prepare
      default_input:
        job_run_id: "{{{{ steps.worktree.output.job_run_id }}}}"
        base: "{{{{ input.base_branch }}}}"
        base_sync: "{{{{ input.base_sync }}}}"
        completed_task_ids: "{{{{ input.task_ids }}}}"
        workspace_path: "{{{{ steps.worktree.output.workspace_path }}}}"
    - id: push
      target: activity:git_push
      default_input:
        job_run_id: "{{{{ steps.worktree.output.job_run_id }}}}"
        completed_task_ids: "{{{{ input.task_ids }}}}"
        workspace_path: "{{{{ steps.worktree.output.workspace_path }}}}"
        branch: "{{{{ steps.prepare_branch.output.head }}}}"
        base: "{{{{ steps.prepare_branch.output.base }}}}"
        base_ref: "{{{{ steps.prepare_branch.output.base_ref }}}}"
    - id: pr_open
      target: activity:pr_open
      default_input:
        job_run_id: "{{{{ steps.worktree.output.job_run_id }}}}"
        completed_task_ids: "{{{{ input.task_ids }}}}"
        workspace_path: "{{{{ steps.worktree.output.workspace_path }}}}"
        base: "{{{{ steps.prepare_branch.output.base }}}}"
        base_ref: "{{{{ steps.prepare_branch.output.base_ref }}}}"
        base_sha: "{{{{ steps.prepare_branch.output.base_sha }}}}"
        base_sync: "{{{{ input.base_sync }}}}"
        head: "{{{{ steps.prepare_branch.output.head }}}}"
    - id: promote_tasks
      target: activity:pr_promote
      default_input:
        job_run_id: "{{{{ steps.worktree.output.job_run_id }}}}"
        completed_task_ids: "{{{{ input.task_ids }}}}"
        workspace_path: "{{{{ steps.worktree.output.workspace_path }}}}"
        head: "{{{{ steps.prepare_branch.output.head }}}}"
        base: "{{{{ steps.prepare_branch.output.base }}}}"
        base_ref: "{{{{ steps.prepare_branch.output.base_ref }}}}"
        base_sha: "{{{{ steps.prepare_branch.output.base_sha }}}}"
        base_sync: "{{{{ input.base_sync }}}}"
        pr_number: "{{{{ steps.pr_open.output.pr_number }}}}"
        pr_url: "{{{{ steps.pr_open.output.pr_url }}}}"
"#
    );
    std::fs::write(path, yaml).unwrap();
}

fn rendezvous_provider_script(port: Option<u16>, outcome: ProviderOutcome) -> String {
    let wait_block = match port {
        Some(port) => format!(
            r#"import socket
sock = socket.create_connection(("127.0.0.1", {port}), timeout=15)
sock.sendall(b"entered\n")
sock.recv(64)
sock.close()
"#
        ),
        None => String::new(),
    };
    let finish_block = match outcome {
        ProviderOutcome::LateSuccess => r#"sys.stdout.write(json.dumps({
    "schemaVersion": 1,
    "status": "success",
    "result": {"summary": "Edited source.txt"},
}))
"#
        .to_string(),
        ProviderOutcome::LateFailure => r#"sys.stdout.write(json.dumps({
    "schemaVersion": 1,
    "status": "failed",
    "error": {"code": "implementer_failed", "message": "simulated step failure"},
    "result": {},
}))
sys.exit(1)
"#
        .to_string(),
    };
    format!(
        r#"#!/usr/bin/env python3
import json, pathlib, sys
_ = sys.stdin.read()
{wait_block}pathlib.Path("source.txt").write_text("edited by worker\n", encoding="utf-8")
{finish_block}"#
    )
}

#[test]
fn late_step_result_after_interrupted_requeue_leaves_task_and_remote_unchanged() {
    for (label, outcome) in [
        ("late_success", ProviderOutcome::LateSuccess),
        ("late_failure", ProviderOutcome::LateFailure),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();

        let script = rendezvous_provider_script(Some(port), outcome);
        let fx = FenceFixture::new(Some(&script));
        let run_id = fx.queue_pipeline_run();

        let worker_rt = fx.runtime.clone();
        let worker_run_id = run_id.clone();
        let worker = std::thread::spawn(move || {
            orbit_core::app::run::execute_pipeline_run_worker(&worker_rt, &worker_run_id)
        });

        let deadline = Instant::now() + Duration::from_secs(15);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if worker.is_finished() {
                        let early = worker.join().unwrap();
                        panic!("{label}: worker exited before implement_one started: {early:?}");
                    }
                    assert!(
                        Instant::now() < deadline,
                        "{label}: timed out waiting for implement_one to start"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("{label}: accept failed: {error}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        let mut entered = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut entered)
            .unwrap();
        assert_eq!(entered.trim(), "entered", "{label}");

        // Confirm worktree_setup admitted the task to this live run.
        let in_progress = task::get_task(fx.runtime.stored(), &fx.task_id).unwrap();
        assert_eq!(in_progress.status, TaskStatus::InProgress, "{label}");
        assert_eq!(
            in_progress.job_run_id.as_deref(),
            Some(run_id.as_str()),
            "{label}"
        );

        // Simulate stale-run reconciliation marking the run `interrupted`
        // (with a stale/dead owner identity) while the worker is still
        // executing `implement_one`, followed by an operator requeue returning
        // the task to backlog.
        let store = fx.runtime.stored().sqlite_store().unwrap();
        let workspace_id = fx.runtime.base().workspace_id().unwrap();
        let mut stale_run = fx.jobs.get_job_run(&run_id).unwrap().unwrap();
        stale_run.pid = Some(999_999_999);
        stale_run.pid_start_time = Some("stale-owner-start-time".into());
        store
            .write(|tx| tx.job_run().put(&workspace_id, &stale_run, None))
            .unwrap();
        let condemned_at = Utc::now();
        assert!(
            fx.jobs
                .finalize_job_run(&run_id, JobRunState::Interrupted, condemned_at, Some(100))
                .unwrap(),
            "{label}: run must finalize to interrupted"
        );
        task::update_task_as_human(
            &fx.runtime,
            &fx.task_id,
            TaskUpdateParams {
                status: Some(TaskStatus::Blocked),
                ..Default::default()
            },
            "human:operator".into(),
        )
        .unwrap();
        task::requeue_task_as_operator(
            &fx.runtime,
            &fx.task_id,
            "operator requeued interrupted run",
            OperatorRequeueDisposition::Resume,
            Some("human:operator"),
        )
        .unwrap();
        let requeued = task::get_task(fx.runtime.stored(), &fx.task_id).unwrap();
        assert_eq!(requeued.status, TaskStatus::Backlog, "{label}");
        let requeued_job_run_id = requeued.job_run_id.clone();

        // Release the worker so `implement_one` delivers its late step result.
        stream.write_all(b"release\n").unwrap();
        drop(stream);

        let worker_result = worker.join().unwrap();
        let err = worker_result.expect_err(&format!(
            "{label}: terminalized worker must fail instead of advancing delivery"
        ));
        assert!(
            err.to_string()
                .contains("a terminal run admits no further work"),
            "{label}: unexpected worker error: {err}"
        );

        // 1. Operator requeue was NOT undone; no failure handoff or PR ref written.
        let after = task::get_task(fx.runtime.stored(), &fx.task_id).unwrap();
        assert_eq!(
            after.status,
            TaskStatus::Backlog,
            "{label}: late worker must not move requeued task out of backlog"
        );
        assert_eq!(after.job_run_id, requeued_job_run_id, "{label}");
        assert!(
            !after
                .external_refs
                .iter()
                .any(|r| r.system == GITHUB_PR_EXTERNAL_REF_SYSTEM),
            "{label}: late worker must not attach a PR ref: {:?}",
            after.external_refs
        );
        let history = task::get_task_history(fx.runtime.stored(), &fx.task_id).unwrap();
        assert!(
            !history
                .iter()
                .any(|entry| entry.event == "pr_failure_handoff"),
            "{label}: late worker must not record pr_failure_handoff: {history:?}"
        );

        // 2. Remote repository and forge are completely untouched.
        assert_eq!(
            fx.remote_refs(),
            vec!["refs/heads/main".to_string()],
            "{label}: late worker must not push any branch"
        );
        assert!(
            fx.gh_call_log().is_empty(),
            "{label}: late worker must not invoke gh: {:?}",
            fx.gh_call_log()
        );

        // 3. The run stayed Interrupted at its reconciled timestamp without
        // running commit, prepare_branch, push, pr_open or pr_failure_handoff.
        let run = fx.jobs.get_job_run(&run_id).unwrap().unwrap();
        assert_eq!(run.state, JobRunState::Interrupted, "{label}");
        assert_eq!(run.finished_at, Some(condemned_at), "{label}");
        let state = fx.jobs.read_run_state(&run_id).unwrap().unwrap();
        assert!(
            state.failure_activity_checkpoint.is_none(),
            "{label}: failure activity must not run for a terminal run"
        );
    }
}

#[test]
fn live_non_terminal_run_keeps_normal_delivery_and_failure_handoff_behavior() {
    // 1. Live successful run completes delivery: pushes branch, opens PR, promotes task.
    {
        let script = rendezvous_provider_script(None, ProviderOutcome::LateSuccess);
        let fx = FenceFixture::new(Some(&script));
        let run_id = fx.queue_pipeline_run();

        orbit_core::app::run::execute_pipeline_run_worker(&fx.runtime, &run_id).unwrap();

        let run = fx.jobs.get_job_run(&run_id).unwrap().unwrap();
        assert_eq!(run.state, JobRunState::Success);
        let task_after = task::get_task(fx.runtime.stored(), &fx.task_id).unwrap();
        assert_eq!(task_after.status, TaskStatus::Review);
        assert!(
            task_after
                .external_refs
                .iter()
                .any(|r| r.system == GITHUB_PR_EXTERNAL_REF_SYSTEM),
            "live run must record PR external ref: {:?}",
            task_after.external_refs
        );
        let refs = fx.remote_refs();
        assert!(
            refs.len() > 1,
            "live run must push feature branch to remote: {refs:?}"
        );
        assert!(
            fx.gh_call_log()
                .iter()
                .any(|call| call.starts_with("pr create")),
            "live run must open a pull request: {:?}",
            fx.gh_call_log()
        );
    }

    // 2. Live failing run still invokes pr_failure_handoff normally.
    {
        let script = rendezvous_provider_script(None, ProviderOutcome::LateFailure);
        let fx = FenceFixture::new(Some(&script));
        let run_id = fx.queue_pipeline_run();

        orbit_core::app::run::execute_pipeline_run_worker(&fx.runtime, &run_id).unwrap();

        let run = fx.jobs.get_job_run(&run_id).unwrap().unwrap();
        assert_eq!(run.state, JobRunState::Failed);
        let task_after = task::get_task(fx.runtime.stored(), &fx.task_id).unwrap();
        assert_eq!(task_after.status, TaskStatus::Blocked);
        let refs = fx.remote_refs();
        assert!(
            refs.len() > 1,
            "live failure handoff must push preservation branch: {refs:?}"
        );
        assert!(
            fx.gh_call_log()
                .iter()
                .any(|call| call.starts_with("pr create")),
            "live failure handoff must open a [BLOCKED] PR: {:?}",
            fx.gh_call_log()
        );
    }
}

#[test]
fn pr_open_quota_hold_comment_follows_the_settled_run_state() {
    use orbit_tools::github_quota::{self, GithubQuotaPolicy, GithubQuotaStore};

    for case in ["clock", "cancel wins", "hold not stored", "source repair"] {
        let cancel_wins = case == "cancel wins";
        let script = rendezvous_provider_script(None, ProviderOutcome::LateSuccess);
        let fx = FenceFixture::new(Some(&script));
        let job_task_id = task::add_task(
            &fx.runtime,
            TaskAddParams {
                title: "Named by the job only".into(),
                description: "This task is no part of the delivery.".into(),
                acceptance_criteria: vec!["No delivery comment lands here.".into()],
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        let run_id = fx.queue_split_task_set_run(&job_task_id, case == "source repair");
        let now = u64::try_from(Utc::now().timestamp()).unwrap();
        let reset = now + 3_600;
        let quota = GithubQuotaStore::new(fx._root.path().join("quota"));
        quota.record_throttle(
            &GithubQuotaPolicy::default(),
            &github_quota::inherited_account_key(&fx.env),
            github_quota::RESOURCE_GRAPHQL,
            &orbit_common::ProviderReadThrottle {
                reset_epoch_seconds: Some(reset),
                ..Default::default()
            },
            now,
        );
        let trigger = match case {
            "clock" => Some(
                "CREATE TRIGGER hold_requires_settled_run BEFORE UPDATE ON job_run_states \
                 WHEN NEW.pipeline_state_json LIKE '%pr_open_graphql_quota_hold%' \
                 AND OLD.pipeline_state_json NOT LIKE '%pr_open_graphql_quota_hold%' \
                 AND (SELECT state FROM job_runs \
                      WHERE workspace_id = NEW.workspace_id AND run_id = NEW.run_id) != 'held' \
                 BEGIN SELECT RAISE(ABORT, 'run must be held first'); END;",
            ),
            // The clock's record of the hold cannot be written.
            "hold not stored" => Some(
                "CREATE TRIGGER hold_not_stored BEFORE UPDATE ON job_run_states \
                 WHEN NEW.pipeline_state_json LIKE '%pr_open_graphql_quota_hold%' \
                 BEGIN SELECT RAISE(ABORT, 'hold not stored'); END;",
            ),
            // The worker keeps the input it was started with. The stored copy
            // loses the key, so that no step asks for a complete admission.
            // This proves only the comment, not source-repair admission or that
            // a generic resume is refused.
            "source repair" => Some(
                "CREATE TRIGGER admission_unread AFTER UPDATE ON job_run_states \
                 BEGIN UPDATE job_runs \
                 SET input_json = json_remove(input_json, '$.__source_repair') \
                 WHERE run_id = NEW.run_id; END;",
            ),
            _ => None,
        };
        if let Some(trigger) = trigger {
            fx.runtime
                .stored()
                .sqlite_store()
                .unwrap()
                .connection()
                .lock()
                .unwrap()
                .execute_batch(trigger)
                .unwrap();
        }
        if cancel_wins {
            // The worker writes its held diagnostic after the job returned and
            // before it settles the run: the cancel lands between the two.
            fx.runtime
                .stored()
                .sqlite_store()
                .unwrap()
                .connection()
                .lock()
                .unwrap()
                .execute_batch(
                    "CREATE TRIGGER cancel_wins AFTER INSERT ON job_run_steps \
                     WHEN NEW.state = 'held' \
                     BEGIN UPDATE job_runs SET state = 'cancelled' \
                     WHERE workspace_id = NEW.workspace_id AND run_id = NEW.run_id; END;",
                )
                .unwrap();
        }

        let work = || {
            let (quota, policy) = (quota.clone(), GithubQuotaPolicy::default());
            let result = github_quota::with_scoped_guard(quota, policy, || {
                orbit_core::app::run::execute_pipeline_run_worker(&fx.runtime, &run_id)
            });
            let error = result
                .expect_err("the quota refusal stops the job")
                .to_string();
            assert!(error.contains("`graphql` reads may resume at"), "{error}");
            fx.jobs.get_job_run(&run_id).unwrap().unwrap().state
        };
        let settled = work();
        if case == "clock" {
            // Replay the same held outcome to exercise comment deduplication.
            assert_eq!(settled, JobRunState::Held);
            fx.runtime
                .stored()
                .sqlite_store()
                .unwrap()
                .connection()
                .lock()
                .unwrap()
                .execute(
                    "UPDATE job_runs SET state = 'pending' WHERE run_id = ?1",
                    [&run_id],
                )
                .unwrap();
            assert_eq!(work(), JobRunState::Held);
        }

        let job_task_comments = task::get_task_comments(fx.runtime.stored(), &job_task_id).unwrap();
        assert!(job_task_comments.is_empty(), "{job_task_comments:?}");
        let comments = task::get_task_comments(fx.runtime.stored(), &fx.task_id).unwrap();
        // The refused lookup itself is recorded either way.
        assert!(
            comments
                .iter()
                .any(|comment| comment.message.contains("lookup was refused locally")),
            "{comments:?}"
        );
        let held: Vec<_> = comments
            .iter()
            .filter(|comment| {
                comment.message.contains("is held") || comment.message.contains("job resume")
            })
            .collect();
        if cancel_wins {
            assert_eq!(settled, JobRunState::Cancelled);
            assert!(held.is_empty(), "{held:?}");
            let run = fx.jobs.get_job_run(&run_id).unwrap().unwrap();
            assert!(
                run.steps.iter().any(|step| {
                    step.error_code.as_deref() == Some("terminal_outcome_conflict")
                }),
                "cancel must win during finalization, after the worker reports the hold"
            );
            let state = fx.jobs.read_run_state(&run_id).unwrap().unwrap();
            assert_eq!(state.pull_drain.pr_open_graphql_quota_hold, None);
            continue;
        }
        let [comment] = held.as_slice() else {
            panic!("{case}: expected one held-handoff comment: {comments:?}");
        };
        assert_eq!(settled, JobRunState::Held, "{case}");
        let state = fx
            .jobs
            .read_run_state(&run_id)
            .unwrap()
            .expect("held run keeps pipeline state");
        // The clock resumes only a stored hold, and nothing resumes an explicit
        // source repair: the comment promises only what will happen.
        let recorded_hold = state.pull_drain.pr_open_graphql_quota_hold;
        assert_eq!(recorded_hold.is_some(), case == "clock", "{case}");
        let promised = match case {
            "clock" => "the clock resumes this run automatically",
            "hold not stored" => "the clock does not resume this run",
            _ => "covers one attempt only",
        };
        assert!(comment.message.contains(promised), "{case}: {comment:?}");
        if let Some(recorded_hold) = recorded_hold {
            assert_eq!(recorded_hold.reset_epoch_seconds, reset);
            assert_eq!(recorded_hold.delivery_task_ids, vec![fx.task_id.clone()]);
            let run = fx.jobs.get_job_run(&run_id).unwrap().unwrap();
            assert_eq!(Some(recorded_hold.held_at), run.finished_at);
        }
        let reset = chrono::DateTime::from_timestamp(i64::try_from(reset).unwrap(), 0)
            .unwrap()
            .to_rfc3339();
        assert!(comment.message.contains(&reset), "{comment:?}");
        assert!(
            comment
                .message
                .contains(&format!("orbit job resume {run_id}")),
            "{comment:?}"
        );
        let actor = comment.actor.as_deref().expect("the comment names its run");
        assert_eq!(actor.job_run_id.as_deref(), Some(run_id.as_str()));
    }
}

#[test]
fn terminal_run_fences_claimed_worker_mutations() {
    super::distributed_drain::claimed_owner::terminal_claimed_mutations_are_fenced();
}

#[test]
fn terminal_run_fences_direct_task_vcs_and_tool_mutations() {
    for terminal_state in [JobRunState::Interrupted, JobRunState::Cancelled] {
        let fx = FenceFixture::new(None);
        let run = fx
            .jobs
            .insert_job_run(
                JOB_NAME,
                1,
                Utc::now(),
                Some(json!({ "task_ids": [fx.task_id] })),
                None,
            )
            .unwrap();
        fx.jobs
            .mark_job_run_running(&run.run_id, Utc::now(), 999_999_999)
            .unwrap();
        let state = PipelineState::new(run.run_id.clone(), JOB_NAME.to_string(), json!({}));
        fx.jobs.write_run_state(&run.run_id, &state).unwrap();

        // Bind task to the running run and create a local commit on a feature branch.
        let live_host = EngineHost::new(&fx.runtime).with_run_id(&run.run_id);
        live_host
            .apply_task_automation_update(
                &fx.task_id,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::InProgress),
                    status_event: Some("started".into()),
                    job_run_id: Some(run.run_id.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
        let history = task::get_task_history(fx.runtime.stored(), &fx.task_id).unwrap();
        let actor = history
            .iter()
            .find(|entry| entry.event == "started")
            .and_then(|entry| entry.actor.as_deref())
            .expect("the run's startup write records its actor");
        assert_eq!(
            actor.actor_kind,
            orbit_types::identity::RecordActorKind::JobRun
        );
        assert_eq!(actor.job_run_id.as_deref(), Some(run.run_id.as_str()));
        assert_eq!(actor.task_id.as_deref(), Some(fx.task_id.as_str()));
        live_host
            .update_task_from_activity(
                &fx.task_id,
                TaskActivityUpdate {
                    status: TaskStatus::InProgress,
                    expected_status: TaskStatus::InProgress,
                    comment: Some("Live activity recorded its progress.".into()),
                    execution_summary: None,
                    note: None,
                    status_decision: None,
                    agent: None,
                    model: None,
                    calling_run_id: None,
                },
            )
            .unwrap();
        let comments = task::get_task_comments(fx.runtime.stored(), &fx.task_id).unwrap();
        let activity_actor = comments
            .iter()
            .find(|comment| comment.message == "Live activity recorded its progress.")
            .and_then(|comment| comment.actor.as_deref())
            .expect("the activity comment records its actor");
        assert_eq!(activity_actor, actor);

        let branch = format!("orbit/{}", run.run_id);
        git(&fx.repo, &["checkout", "-qb", &branch]);
        std::fs::write(fx.repo.join("source.txt"), "local candidate\n").unwrap();
        git(&fx.repo, &["add", "source.txt"]);
        git(&fx.repo, &["commit", "-qm", "local candidate"]);

        // Live control: a child `orbit tool run` process inheriting the
        // managed run's environment succeeds while the run is Running.
        let managed_env = Env::from_vars(
            fx.env
                .utf8_vars()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .chain([
                    ("ORBIT_MANAGED_RUN_CONTEXT".to_string(), "1".to_string()),
                    ("ORBIT_RUN_ID".to_string(), run.run_id.clone()),
                ]),
        );
        let managed_rt = with_runtime_env(
            orbit_core::composition::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap(),
            managed_env,
        );
        orbit_core::adapter::tool_execution::run_tool(
            &managed_rt,
            "orbit.task.update",
            json!({
                "id": fx.task_id,
                "execution_summary": "live summary before terminalization",
            }),
        )
        .expect("managed-run orbit.task.update must succeed while run is live");

        // Turn the run terminal and operator-requeue the task to backlog.
        assert!(
            fx.jobs
                .finalize_job_run(&run.run_id, terminal_state, Utc::now(), Some(50))
                .unwrap()
        );
        task::update_task_as_human(
            &fx.runtime,
            &fx.task_id,
            TaskUpdateParams {
                status: Some(TaskStatus::Blocked),
                ..Default::default()
            },
            "human:operator".into(),
        )
        .unwrap();
        task::requeue_task_as_operator(
            &fx.runtime,
            &fx.task_id,
            "operator requeued terminal run",
            OperatorRequeueDisposition::Resume,
            Some("human:operator"),
        )
        .unwrap();

        let requeued_job_run_id = task::get_task(fx.runtime.stored(), &fx.task_id)
            .unwrap()
            .job_run_id;

        let bound_host = EngineHost::new(&fx.runtime).with_run_id(&run.run_id);
        let assert_fenced = |label: &str, result: Result<Value, orbit_common::OrbitError>| {
            let err = result.expect_err(&format!("{terminal_state} {label} must be refused"));
            assert!(
                err.to_string()
                    .contains("a terminal run admits no further work"),
                "{terminal_state} {label}: unexpected error: {err}"
            );
        };

        let empty_config = json!({});
        let empty_outputs = HashMap::new();

        // 1. pr_failure_handoff deterministic action is refused.
        assert_fenced(
            "pr_failure_handoff",
            execute_deterministic_action(
                &bound_host,
                "pr_failure_handoff",
                &empty_config,
                &json!({
                    "run_id": run.run_id,
                    "job_id": JOB_NAME,
                    "failed_step_id": "prepare_branch",
                    "error_code": "execution_failed",
                    "error_message": "task is not promotable from status 'backlog'",
                    "job_input": { "task_ids": [fx.task_id], "base_branch": "main" },
                    "step_outputs": {
                        "worktree": {
                            "job_run_id": run.run_id,
                            "workspace_path": fx.repo,
                            "base_ref": "origin/main",
                            "base_sha": git(&fx.repo, &["rev-parse", "origin/main"]),
                        }
                    }
                }),
                false,
                &empty_outputs,
                None,
            ),
        );

        // 2. git_push deterministic action is refused.
        assert_fenced(
            "git_push",
            execute_deterministic_action(
                &bound_host,
                "git_push",
                &empty_config,
                &json!({
                    "run_id": run.run_id,
                    "job_run_id": run.run_id,
                    "workspace_path": fx.repo,
                    "branch": branch,
                    "base": "main",
                    "base_ref": "origin/main",
                }),
                false,
                &empty_outputs,
                None,
            ),
        );

        // 3. pr_open deterministic action is refused.
        assert_fenced(
            "pr_open",
            execute_deterministic_action(
                &bound_host,
                "pr_open",
                &empty_config,
                &json!({
                    "run_id": run.run_id,
                    "job_run_id": run.run_id,
                    "completed_task_ids": [fx.task_id],
                    "workspace_path": fx.repo,
                    "base": "main",
                    "base_ref": "origin/main",
                    "base_sha": git(&fx.repo, &["rev-parse", "origin/main"]),
                    "head": branch,
                }),
                false,
                &empty_outputs,
                None,
            ),
        );

        // 4. Task automation update on bound host is refused.
        let update_err = bound_host
            .apply_task_automation_update(
                &fx.task_id,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::Blocked),
                    status_event: Some("pr_failure_handoff".into()),
                    ..Default::default()
                },
            )
            .expect_err("bound host task automation update must be refused");
        assert!(
            update_err
                .to_string()
                .contains("a terminal run admits no further work"),
            "{terminal_state} apply_task_automation_update: {update_err}"
        );

        // 5. Mutating private VCS operations (push, pr.create, pr.edit_body) are refused.
        for (op, payload) in [
            (
                "push",
                json!({
                    "workspace_path": fx.repo,
                    "remote": "origin",
                    "branch": branch,
                }),
            ),
            (
                "pr.create",
                json!({
                    "workspace_path": fx.repo,
                    "title": "Late PR",
                    "body": "Late body",
                    "base": "main",
                    "head": branch,
                }),
            ),
            (
                "pr.edit_body",
                json!({
                    "workspace_path": fx.repo,
                    "pr_number": "42",
                    "body": "Late body edit",
                }),
            ),
        ] {
            assert_fenced(op, bound_host.run_private_vcs_operation(op, payload));
        }

        // 6. Managed-run `orbit.task.update` tool call scoped to the terminal run is refused.
        let tool_err = orbit_core::adapter::tool_execution::run_tool(
            &managed_rt,
            "orbit.task.update",
            json!({
                "id": fx.task_id,
                "status": "blocked",
                "execution_summary": "late summary",
            }),
        )
        .expect_err("managed-run orbit.task.update must be refused for terminal run");
        assert!(
            tool_err
                .to_string()
                .contains("a terminal run admits no further work"),
            "{terminal_state} orbit.task.update: {tool_err}"
        );

        // Verify task, bare remote and fake gh remain completely untouched.
        let task_after = task::get_task(fx.runtime.stored(), &fx.task_id).unwrap();
        assert_eq!(task_after.status, TaskStatus::Backlog, "{terminal_state}");
        assert_eq!(
            task_after.job_run_id, requeued_job_run_id,
            "{terminal_state}"
        );
        assert_eq!(
            fx.remote_refs(),
            vec!["refs/heads/main".to_string()],
            "{terminal_state}"
        );
        assert!(
            fx.gh_call_log().is_empty(),
            "{terminal_state}: {:?}",
            fx.gh_call_log()
        );
    }
}

#[test]
fn terminal_run_fences_review_gate_and_owed_criteria_admissions() {
    use orbit_engine::{PrAutoFixRequest, ReviewGate};
    use orbit_types::workflow::{
        CiRerunAdmission, CiRerunPlan, CiRerunRoot, OwedCriterion, PrAutoFixBlocker,
        PrBaseUpdateAdmission, PrBaseUpdateReservation, PrInfrastructureAdmission,
        PrInfrastructureEvidence,
    };

    let evidence: PrInfrastructureEvidence = serde_json::from_value(json!({
        "repository": "owner/repository",
        "repository_id": 500,
        "pr_number": "42",
        "head_sha": "a".repeat(40),
        "head_branch": "candidate",
        "base_branch": "main",
        "base_sha": "b".repeat(40),
        "required": [{"context": "protected", "app_id": 900}],
        "missing": {"context": "protected", "app_id": 900},
        "app_id": 900,
        "workflow_id": 600,
        "workflow_path": ".github/workflows/ci.yml",
        "workflow_source": "jobs: {}",
        "workflow_blob": "c".repeat(40),
        "workflow_job": "protected",
        "prerequisite": "state",
        "prerequisite_job_id": 1000,
        "run_id": 700,
        "run_attempt": 1,
        "event": "pull_request",
        "policy": {"effective_rules": []},
        "provider": {},
        "run": {"id": 700},
        "jobs": {"total_count": 1},
        "log": "gh: Service Unavailable (HTTP 503)"
    }))
    .unwrap();
    let base_update = PrBaseUpdateReservation {
        execution: "fence-run".into(),
        repository: "owner/repository".into(),
        pr_number: "42".into(),
        head_sha: "a".repeat(40),
        head_branch: "candidate".into(),
        base_branch: "main".into(),
        base_sha: "b".repeat(40),
        deadline_ms: 12345,
        evidence: json!({"policy":"frozen","cause":"absent"}),
    };
    let rerun = CiRerunPlan {
        schema_version: 1,
        repository: "owner/repository".into(),
        repository_id: 1,
        pr_number: "42".into(),
        head_sha: "a".repeat(40),
        head_branch: "candidate".into(),
        base_branch: "main".into(),
        accepted_base: "b".repeat(40),
        run_id: 700,
        run_attempt: 1,
        workflow_id: 600,
        roots: vec![CiRerunRoot {
            job_id: 1000,
            check: "test".into(),
            classification: "flaky".into(),
            signature: "observed failure".into(),
        }],
        failed_jobs: vec![json!({"id":1000})],
        authentication: json!({"fixture":"provider authenticated by engine"}),
    };
    let owed = [OwedCriterion {
        criterion: 1,
        host: "host".into(),
        command: "command".into(),
        target: "p95 <= 150 ms".into(),
        candidate_evidence: "evidence".into(),
    }];

    for terminal_state in [JobRunState::Interrupted, JobRunState::Cancelled] {
        let fx = FenceFixture::new(None);
        let run = fx
            .jobs
            .insert_job_run(
                JOB_NAME,
                1,
                Utc::now(),
                Some(json!({ "task_ids": [fx.task_id] })),
                None,
            )
            .unwrap();
        fx.jobs
            .mark_job_run_running(&run.run_id, Utc::now(), 999_999_999)
            .unwrap();
        let state = PipelineState::new(run.run_id.clone(), JOB_NAME.to_string(), json!({}));
        fx.jobs.write_run_state(&run.run_id, &state).unwrap();
        let host = EngineHost::new(&fx.runtime).with_run_id(&run.run_id);
        let ids = [fx.task_id.clone()];

        // Live control: a non-terminal bound run keeps reserving.
        assert!(matches!(
            host.admit_pr_infrastructure("live-run", &ids, &evidence)
                .unwrap(),
            PrInfrastructureAdmission::Reserved(_)
        ));
        assert!(matches!(
            host.admit_pr_base_update(&ids, &base_update).unwrap(),
            PrBaseUpdateAdmission::Reserved
        ));
        assert!(matches!(
            host.admit_ci_rerun(&ids, None, &rerun, 1_000).unwrap(),
            CiRerunAdmission::Reserved
        ));

        assert!(
            fx.jobs
                .finalize_job_run(&run.run_id, terminal_state, Utc::now(), Some(50))
                .unwrap()
        );
        let before = task::get_task_history(fx.runtime.stored(), &fx.task_id).unwrap();
        let assert_fenced = |label: &str, result: Result<(), orbit_common::OrbitError>| {
            let err = result.expect_err(&format!("{terminal_state} {label} must be refused"));
            assert!(
                err.to_string()
                    .contains("a terminal run admits no further work"),
                "{terminal_state} {label}: unexpected error: {err}"
            );
        };

        assert_fenced(
            "admit_pr_auto_fix",
            host.admit_pr_auto_fix(&PrAutoFixRequest {
                run_id: run.run_id.clone(),
                task_ids: ids.to_vec(),
                pr_number: "42".into(),
                head_sha: "a".repeat(40),
                blocker: PrAutoFixBlocker::FailedChecks,
                allowed_crews: json!(null),
                failure: None,
                landed_repair_applied: false,
            })
            .map(drop),
        );
        assert_fenced(
            "admit_handoff_base_update",
            host.admit_handoff_base_update("handoff", &base_update)
                .map(drop),
        );
        assert_fenced(
            "admit_pr_base_update",
            host.admit_pr_base_update(&ids, &base_update).map(drop),
        );
        assert_fenced(
            "admit_ci_rerun",
            host.admit_ci_rerun(&ids, None, &rerun, 2_000).map(drop),
        );
        assert_fenced(
            "admit_pr_infrastructure",
            host.admit_pr_infrastructure("late-run", &ids, &evidence)
                .map(drop),
        );
        assert_fenced(
            "admit_owed_criteria",
            host.admit_owed_criteria(&fx.task_id, &run.run_id, &owed),
        );

        let after = task::get_task_history(fx.runtime.stored(), &fx.task_id).unwrap();
        assert_eq!(
            before.len(),
            after.len(),
            "{terminal_state}: refused admissions must leave task history unchanged"
        );
    }
}
