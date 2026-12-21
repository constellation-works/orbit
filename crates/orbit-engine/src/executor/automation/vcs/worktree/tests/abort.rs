#![allow(missing_docs)]

use orbit_common::{Env, OrbitError};
use orbit_exec::git::Outcome;
use orbit_types::workflow::EngineDeterministicAction;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tempfile::tempdir;

use super::support::*;
use crate::context::git::{IntegrationRequest, IntegrationStep, Integrator};
use crate::executor::automation::vcs::git::{Integration, merge_in_progress, rebase_in_progress};
use crate::executor::automation::vcs::worktree::integrate::merge_remote_head_into_base;
use crate::executor::automation::vcs::worktree::merge::Batch;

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

enum StepAction {
    Run,
    Fail(Outcome<String>),
    RunThenTimeout { timeout_ms: u64, stderr: String },
    HideGitAndFail(Outcome<String>),
    Err(String),
}

struct ScriptedIntegrator {
    env: Env,
    on_merge: Mutex<Option<StepAction>>,
    on_abort_merge: Mutex<Option<StepAction>>,
    on_rebase: Mutex<Option<StepAction>>,
    on_abort_rebase: Mutex<Option<StepAction>>,
    calls: Mutex<Vec<String>>,
    restores: Mutex<Vec<RestoreEntry>>,
}

impl ScriptedIntegrator {
    fn new(env: Env) -> Self {
        Self {
            env,
            on_merge: Mutex::new(None),
            on_abort_merge: Mutex::new(None),
            on_rebase: Mutex::new(None),
            on_abort_rebase: Mutex::new(None),
            calls: Mutex::new(Vec::new()),
            restores: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn run_slot(
        &self,
        slot: &Mutex<Option<StepAction>>,
        request: IntegrationRequest<'_>,
    ) -> Result<Outcome<String>, OrbitError> {
        let action = slot.lock().unwrap().take().unwrap_or(StepAction::Run);
        match action {
            StepAction::Run => request.execute(&self.env),
            StepAction::Fail(outcome) => Ok(outcome),
            StepAction::RunThenTimeout { timeout_ms, stderr } => {
                let _ = request.execute(&self.env)?;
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
                let git_entry = request.workspace.join(".git");
                let hidden = request.workspace.join(".git-hidden-for-test");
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
        let label = match request.step {
            IntegrationStep::Checkout { .. } => "checkout",
            IntegrationStep::FastForward(_) => "fast_forward",
            IntegrationStep::MergeRemote { .. } => "merge_remote",
            IntegrationStep::Rebase(_) => "rebase",
            IntegrationStep::AbortMerge => "abort_merge",
            IntegrationStep::AbortRebase => "abort_rebase",
        };
        self.calls.lock().unwrap().push(label.to_string());
        match request.step {
            IntegrationStep::MergeRemote { .. } => self.run_slot(&self.on_merge, request),
            IntegrationStep::AbortMerge => self.run_slot(&self.on_abort_merge, request),
            IntegrationStep::Rebase(_) => self.run_slot(&self.on_rebase, request),
            IntegrationStep::AbortRebase => self.run_slot(&self.on_abort_rebase, request),
            _ => request.execute(&self.env),
        }
    }
}

struct ScriptedHost {
    integrator: ScriptedIntegrator,
}

impl ScriptedHost {
    fn new(env: Env) -> Self {
        Self {
            integrator: ScriptedIntegrator::new(env),
        }
    }
}

crate::impl_test_host! { impl RuntimeHostRunSettings for ScriptedHost {} }

crate::impl_test_host! {
    impl HostEnvironment for ScriptedHost {
        fn git_integrator(
            &self,
            _action: EngineDeterministicAction,
            _run_id: Option<&str>,
        ) -> Result<Option<&dyn Integrator>, OrbitError> {
            Ok(Some(&self.integrator))
        }
    }
}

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

fn conflicting_remote_commit(repo: &Path) -> String {
    let base_sha = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-b", "remote-tip"]);
    fs::write(repo.join("base.txt"), "remote change\n").unwrap();
    git(repo, &["add", "base.txt"]);
    git(repo, &["commit", "-m", "remote change"]);
    let remote_sha = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "agent-main"]);
    fs::write(repo.join("base.txt"), "local change\n").unwrap();
    git(repo, &["add", "base.txt"]);
    git(repo, &["commit", "-m", "local change"]);
    assert_ne!(remote_sha, base_sha);
    remote_sha
}

fn diverged_batch_fixture(repo: &Path, worktree: &Path) {
    init_repo(repo);
    add_worktree(repo, worktree, "orbit/batch");
    fs::write(worktree.join("base.txt"), "batch change\n").unwrap();
    git(worktree, &["add", "base.txt"]);
    git(worktree, &["commit", "-m", "batch change"]);
    fs::write(repo.join("base.txt"), "base moved\n").unwrap();
    git(repo, &["add", "base.txt"]);
    git(repo, &["commit", "-m", "base moved"]);
}

#[test]
fn merge_remote_skips_abort_when_no_merge_state_exists() {
    let env = Env::capture();
    for (case, expect_timeout) in [("failure", false), ("timeout", true)] {
        let temp = tempdir().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        let remote_sha = conflicting_remote_commit(&repo);
        let host = ScriptedHost::new(env.clone());
        let action = if expect_timeout {
            StepAction::Fail(timeout_outcome(1234, "merge timed out before MERGE_HEAD"))
        } else {
            StepAction::Fail(failed_outcome(
                "fatal: refusing to merge unrelated histories",
            ))
        };
        *host.integrator.on_merge.lock().unwrap() = Some(action);
        let integration =
            Integration::bind(&host, &env, EngineDeterministicAction::GitPush, None).unwrap();

        let error = merge_remote_head_into_base(&integration, &repo, "agent-main", &remote_sha)
            .expect_err(case);
        let message = error.to_string();

        assert!(
            !host.integrator.calls().iter().any(|c| c == "abort_merge"),
            "{case}: unexpected abort_merge call: {:?}",
            host.integrator.calls()
        );
        assert!(
            !message.contains("Failed to abort the merge"),
            "{case}: {message}"
        );
        if expect_timeout {
            assert!(
                matches!(error, OrbitError::ExecutionTimeout { .. }),
                "{case}: {error:?}"
            );
            assert!(
                message.contains("merge timed out before MERGE_HEAD"),
                "{case}: {message}"
            );
        } else {
            assert!(
                message.contains("push_integration_failed"),
                "{case}: {message}"
            );
            assert!(
                message.contains("fatal: refusing to merge unrelated histories"),
                "{case}: {message}"
            );
        }
    }
}

#[test]
fn merge_remote_reports_both_errors_when_in_progress_abort_fails() {
    let env = Env::capture();
    let temp = tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let remote_sha = conflicting_remote_commit(&repo);
    let host = ScriptedHost::new(env.clone());
    *host.integrator.on_abort_merge.lock().unwrap() =
        Some(StepAction::Err("abort refused by policy".to_string()));
    let integration =
        Integration::bind(&host, &env, EngineDeterministicAction::GitPush, None).unwrap();

    let error = merge_remote_head_into_base(&integration, &repo, "agent-main", &remote_sha)
        .expect_err("conflicting merge must fail");
    let message = error.to_string();

    assert!(host.integrator.calls().iter().any(|c| c == "abort_merge"));
    assert!(merge_in_progress(&env, &repo).unwrap());
    assert!(message.contains("push_integration_failed"), "{message}");
    assert!(message.contains("Failed to abort the merge"), "{message}");
    assert!(message.contains("abort refused by policy"), "{message}");
    assert!(message.contains(&repo.display().to_string()), "{message}");
}

#[test]
fn merge_remote_aborts_in_progress_merge_when_abort_succeeds() {
    let env = Env::capture();
    let temp = tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let remote_sha = conflicting_remote_commit(&repo);
    let host = ScriptedHost::new(env.clone());
    let integration =
        Integration::bind(&host, &env, EngineDeterministicAction::GitPush, None).unwrap();

    let error = merge_remote_head_into_base(&integration, &repo, "agent-main", &remote_sha)
        .expect_err("conflicting merge must fail");
    let message = error.to_string();

    assert!(host.integrator.calls().iter().any(|c| c == "abort_merge"));
    assert!(!merge_in_progress(&env, &repo).unwrap());
    assert!(message.contains("push_integration_failed"), "{message}");
    assert!(!message.contains("Failed to abort the merge"), "{message}");
}

#[test]
fn merge_remote_reports_state_inspection_failure_without_aborting() {
    let env = Env::capture();
    let temp = tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let remote_sha = conflicting_remote_commit(&repo);
    let host = ScriptedHost::new(env.clone());
    *host.integrator.on_merge.lock().unwrap() = Some(StepAction::HideGitAndFail(failed_outcome(
        "merge failed before state check",
    )));
    let integration =
        Integration::bind(&host, &env, EngineDeterministicAction::GitPush, None).unwrap();

    let error = merge_remote_head_into_base(&integration, &repo, "agent-main", &remote_sha)
        .expect_err("failed merge must return error");
    let message = error.to_string();

    assert!(!host.integrator.calls().iter().any(|c| c == "abort_merge"));
    assert!(message.contains("push_integration_failed"), "{message}");
    assert!(
        message.contains("merge failed before state check"),
        "{message}"
    );
    assert!(
        message.contains("Failed to inspect merge state before aborting"),
        "{message}"
    );
    assert!(message.contains(&repo.display().to_string()), "{message}");
}

#[test]
fn rebase_for_retry_skips_abort_when_no_rebase_state_exists() {
    let env = Env::capture();
    for (case, expect_timeout) in [("failure", false), ("timeout", true)] {
        let temp = tempdir().unwrap();
        let repo = temp.path().join("repo");
        let worktree = temp.path().join("batch");
        diverged_batch_fixture(&repo, &worktree);
        let host = ScriptedHost::new(env.clone());
        let action = if expect_timeout {
            StepAction::Fail(timeout_outcome(2345, "rebase timed out before state"))
        } else {
            StepAction::Fail(failed_outcome("fatal: invalid upstream"))
        };
        *host.integrator.on_rebase.lock().unwrap() = Some(action);
        let integration =
            Integration::bind(&host, &env, EngineDeterministicAction::GitMerge, None).unwrap();
        let batch = Batch::open(
            &env,
            repo.clone(),
            "jrun-abort-test",
            &json!({
                "workspace_path": worktree,
                "base": "agent-main",
                "base_sync": "local",
            }),
        )
        .unwrap();

        let error = batch
            .integrate(&integration, &|_, _| Ok(()))
            .err()
            .expect(case);
        let message = error.to_string();

        assert!(
            !host.integrator.calls().iter().any(|c| c == "abort_rebase"),
            "{case}: unexpected abort_rebase call: {:?}",
            host.integrator.calls()
        );
        assert!(
            !message.contains("Failed to abort the rebase"),
            "{case}: {message}"
        );
        if expect_timeout {
            assert!(
                matches!(error, OrbitError::ExecutionTimeout { .. }),
                "{case}: {error:?}"
            );
            assert!(
                message.contains("rebase timed out before state"),
                "{case}: {message}"
            );
            assert!(
                !message.contains("was aborted during timeout recovery"),
                "{case}: {message}"
            );
        } else {
            assert!(
                message.contains("fatal: invalid upstream"),
                "{case}: {message}"
            );
        }
    }
}

#[test]
fn rebase_for_retry_reports_both_errors_when_in_progress_abort_fails() {
    let env = Env::capture();
    let temp = tempdir().unwrap();
    let repo = temp.path().join("repo");
    let worktree = temp.path().join("batch");
    diverged_batch_fixture(&repo, &worktree);
    let host = ScriptedHost::new(env.clone());
    *host.integrator.on_abort_rebase.lock().unwrap() =
        Some(StepAction::Err("abort refused by policy".to_string()));
    let integration =
        Integration::bind(&host, &env, EngineDeterministicAction::GitMerge, None).unwrap();
    let batch = Batch::open(
        &env,
        repo,
        "jrun-abort-test",
        &json!({
            "workspace_path": worktree,
            "base": "agent-main",
            "base_sync": "local",
        }),
    )
    .unwrap();

    let error = batch
        .integrate(&integration, &|_, _| Ok(()))
        .err()
        .expect("conflicting rebase must fail");
    let message = error.to_string();

    assert!(host.integrator.calls().iter().any(|c| c == "abort_rebase"));
    assert!(rebase_in_progress(&env, &worktree).unwrap());
    assert!(message.contains("rebase"), "{message}");
    assert!(message.contains("Failed to abort the rebase"), "{message}");
    assert!(message.contains("abort refused by policy"), "{message}");
    assert!(
        message.contains(&worktree.display().to_string()),
        "{message}"
    );
}

#[test]
fn rebase_for_retry_aborts_in_progress_rebase_on_timeout() {
    let env = Env::capture();
    let temp = tempdir().unwrap();
    let repo = temp.path().join("repo");
    let worktree = temp.path().join("batch");
    diverged_batch_fixture(&repo, &worktree);
    let host = ScriptedHost::new(env.clone());
    *host.integrator.on_rebase.lock().unwrap() = Some(StepAction::RunThenTimeout {
        timeout_ms: 3456,
        stderr: "rebase stalled mid-conflict".to_string(),
    });
    let integration =
        Integration::bind(&host, &env, EngineDeterministicAction::GitMerge, None).unwrap();
    let batch = Batch::open(
        &env,
        repo,
        "jrun-abort-test",
        &json!({
            "workspace_path": worktree,
            "base": "agent-main",
            "base_sync": "local",
        }),
    )
    .unwrap();

    let error = batch
        .integrate(&integration, &|_, _| Ok(()))
        .err()
        .expect("timed-out rebase must fail");
    let message = error.to_string();

    assert!(host.integrator.calls().iter().any(|c| c == "abort_rebase"));
    assert!(!rebase_in_progress(&env, &worktree).unwrap());
    assert!(
        matches!(error, OrbitError::ExecutionTimeout { .. }),
        "{error:?}"
    );
    assert!(
        message.contains("The rebase started by this attempt was aborted during timeout recovery."),
        "{message}"
    );
}

#[test]
fn rebase_for_retry_reports_state_inspection_failure_without_aborting() {
    let env = Env::capture();
    let temp = tempdir().unwrap();
    let repo = temp.path().join("repo");
    let worktree = temp.path().join("batch");
    diverged_batch_fixture(&repo, &worktree);
    let host = ScriptedHost::new(env.clone());
    *host.integrator.on_rebase.lock().unwrap() = Some(StepAction::HideGitAndFail(failed_outcome(
        "rebase failed before state check",
    )));
    let integration =
        Integration::bind(&host, &env, EngineDeterministicAction::GitMerge, None).unwrap();
    let batch = Batch::open(
        &env,
        repo,
        "jrun-abort-test",
        &json!({
            "workspace_path": worktree,
            "base": "agent-main",
            "base_sync": "local",
        }),
    )
    .unwrap();

    let error = batch
        .integrate(&integration, &|_, _| Ok(()))
        .err()
        .expect("failed rebase must return error");
    let message = error.to_string();

    assert!(!host.integrator.calls().iter().any(|c| c == "abort_rebase"));
    assert!(
        message.contains("rebase failed before state check"),
        "{message}"
    );
    assert!(
        message.contains("Failed to inspect rebase state before aborting"),
        "{message}"
    );
    assert!(
        message.contains(&worktree.display().to_string()),
        "{message}"
    );
}
