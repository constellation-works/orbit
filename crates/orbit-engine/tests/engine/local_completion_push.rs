//! The shipped local pipeline's `merge` -> `mark_review` -> `push` ->
//! `complete_tasks` tail against real Git repositories: under
//! `completion: done` the merged base is published before any task is
//! completed, a remote other hosts moved is merged in without rewriting the
//! landed commits, and a publication that cannot succeed leaves the task in
//! `review` with the reason [ORB-25144].

use orbit_common::{Env, OrbitError};
use orbit_engine::activity_job::{V2ActivityCatalog, load_job_asset};
use orbit_engine::git::{IntegrationRequest, IntegrationStep, Integrator};
use orbit_engine::test_support::impl_test_host;
use orbit_engine::{
    DispatchError, JobOutcome, execute_job_with_resume, resolve_job_catalog_refs_for_execution,
};
use orbit_exec::git::Outcome;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::activity_job::{ActivityV2, ActivityV2Spec, DeterministicSpec};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use super::git_fixture::{self, run as git};
use super::v2_runtime::{RECOVERY, build_writer_and_sinks, job_asset, workspace_root};

const RUN: &str = "local-push-run";

struct Fixture {
    _root: tempfile::TempDir,
    repo: PathBuf,
    remote_path: PathBuf,
    other: PathBuf,
    task_commit: String,
    host: Host,
}

impl Fixture {
    /// A base checkout on `main` published to a bare remote, plus a task
    /// worktree whose one commit writes `file`.
    fn new(file: &str, contents: &str) -> Self {
        // The state-inspection tests hide the fixture checkout's `.git`
        // entry and expect Git discovery to fail. That only holds outside
        // an enclosing checkout: hosted shards set `TMPDIR` inside the
        // checked-out workspace, where hiding `.git` would instead
        // discover the enclosing repository and inspect its state.
        // `unenclosed_temp_dir` picks a parent with no enclosing `.git`
        // or `.orbit`; canonicalizing it keeps the spelled paths the
        // assertions compare.
        let parent = orbit_common::test_env::unenclosed_temp_dir();
        let parent = std::fs::canonicalize(&parent).unwrap_or(parent);
        let root = tempfile::tempdir_in(parent).unwrap();
        let (repo, remote_path, other, worktree) = (
            root.path().join("repo"),
            root.path().join("remote.git"),
            root.path().join("other"),
            root.path().join("task"),
        );
        std::fs::create_dir(&repo).unwrap();
        git_fixture::init(&repo);
        configure_identity(&repo);
        std::fs::write(repo.join("README.md"), "base\n").unwrap();
        git(&repo, &["add", "README.md"]);
        git(&repo, &["commit", "-m", "base"]);
        git(&repo, &["branch", "-M", "main"]);
        git(
            root.path(),
            &[
                "init",
                "--bare",
                "--template=",
                remote_path.to_str().unwrap(),
            ],
        );
        git(
            &repo,
            &["remote", "add", "origin", remote_path.to_str().unwrap()],
        );
        git(&repo, &["push", "origin", "main"]);
        git(
            root.path(),
            &[
                "clone",
                "--branch",
                "main",
                remote_path.to_str().unwrap(),
                other.to_str().unwrap(),
            ],
        );
        configure_identity(&other);
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "task-branch",
                worktree.to_str().unwrap(),
            ],
        );
        std::fs::write(worktree.join(file), contents).unwrap();
        git(&worktree, &["add", file]);
        git(&worktree, &["commit", "-m", "task change"]);
        let task_commit = git(&worktree, &["rev-parse", "HEAD"]);
        let host = Host::new(&repo, &worktree);
        Self {
            _root: root,
            repo,
            remote_path,
            other,
            task_commit,
            host,
        }
    }

    /// Fast-forward the candidate into the local base without pushing, then
    /// advance the local base again so the candidate is a strict ancestor of
    /// local `main` and absent from `origin/main`.
    fn contain_candidate_locally_and_advance(&self) -> String {
        git(&self.repo, &["merge", "--ff-only", &self.task_commit]);
        std::fs::write(self.repo.join("later.txt"), "later\n").unwrap();
        git(&self.repo, &["add", "later.txt"]);
        git(&self.repo, &["commit", "-m", "later local base commit"]);
        self.local("main")
    }

    /// Another host publishes a commit to the remote base.
    fn push_from_another_host(&self, file: &str, contents: &str) -> String {
        std::fs::write(self.other.join(file), contents).unwrap();
        git(&self.other, &["add", file]);
        git(&self.other, &["commit", "-m", "from another host"]);
        git(&self.other, &["push", "origin", "main"]);
        git(&self.other, &["rev-parse", "HEAD"])
    }

    /// Advance the local base on `main` so the task worktree has diverged
    /// and landing must rebase it onto the new base tip.
    fn advance_main(&self, file: &str, contents: &str) -> String {
        std::fs::write(self.repo.join(file), contents).unwrap();
        git(&self.repo, &["add", file]);
        git(&self.repo, &["commit", "-m", "base moved"]);
        self.local("main")
    }

    fn local(&self, branch: &str) -> String {
        git(&self.repo, &["rev-parse", branch])
    }

    fn remote(&self, branch: &str) -> String {
        git(&self.remote_path, &["rev-parse", branch])
    }

    fn try_run(&self, completion: &str, auto_push: bool) -> Result<JobOutcome, DispatchError> {
        let audit_root = tempfile::tempdir().expect("audit tempdir");
        let (writer, _envelope, _inner) = build_writer_and_sinks(audit_root.path(), RUN);
        execute_job_with_resume(
            &shipped_tail_job(),
            json!({
                "task_ids": ["FIXTURE"],
                "base_branch": "main",
                "base_sync": "local",
                "completion": completion,
                "auto_push": auto_push,
                "terminal_status": "review",
            }),
            RUN,
            writer,
            &self.host,
            None,
        )
    }

    fn run(&self, completion: &str, auto_push: bool) -> JobOutcome {
        self.try_run(completion, auto_push)
            .expect("the local pipeline tail runs")
    }
}

/// Scriptable Git steps for the real local integrator: each slot defaults
/// to running the real command, and a test may instead fail it, time it
/// out, refuse it, or hide the checkout's `.git` entry so the following
/// state inspection fails (restored when the host drops).
enum StepAction {
    Run,
    Fail(Outcome<String>),
    RunThenTimeout { timeout_ms: u64, stderr: String },
    HideGitAndFail(Outcome<String>),
    Err(String),
}

struct RestoreEntry {
    from: PathBuf,
    to: PathBuf,
}

impl Drop for RestoreEntry {
    fn drop(&mut self) {
        if self.from.exists() && !self.to.exists() {
            let _ = fs::rename(&self.from, &self.to);
        }
    }
}

#[derive(Default)]
struct ScriptedIntegrator {
    on_merge: Mutex<Option<StepAction>>,
    on_abort_merge: Mutex<Option<StepAction>>,
    on_rebase: Mutex<Option<StepAction>>,
    on_abort_rebase: Mutex<Option<StepAction>>,
    calls: Mutex<Vec<String>>,
    restores: Mutex<Vec<RestoreEntry>>,
}

impl ScriptedIntegrator {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn run_slot(
        &self,
        slot: &Mutex<Option<StepAction>>,
        request: IntegrationRequest<'_>,
    ) -> Result<Outcome<String>, OrbitError> {
        let action = slot.lock().unwrap().take().unwrap_or(StepAction::Run);
        let execute = |request: IntegrationRequest<'_>| {
            let settings = orbit_engine::ExecutionSettings::resolve(&Env::capture());
            request.execute(settings.delivery_environment())
        };
        match action {
            StepAction::Run => execute(request),
            StepAction::Fail(outcome) => Ok(outcome),
            StepAction::RunThenTimeout { timeout_ms, stderr } => {
                let _ = execute(request)?;
                Ok(Outcome {
                    stdout: String::new(),
                    stderr,
                    success: false,
                    timed_out: true,
                    timeout_ms,
                    exit_code: None,
                })
            }
            StepAction::HideGitAndFail(outcome) => {
                let git_entry = request.workspace().join(".git");
                let hidden = request.workspace().join(".git-hidden-for-test");
                fs::rename(&git_entry, &hidden).unwrap();
                self.restores.lock().unwrap().push(RestoreEntry {
                    from: hidden,
                    to: git_entry,
                });
                Ok(outcome)
            }
            StepAction::Err(message) => Err(OrbitError::PolicyDenied(message)),
        }
    }
}

impl Integrator for ScriptedIntegrator {
    fn integrate(&self, request: IntegrationRequest<'_>) -> Result<Outcome<String>, OrbitError> {
        let label = match request.step() {
            IntegrationStep::Checkout { .. } => "checkout",
            IntegrationStep::FastForward(_) => "fast_forward",
            IntegrationStep::MergeRemote { .. } => "merge_remote",
            IntegrationStep::Rebase(_) => "rebase",
            IntegrationStep::AbortMerge => "abort_merge",
            IntegrationStep::AbortRebase => "abort_rebase",
        };
        self.calls.lock().unwrap().push(label.to_string());
        match label {
            "merge_remote" => self.run_slot(&self.on_merge, request),
            "abort_merge" => self.run_slot(&self.on_abort_merge, request),
            "rebase" => self.run_slot(&self.on_rebase, request),
            "abort_rebase" => self.run_slot(&self.on_abort_rebase, request),
            _ => {
                let settings = orbit_engine::ExecutionSettings::resolve(&Env::capture());
                request.execute(settings.delivery_environment())
            }
        }
    }
}

/// One `in-progress` task, the real `git_merge`, `update_task` and
/// `git_push` actions and the real private VCS provider.
struct Host {
    task: Mutex<orbit_types::task::Task>,
    history: Mutex<Vec<orbit_types::task::TaskHistoryEntry>>,
    hold_rules: Mutex<Vec<orbit_types::workflow::CompletionHoldRule>>,
    completed: Mutex<bool>,
    integrator: ScriptedIntegrator,
    commit_emails: Mutex<orbit_types::workflow::CommitEmails>,
    repo: PathBuf,
    worktree: PathBuf,
}

impl Host {
    fn new(repo: &Path, worktree: &Path) -> Self {
        let task: orbit_types::task::Task = serde_json::from_value(json!({
            "id": "FIXTURE",
            "title": "Fixture",
            "description": "Fixture",
            "status": "in_progress",
            "priority": "medium",
            "task_type": "bug",
            "tags": [],
            "context_files": [],
            "execution_summary": "Validated the fixture.",
            "job_run_id": RUN,
            "created_at": chrono::Utc::now(),
            "updated_at": chrono::Utc::now(),
        }))
        .expect("fixture task");
        Self {
            task: Mutex::new(task),
            history: Mutex::default(),
            hold_rules: Mutex::default(),
            completed: Mutex::new(false),
            integrator: ScriptedIntegrator::default(),
            commit_emails: Mutex::default(),
            repo: repo.to_path_buf(),
            worktree: worktree.to_path_buf(),
        }
    }

    fn hold_on_tag(&self, tag: &str) {
        self.task.lock().expect("task").tags.push(tag.to_string());
        self.hold_rules
            .lock()
            .expect("hold_rules")
            .push(serde_json::from_value(json!({ "tags": [tag] })).expect("hold rule fixture"));
    }

    fn status(&self) -> TaskStatus {
        self.task.lock().expect("task").status
    }

    fn history(&self) -> Vec<orbit_types::task::TaskHistoryEntry> {
        self.history.lock().expect("history").clone()
    }

    fn completed(&self) -> bool {
        *self.completed.lock().expect("completed")
    }

    /// Sets `commit.committer_email`, read through the run's `pr_config`.
    fn set_committer_email(&self, email: &str) {
        self.commit_emails.lock().expect("commit_emails").committer = Some(email.to_string());
    }

    fn script_merge(&self, action: StepAction) {
        *self.integrator.on_merge.lock().unwrap() = Some(action);
    }

    fn script_abort_merge(&self, action: StepAction) {
        *self.integrator.on_abort_merge.lock().unwrap() = Some(action);
    }

    fn script_rebase(&self, action: StepAction) {
        *self.integrator.on_rebase.lock().unwrap() = Some(action);
    }

    fn script_abort_rebase(&self, action: StepAction) {
        *self.integrator.on_abort_rebase.lock().unwrap() = Some(action);
    }

    fn integrator_calls(&self) -> Vec<String> {
        self.integrator.calls()
    }
}

impl_test_host! {
    impl Dispatch for Host {
        fn run_deterministic(
            &self,
            action: &str,
            config: &Value,
            input: &Value,
            _tool_context: orbit_tools::ToolContext,
        ) -> Result<Value, DispatchError> {
            match action {
                "test_stub_worktree" => Ok(json!({
                    "job_run_id": RUN,
                    "workspace_path": self.worktree,
                })),
                "test_stub_commit" => Ok(json!({
                    "skipped_no_diff_expected": false,
                    "decision": "committed",
                })),
                "test_stub_step_failure_recovery" => Ok(json!({})),
                // `task_complete` is stubbed: it records the call and moves the
                // task to `done`, as the real activity does after its checks.
                "test_stub_task_complete" => {
                    *self.completed.lock().expect("completed") = true;
                    self.task.lock().expect("task").status = TaskStatus::Done;
                    Ok(json!({}))
                }
                "git_merge" | "update_task" | "git_push" => {
                    orbit_engine::execute_deterministic_action(
                        self,
                        action,
                        config,
                        input,
                        false,
                        &std::collections::HashMap::new(),
                        None,
                    )
                    .map_err(|error| DispatchError::JobExecution(error.to_string()))
                }
                other => panic!("unexpected action `{other}`"),
            }
        }
    }
}

impl_test_host! {
    impl HostEnvironment for Host {
        fn git_integrator(
            &self,
            _action: orbit_types::workflow::EngineDeterministicAction,
            _run_id: Option<&str>,
        ) -> Result<Option<&dyn Integrator>, OrbitError> {
            Ok(Some(&self.integrator))
        }

        fn run_private_vcs_operation(
            &self,
            operation: &str,
            input: Value,
        ) -> Result<Value, OrbitError> {
            orbit_engine::run_private_vcs_operation(
                &orbit_common::Env::capture(),
                operation,
                &input,
            )
        }
    }
}

impl_test_host! {
    impl RuntimeHostRunSettings for Host {
        fn run_settings(&self) -> std::sync::Arc<orbit_engine::RunSettings> {
            let mut pr_config = orbit_engine::PrConfig::default();
            pr_config.conventions.commit_emails =
                self.commit_emails.lock().expect("commit_emails").clone();
            std::sync::Arc::new(orbit_engine::RunSettings {
                execution: orbit_engine::ExecutionSettings::resolve(&orbit_common::Env::capture()),
                completion_hold_rules: self.hold_rules.lock().expect("hold_rules").clone(),
                repo_root: Some(self.repo.to_string_lossy().into_owned()),
                pr_config,
                ..orbit_engine::RunSettings::default()
            })
        }
    }
}

impl_test_host! {
    impl RunLifecycle for Host {
        fn get_job_run(
            &self,
            run_id: &str,
        ) -> Result<Option<orbit_types::workflow::JobRun>, OrbitError> {
            if run_id != RUN {
                return Ok(None);
            }
            let now = chrono::Utc::now();
            let run = serde_json::from_value(json!({
                "run_id": RUN,
                "job_id": "task_local_pipeline",
                "attempt": 1,
                "state": "running",
                "scheduled_at": now,
                "started_at": now,
                "created_at": now,
                "input": {"task_ids": ["FIXTURE"]},
            }))
            .expect("recorded local pipeline run");
            Ok(Some(run))
        }

        fn get_task(&self, _: &str) -> Result<orbit_types::task::Task, OrbitError> {
            Ok(self.task.lock().expect("task").clone())
        }

        fn get_task_history(
            &self,
            _: &str,
        ) -> Result<Vec<orbit_types::task::TaskHistoryEntry>, OrbitError> {
            Ok(self.history())
        }

        fn list_run_tasks(&self, _: &str) -> Result<Vec<orbit_types::task::Task>, OrbitError> {
            Ok(vec![self.task.lock().expect("task").clone()])
        }

        fn apply_task_automation_update(
            &self,
            _: &str,
            update: orbit_engine::TaskAutomationUpdate,
        ) -> Result<(), OrbitError> {
            self.history
                .lock()
                .expect("history")
                .extend(update.append_history);
            Ok(())
        }

        fn update_task_from_activity(
            &self,
            _: &str,
            update: orbit_engine::TaskActivityUpdate,
        ) -> Result<orbit_types::task::Task, OrbitError> {
            let mut task = self.task.lock().expect("task");
            assert_eq!(task.status, update.expected_status);
            task.status = update.status;
            Ok(task.clone())
        }
    }
}

impl_test_host! { impl Recovery for Host {} }

impl_test_host! { impl ReviewGate for Host {} }

#[test]
fn completion_publishes_the_merged_base_when_the_remote_is_level() {
    git_fixture::isolated(
        module_path!(),
        "completion_publishes_the_merged_base_when_the_remote_is_level",
        || {
            let fx = Fixture::new("task.txt", "task\n");
            let outcome = fx.run("done", false);
            assert!(outcome.success, "{outcome:?}");
            let landed = fx.local("main");
            assert_eq!(fx.remote("main"), landed, "the merged base is published");
            assert_eq!(landed, fx.task_commit, "a level remote only fast-forwards");
            assert_eq!(fx.host.status(), TaskStatus::Done);
            assert!(fx.host.completed());
        },
    );
}

#[test]
fn completion_merges_a_moved_remote_without_rewriting_the_landed_commit() {
    git_fixture::isolated(
        module_path!(),
        "completion_merges_a_moved_remote_without_rewriting_the_landed_commit",
        || {
            let fx = Fixture::new("task.txt", "task\n");
            let moved = fx.push_from_another_host("other.txt", "other\n");
            let outcome = fx.run("done", false);
            assert!(outcome.success, "{outcome:?}");
            let published = fx.remote("main");
            assert_eq!(fx.local("main"), published);
            for kept in [&fx.task_commit, &moved] {
                git(
                    &fx.remote_path,
                    &["merge-base", "--is-ancestor", kept, &published],
                );
            }
            assert_ne!(published, fx.task_commit, "the remote's own commit is kept");
            assert_eq!(fx.host.status(), TaskStatus::Done);
            assert!(fx.host.completed());
        },
    );
}

#[test]
fn completion_merges_a_moved_remote_without_any_git_identity() {
    git_fixture::isolated(
        module_path!(),
        "completion_merges_a_moved_remote_without_any_git_identity",
        || {
            let fx = Fixture::new("task.txt", "task\n");
            let moved = fx.push_from_another_host("other.txt", "other\n");
            // Neither the repository nor HOME names a Git user, and Git may not
            // guess one from the host: a publish that needs an identity fails.
            clear_repository_identity(&fx.repo);
            append_home_gitconfig("[user]\n\tuseConfigOnly = true\n");
            let outcome = fx.run("done", false);
            assert!(outcome.success, "{outcome:?}");
            let published = fx.remote("main");
            assert_eq!(fx.local("main"), published);
            git(
                &fx.remote_path,
                &["merge-base", "--is-ancestor", &moved, &published],
            );
            assert_merge_identity(
                &fx,
                &published,
                "orbit <orbit@orbit.invalid>|orbit <orbit@orbit.invalid>",
            );
            assert_eq!(fx.host.status(), TaskStatus::Done);
            assert!(fx.host.completed());
        },
    );
}

#[test]
fn completion_merge_commit_keeps_the_orbit_identity_over_a_different_git_user() {
    git_fixture::isolated(
        module_path!(),
        "completion_merge_commit_keeps_the_orbit_identity_over_a_different_git_user",
        || {
            let fx = Fixture::new("task.txt", "task\n");
            fx.push_from_another_host("other.txt", "other\n");
            fx.host.set_committer_email("committer@example.org");
            // The Git user comes from HOME, not the repository, and differs
            // from Orbit's configured committer.
            clear_repository_identity(&fx.repo);
            append_home_gitconfig(
                "[user]\n\tuseConfigOnly = true\n\tname = Local Operator\n\temail = local.operator@example.com\n",
            );
            let outcome = fx.run("done", false);
            assert!(outcome.success, "{outcome:?}");
            let published = fx.remote("main");
            assert_merge_identity(
                &fx,
                &published,
                "orbit <committer@example.org>|orbit <committer@example.org>",
            );
            assert_eq!(
                git(&fx.repo, &["config", "user.name"]),
                "Local Operator",
                "the Git user is left unchanged"
            );
            assert_eq!(
                git(&fx.repo, &["config", "user.email"]),
                "local.operator@example.com",
                "the Git user is left unchanged"
            );
        },
    );
}

#[test]
fn completion_stays_in_review_when_the_moved_remote_cannot_be_merged() {
    git_fixture::isolated(
        module_path!(),
        "completion_stays_in_review_when_the_moved_remote_cannot_be_merged",
        || {
            let fx = Fixture::new("README.md", "task\n");
            let moved = fx.push_from_another_host("README.md", "other\n");
            let failed = fx.try_run("done", false);
            let message = format!("{failed:?}");
            assert!(
                failed.as_ref().map_or(true, |outcome| !outcome.success),
                "{message}"
            );
            assert!(message.contains("push_integration_failed"), "{message}");
            assert_eq!(fx.remote("main"), moved, "nothing was published");
            assert_eq!(
                fx.local("main"),
                fx.task_commit,
                "the local base is unchanged"
            );
            assert!(
                git(&fx.repo, &["status", "--porcelain"]).is_empty(),
                "the aborted merge leaves the base checkout clean"
            );
            assert!(
                fx.host
                    .integrator_calls()
                    .iter()
                    .any(|c| c == "abort_merge"),
                "the in-progress merge is aborted: {:?}",
                fx.host.integrator_calls()
            );
            assert!(
                !message.contains("Failed to abort the merge"),
                "a successful abort adds no failure suffix: {message}"
            );
            assert_eq!(fx.host.status(), TaskStatus::Review);
            assert!(!fx.host.completed(), "completion is never reached");
        },
    );
}

/// A remote merge that fails or times out before Git writes `MERGE_HEAD`
/// must not be followed by a blind `git merge --abort` [ORB-40012].
#[test]
fn remote_merge_without_merge_state_skips_abort() {
    git_fixture::isolated(
        module_path!(),
        "remote_merge_without_merge_state_skips_abort",
        || {
            for (case, action) in [
                (
                    "failure",
                    StepAction::Fail(failed_outcome(
                        "fatal: refusing to merge unrelated histories",
                    )),
                ),
                (
                    "timeout",
                    StepAction::Fail(timeout_outcome(1234, "merge timed out before MERGE_HEAD")),
                ),
            ] {
                let fx = Fixture::new("README.md", "task\n");
                let moved = fx.push_from_another_host("README.md", "other\n");
                fx.host.script_merge(action);
                let failed = fx.try_run("done", false);
                let message = format!("{failed:?}");
                assert!(
                    !fx.host
                        .integrator_calls()
                        .iter()
                        .any(|c| c == "abort_merge"),
                    "{case}: no merge is in progress, so no abort runs: {:?}",
                    fx.host.integrator_calls()
                );
                assert!(
                    !message.contains("Failed to abort the merge"),
                    "{case}: {message}"
                );
                if case == "failure" {
                    assert!(
                        message.contains("push_integration_failed"),
                        "{case}: {message}"
                    );
                    assert!(
                        message.contains("fatal: refusing to merge unrelated histories"),
                        "{case}: {message}"
                    );
                } else {
                    assert!(
                        message.contains("merge timed out before MERGE_HEAD"),
                        "{case}: {message}"
                    );
                }
                assert_eq!(fx.remote("main"), moved, "{case}: nothing was published");
                assert_eq!(
                    fx.local("main"),
                    fx.task_commit,
                    "{case}: the local base is unchanged"
                );
            }
        },
    );
}

/// When a merge IS in progress and the abort is refused, both the original
/// failure and the abort failure naming the checkout are reported [ORB-40012].
#[test]
fn remote_merge_in_progress_abort_refusal_reports_both_errors() {
    git_fixture::isolated(
        module_path!(),
        "remote_merge_in_progress_abort_refusal_reports_both_errors",
        || {
            let fx = Fixture::new("README.md", "task\n");
            let moved = fx.push_from_another_host("README.md", "other\n");
            fx.host
                .script_abort_merge(StepAction::Err("abort refused by policy".to_string()));
            let failed = fx.try_run("done", false);
            let message = format!("{failed:?}");
            assert!(
                fx.host
                    .integrator_calls()
                    .iter()
                    .any(|c| c == "abort_merge"),
                "the in-progress merge abort is attempted: {:?}",
                fx.host.integrator_calls()
            );
            assert!(message.contains("push_integration_failed"), "{message}");
            assert!(message.contains("Failed to abort the merge"), "{message}");
            assert!(message.contains("abort refused by policy"), "{message}");
            assert!(
                message.contains(&fx.repo.display().to_string()),
                "{message}"
            );
            assert_eq!(fx.remote("main"), moved, "nothing was published");
            assert_eq!(
                fx.local("main"),
                fx.task_commit,
                "the local base is unchanged"
            );
        },
    );
}

/// When merge state cannot be inspected, the original failure is reported
/// with the inspection failure and no blind abort is attempted [ORB-40012].
#[test]
fn remote_merge_state_inspection_failure_skips_abort() {
    git_fixture::isolated(
        module_path!(),
        "remote_merge_state_inspection_failure_skips_abort",
        || {
            let fx = Fixture::new("README.md", "task\n");
            fx.push_from_another_host("README.md", "other\n");
            fx.host
                .script_merge(StepAction::HideGitAndFail(failed_outcome(
                    "merge failed before state check",
                )));
            let failed = fx.try_run("done", false);
            let message = format!("{failed:?}");
            assert!(
                !fx.host
                    .integrator_calls()
                    .iter()
                    .any(|c| c == "abort_merge"),
                "no blind abort after an inspection failure: {:?}",
                fx.host.integrator_calls()
            );
            assert!(message.contains("push_integration_failed"), "{message}");
            assert!(
                message.contains("merge failed before state check"),
                "{message}"
            );
            assert!(
                message.contains("Failed to inspect merge state before aborting"),
                "{message}"
            );
            assert!(
                message.contains(&fx.repo.display().to_string()),
                "{message}"
            );
        },
    );
}

/// A landing rebase that fails or times out before Git writes rebase state
/// must not be followed by a blind `git rebase --abort` [ORB-40012].
#[test]
fn landing_rebase_without_rebase_state_skips_abort() {
    git_fixture::isolated(
        module_path!(),
        "landing_rebase_without_rebase_state_skips_abort",
        || {
            for (case, action) in [
                (
                    "failure",
                    StepAction::Fail(failed_outcome("fatal: invalid upstream")),
                ),
                (
                    "timeout",
                    StepAction::Fail(timeout_outcome(2345, "rebase timed out before state")),
                ),
            ] {
                let fx = Fixture::new("README.md", "task\n");
                fx.advance_main("README.md", "base moved\n");
                fx.host.script_rebase(action);
                let failed = fx.try_run("done", false);
                let message = format!("{failed:?}");
                assert!(
                    !fx.host
                        .integrator_calls()
                        .iter()
                        .any(|c| c == "abort_rebase"),
                    "{case}: no rebase is in progress, so no abort runs: {:?}",
                    fx.host.integrator_calls()
                );
                assert!(
                    !message.contains("Failed to abort the rebase"),
                    "{case}: {message}"
                );
                if case == "failure" {
                    assert!(
                        message.contains("fatal: invalid upstream"),
                        "{case}: {message}"
                    );
                } else {
                    assert!(
                        message.contains("rebase timed out before state"),
                        "{case}: {message}"
                    );
                    assert!(
                        !message.contains("was aborted during timeout recovery"),
                        "{case}: {message}"
                    );
                }
            }
        },
    );
}

/// When a rebase IS in progress and the abort is refused, both the original
/// failure and the abort failure naming the worktree are reported [ORB-40012].
#[test]
fn landing_rebase_in_progress_abort_refusal_reports_both_errors() {
    git_fixture::isolated(
        module_path!(),
        "landing_rebase_in_progress_abort_refusal_reports_both_errors",
        || {
            let fx = Fixture::new("README.md", "task\n");
            fx.advance_main("README.md", "base moved\n");
            fx.host
                .script_abort_rebase(StepAction::Err("abort refused by policy".to_string()));
            let failed = fx.try_run("done", false);
            let message = format!("{failed:?}");
            assert!(
                fx.host
                    .integrator_calls()
                    .iter()
                    .any(|c| c == "abort_rebase"),
                "the in-progress rebase abort is attempted: {:?}",
                fx.host.integrator_calls()
            );
            assert!(message.contains("Failed to abort the rebase"), "{message}");
            assert!(message.contains("abort refused by policy"), "{message}");
            assert!(
                message.contains(&fx.host.worktree.display().to_string()),
                "{message}"
            );
        },
    );
}

/// A timed-out landing rebase that left a rebase in progress is aborted
/// during timeout recovery and says so [ORB-40012].
#[test]
fn landing_rebase_in_progress_timeout_aborts_and_reports_recovery() {
    git_fixture::isolated(
        module_path!(),
        "landing_rebase_in_progress_timeout_aborts_and_reports_recovery",
        || {
            let fx = Fixture::new("README.md", "task\n");
            fx.advance_main("README.md", "base moved\n");
            fx.host.script_rebase(StepAction::RunThenTimeout {
                timeout_ms: 3456,
                stderr: "rebase stalled mid-conflict".to_string(),
            });
            let failed = fx.try_run("done", false);
            let message = format!("{failed:?}");
            assert!(
                fx.host
                    .integrator_calls()
                    .iter()
                    .any(|c| c == "abort_rebase"),
                "the in-progress rebase abort is attempted: {:?}",
                fx.host.integrator_calls()
            );
            assert!(
                message.contains(
                    "The rebase started by this attempt was aborted during timeout recovery."
                ),
                "{message}"
            );
            assert!(
                git(&fx.host.worktree, &["status", "--porcelain"]).is_empty(),
                "the aborted rebase leaves the worktree clean"
            );
        },
    );
}

/// When rebase state cannot be inspected, the original failure is reported
/// with the inspection failure and no blind abort is attempted [ORB-40012].
#[test]
fn landing_rebase_state_inspection_failure_skips_abort() {
    git_fixture::isolated(
        module_path!(),
        "landing_rebase_state_inspection_failure_skips_abort",
        || {
            let fx = Fixture::new("README.md", "task\n");
            fx.advance_main("README.md", "base moved\n");
            fx.host
                .script_rebase(StepAction::HideGitAndFail(failed_outcome(
                    "rebase failed before state check",
                )));
            let failed = fx.try_run("done", false);
            let message = format!("{failed:?}");
            assert!(
                !fx.host
                    .integrator_calls()
                    .iter()
                    .any(|c| c == "abort_rebase"),
                "no blind abort after an inspection failure: {:?}",
                fx.host.integrator_calls()
            );
            assert!(
                message.contains("rebase failed before state check"),
                "{message}"
            );
            assert!(
                message.contains("Failed to inspect rebase state before aborting"),
                "{message}"
            );
            assert!(
                message.contains(&fx.host.worktree.display().to_string()),
                "{message}"
            );
        },
    );
}

#[test]
fn a_review_ending_run_without_auto_push_publishes_nothing() {
    git_fixture::isolated(
        module_path!(),
        "a_review_ending_run_without_auto_push_publishes_nothing",
        || {
            let fx = Fixture::new("task.txt", "task\n");
            let before = fx.remote("main");
            let outcome = fx.run("review", false);
            assert!(outcome.success, "{outcome:?}");
            assert_eq!(fx.remote("main"), before);
            assert_eq!(fx.local("main"), fx.task_commit);
            assert_eq!(fx.host.status(), TaskStatus::Review);
        },
    );
}

#[test]
fn already_contained_candidate_honors_auto_push() {
    git_fixture::isolated(
        module_path!(),
        "already_contained_candidate_honors_auto_push",
        || {
            let fx = Fixture::new("task.txt", "task\n");
            let local_head = fx.contain_candidate_locally_and_advance();
            let outcome = fx.run("review", true);
            assert!(outcome.success, "{outcome:?}");
            assert_eq!(outcome.pipeline["merge"]["merged"], false);
            assert_eq!(outcome.pipeline["merge"]["already_contained"], true);
            assert_eq!(outcome.pipeline["merge"]["completion_held"], false);
            assert_eq!(outcome.pipeline["merge"]["base_commit"], local_head);
            assert!(outcome.pipeline["merge"].get("landed_commit").is_none());
            assert_eq!(
                fx.remote("main"),
                local_head,
                "auto_push publishes the local base containing the candidate"
            );
            assert_eq!(fx.host.status(), TaskStatus::Review);
            assert!(!fx.host.completed());
        },
    );
}

#[test]
fn completion_publishes_already_contained_candidate_before_completing() {
    git_fixture::isolated(
        module_path!(),
        "completion_publishes_already_contained_candidate_before_completing",
        || {
            let fx = Fixture::new("task.txt", "task\n");
            let local_head = fx.contain_candidate_locally_and_advance();
            let outcome = fx.run("done", false);
            assert!(outcome.success, "{outcome:?}");
            assert_eq!(outcome.pipeline["merge"]["merged"], false);
            assert_eq!(outcome.pipeline["merge"]["already_contained"], true);
            assert_eq!(outcome.pipeline["merge"]["completion_held"], false);
            assert_eq!(outcome.pipeline["merge"]["base_commit"], local_head);
            assert!(outcome.pipeline["merge"].get("landed_commit").is_none());
            assert_eq!(
                fx.remote("main"),
                local_head,
                "completion publishes the local base before completing"
            );
            assert_eq!(fx.host.status(), TaskStatus::Done);
            assert!(fx.host.completed());
        },
    );
}

#[test]
fn completion_stays_in_review_when_already_contained_publication_is_refused() {
    git_fixture::isolated(
        module_path!(),
        "completion_stays_in_review_when_already_contained_publication_is_refused",
        || {
            let fx = Fixture::new("README.md", "task\n");
            let local_head = fx.contain_candidate_locally_and_advance();
            let moved = fx.push_from_another_host("README.md", "other\n");
            let failed = fx.try_run("done", false);
            let message = format!("{failed:?}");
            assert!(
                failed.as_ref().map_or(true, |outcome| !outcome.success),
                "{message}"
            );
            assert!(message.contains("push_integration_failed"), "{message}");
            assert_eq!(fx.remote("main"), moved, "nothing was published");
            assert_eq!(fx.local("main"), local_head, "the local base is unchanged");
            assert!(
                git(&fx.repo, &["status", "--porcelain"]).is_empty(),
                "the aborted merge leaves the base checkout clean"
            );
            assert_eq!(fx.host.status(), TaskStatus::Review);
            assert!(!fx.host.completed(), "completion is never reached");
        },
    );
}

#[test]
fn remote_integration_protects_ignored_files_on_an_unheld_base() {
    git_fixture::isolated(
        module_path!(),
        "remote_integration_protects_ignored_files_on_an_unheld_base",
        || {
            for collision in [true, false] {
                let fx = Fixture::new("task.txt", "task\n");
                std::fs::write(fx.repo.join("private.txt"), "tracked\n").unwrap();
                git(&fx.repo, &["add", "private.txt"]);
                git(&fx.repo, &["commit", "-m", "local private"]);
                let local_main = fx.local("main");
                git(&fx.repo, &["checkout", "-b", "side", "main^", "--"]);
                let file = if collision {
                    "private.txt"
                } else {
                    "unrelated.txt"
                };
                std::fs::create_dir_all(fx.repo.join(".git/info")).unwrap();
                std::fs::write(fx.repo.join(".git/info/exclude"), format!("/{file}\n")).unwrap();
                std::fs::write(fx.repo.join(file), "owner bytes\n").unwrap();
                let moved = fx.push_from_another_host("other.txt", "other\n");
                let result = orbit_engine::execute_deterministic_action(
                    &fx.host,
                    "git_push",
                    &Value::Null,
                    &json!({
                        "workspace_path": fx.host.worktree,
                        "branch": "main",
                        "integrate_remote": true,
                    }),
                    false,
                    &std::collections::HashMap::new(),
                    None,
                );
                if collision {
                    assert!(result.is_err(), "{result:?}");
                    assert_eq!(git(&fx.repo, &["branch", "--show-current"]), "side");
                    assert_eq!(fx.local("main"), local_main);
                    assert_eq!(fx.remote("main"), moved);
                    assert_eq!(fx.local("task-branch"), fx.task_commit);
                } else {
                    assert!(result.is_ok(), "{result:?}");
                    assert_eq!(git(&fx.repo, &["branch", "--show-current"]), "main");
                    assert_eq!(fx.remote("main"), fx.local("main"));
                }
                assert_eq!(
                    std::fs::read_to_string(fx.repo.join(file)).unwrap(),
                    "owner bytes\n"
                );
            }
        },
    );
}

#[test]
fn remote_integration_refuses_a_dirty_checkout_on_another_branch_without_switching_it() {
    git_fixture::isolated(
        module_path!(),
        "remote_integration_refuses_a_dirty_checkout_on_another_branch_without_switching_it",
        || {
            let fx = Fixture::new("task.txt", "task\n");
            let moved = fx.push_from_another_host("other.txt", "other\n");
            let local_main = fx.local("main");
            // No worktree holds `main`; the repo root sits on another branch
            // with a tracked edit that does not conflict with `main`.
            git(&fx.repo, &["checkout", "-b", "side"]);
            std::fs::write(fx.repo.join("README.md"), "dirty\n").unwrap();
            let failed = orbit_engine::execute_deterministic_action(
                &fx.host,
                "git_push",
                &Value::Null,
                &json!({
                    "workspace_path": fx.host.worktree,
                    "branch": "main",
                    "integrate_remote": true,
                }),
                false,
                &std::collections::HashMap::new(),
                None,
            );
            let message = format!("{failed:?}");
            assert!(failed.is_err(), "{message}");
            assert!(message.contains("must be clean"), "{message}");
            assert_eq!(
                git(&fx.repo, &["rev-parse", "--abbrev-ref", "HEAD"]),
                "side",
                "the dirty checkout is never switched onto the base: {message}"
            );
            assert_eq!(
                std::fs::read_to_string(fx.repo.join("README.md")).unwrap(),
                "dirty\n"
            );
            assert_eq!(fx.remote("main"), moved, "nothing was published");
            assert_eq!(fx.local("main"), local_main, "the local base is unchanged");
        },
    );
}

#[test]
fn a_held_task_leaves_the_local_base_until_the_hold_is_released() {
    git_fixture::isolated(
        module_path!(),
        "a_held_task_leaves_the_local_base_until_the_hold_is_released",
        || {
            let fx = Fixture::new("feature.txt", "feature\n");
            let base = fx.local("main");
            fx.host.task.lock().unwrap().hold = Some(crate::held_fixture::hold());
            let held = format!("{:?}", fx.try_run("done", true));
            assert!(held.contains("FIXTURE is held"), "{held}");
            assert_eq!((fx.local("main"), fx.remote("main")), (base.clone(), base));
            assert!(!fx.host.completed());

            fx.host.task.lock().unwrap().hold = None;
            assert!(fx.run("done", true).success);
            assert_eq!(fx.local("main"), fx.task_commit);
            assert!(fx.host.completed());
        },
    );
}

#[test]
fn completion_hold_skips_push_and_leaves_already_contained_candidate_in_review() {
    git_fixture::isolated(
        module_path!(),
        "completion_hold_skips_push_and_leaves_already_contained_candidate_in_review",
        || {
            let fx = Fixture::new("task.txt", "task\n");
            let local_head = fx.contain_candidate_locally_and_advance();
            let remote_before = fx.remote("main");
            fx.host.hold_on_tag("sensitive");
            let outcome = fx.run("done", true);
            assert!(outcome.success, "{outcome:?}");
            assert_eq!(outcome.pipeline["merge"]["merged"], false);
            assert_eq!(outcome.pipeline["merge"]["completion_held"], true);
            assert_eq!(outcome.pipeline["merge"]["reason"], "completion_held");
            assert_eq!(
                fx.remote("main"),
                remote_before,
                "a completion hold publishes nothing"
            );
            assert_eq!(fx.local("main"), local_head, "the local base is unchanged");
            assert_eq!(fx.host.status(), TaskStatus::Review);
            assert!(!fx.host.completed(), "a held completion stays in review");
            assert!(
                fx.host
                    .history()
                    .iter()
                    .any(|entry| entry.event == orbit_types::workflow::COMPLETION_HELD_EVENT),
                "the hold is recorded on the task"
            );
        },
    );
}

/// Drops the identity `Fixture::new` set to build history, so the run sees
/// only the Git user the test then provides.
fn clear_repository_identity(repo: &Path) {
    git(repo, &["config", "--unset", "user.name"]);
    git(repo, &["config", "--unset", "user.email"]);
}

/// Appends to the isolated HOME's Git config, which the fixture child owns.
fn append_home_gitconfig(contents: &str) {
    use std::io::Write;
    let home = std::env::var_os("HOME").expect("isolated fixture HOME");
    let mut config = fs::OpenOptions::new()
        .append(true)
        .open(Path::new(&home).join(".gitconfig"))
        .expect("isolated fixture gitconfig");
    config
        .write_all(contents.as_bytes())
        .expect("append isolated fixture gitconfig");
}

/// Checks that `merge` is a two-parent commit whose author and committer
/// (`name <email>` each) are `expected` as `author|committer`.
fn assert_merge_identity(fx: &Fixture, merge: &str, expected: &str) {
    let parents = git(&fx.repo, &["rev-list", "--parents", "-n", "1", merge]);
    assert_eq!(
        parents.split_whitespace().count(),
        3,
        "{merge} merges the moved remote head into the local base"
    );
    assert_eq!(
        git(
            &fx.repo,
            &["log", "-1", "--format=%an <%ae>|%cn <%ce>", merge]
        ),
        expected
    );
}

fn configure_identity(repo: &Path) {
    git(repo, &["config", "user.name", "Orbit Test"]);
    git(
        repo,
        &["config", "user.email", "orbit-test@example.invalid"],
    );
}

/// The shipped local pipeline's `merge`, `mark_review`, `push` and
/// `complete_tasks` steps; `worktree`, `commit` and the task completion write
/// are stubs so the run needs no task store.
fn failed_outcome(stderr: &str) -> Outcome<String> {
    Outcome {
        stdout: String::new(),
        stderr: stderr.to_string(),
        success: false,
        timed_out: false,
        timeout_ms: 5_000,
        exit_code: Some(128),
    }
}

fn timeout_outcome(timeout_ms: u64, stderr: &str) -> Outcome<String> {
    Outcome {
        stdout: String::new(),
        stderr: stderr.to_string(),
        success: false,
        timed_out: true,
        timeout_ms,
        exit_code: None,
    }
}

fn shipped_tail_job() -> orbit_types::workflow::JobV2 {
    let shipped = std::fs::read_to_string(
        workspace_root().join("crates/orbit-core/assets/jobs/task_local_pipeline.yaml"),
    )
    .expect("read the shipped local pipeline");
    let shipped = load_job_asset(&shipped)
        .expect("the shipped local pipeline loads")
        .spec;
    let find_step = |id: &str| {
        shipped
            .steps
            .iter()
            .find(|step| step.id == id)
            .cloned()
            .unwrap_or_else(|| panic!("the shipped local pipeline has `{id}`"))
    };
    let stub = |id: &str| {
        json!({
            "id": id,
            "spec": { "type": "deterministic", "action": format!("test_stub_{id}"), "config": {} },
        })
    };
    let mut job = job_asset(json!([stub("worktree"), stub("commit")]));
    job.default_input = shipped.default_input.clone();
    for id in ["merge", "mark_review", "push", "complete_tasks"] {
        job.steps.push(find_step(id));
    }
    let mut catalog = V2ActivityCatalog::new();
    for (name, action) in [
        ("git_merge", "git_merge"),
        ("update_task", "update_task"),
        ("git_push", "git_push"),
        ("task_complete", "test_stub_task_complete"),
        (RECOVERY, "test_stub_step_failure_recovery"),
    ] {
        catalog.insert(
            name.to_string(),
            ActivityV2 {
                description: format!("scripted `{name}`"),
                input_schema_json: Value::Null,
                output_schema_json: Value::Null,
                fs_profile: None,
                spec: ActivityV2Spec::Deterministic(DeterministicSpec {
                    action: action.to_string(),
                    config: Value::Null,
                }),
            },
        );
    }
    resolve_job_catalog_refs_for_execution(&mut job, &catalog)
        .expect("resolve the shipped local pipeline steps");
    job
}
