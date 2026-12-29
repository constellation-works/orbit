//! Explicit operator source repair after a verified base-only merge and
//! stopped-before-source held successor lineage (ORB-32009).

use orbit_core::app::task;
use orbit_engine::RunLifecycle;
use orbit_store::contract::JobRunStepParams;
use orbit_types::workflow::{DeliveryRefusal, JobRun, JobTargetType};
use tempfile::TempDir;

use super::published_owner::{next, publication, requeue, save_run};
use super::*;

/// The fixture job's `resume_candidate` step index.
const ADOPTION: u32 = 6;

fn audit_started(f: &Fixture, run: &JobRun, step_id: &str) {
    use orbit_types::workflow::activity_job::{V2AuditEnvelope, V2AuditEvent, V2AuditEventKind};
    let kind = V2AuditEventKind::StepStarted {
        step_id: step_id.into(),
    };
    let event = V2AuditEvent {
        envelope: V2AuditEnvelope {
            schema_version: 1,
            event_type: kind.event_type().into(),
            event_id: format!("{}-{step_id}-started", run.run_id),
            ts: Utc::now(),
            run_id: run.run_id.clone(),
            agent_identity: "system".into(),
            parent_event_id: None,
            workspace_path: None,
        },
        kind,
    };
    f.runtime
        .stored()
        .insert_v2_audit_event(&orbit_core::test_support::V2AuditEventInsertParams {
            workspace_id: f.runtime.base().workspace_id().unwrap(),
            event_id: event.envelope.event_id.clone(),
            source: "v2_envelope".into(),
            schema_version: 1,
            event_type: event.envelope.event_type.clone(),
            ts: event.envelope.ts,
            run_id: run.run_id.clone(),
            agent_identity: "system".into(),
            parent_event_id: None,
            workspace_path: None,
            payload_json: serde_json::to_string(&event).unwrap(),
        })
        .unwrap();
}

/// Clone the fixture's bare `origin.git` into an independent scratch checkout
/// so remote mutations (like GitHub's "Update branch") happen without touching
/// `f.repo`'s local refs or object store.
fn clone_origin(f: &Fixture) -> (TempDir, PathBuf) {
    let dir = TempDir::new_in(f._root.path()).unwrap();
    let clone = dir.path().join("remote-actor");
    let origin = f._root.path().join("origin.git");
    git(
        dir.path(),
        &[
            "clone",
            "-q",
            origin.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    git(&clone, &["config", "user.email", "operator@example.com"]);
    git(&clone, &["config", "user.name", "Operator"]);
    git(&clone, &["config", "commit.gpgsign", "false"]);
    git(&clone, &["config", "maintenance.auto", "false"]);
    (dir, clone)
}

fn set_pr_head(f: &Fixture, head_sha: &str) {
    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["headRefOid"] = json!(head_sha);
    std::fs::write(&f.answer, answer.to_string()).unwrap();
}

/// Advance `origin/main` with `file` and merge `main` cleanly into `f.branch`
/// on `origin.git`, returning `(merged_base_sha, merge_head_sha, merge_tree_sha)`.
fn remote_clean_base_merge(f: &Fixture, file: &str, content: &str) -> (String, String, String) {
    let (_tmp, clone) = clone_origin(f);
    git(&clone, &["checkout", "-q", "main"]);
    std::fs::write(clone.join(file), content).unwrap();
    git(&clone, &["add", file]);
    git(
        &clone,
        &["commit", "-qm", &format!("advance main ({file})")],
    );
    let merged_base = git(&clone, &["rev-parse", "HEAD"]);
    git(&clone, &["push", "-q", "origin", "main"]);

    git(
        &clone,
        &[
            "checkout",
            "-qb",
            &f.branch,
            &format!("origin/{}", f.branch),
        ],
    );
    git(
        &clone,
        &[
            "merge",
            "--no-ff",
            "-qm",
            &format!("Merge branch 'main' into {}", f.branch),
            &merged_base,
        ],
    );
    let merge_head = git(&clone, &["rev-parse", "HEAD"]);
    let merge_tree = git(&clone, &["rev-parse", "HEAD^{tree}"]);
    git(&clone, &["push", "-q", "origin", &f.branch]);
    set_pr_head(f, &merge_head);
    (merged_base, merge_head, merge_tree)
}

fn snapshot_durable(f: &Fixture, source_id: &str) -> Value {
    json!({
        "task": task::get_task(f.runtime.stored(), &f.task).unwrap(),
        "history": task::get_task_history(f.runtime.stored(), &f.task).unwrap(),
        "source_run":
            orbit_core::app::run::show_job_run_observed(f.runtime.stored(), source_id).unwrap(),
        "source_state":
            orbit_core::app::run::read_run_state(f.runtime.stored(), source_id).unwrap(),
        "refs": git(&f.repo, &["ls-remote", "origin"]),
        "local_refs": git(&f.repo, &["for-each-ref", "--format=%(refname) %(objectname)"]),
    })
}

fn assert_inspect_refused_without_writes(f: &Fixture, case: &str, expected_substr: &str) {
    let before = snapshot_durable(f, &f.source.run_id);
    let error = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        f.request("inspect"),
    )
    .expect_err(case)
    .to_string();
    assert!(
        error.contains(expected_substr),
        "{case}: expected `{expected_substr}` in `{error}`"
    );
    assert_eq!(
        snapshot_durable(f, &f.source.run_id),
        before,
        "{case}: refused inspection must leave task, history, receipts and remote untouched"
    );
}

fn hold_source_run(f: &mut Fixture) {
    f.source.state = JobRunState::Held;
    save_run(f, &f.source);
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .complete_job_run_step(
            &f.source.run_id,
            &JobRunStepParams {
                step_index: 6,
                target_type: JobTargetType::Job,
                target_id: f.source.job_id.clone(),
                state: JobRunState::Held,
                started_at: f.source.created_at,
                finished_at: f.source.finished_at.unwrap(),
                duration_ms: None,
                exit_code: None,
                lock_wait_ms: None,
                agent_response_json: None,
                error_code: Some(
                    DeliveryRefusal::CheckEvidenceInconclusive
                        .error_code()
                        .into(),
                ),
                error_message: Some("auto_fix_stopped: check_evidence_inconclusive".into()),
            },
        )
        .unwrap();
}

/// AC1 & AC4: A stopped native publication whose remote PR tip is a clean
/// operator base-only merge can be inspected and explicitly submitted for
/// review-only repair on the same PR under the exact current remote lease,
/// requiring fresh validation and configured review without merging or mutating
/// the original run.
pub(super) fn verified_base_only_merge_admits_review_only_repair_under_exact_remote_lease() {
    let mut f = Fixture::with_policy("before-landing");
    hold_source_run(&mut f);
    git(&f.repo, &["fetch", "-q", "origin"]);
    let published_head = f.head.clone();
    let (merged_base, merge_head, merge_tree) =
        remote_clean_base_merge(&f, "upstream-base.txt", "base update from agent-main\n");
    let refs_before = git(
        &f.repo,
        &["for-each-ref", "--format=%(refname) %(objectname)"],
    );
    assert!(
        git2::Repository::open(&f.repo)
            .unwrap()
            .find_commit(git2::Oid::from_str(&merge_head).unwrap())
            .is_err()
    );

    // Local branch in f.repo stays at P and has not fetched M yet.
    assert_eq!(
        git(&f.repo, &["rev-parse", &format!("refs/heads/{}", f.branch)]),
        published_head
    );

    // Non-explicit operator shortcut (`orbit.task.resume_delivery`) must still refuse.
    let shortcut_err = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.task.resume_delivery",
        json!({
            "id": f.task,
            "run_id": f.source.run_id,
            "diagnosis": "non-explicit shortcut must not adopt a base-only merge",
        }),
    )
    .unwrap_err()
    .to_string();
    assert!(
        shortcut_err.contains("published branch lease drifted or disappeared"),
        "non-explicit delivery recovery must refuse base-only merge: {shortcut_err}"
    );

    // Explicit inspection authenticates M without moving the local branch.
    let inspection = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        f.request("inspect"),
    )
    .unwrap();
    let binding = &inspection["binding"];
    assert_eq!(
        git(
            &f.repo,
            &["for-each-ref", "--format=%(refname) %(objectname)"]
        ),
        refs_before
    );
    assert!(
        git2::Repository::open(&f.repo)
            .unwrap()
            .find_commit(git2::Oid::from_str(&merge_head).unwrap())
            .is_ok()
    );
    assert_eq!(binding["head_sha"], merge_head);
    assert_eq!(binding["candidate_head_sha"], published_head);
    assert_eq!(
        binding["base_only_merge"]["published_head_sha"],
        published_head
    );
    assert_eq!(binding["base_only_merge"]["merged_base_sha"], merged_base);
    assert_eq!(binding["base_only_merge"]["tree_sha"], merge_tree);
    assert_eq!(
        git(&f.repo, &["rev-parse", &format!("refs/heads/{}", f.branch)]),
        published_head,
        "inspect must not mutate the local branch"
    );

    // Explicit submission admits a fresh review-only repair run.
    let submit_input = f.submit(binding.clone());
    let admitted = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        submit_input.clone(),
    )
    .unwrap();
    let repair_id = admitted["run_id"].as_str().unwrap();
    assert_eq!(admitted["completion"], "review");
    f.wait(repair_id);
    let repair_run =
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), repair_id).unwrap();
    let run_input = repair_run.input.as_ref().unwrap();
    assert_eq!(run_input["completion"], "review");
    assert_eq!(run_input["auto_fix"], false);
    assert_eq!(run_input["review"]["timing"], "before-landing");
    assert!(
        orbit_core::app::run::read_run_state(f.runtime.stored(), repair_id)
            .unwrap()
            .unwrap()
            .step_states
            .is_empty(),
        "no validation, review or completion checkpoint is inherited"
    );

    // Worker executes worktree_setup -> candidate_resume -> edit -> commit ->
    // fresh validation -> push under exact M lease -> pr_open reuse.
    f.start_actions(repair_id);
    let setup = f.action(
        "worktree_setup",
        json!({
            "job_run_id": repair_id,
            "task_ids": [f.task],
            "base": "main",
            "base_sync": "remote",
        }),
    );
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    assert_eq!(setup["base_sha"], merged_base);
    assert!(checkout.join("upstream-base.txt").is_file());

    let resumed = f.action(
        "candidate_resume",
        json!({
            "job_run_id": repair_id,
            "task_ids": [f.task],
            "workspace_path": checkout,
            "base_sha": setup["base_sha"],
            "prior_job_run_id": f.source.run_id,
        }),
    );
    assert_eq!(resumed["implement"], true);
    assert_eq!(resumed["source_sha"], published_head);
    assert_eq!(resumed["reused_branch"], f.branch);
    assert_eq!(resumed["reused_head_sha"], merge_head);
    assert_eq!(resumed["prior_pull_request"], "17");
    assert_eq!(git(&checkout, &["branch", "--show-current"]), f.branch);
    assert_eq!(
        std::fs::read_to_string(checkout.join("source.txt")).unwrap(),
        "candidate needing repair\n"
    );

    // Apply fresh source repair, commit, and run fresh validation.
    std::fs::write(checkout.join("source.txt"), "repaired after base merge\n").unwrap();
    f.action(
        "git_commit",
        json!({
            "job_run_id": repair_id,
            "scope": "all",
            "workspace_path": checkout,
            "base_sha": setup["base_sha"],
            "base_ref": setup["base_ref"],
        }),
    );
    let validated = f.action(
        "candidate_validate",
        json!({
            "job_run_id": repair_id,
            "completed_task_ids": [f.task],
            "workspace_path": checkout,
            "base_sha": setup["base_sha"],
            "base_ref": setup["base_ref"],
        }),
    );
    assert_eq!(validated["decision"], "passed");

    // If the remote lease drifts away from M before push, push refuses.
    let (_drift_tmp, drift_clone) = clone_origin(&f);
    git(
        &drift_clone,
        &[
            "checkout",
            "-qb",
            &f.branch,
            &format!("origin/{}", f.branch),
        ],
    );
    std::fs::write(drift_clone.join("stray.txt"), "unexpected drift\n").unwrap();
    git(&drift_clone, &["add", "stray.txt"]);
    git(&drift_clone, &["commit", "-qm", "unexpected remote drift"]);
    let drifted_head = git(&drift_clone, &["rev-parse", "HEAD"]);
    git(&drift_clone, &["push", "-q", "origin", &f.branch]);
    set_pr_head(&f, &drifted_head);

    let push_input = json!({
        "job_run_id": repair_id,
        "workspace_path": checkout,
        "branch": f.branch,
        "base": "main",
        "base_ref": setup["base_ref"],
    });
    let lease_err = f.action_error("git_push", push_input.clone());
    assert!(
        lease_err.contains("push_lease_lost"),
        "push must refuse drifted remote lease: {lease_err}"
    );

    // Restore exact bound remote lease M, then push and reuse PR #17.
    git(
        &drift_clone,
        &[
            "push",
            "-q",
            "--force",
            "origin",
            &format!("{merge_head}:refs/heads/{}", f.branch),
        ],
    );
    set_pr_head(&f, &merge_head);

    let pushed = f.action("git_push", push_input);
    assert_eq!(pushed["force_with_lease"], true);
    published_owner::checkpoint(&f, repair_id, 4, "push", pushed);
    let repaired_head = git(&checkout, &["rev-parse", "HEAD"]);
    set_pr_head(&f, &repaired_head);
    let opened = f.action(
        "pr_open",
        json!({
            "job_run_id": repair_id,
            "completed_task_ids": [f.task],
            "workspace_path": checkout,
            "head": f.branch,
            "base": "main",
            "base_ref": setup["base_ref"],
            "base_sha": setup["base_sha"],
        }),
    );
    assert_eq!(opened["pr_number"], "17");
    assert_eq!(opened["pr_reused"], true);

    // Configured before-landing review still applies; adoption never merges.
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Review),
                ..Default::default()
            },
        )
        .unwrap();
    let gate = f.action(
        "review_gate_admit",
        json!({
            "job_run_id": repair_id,
            "completed_task_ids": [f.task],
            "workspace_path": checkout,
            "base": "main",
            "base_sha": setup["base_sha"],
            "base_sync": "remote",
            "mode": "pr",
            "before_landing": true,
        }),
    );
    assert_eq!(gate["applies"], true);
    let gh_calls = std::fs::read_to_string(f._root.path().join("gh-calls")).unwrap();
    assert!(!gh_calls.lines().any(|line| line.starts_with("pr merge ")));
    assert!(!gh_calls.lines().any(|line| line.starts_with("pr create ")));
    f.assert_original();
    drop(f);

    // Also verify a local branch already pulled to M inspects cleanly.
    let f2 = Fixture::new();
    let (_, merge_head2, _) =
        remote_clean_base_merge(&f2, "upstream-base-2.txt", "second clean merge\n");
    git(&f2.repo, &["fetch", "-q", "origin", &f2.branch]);
    git(&f2.repo, &["reset", "--hard", "-q", &merge_head2]);
    let inspected2 = f2.inspect();
    assert_eq!(inspected2["head_sha"], merge_head2);
    assert_eq!(inspected2["candidate_head_sha"], f2.head);
}

/// AC2: Additional commits, wrong merge parents, altered merge trees, manual
/// conflict merges, changed task specifications, active writers, and
/// lease changes between inspection and submission are all refused before any
/// reservation or source/forge mutation.
pub(super) fn base_only_merge_refusals_block_altered_heads_parents_trees_spec_writers_and_lease() {
    // 1. Additional source commit after a clean base-only merge.
    {
        let f = Fixture::new();
        git(&f.repo, &["fetch", "-q", "origin"]);
        remote_clean_base_merge(&f, "base-1.txt", "base\n");
        let (_tmp, clone) = clone_origin(&f);
        git(
            &clone,
            &[
                "checkout",
                "-qb",
                &f.branch,
                &format!("origin/{}", f.branch),
            ],
        );
        std::fs::write(clone.join("extra.txt"), "extra commit after merge\n").unwrap();
        git(&clone, &["add", "extra.txt"]);
        git(&clone, &["commit", "-qm", "extra source commit"]);
        let head = git(&clone, &["rev-parse", "HEAD"]);
        git(&clone, &["push", "-q", "origin", &f.branch]);
        set_pr_head(&f, &head);
        assert!(
            git2::Repository::open(&f.repo)
                .unwrap()
                .find_commit(git2::Oid::from_str(&head).unwrap())
                .is_err()
        );
        assert_inspect_refused_without_writes(
            &f,
            "extra commit after merge",
            "not a two-parent merge commit",
        );
    }

    // 2. Additional source commit before the merge (M^1 != P).
    {
        let f = Fixture::new();
        let (_tmp, clone) = clone_origin(&f);
        git(&clone, &["checkout", "-q", "main"]);
        std::fs::write(clone.join("base-1.txt"), "base\n").unwrap();
        git(&clone, &["add", "base-1.txt"]);
        git(&clone, &["commit", "-qm", "advance main"]);
        let merged_base = git(&clone, &["rev-parse", "HEAD"]);
        git(&clone, &["push", "-q", "origin", "main"]);

        git(
            &clone,
            &[
                "checkout",
                "-qb",
                &f.branch,
                &format!("origin/{}", f.branch),
            ],
        );
        std::fs::write(clone.join("extra.txt"), "unauthenticated commit\n").unwrap();
        git(&clone, &["add", "extra.txt"]);
        git(&clone, &["commit", "-qm", "extra before merge"]);
        git(
            &clone,
            &["merge", "--no-ff", "-qm", "Merge main", &merged_base],
        );
        let head = git(&clone, &["rev-parse", "HEAD"]);
        git(&clone, &["push", "-q", "origin", &f.branch]);
        set_pr_head(&f, &head);
        assert_inspect_refused_without_writes(
            &f,
            "extra commit before merge",
            "first parent is not the authenticated published candidate",
        );
    }

    // 3. Wrong merge parent: commit from a non-base branch.
    {
        let f = Fixture::new();
        let (_tmp, clone) = clone_origin(&f);
        git(&clone, &["checkout", "-qb", "other-branch", "origin/main"]);
        std::fs::write(clone.join("other.txt"), "wrong branch\n").unwrap();
        git(&clone, &["add", "other.txt"]);
        git(&clone, &["commit", "-qm", "commit on other branch"]);
        let other_head = git(&clone, &["rev-parse", "HEAD"]);

        git(
            &clone,
            &[
                "checkout",
                "-qb",
                &f.branch,
                &format!("origin/{}", f.branch),
            ],
        );
        git(
            &clone,
            &["merge", "--no-ff", "-qm", "Merge other", &other_head],
        );
        let head = git(&clone, &["rev-parse", "HEAD"]);
        git(&clone, &["push", "-q", "origin", &f.branch]);
        set_pr_head(&f, &head);
        assert_inspect_refused_without_writes(
            &f,
            "wrong branch merge parent",
            "not on the base branch",
        );
    }

    // 4. Wrong merge parent: side-branch commit merged as 2nd parent into main.
    {
        let f = Fixture::new();
        let (_tmp, clone) = clone_origin(&f);
        git(&clone, &["checkout", "-qb", "side-pr", "origin/main"]);
        std::fs::write(clone.join("side.txt"), "side branch\n").unwrap();
        git(&clone, &["add", "side.txt"]);
        git(&clone, &["commit", "-qm", "side branch commit"]);
        let side_head = git(&clone, &["rev-parse", "HEAD"]);
        git(&clone, &["checkout", "-q", "main"]);
        std::fs::write(clone.join("main-only.txt"), "main commit\n").unwrap();
        git(&clone, &["add", "main-only.txt"]);
        git(&clone, &["commit", "-qm", "main commit"]);
        git(
            &clone,
            &["merge", "--no-ff", "-qm", "Merge side-pr", &side_head],
        );
        git(&clone, &["push", "-q", "origin", "main"]);

        git(
            &clone,
            &[
                "checkout",
                "-qb",
                &f.branch,
                &format!("origin/{}", f.branch),
            ],
        );
        git(
            &clone,
            &[
                "merge",
                "--no-ff",
                "-qm",
                "Merge side-pr directly",
                &side_head,
            ],
        );
        let head = git(&clone, &["rev-parse", "HEAD"]);
        git(&clone, &["push", "-q", "origin", &f.branch]);
        set_pr_head(&f, &head);
        assert_inspect_refused_without_writes(
            &f,
            "side-branch second parent",
            "first-parent lineage",
        );
    }

    // 5. Reversed merge parents (M^1 = base, M^2 = P).
    {
        let f = Fixture::new();
        let (_tmp, clone) = clone_origin(&f);
        git(&clone, &["checkout", "-q", "main"]);
        std::fs::write(clone.join("base-rev.txt"), "base\n").unwrap();
        git(&clone, &["add", "base-rev.txt"]);
        git(&clone, &["commit", "-qm", "advance main"]);
        git(&clone, &["push", "-q", "origin", "main"]);
        git(
            &clone,
            &["merge", "--no-ff", "-qm", "Reversed merge", &f.head],
        );
        let reversed = git(&clone, &["rev-parse", "HEAD"]);
        git(
            &clone,
            &[
                "push",
                "-q",
                "--force",
                "origin",
                &format!("{reversed}:refs/heads/{}", f.branch),
            ],
        );
        set_pr_head(&f, &reversed);
        assert_inspect_refused_without_writes(
            &f,
            "reversed merge parents",
            "first parent is not the authenticated published candidate",
        );
    }

    // 6. Altered merge tree (evil merge: exact parents M^1 = P, M^2 = B_m, altered tree).
    {
        let f = Fixture::new();
        let (_tmp, clone) = clone_origin(&f);
        git(&clone, &["checkout", "-q", "main"]);
        std::fs::write(clone.join("base-evil.txt"), "base\n").unwrap();
        git(&clone, &["add", "base-evil.txt"]);
        git(&clone, &["commit", "-qm", "advance main"]);
        let merged_base = git(&clone, &["rev-parse", "HEAD"]);
        git(&clone, &["push", "-q", "origin", "main"]);

        git(
            &clone,
            &[
                "checkout",
                "-qb",
                &f.branch,
                &format!("origin/{}", f.branch),
            ],
        );
        git(&clone, &["merge", "--no-ff", "--no-commit", &merged_base]);
        std::fs::write(clone.join("source.txt"), "sneaky edit inside merge\n").unwrap();
        git(&clone, &["add", "source.txt"]);
        git(&clone, &["commit", "-qm", "Merge branch 'main'"]);
        let evil_head = git(&clone, &["rev-parse", "HEAD"]);
        git(&clone, &["push", "-q", "origin", &f.branch]);
        set_pr_head(&f, &evil_head);
        assert_inspect_refused_without_writes(
            &f,
            "altered merge tree",
            "merge tree differs from the clean merge",
        );
    }

    // 7. Conflicting merge manually resolved into a 2-parent merge commit.
    {
        let f = Fixture::new();
        let (_tmp, clone) = clone_origin(&f);
        git(&clone, &["checkout", "-q", "main"]);
        std::fs::write(clone.join("source.txt"), "conflicting base edit\n").unwrap();
        git(&clone, &["add", "source.txt"]);
        git(&clone, &["commit", "-qm", "conflicting main change"]);
        let merged_base = git(&clone, &["rev-parse", "HEAD"]);
        git(&clone, &["push", "-q", "origin", "main"]);

        git(
            &clone,
            &[
                "checkout",
                "-qb",
                &f.branch,
                &format!("origin/{}", f.branch),
            ],
        );
        let status = crate::git_test_support::command()
            .current_dir(&clone)
            .args(["merge", "--no-ff", &merged_base])
            .status()
            .unwrap();
        assert!(
            !status.success(),
            "fixture setup must trigger a merge conflict"
        );
        std::fs::write(clone.join("source.txt"), "manually resolved conflict\n").unwrap();
        git(&clone, &["add", "source.txt"]);
        git(&clone, &["commit", "-qm", "Merge branch 'main'"]);
        let resolved_head = git(&clone, &["rev-parse", "HEAD"]);
        git(&clone, &["push", "-q", "origin", &f.branch]);
        set_pr_head(&f, &resolved_head);
        assert_inspect_refused_without_writes(
            &f,
            "conflicting manual merge",
            "not a clean conflict-free merge",
        );
    }

    // 8. Changed task specification (description and acceptance criteria).
    for kind in ["description", "acceptance_criteria"] {
        let f = Fixture::new();
        remote_clean_base_merge(&f, "base-spec.txt", "base\n");
        let params = if kind == "description" {
            orbit_core::app::task::TaskUpdateParams {
                description: Some("Changed specification after publication".into()),
                ..Default::default()
            }
        } else {
            orbit_core::app::task::TaskUpdateParams {
                acceptance_criteria: Some(vec!["Brand new criterion".into()]),
                ..Default::default()
            }
        };
        task::update_task_as_human(&f.runtime, &f.task, params, "operator".into()).unwrap();
        assert_inspect_refused_without_writes(
            &f,
            kind,
            "task specification changed after publication",
        );
    }

    // 9. Active writer (live delivery run on the task) and changed lease between
    // inspect and submit.
    {
        let f = Fixture::new();
        remote_clean_base_merge(&f, "base-live.txt", "base\n");
        let binding = f.inspect();
        let submit = f.submit(binding);

        // Insert an active delivery run for the same task.
        let mut active = orbit_core::test_support::EngineHost::new(&f.runtime)
            .insert_job_run(
                "task_pr_pipeline",
                1,
                Utc::now() + chrono::Duration::seconds(1),
                Some(json!({"task_ids": [f.task]})),
                None,
            )
            .unwrap();
        active.state = JobRunState::Running;
        active.pid = Some(std::process::id());
        active.started_at = Some(Utc::now());
        save_run(&f, &active);

        let before = snapshot_durable(&f, &f.source.run_id);
        let err = orbit_core::adapter::tool_execution::run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            submit.clone(),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("active or unstopped delivery run"), "{err}");
        assert_eq!(snapshot_durable(&f, &f.source.run_id), before);

        // Stop the extra run -> now still refused as unacknowledged newer delivery!
        active.state = JobRunState::Cancelled;
        active.pid = None;
        active.finished_at = Some(Utc::now() + chrono::Duration::seconds(2));
        save_run(&f, &active);
        let err = orbit_core::adapter::tool_execution::run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            submit,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("newer execution makes publication association ambiguous"),
            "{err}"
        );
    }

    // 10. Changed lease between inspect and submit (even to another valid merge M2).
    {
        let f = Fixture::new();
        remote_clean_base_merge(&f, "base-m1.txt", "first base\n");
        let binding = f.inspect();
        let submit = f.submit(binding);

        // Advance origin/main again and force-push a fresh clean merge M2 of P + B2.
        let (_tmp, clone) = clone_origin(&f);
        git(&clone, &["checkout", "-q", "main"]);
        std::fs::write(clone.join("base-m2.txt"), "second base\n").unwrap();
        git(&clone, &["add", "base-m2.txt"]);
        git(&clone, &["commit", "-qm", "advance main again"]);
        let b2 = git(&clone, &["rev-parse", "HEAD"]);
        git(&clone, &["push", "-q", "origin", "main"]);

        git(&clone, &["checkout", "-qb", "fresh-m2", &f.head]);
        git(&clone, &["merge", "--no-ff", "-qm", "Merge main B2", &b2]);
        let m2 = git(&clone, &["rev-parse", "HEAD"]);
        git(
            &clone,
            &[
                "push",
                "-q",
                "--force",
                "origin",
                &format!("{m2}:refs/heads/{}", f.branch),
            ],
        );
        set_pr_head(&f, &m2);

        let before = snapshot_durable(&f, &f.source.run_id);
        let err = orbit_core::adapter::tool_execution::run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            submit,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("binding is stale"), "{err}");
        assert_eq!(snapshot_durable(&f, &f.source.run_id), before);
    }
}

/// AC3: The ORB-31886 case — original publisher failed + requeued, PR head
/// moved via a clean base-only merge (and later conflicts with a newer base),
/// and a newer held successor stopped at `candidate_resume` without writing
/// source — is safely handled through explicit authenticated lineage without
/// editing receipts or historical run states.
pub(super) fn orb_31886_held_pre_adoption_successor_and_base_only_merge() {
    let mut f = Fixture::with_policy("before-landing");
    publication(&mut f);
    requeue(&mut f);
    let published_head = f.head.clone();
    let (merged_base, merge_head, merge_tree) =
        remote_clean_base_merge(&f, "agent-main-merge.txt", "clean merge commit\n");

    // Advance origin/main once more with a conflicting edit on source.txt (like #12892).
    let (_tmp, clone) = clone_origin(&f);
    git(&clone, &["checkout", "-q", "main"]);
    std::fs::write(clone.join("source.txt"), "newer conflicting agent-main\n").unwrap();
    git(&clone, &["add", "source.txt"]);
    git(&clone, &["commit", "-qm", "newer conflicting base"]);
    let conflicting_base = git(&clone, &["rev-parse", "HEAD"]);
    git(&clone, &["push", "-q", "origin", "main"]);

    // Admit a newer run that stops `Held` at `resume_candidate` without writing
    // source (as `jrun-20261204-1659-c9` did on ORB-31886).
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        )
        .unwrap();
    let (mut held_successor, held_setup) = next(&f);
    let held_checkout = PathBuf::from(held_setup["workspace_path"].as_str().unwrap());

    // Automatic adoption refuses the moved remote head (explicit repair only).
    let auto_err = f.action_error(
        "candidate_resume",
        json!({
            "job_run_id": held_successor.run_id,
            "task_ids": [f.task],
            "workspace_path": held_checkout,
            "base_sha": held_setup["base_sha"],
            "prior_job_run_id": f.source.run_id,
        }),
    );
    assert!(
        auto_err.contains("published branch lease drifted or disappeared"),
        "automatic adoption must still refuse a base-only merge: {auto_err}"
    );

    // Record the stopped `Held` outcome at `resume_candidate`, with no commit
    // or delivery, leaving the task `in-progress` bound to `held_successor`.
    let mut held_state =
        orbit_core::app::run::read_run_state(f.runtime.stored(), &held_successor.run_id)
            .unwrap()
            .unwrap();
    held_state.record_step(ADOPTION, JobRunState::Held, None, None);
    orbit_core::app::run::write_run_state(f.runtime.stored(), &held_successor.run_id, &held_state)
        .unwrap();
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .complete_job_run_step(
            &held_successor.run_id,
            &JobRunStepParams {
                step_index: ADOPTION as usize,
                target_type: JobTargetType::Activity,
                target_id: "resume_candidate".into(),
                state: JobRunState::Held,
                started_at: Utc::now(),
                finished_at: Utc::now(),
                duration_ms: Some(1),
                exit_code: Some(1),
                lock_wait_ms: None,
                agent_response_json: None,
                error_code: Some(DeliveryRefusal::SourceRepairDecision.error_code().into()),
                error_message: Some(auto_err),
            },
        )
        .unwrap();
    audit_started(&f, &held_successor, "worktree");
    audit_started(&f, &held_successor, "resume_candidate");
    held_successor.state = JobRunState::Held;
    held_successor.pid = None;
    held_successor.finished_at = Some(Utc::now());
    save_run(&f, &held_successor);

    let source_run_before = serde_json::to_value(
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &f.source.run_id).unwrap(),
    )
    .unwrap();
    let source_state_before = serde_json::to_value(
        orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id).unwrap(),
    )
    .unwrap();
    let held_run_before = serde_json::to_value(
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &held_successor.run_id)
            .unwrap(),
    )
    .unwrap();
    let held_state_before = serde_json::to_value(
        orbit_core::app::run::read_run_state(f.runtime.stored(), &held_successor.run_id).unwrap(),
    )
    .unwrap();

    // First verify held-successor safety boundaries refuse any evidence of source work.
    {
        // Passed adoption via step state.
        let mut passed = held_state.clone();
        passed.record_step(
            ADOPTION,
            JobRunState::Success,
            Some(json!({"outcome": "fresh"})),
            None,
        );
        orbit_core::app::run::write_run_state(f.runtime.stored(), &held_successor.run_id, &passed)
            .unwrap();
        assert_inspect_refused_without_writes(
            &f,
            "held successor passed adoption",
            "newer held execution passed candidate adoption",
        );

        // Passed adoption via pipeline output.
        let mut adopted_out = held_state.clone();
        adopted_out
            .record_pipeline_output("resume_candidate", json!({"outcome": "resumed_carried"}));
        orbit_core::app::run::write_run_state(
            f.runtime.stored(),
            &held_successor.run_id,
            &adopted_out,
        )
        .unwrap();
        assert_inspect_refused_without_writes(
            &f,
            "held successor wrote adoption output",
            "newer held execution passed candidate adoption",
        );

        // Footprint-held successor that wrote a commit checkpoint.
        let mut committed = held_state.clone();
        committed.record_pipeline_output("commit", json!({"committed": true}));
        orbit_core::app::run::write_run_state(
            f.runtime.stored(),
            &held_successor.run_id,
            &committed,
        )
        .unwrap();
        assert_inspect_refused_without_writes(
            &f,
            "footprint-held successor with commit",
            "candidate/publication evidence",
        );

        orbit_core::app::run::write_run_state(
            f.runtime.stored(),
            &held_successor.run_id,
            &held_state,
        )
        .unwrap();

        // Uncommitted work in the held successor's checkout.
        let dirty = held_checkout.join("unfinished.txt");
        std::fs::write(&dirty, "uncommitted edit\n").unwrap();
        assert_inspect_refused_without_writes(
            &f,
            "held successor uncommitted work",
            "newer held execution left uncommitted work",
        );
        std::fs::remove_file(&dirty).unwrap();

        // Live held successor (PID still alive).
        let mut live = held_successor.clone();
        live.pid = Some(std::process::id());
        save_run(&f, &live);
        assert_inspect_refused_without_writes(
            &f,
            "live held successor",
            "conclusively stopped cancelled, failed or held owner-local replacement",
        );
        save_run(&f, &held_successor);
    }

    // Explicit inspection on the original publisher succeeds and binds both
    // the base-only merge and the held pre-adoption successor.
    let binding = f.inspect();
    assert_eq!(binding["source_run_id"], f.source.run_id);
    assert_eq!(binding["head_sha"], merge_head);
    assert_eq!(binding["candidate_head_sha"], published_head);
    assert_eq!(
        binding["base_only_merge"]["published_head_sha"],
        published_head
    );
    assert_eq!(binding["base_only_merge"]["merged_base_sha"], merged_base);
    assert_eq!(binding["base_only_merge"]["tree_sha"], merge_tree);
    assert_eq!(binding["superseded"]["run_id"], held_successor.run_id);

    // Explicit submission admits a fresh review-only repair run.
    let admitted = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        f.submit(binding),
    )
    .unwrap();
    let repair_id = admitted["run_id"].as_str().unwrap();
    assert_eq!(admitted["retry_source_run_id"], f.source.run_id);
    assert_eq!(admitted["completion"], "review");
    f.wait(repair_id);

    // Worker adopts P onto the newer conflicting base -> conflict trigger for implementer.
    f.start_actions(repair_id);
    let setup = f.action(
        "worktree_setup",
        json!({
            "job_run_id": repair_id,
            "run_id": repair_id,
            "task_ids": [f.task],
            "base": "main",
            "base_sync": "remote",
        }),
    );
    assert_eq!(setup["base_sha"], conflicting_base);
    let resume_input = json!({
        "job_run_id": repair_id,
        "task_ids": [f.task],
        "workspace_path": setup["workspace_path"],
        "base_sha": setup["base_sha"],
    });
    let resumed = f.action("candidate_resume", resume_input.clone());
    assert_eq!(resumed["implement"], true);
    assert_eq!(resumed["repair"]["trigger"], "conflict");
    assert_eq!(
        resumed["repair"]["conflicting_paths"],
        json!(["source.txt"])
    );
    assert_eq!(resumed["source_run_id"], f.source.run_id);
    assert_eq!(resumed["source_sha"], published_head);
    assert_eq!(resumed["reused_branch"], f.branch);
    assert_eq!(resumed["reused_head_sha"], merge_head);
    assert_eq!(resumed["prior_pull_request"], "17");

    // Mutating the held successor after admission invalidates the binding.
    // `save_run` derived its stored duration from wall-clock timing, so the
    // edit is made relative to the stored row: a fixed value could match it.
    let stored_held = orbit_core::test_support::EngineHost::new(&f.runtime)
        .get_job_run(&held_successor.run_id)
        .unwrap()
        .unwrap();
    let mut mutated_held = stored_held.clone();
    mutated_held.duration_ms = Some(stored_held.duration_ms.map_or(1, |ms| ms + 1));
    save_run(&f, &mutated_held);
    let stale_err = f.action_error("candidate_resume", resume_input);
    assert!(
        stale_err.contains("newer execution changed"),
        "mutating a bound held successor must invalidate admission: {stale_err}"
    );
    save_run(&f, &stored_held);

    // Confirm both historical runs and receipts stayed completely untouched.
    assert_eq!(
        serde_json::to_value(
            orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &f.source.run_id)
                .unwrap()
        )
        .unwrap(),
        source_run_before
    );
    assert_eq!(
        serde_json::to_value(
            orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id).unwrap()
        )
        .unwrap(),
        source_state_before
    );
    assert_eq!(
        serde_json::to_value(
            orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &held_successor.run_id)
                .unwrap()
        )
        .unwrap(),
        held_run_before
    );
    assert_eq!(
        serde_json::to_value(
            orbit_core::app::run::read_run_state(f.runtime.stored(), &held_successor.run_id)
                .unwrap()
        )
        .unwrap(),
        held_state_before
    );

    // Also verify a post-adoption audit row on a held successor refuses inspection.
    drop(f);
    let mut f_audit = Fixture::new();
    publication(&mut f_audit);
    requeue(&mut f_audit);
    remote_clean_base_merge(&f_audit, "audit-base.txt", "base\n");
    orbit_core::test_support::EngineHost::new(&f_audit.runtime)
        .apply_task_automation_update(
            &f_audit.task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        )
        .unwrap();
    let (mut held2, _) = next(&f_audit);
    audit_started(&f_audit, &held2, "worktree");
    audit_started(&f_audit, &held2, "complete_pr");
    held2.state = JobRunState::Held;
    held2.pid = None;
    held2.finished_at = Some(Utc::now());
    save_run(&f_audit, &held2);
    assert_inspect_refused_without_writes(
        &f_audit,
        "held successor post-adoption audit",
        "newer held execution may have started implementation before checkpointing",
    );
}

crate::scenario_table!(
    base_only_merge_scenarios,
    verified_base_only_merge_admits_review_only_repair_under_exact_remote_lease,
    base_only_merge_refusals_block_altered_heads_parents_trees_spec_writers_and_lease,
    orb_31886_held_pre_adoption_successor_and_base_only_merge,
);
