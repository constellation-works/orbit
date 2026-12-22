//! A worktree owner's job_run_id alone used to allow local writes after cancellation.

use orbit_common::OrbitError;
use orbit_types::workflow::EngineDeterministicAction;

use super::*;

/// HEAD, the staged note, the conflicted worktree file, and rebase metadata.
#[derive(Debug, PartialEq, Eq)]
struct StoppedRebase {
    head: String,
    status: String,
    staged_note: String,
    worktree: Vec<u8>,
    metadata: String,
}

crate::scenario_table!(
    local_git_writes_require_a_live_host,
    local_commit_and_rebase,
    local_integration_requires_the_live_owner
);

fn start_owner(fx: &FenceFixture) -> String {
    let owner = start_running(fx);
    EngineHost::new(&fx.runtime)
        .with_run_id(&owner)
        .apply_task_automation_update(
            &fx.task_id,
            TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                status_event: Some("started".into()),
                job_run_id: Some(owner.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    owner
}

fn cancelled_run(fx: &FenceFixture) -> String {
    let id = start_running(fx);
    assert!(
        fx.jobs
            .finalize_job_run(&id, JobRunState::Cancelled, Utc::now(), Some(1))
            .unwrap()
    );
    id
}

fn local_commit_and_rebase() {
    let fx = FenceFixture::new(None);
    let owner = start_owner(&fx);
    let unbound = EngineHost::new(&fx.runtime);
    let live = unbound.clone().with_run_id(&owner);
    // A resumed worker can be cancelled while the worktree owner is live.
    let cancelled = EngineHost::new(&fx.runtime).with_run_id(cancelled_run(&fx));

    let repo = &fx.repo;
    git(repo, &["branch", "candidate"]);
    std::fs::write(repo.join("base.txt"), "advanced\n").unwrap();
    git(repo, &["add", "base.txt"]);
    git(repo, &["commit", "-qm", "advance base"]);
    let base = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-q", "candidate"]);
    std::fs::write(repo.join("source.txt"), "candidate\n").unwrap();

    // The same input must succeed for the live host. In particular, a refusal
    // before commit must leave the candidate unstaged, even if HEAD never moves.
    let dispatch = |action: &str, mut input: Value| {
        input["workspace_path"] = json!(repo);
        input["job_run_id"] = json!(owner);
        input["completed_task_ids"] = json!([fx.task_id]);
        let invoke = |host: &EngineHost<'_>| {
            execute_deterministic_action(
                host,
                action,
                &json!({}),
                &input,
                false,
                &HashMap::new(),
                None,
            )
        };
        let snapshot = || {
            (
                // Includes HEAD's object ID and separate index/worktree changes.
                git(repo, &["status", "--porcelain=v2", "--branch"]),
                std::fs::read(repo.join("source.txt")).unwrap(),
            )
        };
        let before = snapshot();
        for (host, reason) in [(&unbound, "bound job run"), (&cancelled, "terminal run")] {
            let error = invoke(host).unwrap_err();
            assert!(
                matches!(&error, OrbitError::JobValidation(message) if message.contains(reason)),
                "{action}: {error}"
            );
            assert_eq!(snapshot(), before, "{action}: {error}");
        }
        invoke(&live).unwrap()
    };
    let committed = dispatch("git_commit", json!({"scope": "per_task"}));
    assert_eq!(committed["committed_task_ids"], json!([fx.task_id]));
    let head = git(repo, &["rev-parse", "HEAD"]);
    let rebased = dispatch(
        "git_rebase",
        json!({
            "head": "candidate", "head_sha": head, "base": "main", "base_ref": "main",
            "base_sha": base, "base_sync": "local", "commits_behind": 1, "sync_required": true
        }),
    );
    assert_eq!(rebased["decision"], "performed");
    assert_ne!(git(repo, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(repo, &["rev-parse", "HEAD^"]), base);
    assert_eq!(git(repo, &["show", "HEAD:source.txt"]), "candidate");
    assert_eq!(git(repo, &["status", "--porcelain"]), "");
}

fn worker_runtime(fx: &FenceFixture, owner: &str) -> Run {
    use orbit_types::tool::{ToolSessionContext, WorkerInvocation};

    struct NoCoordination;
    impl orbit_tools::OwnerCoordinator for NoCoordination {
        fn call(&self, name: &str, _: Value, _: ToolSessionContext) -> Result<Value, OrbitError> {
            panic!("unexpected owner call during local integration: {name}")
        }
    }

    orbit_core::runtime::with_worker_invocation(
        fx.runtime.clone(),
        WorkerInvocation {
            owner_machine_id: "hm_owner".into(),
            owner_workspace_id: "ws_owner".into(),
            owner_destination: "owner".into(),
            task_id: fx.task_id.clone(),
            claim_id: "claim-worktree".into(),
            execution: orbit_types::task::ExecutionLocation {
                machine_id: "hm_worker".into(),
                machine_name: None,
            },
            bound_run_id: owner.into(),
        },
        Arc::new(NoCoordination),
    )
    .unwrap()
}

fn local_integration_requires_the_live_owner() {
    let fx = FenceFixture::new(None);
    let owner = start_owner(&fx);
    let repo = &fx.repo;
    // A cancelled run used to switch the checkout even when recording intent
    // failed. A live but mismatched host could also advance main.
    git(repo, &["checkout", "-qb", "operator"]);
    let workspace = repo.with_file_name("candidate");
    git(
        repo,
        &[
            "worktree",
            "add",
            "-qb",
            "candidate",
            workspace.to_str().unwrap(),
            "main",
        ],
    );
    std::fs::write(workspace.join("source.txt"), "candidate\n").unwrap();
    git(&workspace, &["commit", "-qam", "candidate"]);
    let candidate = git(&workspace, &["rev-parse", "HEAD"]);
    git(repo, &["push", "-q", "origin", "candidate:main"]);

    let snapshot = || {
        (
            git(repo, &["show-ref"]),
            git(repo, &["status", "--porcelain=v2", "--branch"]),
            git(&workspace, &["status", "--porcelain=v2", "--branch"]),
            git(&fx.remote, &["show-ref"]),
        )
    };
    let intents = || {
        fx.runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .read()
            .unwrap()
            .automation()
            .delivery_intents("owner/repository", "main", std::slice::from_ref(&candidate))
            .unwrap()
    };
    let before = snapshot();
    let invoke = |host: &EngineHost<'_>, action: &str, input: &Value| {
        execute_deterministic_action(
            host,
            action,
            &json!({}),
            input,
            false,
            &HashMap::new(),
            None,
        )
    };
    let merge = |run: &str| {
        json!({
            "run_id": run, "job_run_id": owner, "workspace_path": workspace,
            "base": "main", "base_sync": "local", "strategy": "fast_forward",
        })
    };
    let unbound = EngineHost::new(&fx.runtime);
    let mismatch = unbound.clone().with_run_id(start_running(&fx));
    let stopped = cancelled_run(&fx);
    let cancelled = unbound.clone().with_run_id(&stopped);
    for (host, run, reason) in [
        (&unbound, &owner, "bound job run"),
        (&mismatch, &owner, "does not match the bound job run"),
        (&cancelled, &stopped, "terminal run"),
    ] {
        let error = invoke(host, "git_merge", &merge(run)).unwrap_err();
        assert!(
            matches!(&error, OrbitError::JobValidation(message) if message.contains(reason)),
            "{error}"
        );
        assert_eq!(snapshot(), before, "{error}");
        assert!(intents().is_empty(), "{error}");
    }

    // Replica task lists are empty. A push reconciling a moved remote must
    // reach the same integration boundary even without a batch of tasks.
    let replica = orbit_core::runtime::with_coordination_write_owner(
        fx.runtime.clone(),
        Some("hm_owner".into()),
    );
    let worker = worker_runtime(&fx, &owner);
    let push = json!({"workspace_path": repo, "branch": "main", "integrate_remote": true});
    let assert_owner_refusal = |error: &OrbitError, action: &str| {
        let OrbitError::JobValidation(message) = error else {
            panic!("expected owner refusal for {action}, got {error}");
        };
        assert!(
            message.contains(action) && message.contains("owner checkout"),
            "{message}"
        );
    };
    for rt in [&replica, &worker] {
        let host = EngineHost::new(rt).with_run_id(&owner);
        for action in [
            EngineDeterministicAction::GitMerge,
            EngineDeterministicAction::HandoffLand,
        ] {
            let Err(error) = host.git_integrator(action, Some(&owner)) else {
                panic!("{} must refuse a non-owner", action.name());
            };
            assert_owner_refusal(&error, action.name());
        }
        let error = invoke(&host, "git_push", &push).unwrap_err();
        assert_owner_refusal(&error, "git_push");
        assert_eq!(snapshot(), before, "{error}");
        assert!(intents().is_empty(), "{error}");
    }

    let live = unbound.with_run_id(&owner);
    let result = invoke(&live, "git_merge", &merge(&owner)).unwrap();
    assert_eq!(result["landed_commit"], candidate);
    assert_eq!(git(repo, &["branch", "--show-current"]), "main");
    assert_eq!(git(repo, &["rev-parse", "HEAD"]), candidate);
    let recorded = intents();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].task_ids, [fx.task_id]);
}

crate::scenario_table!(
    failure_handoff_rebase_abort_requires_the_bound_run,
    owned_rebase_abort_follows_the_bound_run
);

fn stopped_rebase(repo: &Path) -> StoppedRebase {
    let git_dir = git(repo, &["rev-parse", "--absolute-git-dir"]);
    let meta = Path::new(&git_dir).join("rebase-merge");
    StoppedRebase {
        head: git(repo, &["rev-parse", "HEAD"]),
        status: git(repo, &["status", "--porcelain=v2", "--branch"]),
        staged_note: git(repo, &["show", ":note.txt"]),
        worktree: std::fs::read(repo.join("source.txt")).unwrap(),
        metadata: format!(
            "{}|{}|{}",
            std::fs::read_to_string(meta.join("orig-head")).unwrap(),
            std::fs::read_to_string(meta.join("onto")).unwrap(),
            std::fs::read_to_string(meta.join("head-name")).unwrap(),
        ),
    }
}

fn start_running(fx: &FenceFixture) -> String {
    let id = fx.queue_pipeline_run();
    // Reconciliation can run while Git is busy. A placeholder PID would
    // turn a live delivery into an interrupted run on slower hosts.
    fx.jobs
        .mark_job_run_running(&id, Utc::now(), std::process::id())
        .unwrap();
    id
}

fn stop_owned_rebase(repo: &Path) -> (String, String) {
    git(repo, &["checkout", "-q", "-b", "candidate"]);
    std::fs::write(repo.join("source.txt"), "candidate\n").unwrap();
    git(repo, &["add", "source.txt"]);
    git(repo, &["commit", "-qm", "candidate"]);
    let head = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-q", "main"]);
    std::fs::write(repo.join("source.txt"), "advanced\n").unwrap();
    git(repo, &["add", "source.txt"]);
    git(repo, &["commit", "-qm", "advance base"]);
    let base = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "-q", "candidate"]);
    let rebase = crate::git_test_support::command()
        .current_dir(repo)
        .args(["rebase", "main"])
        .output()
        .unwrap();
    assert!(
        !rebase.status.success(),
        "owned rebase must stop with a conflict: {rebase:?}"
    );
    std::fs::write(repo.join("note.txt"), "staged-during-rebase\n").unwrap();
    git(repo, &["add", "note.txt"]);
    (head, base)
}

fn handoff_input(
    run_id: &str,
    task_id: &str,
    repo: &Path,
    head_sha: &str,
    base_sha: &str,
    error_code: &str,
) -> Value {
    json!({
        "run_id": run_id,
        "failed_step_id": "sync_base",
        "error_code": error_code,
        "error_message": "rebase stopped",
        "job_input": {
            "task_ids": [task_id],
            "base_branch": "main",
            "base_sync": "local",
        },
        "pipeline": {
            "worktree": {
                "job_run_id": run_id,
                "workspace_path": repo,
                "base_ref": "main",
                "base_sha": base_sha,
            },
            "prepare_branch": {
                "head": "candidate",
                "head_sha": head_sha,
                "base_sha": base_sha,
            },
        },
    })
}

fn owned_rebase_abort_follows_the_bound_run() {
    let fx = FenceFixture::new(None);
    let owner = start_owner(&fx);
    let live = EngineHost::new(&fx.runtime).with_run_id(&owner);
    let mismatched = EngineHost::new(&fx.runtime).with_run_id(start_running(&fx));
    let cancelled = EngineHost::new(&fx.runtime).with_run_id(cancelled_run(&fx));
    let unbound = EngineHost::new(&fx.runtime);

    let repo = &fx.repo;
    let (head, base) = stop_owned_rebase(repo);
    let before = stopped_rebase(repo);
    assert!(
        before.status.contains("note.txt")
            && before.worktree.windows(7).any(|mark| mark == b"<<<<<<<"),
        "the stopped rebase must have a staged note and conflicted worktree bytes: {before:?}"
    );
    assert!(
        before.metadata.contains(&head)
            && before.metadata.contains(&base)
            && before.metadata.contains("refs/heads/candidate"),
        "rebase metadata must name this attempt: {}",
        before.metadata
    );

    let invoke = |host: &EngineHost<'_>, input: &Value| {
        execute_deterministic_action(
            host,
            "pr_failure_handoff",
            &json!({}),
            input,
            false,
            &HashMap::new(),
            None,
        )
    };
    let owned = handoff_input(
        &owner,
        &fx.task_id,
        repo,
        &head,
        &base,
        "pipeline_step_failed",
    );
    for (host, reason) in [
        (&unbound, "bound job run"),
        (&mismatched, "does not match the bound job run"),
        (&cancelled, "terminal run"),
    ] {
        let error = invoke(host, &owned).unwrap_err();
        assert!(
            matches!(&error, OrbitError::JobValidation(message) if message.contains(reason)),
            "{reason}: {error}"
        );
        assert_eq!(stopped_rebase(repo), before, "{reason}");
    }

    let foreign = handoff_input(
        &owner,
        &fx.task_id,
        repo,
        &base,
        &base,
        "pipeline_step_failed",
    );
    let refused = invoke(&live, &foreign).unwrap();
    assert_eq!(refused["decision"], "foreign_rebase_refused");
    assert_eq!(stopped_rebase(repo), before, "foreign rebase");

    let preserved = handoff_input(&owner, &fx.task_id, repo, &head, &base, "child_timeout");
    let held = invoke(&live, &preserved).unwrap();
    assert_eq!(held["decision"], "held_child_timeout");
    assert_eq!(held["candidate_preserved"], true);
    assert_eq!(held["branch"], "candidate");
    let git_dir = git(repo, &["rev-parse", "--absolute-git-dir"]);
    assert!(!Path::new(&git_dir).join("rebase-merge").exists());
    assert!(!Path::new(&git_dir).join("rebase-apply").exists());
    assert_eq!(git(repo, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        std::fs::read(repo.join("source.txt")).unwrap(),
        b"candidate\n"
    );
    assert!(
        !repo.join("note.txt").exists(),
        "abort drops the staged note"
    );
    assert_eq!(git(repo, &["status", "--porcelain"]), "");
}
