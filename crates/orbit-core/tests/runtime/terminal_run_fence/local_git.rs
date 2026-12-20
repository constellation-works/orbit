//! A worktree owner's job_run_id alone used to allow local writes after cancellation.

use orbit_common::OrbitError;

use super::*;

crate::scenario_table!(
    local_git_writes_require_a_live_host,
    local_commit_and_rebase
);

fn local_commit_and_rebase() {
    let fx = FenceFixture::new(None);
    let start = || {
        let id = fx.queue_pipeline_run();
        fx.jobs
            .mark_job_run_running(&id, Utc::now(), 999_999_999)
            .unwrap();
        id
    };
    let owner = start();
    let unbound = EngineHost::new(&fx.runtime);
    let live = unbound.clone().with_run_id(&owner);
    live.apply_task_automation_update(
        &fx.task_id,
        TaskAutomationUpdate {
            status: Some(TaskStatus::InProgress),
            status_event: Some("started".into()),
            job_run_id: Some(owner.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    // A resumed worker can be cancelled while the worktree owner is live.
    let other = start();
    let cancelled = unbound.clone().with_run_id(&other);
    assert!(
        fx.jobs
            .finalize_job_run(&other, JobRunState::Cancelled, Utc::now(), Some(1))
            .unwrap()
    );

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
