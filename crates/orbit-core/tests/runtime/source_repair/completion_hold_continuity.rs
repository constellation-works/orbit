//! ORB-44948 & Criterion 5/6 disposable-store regressions:
//! Full managed `source_repair` `completion_hold` lifecycle continuity across:
//! - Fresh-pilot held `review` -> `source_repair` (`completion=review`, `auto_fix=false`)
//!   -> successful review-only publication (`pr_promote`) with same protected paths,
//!   changed protected paths, paths no longer matching rules, and unreadable fail-closed proof;
//! - Pending gate visibility during `in-progress` repair, zero gap for automatic landing,
//!   no inheriting prior head's approval, and idempotent replay (zero duplicate decisions/charges);
//! - Cancelled, interrupted, and post-worktree failed repair runs returning to `review`
//!   via finalization, `recover`, or `orbit task update --status review`;
//! - Explicit resolution and ordinary lifecycle transitions never resurrecting resolved holds;
//! - Previously unheld tasks remaining completely unaffected.

use chrono::Utc;
use orbit_core::adapter::tool_execution::run_tool_as_human;
use orbit_core::app::run::{
    finalize_job_run_with_reservation_cleanup, read_run_state, show_job_run_observed,
    write_run_state,
};
use orbit_core::app::task::{self, TaskUpdateParams};
use orbit_core::runtime::task_pr_forge::{ForgePullRequest, MergedPullRequest, TaskPrForge};
use orbit_engine::test_support::{
    prepare_landing_push_completion_hold_for_head, push_batch_changes_with_prepare,
};
use orbit_engine::{RunLifecycle, TaskAutomationUpdate, execute_deterministic_action};
use orbit_store::contract::{JobRunStepParams, TaskReservationReleaseReason};
use orbit_types::task::{TaskDecision, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    COMPLETION_HELD_EVENT, COMPLETION_HOLD_PENDING_EVENT, COMPLETION_HOLD_RECONCILED_EVENT,
    CompletionHold, CompletionHoldField, CompletionHoldReconciliationProvenance, JobRunState,
    JobTargetType, PR_AUTO_FIX_PUSHED_EVENT, PrAutoFixBlocker, PrAutoFixPush,
    TaskCancellationPolicy, current_completion_hold, pr_auto_fix_pushes,
    source_repair_reservations, unresolved_source_repair_completion_hold,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use super::inline_publication::{rework, supported_incident};
use super::published_owner::{get_task, host, save_run};
use super::*;

struct MergedReplacementForge {
    merged: MergedPullRequest,
}

impl TaskPrForge for MergedReplacementForge {
    fn open_pull_requests(
        &self,
        _repo_root: &Path,
    ) -> Result<Vec<ForgePullRequest>, orbit_common::OrbitError> {
        Ok(Vec::new())
    }

    fn authenticated_login(&self, _repo_root: &Path) -> Result<String, orbit_common::OrbitError> {
        Ok("orbit-bot".into())
    }

    fn close_pull_request(
        &self,
        _repo_root: &Path,
        _number: u64,
        _comment: &str,
    ) -> Result<(), orbit_common::OrbitError> {
        Ok(())
    }

    fn merged_pull_request(
        &self,
        _repo_root: &Path,
        number: u64,
    ) -> Result<Option<MergedPullRequest>, orbit_common::OrbitError> {
        Ok((self.merged.pull.number == number).then(|| self.merged.clone()))
    }
}

pub(super) fn configure_completion_hold_rules(f: &mut Fixture, rules_toml: &str) {
    let path = f.repo.join(".orbit/config.toml");
    let cfg = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{cfg}\n{rules_toml}\n")).unwrap();
    let global = f._root.path().join("global");
    let rt = orbit_core::composition::from_roots(&global, &f.repo.join(".orbit")).unwrap();
    f.runtime =
        orbit_core::runtime::with_automation_machine_identity(rt, Some("hm_fixture".into()));
    let forge = super::escalated_publication::green_forge(f);
    forge.set(&f.head, &["help-entrypoint"], &[], &[]);
}

pub(super) fn seed_completion_hold(f: &Fixture, hold: &CompletionHold) {
    host(f)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
                        .with_note(Some(hold.summary()))
                        .with_decision(Some(TaskDecision::CompletionHeld(hold.clone()))),
                ],
                ..Default::default()
            },
        )
        .unwrap();
}

fn seed_prior_owner_approval(f: &Fixture, hold: &CompletionHold) {
    let approval_note = json!({
        "version": {
            "workspace": f.runtime.base().workspace_id().unwrap(),
            "task": f.task,
            "machine": "hm_fixture",
            "number": 17,
            "url": "https://github.com/owner/repository/pull/17",
            "branch": f.branch,
            "head": f.head,
            "base_branch": "main",
            "base": f.base,
            "held_at": Utc::now(),
            "hold": hold,
        },
        "operator": "human:daniel",
        "at": Utc::now(),
        "request_id": "prior-approval-1",
        "withdrawn": false,
        "reason": null,
        "refused": null,
    });
    host(f)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(Utc::now(), "system", "owner_delivery_approval")
                        .with_note(Some(approval_note.to_string())),
                ],
                ..Default::default()
            },
        )
        .unwrap();
}

fn commit_candidate_branch(f: &Fixture, branch: &str, edits: &[(&str, Option<&str>)]) -> String {
    git(&f.repo, &["checkout", "-q", "-B", branch, "main"]);
    for (rel, content) in edits {
        let full = f.repo.join(rel);
        match content {
            Some(text) => {
                if let Some(parent) = full.parent() {
                    std::fs::create_dir_all(parent).unwrap();
                }
                std::fs::write(&full, text).unwrap();
                git(&f.repo, &["add", rel]);
            }
            None => {
                if full.exists() {
                    git(&f.repo, &["rm", "-q", rel]);
                }
            }
        }
    }
    git(&f.repo, &["commit", "-qm", "source repair candidate"]);
    git(&f.repo, &["rev-parse", "HEAD"])
}

fn run_pr_promote(
    f: &Fixture,
    repair_run_id: &str,
    head_branch: &str,
    base: Option<&str>,
    published_head_sha: Option<&str>,
) -> Value {
    // Bind task.job_run_id to repair_run_id as worktree_setup does before pr_promote.
    host(f)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                job_run_id: Some(repair_run_id.to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    let mut input = json!({
        "job_run_id": repair_run_id,
        "completed_task_ids": [f.task],
        "workspace_path": f.repo,
        "head": head_branch,
        "base_sync": "local",
        "pr_number": "17",
        "pr_url": "https://github.com/owner/repository/pull/17",
    });
    if let Some(base) = base {
        input["base"] = json!(base);
        input["base_ref"] = json!(base);
        input["base_sha"] = json!(git(&f.repo, &["rev-parse", base]));
    }
    if let Some(sha) = published_head_sha {
        input["published_head_sha"] = json!(sha);
    }
    execute_deterministic_action(
        &host(f).with_run_id(repair_run_id),
        "pr_promote",
        &json!({}),
        &input,
        false,
        &HashMap::new(),
        None,
    )
    .unwrap()
}

fn orb44948_fresh_pilot_held_review_source_repair_same_protected_paths_and_replay() {
    let (mut f, _, _) = supported_incident();
    configure_completion_hold_rules(
        &mut f,
        "[[completion.hold]]\nname = \"canon-security-paths\"\npaths = [\"source.txt\", \"docs/standards/**\"]\n",
    );
    let original_hold = CompletionHold {
        rule: "canon-security-paths".into(),
        field: CompletionHoldField::Paths,
        pattern: "source.txt".into(),
        matched: "source.txt".into(),
        matched_task_id: None,
        run_id: f.source.run_id.clone(),
    };
    seed_completion_hold(&f, &original_hold);
    seed_prior_owner_approval(&f, &original_hold);

    // Inspect shows preserved_completion_hold; submit runs with completion=review, auto_fix=false.
    let inspect = run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        f.request("inspect"),
    )
    .unwrap();
    assert_eq!(
        inspect["preserved_completion_hold"]["rule"], "canon-security-paths",
        "{inspect}"
    );
    let admitted = run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", rework(&f)).unwrap();
    assert_eq!(admitted["completion"], "review");
    let repair_run_id = admitted["run_id"].as_str().unwrap().to_string();
    f.wait(&repair_run_id);
    f.start_actions(&repair_run_id);

    // During repair, the pending gate must be visible and historical evidence preserved.
    let mid_task = get_task(&f, &f.task);
    assert_eq!(mid_task.status, TaskStatus::InProgress);
    let mid_show = run_tool_as_human(&f.runtime, "orbit.task.show", json!({"id": f.task})).unwrap();
    assert_eq!(
        mid_show["completion_hold"]["rule"], "canon-security-paths",
        "pending completion_hold must be visible during in-progress source_repair: {mid_show}"
    );
    let mid_field = run_tool_as_human(
        &f.runtime,
        "orbit.task.show",
        json!({"id": f.task, "field": "completion_hold"}),
    )
    .unwrap();
    assert_eq!(mid_field["rule"], "canon-security-paths", "{mid_field}");
    let mid_history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(
        current_completion_hold(mid_task.status, &mid_history),
        Some(&original_hold)
    );
    assert!(
        task::land_completion_authorized_tasks(&f.runtime)
            .unwrap()
            .is_empty(),
        "auto-landing must never land during held source_repair"
    );

    // Successful review-only publication (`pr_promote`) touching the same protected path.
    let new_head = commit_candidate_branch(
        &f,
        "orbit/repair-same-path",
        &[("source.txt", Some("repaired protected content\n"))],
    );
    let promote = run_pr_promote(
        &f,
        &repair_run_id,
        "orbit/repair-same-path",
        Some("main"),
        Some(&new_head),
    );
    assert_eq!(promote["decision"], "performed", "{promote}");

    // On return to review: hold is active with NEW repair run_id, original evidence preserved.
    let after_task = get_task(&f, &f.task);
    assert_eq!(after_task.status, TaskStatus::Review);
    let after_history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    let current = current_completion_hold(after_task.status, &after_history)
        .expect("completion_hold must remain active after review-only source_repair pr_promote");
    assert_eq!(current.rule, "canon-security-paths");
    assert_eq!(current.matched, "source.txt");
    assert_eq!(
        current.run_id, repair_run_id,
        "new hold must bind to repair run_id, never inheriting prior approval for old head"
    );
    let all_holds: Vec<_> = after_history
        .iter()
        .filter_map(|e| match &e.decision {
            Some(TaskDecision::CompletionHeld(h)) if e.event == COMPLETION_HELD_EVENT => Some(h),
            _ => None,
        })
        .collect();
    assert!(
        all_holds.iter().any(|h| h.run_id == f.source.run_id),
        "original hold preserved in history"
    );
    assert_eq!(
        all_holds.last().unwrap().run_id,
        repair_run_id,
        "latest hold bound to repair run_id"
    );
    let held_count_before_replay = all_holds.len();

    let after_show =
        run_tool_as_human(&f.runtime, "orbit.task.show", json!({"id": f.task})).unwrap();
    assert_eq!(after_show["completion_hold"]["run_id"], repair_run_id);

    // Prior approval for old head must NOT unlock auto-landing on the new head.
    let mut repair_run = show_job_run_observed(f.runtime.stored(), &repair_run_id).unwrap();
    repair_run.state = JobRunState::Success;
    repair_run.pid = None;
    repair_run.finished_at = Some(Utc::now());
    save_run(&f, &repair_run);
    assert!(
        task::land_completion_authorized_tasks(&f.runtime)
            .unwrap()
            .is_empty(),
        "review-only repaired PR must not auto-land or inherit old approval"
    );

    // Replay of pr_promote writes zero duplicate completion_held decisions and zero extra budget.
    let replay = run_pr_promote(
        &f,
        &repair_run_id,
        "orbit/repair-same-path",
        Some("main"),
        Some(&new_head),
    );
    assert_eq!(replay["decision"], "reused", "{replay}");
    let replay_history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(
        replay_history
            .iter()
            .filter(|e| e.event == COMPLETION_HELD_EVENT)
            .count(),
        held_count_before_replay,
        "pr_promote replay must not duplicate completion_held"
    );
    assert_eq!(
        source_repair_reservations(&replay_history).unwrap().len(),
        1,
        "replay must spend zero extra budget"
    );
}

fn orb44948_changed_paths_reassesses_new_protected_path_cleared_path_and_fail_closed_unreadable() {
    // Subcase A: Changed paths touch a DIFFERENT protected path (`docs/standards/STD-02.md`).
    {
        let (mut f, _, _) = supported_incident();
        configure_completion_hold_rules(
            &mut f,
            "[[completion.hold]]\nname = \"canon-security-paths\"\npaths = [\"source.txt\", \"docs/standards/**\"]\n",
        );
        let original_hold = CompletionHold {
            rule: "canon-security-paths".into(),
            field: CompletionHoldField::Paths,
            pattern: "source.txt".into(),
            matched: "source.txt".into(),
            matched_task_id: None,
            run_id: f.source.run_id.clone(),
        };
        seed_completion_hold(&f, &original_hold);
        let admitted =
            run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", rework(&f)).unwrap();
        let repair_run_id = admitted["run_id"].as_str().unwrap().to_string();
        f.wait(&repair_run_id);
        f.start_actions(&repair_run_id);

        let new_head = commit_candidate_branch(
            &f,
            "orbit/repair-new-protected-path",
            &[("docs/standards/STD-02.md", Some("# Updated standard\n"))],
        );
        run_pr_promote(
            &f,
            &repair_run_id,
            "orbit/repair-new-protected-path",
            Some("main"),
            Some(&new_head),
        );
        let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        let hold = current_completion_hold(TaskStatus::Review, &history)
            .expect("new protected path must be held");
        assert_eq!(hold.rule, "canon-security-paths");
        assert_eq!(hold.matched, "docs/standards/STD-02.md");
        assert_eq!(hold.run_id, repair_run_id);
    }

    // Subcase B: Changed paths NO LONGER match any configured `completion.hold` rule.
    {
        let (mut f, _, _) = supported_incident();
        configure_completion_hold_rules(
            &mut f,
            "[[completion.hold]]\nname = \"canon-security-paths\"\npaths = [\"source.txt\", \"docs/standards/**\"]\n",
        );
        let original_hold = CompletionHold {
            rule: "canon-security-paths".into(),
            field: CompletionHoldField::Paths,
            pattern: "source.txt".into(),
            matched: "source.txt".into(),
            matched_task_id: None,
            run_id: f.source.run_id.clone(),
        };
        seed_completion_hold(&f, &original_hold);
        let admitted =
            run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", rework(&f)).unwrap();
        let repair_run_id = admitted["run_id"].as_str().unwrap().to_string();
        f.wait(&repair_run_id);
        f.start_actions(&repair_run_id);

        let clean_head = commit_candidate_branch(
            &f,
            "orbit/repair-unprotected-path",
            &[("README.md", Some("non-protected change\n"))],
        );
        run_pr_promote(
            &f,
            &repair_run_id,
            "orbit/repair-unprotected-path",
            Some("main"),
            Some(&clean_head),
        );
        let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert_eq!(
            current_completion_hold(TaskStatus::Review, &history),
            None,
            "candidate proven to touch no protected path clears current_completion_hold"
        );
        assert!(
            history.iter().any(|e| e.event == COMPLETION_HELD_EVENT),
            "original historical completion_held evidence remains intact"
        );
        assert!(
            task::land_completion_authorized_tasks(&f.runtime)
                .unwrap()
                .is_empty(),
            "review-only source_repair still prevents auto-landing"
        );
    }

    // Subcase C: Proof unavailable (missing base / unreadable candidate) -> FAIL CLOSED!
    {
        let (mut f, _, _) = supported_incident();
        configure_completion_hold_rules(
            &mut f,
            "[[completion.hold]]\nname = \"canon-security-paths\"\npaths = [\"source.txt\", \"docs/standards/**\"]\n",
        );
        let original_hold = CompletionHold {
            rule: "canon-security-paths".into(),
            field: CompletionHoldField::Paths,
            pattern: "source.txt".into(),
            matched: "source.txt".into(),
            matched_task_id: None,
            run_id: f.source.run_id.clone(),
        };
        seed_completion_hold(&f, &original_hold);
        let admitted =
            run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", rework(&f)).unwrap();
        let repair_run_id = admitted["run_id"].as_str().unwrap().to_string();
        f.wait(&repair_run_id);
        f.start_actions(&repair_run_id);

        run_pr_promote(
            &f,
            &repair_run_id,
            "orbit/nonexistent-branch",
            None,
            Some("0000000000000000000000000000000000000000"),
        );
        let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        let hold = current_completion_hold(TaskStatus::Review, &history)
            .expect("unreadable diff proof must fail closed with an active completion_hold");
        assert!(
            hold.matched.contains("changed files unreadable"),
            "expected unreadable fail-closed hold, got: {hold:?}"
        );
        assert_eq!(hold.run_id, repair_run_id);
    }
}

fn cancelled_interrupted_and_failed_source_repair_preserve_hold() {
    // Subcase A: Pre-worktree Cancelled auto-restores review + hold; pre-worktree
    // Interrupted preserves the pending gate while in-progress and restores review
    // + hold cleanly via `recover`.
    for state in [JobRunState::Cancelled, JobRunState::Interrupted] {
        let (mut f, _, _) = supported_incident();
        configure_completion_hold_rules(
            &mut f,
            "[[completion.hold]]\nname = \"canon-security-paths\"\npaths = [\"source.txt\"]\n",
        );
        let hold = CompletionHold {
            rule: "canon-security-paths".into(),
            field: CompletionHoldField::Paths,
            pattern: "source.txt".into(),
            matched: "source.txt".into(),
            matched_task_id: None,
            run_id: f.source.run_id.clone(),
        };
        seed_completion_hold(&f, &hold);
        let admitted =
            run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", rework(&f)).unwrap();
        let repair_run_id = admitted["run_id"].as_str().unwrap().to_string();
        f.wait(&repair_run_id);
        f.start_actions(&repair_run_id);

        finalize_job_run_with_reservation_cleanup(
            &f.runtime,
            &repair_run_id,
            state,
            Utc::now(),
            None,
            TaskReservationReleaseReason::RunTerminal,
        )
        .unwrap();

        if state == JobRunState::Cancelled {
            let task = get_task(&f, &f.task);
            assert_eq!(
                task.status,
                TaskStatus::Review,
                "pre-worktree Cancelled must auto-restore review"
            );
            let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
            assert_eq!(
                current_completion_hold(task.status, &history),
                Some(&hold),
                "pre-worktree Cancelled must restore completion_hold"
            );
        } else {
            let task = get_task(&f, &f.task);
            assert_eq!(task.status, TaskStatus::InProgress);
            let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
            assert_eq!(
                current_completion_hold(task.status, &history),
                Some(&hold),
                "pre-worktree Interrupted must preserve active pending gate"
            );
            // Returning an interrupted repair task to review preserves/re-evaluates hold.
            task::update_task_as_human(
                &f.runtime,
                &f.task,
                TaskUpdateParams {
                    status: Some(TaskStatus::Review),
                    ..Default::default()
                },
                "operator".into(),
            )
            .unwrap();
            let after_history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
            assert_eq!(
                current_completion_hold(TaskStatus::Review, &after_history),
                Some(&hold),
                "returning pre-worktree Interrupted to review must restore completion_hold"
            );
        }
    }

    // Subcase B: Post-worktree cancelled/failed repair moves task to Blocked ->
    // `unresolved_source_repair_completion_hold` stays active and `recover` restores hold.
    {
        let (mut f, _, _) = supported_incident();
        configure_completion_hold_rules(
            &mut f,
            "[[completion.hold]]\nname = \"canon-security-paths\"\npaths = [\"source.txt\"]\n",
        );
        let hold = CompletionHold {
            rule: "canon-security-paths".into(),
            field: CompletionHoldField::Paths,
            pattern: "source.txt".into(),
            matched: "source.txt".into(),
            matched_task_id: None,
            run_id: f.source.run_id.clone(),
        };
        seed_completion_hold(&f, &hold);
        let admitted =
            run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", rework(&f)).unwrap();
        let repair_run_id = admitted["run_id"].as_str().unwrap().to_string();
        f.wait(&repair_run_id);
        f.start_actions(&repair_run_id);

        // Mark post-worktree step + workflow_run_cancelled -> Blocked.
        let now = Utc::now();
        host(&f)
            .complete_job_run_step(
                &repair_run_id,
                &JobRunStepParams {
                    step_index: 0,
                    target_type: JobTargetType::Activity,
                    target_id: "worktree".into(),
                    state: JobRunState::Success,
                    started_at: now,
                    finished_at: now,
                    duration_ms: Some(1),
                    exit_code: Some(0),
                    lock_wait_ms: None,
                    agent_response_json: None,
                    error_code: None,
                    error_message: None,
                },
            )
            .unwrap();
        if let Some(mut st) = read_run_state(f.runtime.stored(), &repair_run_id).unwrap() {
            st.record_pipeline_output("worktree", json!({"job_run_id": repair_run_id}));
            write_run_state(f.runtime.stored(), &repair_run_id, &st).unwrap();
        }
        let mut run = show_job_run_observed(f.runtime.stored(), &repair_run_id).unwrap();
        run.state = JobRunState::Cancelled;
        run.pid = None;
        run.finished_at = Some(Utc::now());
        save_run(&f, &run);
        host(&f)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::Blocked),
                    job_run_id: Some(repair_run_id.clone()),
                    status_event: Some("workflow_run_cancelled".into()),
                    ..Default::default()
                },
            )
            .unwrap();

        let blocked_history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert_eq!(
            current_completion_hold(TaskStatus::Blocked, &blocked_history),
            None
        );
        assert_eq!(
            unresolved_source_repair_completion_hold(TaskStatus::Blocked, &blocked_history),
            Some(&hold)
        );

        // Explicit `source_repair` `recover` returns blocked repair task to review with hold.
        let recovered = run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            f.request("recover"),
        )
        .unwrap();
        assert_eq!(recovered["status"], "review", "{recovered}");
        assert_eq!(recovered["status_restored"], true);
        assert_eq!(recovered["completion_hold_restored"], true);
        let returned_history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert_eq!(
            current_completion_hold(TaskStatus::Review, &returned_history),
            Some(&hold),
            "recovering stopped post-worktree source_repair task to review must restore completion_hold"
        );
        let held_count = returned_history
            .iter()
            .filter(|e| e.event == COMPLETION_HELD_EVENT)
            .count();
        // Replay of recover is idempotent with zero duplicate decisions.
        let replay = run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            f.request("recover"),
        )
        .unwrap();
        assert_eq!(replay["completion_hold_restored"], false);
        assert_eq!(
            task::get_task_history(f.runtime.stored(), &f.task)
                .unwrap()
                .iter()
                .filter(|e| e.event == COMPLETION_HELD_EVENT)
                .count(),
            held_count
        );
    }

    // Subcase C: Explicit resolution (`review -> done`) and ordinary moves never resurrect.
    {
        let (f, _, _) = supported_incident();
        let hold = CompletionHold {
            rule: "canon-security-paths".into(),
            field: CompletionHoldField::Paths,
            pattern: "source.txt".into(),
            matched: "source.txt".into(),
            matched_task_id: None,
            run_id: f.source.run_id.clone(),
        };
        seed_completion_hold(&f, &hold);

        // Explicit close to done, then reopen to backlog -> in-progress -> review.
        host(&f)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::Done),
                    status_event: Some("completed".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        host(&f)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::Backlog),
                    status_event: Some("status_changed".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        host(&f)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::InProgress),
                    status_event: Some("started".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        task::update_task_as_human(
            &f.runtime,
            &f.task,
            TaskUpdateParams {
                status: Some(TaskStatus::Review),
                ..Default::default()
            },
            "operator".into(),
        )
        .unwrap();
        let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert_eq!(
            current_completion_hold(TaskStatus::Review, &history),
            None,
            "explicitly resolved hold must never be resurrected on ordinary lifecycle transitions"
        );
    }
}

fn unheld_review_task_source_repair_stays_unaffected() {
    let (mut f, _, _) = supported_incident();
    configure_completion_hold_rules(
        &mut f,
        "[[completion.hold]]\nname = \"canon-security-paths\"\npaths = [\"docs/standards/**\"]\n",
    );
    let inspect = run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        f.request("inspect"),
    )
    .unwrap();
    assert!(inspect["preserved_completion_hold"].is_null(), "{inspect}");

    let admitted = run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", rework(&f)).unwrap();
    let repair_run_id = admitted["run_id"].as_str().unwrap().to_string();
    f.wait(&repair_run_id);
    f.start_actions(&repair_run_id);

    // During repair: previously unheld task has NO completion_hold.
    let mid_show = run_tool_as_human(&f.runtime, "orbit.task.show", json!({"id": f.task})).unwrap();
    assert!(
        mid_show.get("completion_hold").is_none(),
        "previously unheld task must stay unaffected during source_repair: {mid_show}"
    );

    // After review-only pr_promote: still NO completion_hold recorded!
    let new_head = commit_candidate_branch(
        &f,
        "orbit/unheld-repair",
        &[(
            "docs/standards/STD-01.md",
            Some("# untouched unheld flow\n"),
        )],
    );
    run_pr_promote(
        &f,
        &repair_run_id,
        "orbit/unheld-repair",
        Some("main"),
        Some(&new_head),
    );
    let after_history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(
        current_completion_hold(TaskStatus::Review, &after_history),
        None
    );
    assert!(
        after_history
            .iter()
            .all(|e| e.event != COMPLETION_HELD_EVENT),
        "previously unheld task must gain zero completion_held entries"
    );
}

fn branch_worktree(f: &Fixture) -> std::path::PathBuf {
    let raw = f.state.pipeline["worktree"]["workspace_path"]
        .as_str()
        .unwrap_or_else(|| f.repo.to_str().unwrap());
    std::path::PathBuf::from(raw)
}

fn commit_in_dir(
    dir: &Path,
    branch: &str,
    edits: &[(&str, Option<&str>)],
    message: &str,
) -> String {
    git(dir, &["checkout", "-q", "-B", branch, "main"]);
    for (rel, content) in edits {
        let full = dir.join(rel);
        match content {
            Some(text) => {
                if let Some(parent) = full.parent() {
                    std::fs::create_dir_all(parent).unwrap();
                }
                std::fs::write(&full, text).unwrap();
                git(dir, &["add", rel]);
            }
            None => {
                if full.exists() {
                    git(dir, &["rm", "-q", rel]);
                }
            }
        }
    }
    git(dir, &["commit", "-qm", message]);
    git(dir, &["rev-parse", "HEAD"])
}

fn commit_on_head_in_dir(dir: &Path, edits: &[(&str, Option<&str>)], message: &str) -> String {
    for (rel, content) in edits {
        let full = dir.join(rel);
        match content {
            Some(text) => {
                if let Some(parent) = full.parent() {
                    std::fs::create_dir_all(parent).unwrap();
                }
                std::fs::write(&full, text).unwrap();
                git(dir, &["add", rel]);
            }
            None => {
                if full.exists() {
                    git(dir, &["rm", "-q", rel]);
                }
            }
        }
    }
    git(dir, &["commit", "-qm", message]);
    git(dir, &["rev-parse", "HEAD"])
}

fn landing_push_input(
    f: &Fixture,
    workspace: &Path,
    repair_run_id: &str,
    branch: &str,
    lease_remote_sha: &str,
    expected_local_sha: Option<&str>,
) -> Value {
    let mut input = json!({
        "run_id": repair_run_id,
        "job_run_id": repair_run_id,
        "completed_task_ids": [f.task],
        "workspace_path": workspace,
        "branch": branch,
        "base": "main",
        "base_ref": "main",
        "base_sync": "local",
        "lease_remote_sha": lease_remote_sha,
        "pr_number": "17",
    });
    if let Some(sha) = expected_local_sha {
        input["expected_local_sha"] = json!(sha);
    }
    input
}

fn set_live_pr_base(f: &Fixture, base_branch: &str) {
    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["baseRefName"] = json!(base_branch);
    std::fs::write(&f.answer, answer.to_string()).unwrap();
}

fn set_live_pr_head(f: &Fixture, head_sha: &str) {
    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["headRefOid"] = json!(head_sha);
    std::fs::write(&f.answer, answer.to_string()).unwrap();
}

fn record_run_push_checkpoint(f: &Fixture, repair_run_id: &str, branch: &str, local_sha: &str) {
    let path = f
        ._root
        .path()
        .join("global/resources/jobs/task_pr_pipeline.yaml");
    let job: Value = serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let push_index = job["spec"]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .position(|step| step["id"] == "push")
        .unwrap() as u32;
    let output = json!({
        "phase": "push",
        "branch": branch,
        "local_sha": local_sha,
    });
    let mut st = read_run_state(f.runtime.stored(), repair_run_id)
        .unwrap()
        .unwrap_or_else(|| {
            orbit_types::workflow::PipelineState::new(
                repair_run_id.to_string(),
                orbit_types::workflow::TASK_PR_PIPELINE_JOB.to_string(),
                json!({}),
            )
        });
    st.step_states.insert(push_index, JobRunState::Success);
    st.step_outputs.insert(push_index, output.clone());
    st.record_pipeline_output("push", output);
    write_run_state(f.runtime.stored(), repair_run_id, &st).unwrap();
}

fn landing_push_pending_gate_survives_interruption_and_reconciles_idempotently() {
    // Subcase A: Proven write (push_batch_changes_with_prepare validates lease, writes
    // durable CompletionHoldPending gate, pushes protected H2, records pr_auto_fix_pushed),
    // then crashes BEFORE reassess_landing_push_completion_hold.
    // Durable pending gate protects H2 immediately, and replay succeeds and reconciles
    // idempotently to concrete CompletionHeld with zero duplicates on second replay.
    {
        let (mut f, _, _) = supported_incident();
        let wt = branch_worktree(&f);
        configure_completion_hold_rules(
            &mut f,
            "[[completion.hold]]\nname = \"canon-security-paths\"\n\
             paths = [\"source.txt\", \"docs/standards/**\"]\n",
        );
        let original_hold = CompletionHold {
            rule: "canon-security-paths".into(),
            field: CompletionHoldField::Paths,
            pattern: "source.txt".into(),
            matched: "source.txt".into(),
            matched_task_id: None,
            run_id: f.source.run_id.clone(),
        };
        seed_completion_hold(&f, &original_hold);
        let admitted =
            run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", rework(&f)).unwrap();
        let repair_run_id = admitted["run_id"].as_str().unwrap().to_string();
        f.wait(&repair_run_id);
        f.start_actions(&repair_run_id);

        let branch = f.branch.clone();
        let h1 = commit_in_dir(
            &wt,
            &branch,
            &[("README.md", Some("clean h1\n"))],
            "source repair clean h1",
        );
        git(&wt, &["push", "--force", "-q", "origin", &branch]);
        record_run_push_checkpoint(&f, &repair_run_id, &branch, &h1);
        set_live_pr_head(&f, &h1);
        let forge = super::escalated_publication::green_forge(&mut f);
        forge.set(&h1, &["help-entrypoint"], &[], &[]);
        run_pr_promote(&f, &repair_run_id, &branch, Some("main"), Some(&h1));
        let after_h1 = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert_eq!(
            current_completion_hold(TaskStatus::Review, &after_h1),
            None,
            "clean H1 clears active hold on pr_promote"
        );

        let h2 = commit_on_head_in_dir(
            &wt,
            &[("docs/standards/STD-02.md", Some("# Reviewer edit\n"))],
            "reviewer follow-up commit",
        );
        let input = landing_push_input(&f, &wt, &repair_run_id, &branch, &h1, Some(&h2));
        let engine_host = host(&f).with_run_id(&repair_run_id);

        // Simulate crash right after push_batch_changes_with_prepare (gate armed, remote
        // pushed, pr_auto_fix_pushed recorded) and BEFORE reassessment.
        let prepare = |pinned: &str| {
            prepare_landing_push_completion_hold_for_head(&engine_host, &input, pinned)
        };
        let pushed = push_batch_changes_with_prepare(&engine_host, &input, Some(&prepare)).unwrap();
        assert_eq!(pushed["local_sha"], h2);
        set_live_pr_head(&f, &h2);
        forge.set(&h2, &["help-entrypoint"], &[], &[]);

        let mid_history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        let pending = current_completion_hold(TaskStatus::Review, &mid_history)
            .expect("durable pending gate must protect H2 immediately after crash");
        assert_eq!(pending.run_id, repair_run_id);
        assert!(
            pending.matched.contains("pending reassessment"),
            "unexpected pending hold: {pending:?}"
        );
        let mid_show =
            run_tool_as_human(&f.runtime, "orbit.task.show", json!({"id": f.task})).unwrap();
        assert_eq!(mid_show["completion_hold"]["run_id"], repair_run_id);
        assert!(
            task::land_completion_authorized_tasks(&f.runtime)
                .unwrap()
                .is_empty(),
            "interrupted reviewer push must never auto-land"
        );

        // Replay landing_push with the exact original lease_remote_sha = H1 while
        // origin/<branch> is already at H2: proven pr_auto_fix_pushed reconciles cleanly.
        let replay = execute_deterministic_action(
            &engine_host,
            "git_push",
            &json!({}),
            &input,
            false,
            &HashMap::new(),
            None,
        )
        .unwrap();
        assert_eq!(replay["decision"], "reused_current", "{replay}");

        let reconciled = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        let pushes = pr_auto_fix_pushes(&reconciled, "17").unwrap();
        assert!(
            pushes.contains(&PrAutoFixPush {
                pr_number: "17".into(),
                from_head_sha: h1.clone(),
                to_head_sha: h2.clone(),
                blocker: PrAutoFixBlocker::LandingReview,
                run_id: repair_run_id.clone(),
            }),
            "proven publication evidence must be recorded: {pushes:?}"
        );
        let concrete = current_completion_hold(TaskStatus::Review, &reconciled)
            .expect("reconciled hold must be active for protected reviewer head H2");
        assert_eq!(concrete.rule, "canon-security-paths");
        assert_eq!(concrete.matched, "docs/standards/STD-02.md");
        assert_eq!(concrete.run_id, repair_run_id);

        // Second replay is strictly idempotent: zero duplicate gate/push/hold events.
        let pending_count = reconciled
            .iter()
            .filter(|e| e.event == COMPLETION_HOLD_PENDING_EVENT)
            .count();
        let push_count = reconciled
            .iter()
            .filter(|e| e.event == PR_AUTO_FIX_PUSHED_EVENT)
            .count();
        let held_count = reconciled
            .iter()
            .filter(|e| e.event == COMPLETION_HELD_EVENT)
            .count();
        let replay2 = execute_deterministic_action(
            &engine_host,
            "git_push",
            &json!({}),
            &input,
            false,
            &HashMap::new(),
            None,
        )
        .unwrap();
        assert_eq!(replay2["decision"], "reused_current", "{replay2}");
        let after_replay2 = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert_eq!(
            after_replay2
                .iter()
                .filter(|e| e.event == COMPLETION_HOLD_PENDING_EVENT)
                .count(),
            pending_count
        );
        assert_eq!(
            after_replay2
                .iter()
                .filter(|e| e.event == PR_AUTO_FIX_PUSHED_EVENT)
                .count(),
            push_count
        );
        assert_eq!(
            after_replay2
                .iter()
                .filter(|e| e.event == COMPLETION_HELD_EVENT)
                .count(),
            held_count
        );
    }

    // Subcase B: H1 held on docs/standards/STD-02.md; reviewer commit H2 removes
    // docs/standards/STD-02.md (absent on main) and edits only README.md. Crash
    // between push_batch_changes_with_prepare and reassessment leaves pending gate
    // active; replay reconciles to CompletionHoldReconciled (current hold None)
    // while keeping original completion_held evidence intact.
    {
        let (mut f, _, _) = supported_incident();
        let wt = branch_worktree(&f);
        configure_completion_hold_rules(
            &mut f,
            "[[completion.hold]]\nname = \"canon-security-paths\"\n\
             paths = [\"docs/standards/**\"]\n",
        );
        let original_hold = CompletionHold {
            rule: "canon-security-paths".into(),
            field: CompletionHoldField::Paths,
            pattern: "docs/standards/**".into(),
            matched: "docs/standards/STD-02.md".into(),
            matched_task_id: None,
            run_id: f.source.run_id.clone(),
        };
        seed_completion_hold(&f, &original_hold);
        let admitted =
            run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", rework(&f)).unwrap();
        let repair_run_id = admitted["run_id"].as_str().unwrap().to_string();
        f.wait(&repair_run_id);
        f.start_actions(&repair_run_id);

        let branch = f.branch.clone();
        let h1 = commit_in_dir(
            &wt,
            &branch,
            &[("docs/standards/STD-02.md", Some("protected h1\n"))],
            "source repair protected h1",
        );
        git(&wt, &["push", "--force", "-q", "origin", &branch]);
        record_run_push_checkpoint(&f, &repair_run_id, &branch, &h1);
        set_live_pr_head(&f, &h1);
        let forge = super::escalated_publication::green_forge(&mut f);
        forge.set(&h1, &["help-entrypoint"], &[], &[]);
        run_pr_promote(&f, &repair_run_id, &branch, Some("main"), Some(&h1));
        let h2 = commit_on_head_in_dir(
            &wt,
            &[
                ("docs/standards/STD-02.md", None),
                ("README.md", Some("clean reviewer fix\n")),
            ],
            "reviewer clean h2",
        );
        let input = landing_push_input(&f, &wt, &repair_run_id, &branch, &h1, Some(&h2));
        let engine_host = host(&f).with_run_id(&repair_run_id);

        let prepare = |pinned: &str| {
            prepare_landing_push_completion_hold_for_head(&engine_host, &input, pinned)
        };
        let pushed = push_batch_changes_with_prepare(&engine_host, &input, Some(&prepare)).unwrap();
        assert_eq!(pushed["local_sha"], h2);
        set_live_pr_head(&f, &h2);
        forge.set(&h2, &["help-entrypoint"], &[], &[]);
        let mid_history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert!(
            current_completion_hold(TaskStatus::Review, &mid_history)
                .is_some_and(|h| h.matched.contains("pending reassessment")),
            "pending gate must stay active until reconciled"
        );

        let replay = execute_deterministic_action(
            &engine_host,
            "git_push",
            &json!({}),
            &input,
            false,
            &HashMap::new(),
            None,
        )
        .unwrap();
        assert_eq!(replay["decision"], "reused_current", "{replay}");
        let reconciled = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert_eq!(
            current_completion_hold(TaskStatus::Review, &reconciled),
            None,
            "clean H2 must clear active hold via CompletionHoldReconciled"
        );
        assert_eq!(
            reconciled
                .iter()
                .filter(|e| e.event == COMPLETION_HOLD_RECONCILED_EVENT)
                .count(),
            1
        );
        assert!(
            reconciled.iter().any(|e| e.event == COMPLETION_HELD_EVENT),
            "historical completion_held evidence remains preserved"
        );
        assert!(
            reconciled.iter().any(|e| {
                e.event == COMPLETION_HOLD_RECONCILED_EVENT
                    && matches!(
                        &e.decision,
                        Some(TaskDecision::CompletionHoldReconciled {
                            run_id,
                            pr_number,
                            head_sha,
                            provenance: CompletionHoldReconciliationProvenance::VerifiedPublication,
                            reconciled_by: None,
                        }) if run_id == &repair_run_id && pr_number == "17" && head_sha == &h2
                    )
            }),
            "proven pr_auto_fix_pushed reconciliation must record VerifiedPublication provenance"
        );

        // Second replay writes zero duplicate reconciled events.
        execute_deterministic_action(
            &engine_host,
            "git_push",
            &json!({}),
            &input,
            false,
            &HashMap::new(),
            None,
        )
        .unwrap();
        let after_replay2 = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert_eq!(
            after_replay2
                .iter()
                .filter(|e| e.event == COMPLETION_HOLD_RECONCILED_EVENT)
                .count(),
            1
        );
    }

    // Subcase C: PRE-RECEIPT interruption — crash AFTER durable CompletionHoldPending
    // gate and successful remote write (H1 -> H2) but BEFORE pr_auto_fix_pushed
    // persistence, for BOTH protected H2 and clean H2:
    // - Pending gate stays active and blocks auto-land;
    // - Repeated landing_push replay refuses fail-closed (push_lease_lost +
    //   ambiguous_landing_publication) with zero duplicate push, zero fabricated
    //   pr_auto_fix_pushed attribution, and zero duplicate pending gate events;
    // - source_repair recover without disposition, while run is live, or with wrong
    //   observed head refuses and keeps the pending gate active;
    // - Explicit operator disposition via source_repair recover (reconcile_observed_head
    //   + disposition) once stopped reconciles idempotently with exact provenance
    //   (ObservedPublicationOperatorDisposition) and NEVER mints pr_auto_fix_pushed.
    for protected_h2 in [true, false] {
        let (mut f, _, _) = supported_incident();
        let wt = branch_worktree(&f);
        configure_completion_hold_rules(
            &mut f,
            "[[completion.hold]]\nname = \"canon-security-paths\"\n\
             paths = [\"docs/standards/**\"]\n",
        );
        let original_hold = CompletionHold {
            rule: "canon-security-paths".into(),
            field: CompletionHoldField::Paths,
            pattern: "docs/standards/**".into(),
            matched: "docs/standards/STD-02.md".into(),
            matched_task_id: None,
            run_id: f.source.run_id.clone(),
        };
        seed_completion_hold(&f, &original_hold);
        let admitted =
            run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", rework(&f)).unwrap();
        let repair_run_id = admitted["run_id"].as_str().unwrap().to_string();
        f.wait(&repair_run_id);
        f.start_actions(&repair_run_id);

        let branch = f.branch.clone();
        let h1 = if protected_h2 {
            commit_in_dir(
                &wt,
                &branch,
                &[("README.md", Some("clean h1\n"))],
                "source repair clean h1",
            )
        } else {
            commit_in_dir(
                &wt,
                &branch,
                &[("docs/standards/STD-02.md", Some("protected h1\n"))],
                "source repair protected h1",
            )
        };
        git(&wt, &["push", "--force", "-q", "origin", &branch]);
        record_run_push_checkpoint(&f, &repair_run_id, &branch, &h1);
        set_live_pr_head(&f, &h1);
        let forge = super::escalated_publication::green_forge(&mut f);
        forge.set(&h1, &["help-entrypoint"], &[], &[]);
        run_pr_promote(&f, &repair_run_id, &branch, Some("main"), Some(&h1));

        let h2 = if protected_h2 {
            commit_on_head_in_dir(
                &wt,
                &[(
                    "docs/standards/STD-02.md",
                    Some("# Protected reviewer fix\n"),
                )],
                "protected reviewer h2",
            )
        } else {
            commit_on_head_in_dir(
                &wt,
                &[
                    ("docs/standards/STD-02.md", None),
                    ("README.md", Some("clean reviewer fix\n")),
                ],
                "clean reviewer h2",
            )
        };
        let input = landing_push_input(&f, &wt, &repair_run_id, &branch, &h1, Some(&h2));
        let engine_host = host(&f).with_run_id(&repair_run_id);

        // Simulate crash AFTER durable pending gate + remote write succeeded,
        // BEFORE LandingPublication::record persists pr_auto_fix_pushed.
        prepare_landing_push_completion_hold_for_head(&engine_host, &input, &h2).unwrap();
        git(
            &wt,
            &[
                "push",
                "-q",
                &format!("--force-with-lease=refs/heads/{branch}:{h1}"),
                "origin",
                &format!("{h2}:refs/heads/{branch}"),
            ],
        );
        set_live_pr_head(&f, &h2);
        forge.set(&h2, &["help-entrypoint"], &[], &[]);

        let mid_history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert!(
            pr_auto_fix_pushes(&mid_history, "17").unwrap().is_empty(),
            "pre-receipt interruption has no pr_auto_fix_pushed entry"
        );
        assert!(
            current_completion_hold(TaskStatus::Review, &mid_history)
                .is_some_and(|h| h.matched.contains("pending reassessment")),
            "pending gate must protect observed head H2 immediately"
        );
        assert!(
            task::land_completion_authorized_tasks(&f.runtime)
                .unwrap()
                .is_empty(),
            "ambiguous pending gate must refuse auto-landing"
        );

        // Repeated replay of landing_push refuses fail-closed with zero duplicate
        // push, zero fabricated pr_auto_fix_pushed, and zero duplicate pending gate.
        for attempt in 0..2 {
            let err = execute_deterministic_action(
                &engine_host,
                "git_push",
                &json!({}),
                &input,
                false,
                &HashMap::new(),
                None,
            )
            .unwrap_err()
            .to_string();
            assert!(
                err.contains("push_lease_lost") && err.contains("ambiguous_landing_publication"),
                "replay {attempt} must refuse as ambiguous_landing_publication: {err}"
            );
            let hist = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
            assert!(
                pr_auto_fix_pushes(&hist, "17").unwrap().is_empty(),
                "replay {attempt} must never fabricate pr_auto_fix_pushed"
            );
            assert_eq!(
                hist.iter()
                    .filter(|e| e.event == COMPLETION_HOLD_PENDING_EVENT)
                    .count(),
                1,
                "replay {attempt} must not duplicate completion_hold_pending"
            );
            assert!(
                current_completion_hold(TaskStatus::Review, &hist)
                    .is_some_and(|h| h.matched.contains("pending reassessment")),
                "replay {attempt} must keep pending gate active"
            );
        }

        // Calling source_repair recover without explicit disposition refuses.
        let no_disp = run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            json!({
                "id": f.source.run_id,
                "source_repair": {
                    "action": "recover",
                    "task_id": f.task,
                }
            }),
        )
        .unwrap_err()
        .to_string();
        assert!(
            no_disp.contains("reconcile_observed_head"),
            "recover without disposition must guide operator to explicit reconciliation: {no_disp}"
        );

        // Calling source_repair recover with explicit disposition while the repair run
        // is still live refuses and keeps the pending gate active.
        let while_live = run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            json!({
                "id": repair_run_id,
                "source_repair": {
                    "action": "recover",
                    "task_id": f.task,
                    "reconcile_observed_head": h2,
                    "disposition": "inspected live PR #17 after pre-receipt interruption",
                }
            }),
        )
        .unwrap_err()
        .to_string();
        assert!(
            while_live.contains("still live"),
            "recover must refuse while repair run is live: {while_live}"
        );

        // Mark the interrupted repair run conclusively stopped (owner exited).
        let mut stopped = show_job_run_observed(f.runtime.stored(), &repair_run_id).unwrap();
        stopped.state = JobRunState::Interrupted;
        stopped.finished_at = Some(Utc::now());
        stopped.pid = None;
        save_run(&f, &stopped);

        // Wrong reconcile_observed_head refuses and leaves the pending gate active.
        let wrong_head = run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            json!({
                "id": repair_run_id,
                "source_repair": {
                    "action": "recover",
                    "task_id": f.task,
                    "reconcile_observed_head": h1,
                    "disposition": "wrong head check",
                }
            }),
        )
        .unwrap_err()
        .to_string();
        assert!(
            wrong_head.contains("does not match pending gate head"),
            "wrong reconcile_observed_head must refuse: {wrong_head}"
        );

        // Diverged live PR head refuses and leaves the pending gate active.
        set_live_pr_head(&f, &h1);
        let diverged_pr = run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            json!({
                "id": repair_run_id,
                "source_repair": {
                    "action": "recover",
                    "task_id": f.task,
                    "reconcile_observed_head": h2,
                    "disposition": "live pr mismatch check",
                }
            }),
        )
        .unwrap_err()
        .to_string();
        assert!(
            diverged_pr.contains("disagrees with pending gate"),
            "diverged live PR head must refuse: {diverged_pr}"
        );
        set_live_pr_head(&f, &h2);

        // Mismatched repository/PR URL (same PR number, branch, base, and head SHA)
        // must refuse and leave both the pending gate and push ledger intact.
        let orig_answer = std::fs::read(&f.answer).unwrap();
        let mut wrong_url_answer: Value = serde_json::from_slice(&orig_answer).unwrap();
        wrong_url_answer["url"] = json!("https://github.com/other-org/other-repo/pull/17");
        std::fs::write(&f.answer, wrong_url_answer.to_string()).unwrap();
        let wrong_pr_url = run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            json!({
                "id": repair_run_id,
                "source_repair": {
                    "action": "recover",
                    "task_id": f.task,
                    "reconcile_observed_head": h2,
                    "disposition": "mismatched pr url check",
                }
            }),
        )
        .unwrap_err()
        .to_string();
        std::fs::write(&f.answer, &orig_answer).unwrap();
        assert!(
            wrong_pr_url.contains("disagrees with pending gate"),
            "mismatched PR URL must refuse: {wrong_pr_url}"
        );
        let after_wrong_url = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert!(
            current_completion_hold(TaskStatus::Review, &after_wrong_url)
                .is_some_and(|h| h.matched.contains("pending reassessment")),
            "mismatched PR URL must keep pending gate active"
        );
        assert_eq!(
            after_wrong_url
                .iter()
                .filter(|e| e.event == COMPLETION_HOLD_PENDING_EVENT)
                .count(),
            1
        );
        assert_eq!(
            after_wrong_url
                .iter()
                .filter(|e| e.event == COMPLETION_HOLD_RECONCILED_EVENT)
                .count(),
            0
        );
        assert!(
            pr_auto_fix_pushes(&after_wrong_url, "17")
                .unwrap()
                .is_empty(),
            "mismatched PR URL must leave push ledger empty"
        );

        // Mismatched checkout remote.origin.url (including credential userinfo) must refuse,
        // redact credentials in the error message, and leave pending gate + ledgers intact.
        let orig_remote_url = git(&f.repo, &["config", "--get", "remote.origin.url"]);
        let spoofed_remote = "https://user:super-secret-token@github.com/other-org/other-repo.git";
        git(&f.repo, &["remote", "set-url", "origin", spoofed_remote]);
        let wrong_origin = run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            json!({
                "id": repair_run_id,
                "source_repair": {
                    "action": "recover",
                    "task_id": f.task,
                    "reconcile_observed_head": h2,
                    "disposition": "mismatched origin remote_url check",
                }
            }),
        )
        .unwrap_err()
        .to_string();
        git(&f.repo, &["remote", "set-url", "origin", &orig_remote_url]);
        assert!(
            wrong_origin.contains("disagrees with reserved source_repair remote_url"),
            "mismatched remote.origin.url must refuse: {wrong_origin}"
        );
        assert!(
            !wrong_origin.contains("super-secret-token"),
            "remote URL mismatch error must redact credentials: {wrong_origin}"
        );
        let after_wrong_origin = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert!(
            current_completion_hold(TaskStatus::Review, &after_wrong_origin)
                .is_some_and(|h| h.matched.contains("pending reassessment")),
            "mismatched remote.origin.url must keep pending gate active"
        );
        assert_eq!(
            after_wrong_origin
                .iter()
                .filter(|e| e.event == COMPLETION_HOLD_PENDING_EVENT)
                .count(),
            1
        );
        assert_eq!(
            after_wrong_origin
                .iter()
                .filter(|e| e.event == COMPLETION_HOLD_RECONCILED_EVENT)
                .count(),
            0
        );
        assert!(
            pr_auto_fix_pushes(&after_wrong_origin, "17")
                .unwrap()
                .is_empty(),
            "mismatched remote.origin.url must leave push ledger empty"
        );

        // Missing live baseRef.target.oid (even when stale baseRefOid IS present)
        // must fail closed and keep pending gate + both ledgers intact.
        let mut missing_base_answer: Value = serde_json::from_slice(&orig_answer).unwrap();
        missing_base_answer["baseRef"] = Value::Null;
        std::fs::write(&f.answer, missing_base_answer.to_string()).unwrap();
        let missing_base_err = run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            json!({
                "id": repair_run_id,
                "source_repair": {
                    "action": "recover",
                    "task_id": f.task,
                    "reconcile_observed_head": h2,
                    "disposition": "missing live baseRef.target.oid check",
                }
            }),
        )
        .unwrap_err()
        .to_string();
        std::fs::write(&f.answer, &orig_answer).unwrap();
        assert!(
            missing_base_err.contains("baseRef.target.oid"),
            "missing live baseRef.target.oid must fail closed even when baseRefOid is present: \
             {missing_base_err}"
        );

        // Retargeted/divergent url.*.insteadOf Git mirror supplying the exact expected
        // head H2 and a different `main` base commit (with local tracking ref agreeing
        // with that mirror) MUST refuse because it disagrees with the forge PR's
        // authoritative live baseRef.target.oid, leaving pending gate and both ledgers intact.
        let orig_bare = git(&f.repo, &["ls-remote", "--get-url", "origin"]);
        let orig_local_main = git(&f.repo, &["rev-parse", "refs/heads/main"]);
        let orig_tracking_main = git(&f.repo, &["rev-parse", "refs/remotes/origin/main"]);
        let spoofed_bare = f._root.path().join("spoofed-mirror.git");
        git(
            &f.repo,
            &[
                "clone",
                "--bare",
                "-q",
                &orig_bare,
                spoofed_bare.to_str().unwrap(),
            ],
        );
        let spoofed_work = f._root.path().join("spoofed-mirror-work");
        git(
            &f.repo,
            &[
                "clone",
                "-q",
                spoofed_bare.to_str().unwrap(),
                spoofed_work.to_str().unwrap(),
            ],
        );
        git(&spoofed_work, &["config", "user.name", "Mirror"]);
        git(
            &spoofed_work,
            &["config", "user.email", "mirror@example.com"],
        );
        git(&spoofed_work, &["checkout", "-q", "main"]);
        let spoofed_base = commit_on_head_in_dir(
            &spoofed_work,
            &[("docs/standards/STD-02.md", Some("# Spoofed base\n"))],
            "spoofed mirror base commit",
        );
        git(&spoofed_work, &["push", "-q", "origin", "main"]);
        // Retarget url.*.insteadOf to spoofed_bare and align local origin/main + main
        // with spoofed_base while forge still reports live baseRef.target.oid = orig_local_main.
        let orig_instead_key = format!("url.{orig_bare}.insteadOf");
        let spoofed_instead_key = format!("url.{}.insteadOf", spoofed_bare.display());
        git(&f.repo, &["config", "--unset-all", &orig_instead_key]);
        git(&f.repo, &["config", &spoofed_instead_key, &orig_remote_url]);
        git(&f.repo, &["fetch", "-q", "origin", "main"]);
        git(&f.repo, &["update-ref", "refs/heads/main", &spoofed_base]);
        git(
            &f.repo,
            &["update-ref", "refs/remotes/origin/main", &spoofed_base],
        );
        let mirror_mismatch = run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            json!({
                "id": repair_run_id,
                "source_repair": {
                    "action": "recover",
                    "task_id": f.task,
                    "reconcile_observed_head": h2,
                    "disposition": "retargeted mirror base mismatch check",
                }
            }),
        )
        .unwrap_err()
        .to_string();
        assert!(
            mirror_mismatch.contains("disagrees with forge pull request"),
            "retargeted divergent mirror must refuse against live baseRef.target.oid: \
             {mirror_mismatch}"
        );
        let after_mirror = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert!(
            current_completion_hold(TaskStatus::Review, &after_mirror)
                .is_some_and(|h| h.matched.contains("pending reassessment")),
            "divergent mirror refusal must keep pending gate active"
        );
        assert_eq!(
            after_mirror
                .iter()
                .filter(|e| e.event == COMPLETION_HOLD_PENDING_EVENT)
                .count(),
            1
        );
        assert_eq!(
            after_mirror
                .iter()
                .filter(|e| e.event == COMPLETION_HOLD_RECONCILED_EVENT)
                .count(),
            0
        );
        assert!(
            pr_auto_fix_pushes(&after_mirror, "17").unwrap().is_empty(),
            "divergent mirror refusal must leave push ledger empty"
        );

        // Divergent stale baseRefOid vs live baseRef.target.oid via live GraphQL
        // prBaseRefTip path (as on real GitHub when `main` advances after PR open):
        // - `gh pr view` omits `baseRef` and carries stale `baseRefOid = orig_local_main`;
        // - `gh api graphql` (`prBaseRefTip`) returns live `baseRef.target.oid = live_base`;
        // - A stale mirror + local tracking ref agreeing with stale `baseRefOid` MUST be
        //   REFUSED (leaving pending gate and both ledgers intact);
        // - Only the current origin + local tracking ref agreeing with live
        //   `baseRef.target.oid` is accepted.
        let stale_bare = f._root.path().join("stale-mirror.git");
        git(
            &f.repo,
            &[
                "clone",
                "--bare",
                "-q",
                &orig_bare,
                stale_bare.to_str().unwrap(),
            ],
        );
        let live_work = f._root.path().join("live-base-advance-work");
        git(
            &f.repo,
            &["clone", "-q", &orig_bare, live_work.to_str().unwrap()],
        );
        git(&live_work, &["config", "user.name", "Base"]);
        git(&live_work, &["config", "user.email", "base@example.com"]);
        git(&live_work, &["checkout", "-q", "main"]);
        let live_base = commit_on_head_in_dir(
            &live_work,
            &[("CHANGELOG.txt", Some("unrelated base advance\n"))],
            "advance live main past stale baseRefOid",
        );
        git(&live_work, &["push", "-q", "origin", "main"]);
        assert_ne!(live_base, orig_local_main);

        // Remove `baseRef` from `pr.json` (keeping stale `baseRefOid = orig_local_main`)
        // and have mock `gh` answer `api graphql` with live `baseRef.target.oid = live_base`.
        let mut stale_view_answer: Value = serde_json::from_slice(&orig_answer).unwrap();
        stale_view_answer.as_object_mut().unwrap().remove("baseRef");
        stale_view_answer["baseRefOid"] = json!(orig_local_main);
        std::fs::write(&f.answer, stale_view_answer.to_string()).unwrap();
        let gql_answer = f._root.path().join("pr-base-tip.json");
        std::fs::write(
            &gql_answer,
            json!({
                "data": {
                    "repository": {
                        "pullRequest": {
                            "url": "https://github.com/owner/repository/pull/17",
                            "number": 17,
                            "state": "OPEN",
                            "headRefName": branch,
                            "headRefOid": h2,
                            "baseRefName": "main",
                            "baseRef": { "target": { "oid": live_base } },
                        }
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        let gh_bin = f._root.path().join("bin/gh");
        let gh_calls = f._root.path().join("gh-calls");
        std::fs::write(
            &gh_bin,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n\
                 if [ \"$1 $2 $3\" = \"pr view 17\" ]; then cat '{}'; exit 0; fi\n\
                 if [ \"$1 $2\" = \"api graphql\" ]; then cat '{}'; exit 0; fi\n\
                 exit 99\n",
                gh_calls.display(),
                f.answer.display(),
                gql_answer.display(),
            ),
        )
        .unwrap();

        // Point mirror + local main/origin/main to stale_bare (which agrees with stale
        // baseRefOid = orig_local_main, NOT live baseRef.target.oid = live_base).
        let stale_instead_key = format!("url.{}.insteadOf", stale_bare.display());
        git(&f.repo, &["config", "--unset-all", &spoofed_instead_key]);
        git(&f.repo, &["config", &stale_instead_key, &orig_remote_url]);
        git(
            &f.repo,
            &["update-ref", "refs/heads/main", &orig_local_main],
        );
        git(
            &f.repo,
            &[
                "update-ref",
                "refs/remotes/origin/main",
                &orig_tracking_main,
            ],
        );
        let stale_base_err = run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            json!({
                "id": repair_run_id,
                "source_repair": {
                    "action": "recover",
                    "task_id": f.task,
                    "reconcile_observed_head": h2,
                    "disposition": "stale baseRefOid agreement must refuse",
                }
            }),
        )
        .unwrap_err()
        .to_string();
        assert!(
            stale_base_err.contains("disagrees with forge pull request"),
            "agreeing with stale baseRefOid instead of live baseRef.target.oid must refuse: \
             {stale_base_err}"
        );
        let after_stale = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert!(
            current_completion_hold(TaskStatus::Review, &after_stale)
                .is_some_and(|h| h.matched.contains("pending reassessment")),
            "stale baseRefOid refusal must keep pending gate active"
        );
        assert_eq!(
            after_stale
                .iter()
                .filter(|e| e.event == COMPLETION_HOLD_PENDING_EVENT)
                .count(),
            1
        );
        assert_eq!(
            after_stale
                .iter()
                .filter(|e| e.event == COMPLETION_HOLD_RECONCILED_EVENT)
                .count(),
            0
        );
        assert!(
            pr_auto_fix_pushes(&after_stale, "17").unwrap().is_empty(),
            "stale baseRefOid refusal must leave push ledger empty"
        );

        // Restore legitimate origin + fetch live_base so origin and local tracking ref
        // agree with live baseRef.target.oid = live_base while pr.json baseRefOid stays stale.
        git(&f.repo, &["config", "--unset-all", &stale_instead_key]);
        git(&f.repo, &["config", &orig_instead_key, &orig_remote_url]);
        git(&f.repo, &["fetch", "-q", "origin", "main"]);
        git(&f.repo, &["update-ref", "refs/heads/main", &live_base]);
        git(
            &f.repo,
            &["update-ref", "refs/remotes/origin/main", &live_base],
        );

        // Explicit operator reconciliation against observed H2 and live baseRef.target.oid
        // succeeds even though baseRefOid is stale, and preserves
        // ObservedPublicationOperatorDisposition provenance without minting
        // pr_auto_fix_pushed.
        let reconcile_payload = json!({
            "id": repair_run_id,
            "source_repair": {
                "action": "recover",
                "task_id": f.task,
                "reconcile_observed_head": h2,
                "disposition": "inspected live PR #17 after pre-receipt interruption",
            }
        });
        let reconciled_resp = run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            reconcile_payload.clone(),
        )
        .unwrap();
        assert_eq!(reconciled_resp["base_sha"], live_base, "{reconciled_resp}");
        assert_eq!(reconciled_resp["reconciled"], true, "{reconciled_resp}");
        assert_eq!(
            reconciled_resp["already_settled"], false,
            "{reconciled_resp}"
        );
        assert_eq!(
            reconciled_resp["provenance"], "observed_publication_operator_disposition",
            "{reconciled_resp}"
        );
        assert_eq!(
            reconciled_resp["pr_auto_fix_pushed_recorded"], false,
            "{reconciled_resp}"
        );

        let after_reconcile = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert!(
            pr_auto_fix_pushes(&after_reconcile, "17")
                .unwrap()
                .is_empty(),
            "operator disposition reconciliation must NEVER mint pr_auto_fix_pushed"
        );
        if protected_h2 {
            let concrete = current_completion_hold(TaskStatus::Review, &after_reconcile)
                .expect("protected H2 must settle to concrete CompletionHeld");
            assert_eq!(concrete.rule, "canon-security-paths");
            assert_eq!(concrete.matched, "docs/standards/STD-02.md");
            assert_eq!(concrete.run_id, repair_run_id);
            assert!(
                after_reconcile.iter().rev().any(|e| {
                    e.event == COMPLETION_HELD_EVENT
                        && e.note.as_deref().is_some_and(|n| {
                            n.contains("observed_publication_operator_disposition")
                                && n.contains("pr_auto_fix_pushed=absent")
                                && n.contains(
                                    "inspected live PR #17 after pre-receipt interruption",
                                )
                        })
                }),
                "concrete hold history note must preserve operator disposition provenance"
            );
            assert!(
                task::land_completion_authorized_tasks(&f.runtime)
                    .unwrap()
                    .is_empty(),
                "reconciled protected H2 must still refuse auto-landing"
            );
        } else {
            assert_eq!(
                current_completion_hold(TaskStatus::Review, &after_reconcile),
                None,
                "clean H2 must clear active hold via CompletionHoldReconciled"
            );
            let expected_provenance =
                CompletionHoldReconciliationProvenance::ObservedPublicationOperatorDisposition;
            assert!(
                after_reconcile.iter().any(|e| {
                    e.event == COMPLETION_HOLD_RECONCILED_EVENT
                        && matches!(
                            &e.decision,
                            Some(TaskDecision::CompletionHoldReconciled {
                                run_id,
                                pr_number,
                                head_sha,
                                provenance,
                                reconciled_by: Some(_),
                            }) if run_id == &repair_run_id
                                && pr_number == "17"
                                && head_sha == &h2
                                && *provenance == expected_provenance
                        )
                }),
                "clean H2 reconciliation must preserve ObservedPublicationOperatorDisposition provenance"
            );
            assert!(
                after_reconcile
                    .iter()
                    .any(|e| e.event == COMPLETION_HELD_EVENT),
                "historical completion_held evidence remains preserved"
            );
        }

        // Repeated operator reconciliation is strictly idempotent: already_settled=true,
        // same provenance, zero duplicate events, zero pr_auto_fix_pushed.
        let held_count = after_reconcile
            .iter()
            .filter(|e| e.event == COMPLETION_HELD_EVENT)
            .count();
        let reconciled_count = after_reconcile
            .iter()
            .filter(|e| e.event == COMPLETION_HOLD_RECONCILED_EVENT)
            .count();
        let pending_count = after_reconcile
            .iter()
            .filter(|e| e.event == COMPLETION_HOLD_PENDING_EVENT)
            .count();
        let repeat_resp =
            run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", reconcile_payload).unwrap();
        assert_eq!(repeat_resp["reconciled"], true, "{repeat_resp}");
        assert_eq!(repeat_resp["already_settled"], true, "{repeat_resp}");
        assert_eq!(
            repeat_resp["provenance"], "observed_publication_operator_disposition",
            "{repeat_resp}"
        );
        assert_eq!(
            repeat_resp["pr_auto_fix_pushed_recorded"], false,
            "{repeat_resp}"
        );
        let after_repeat = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert_eq!(
            after_repeat
                .iter()
                .filter(|e| e.event == COMPLETION_HELD_EVENT)
                .count(),
            held_count
        );
        assert_eq!(
            after_repeat
                .iter()
                .filter(|e| e.event == COMPLETION_HOLD_RECONCILED_EVENT)
                .count(),
            reconciled_count
        );
        assert_eq!(
            after_repeat
                .iter()
                .filter(|e| e.event == COMPLETION_HOLD_PENDING_EVENT)
                .count(),
            pending_count
        );
        assert!(
            pr_auto_fix_pushes(&after_repeat, "17").unwrap().is_empty(),
            "repeated reconciliation must never mint pr_auto_fix_pushed"
        );

        // Even after explicit operator reconciliation, replaying landing_push on the
        // stopped run without a pr_auto_fix_pushed receipt still refuses (no duplicate
        // push or attribution) and leaves the settled hold state untouched.
        let post_replay_err = execute_deterministic_action(
            &engine_host,
            "git_push",
            &json!({}),
            &input,
            false,
            &HashMap::new(),
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(
            post_replay_err.contains("push_lease_lost")
                || post_replay_err.contains("terminal run admits no further work"),
            "post-reconciliation replay without push receipt must still refuse: {post_replay_err}"
        );
        let after_post_replay = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert!(
            pr_auto_fix_pushes(&after_post_replay, "17")
                .unwrap()
                .is_empty(),
            "post-reconciliation replay must never fabricate pr_auto_fix_pushed"
        );
        assert_eq!(
            after_post_replay
                .iter()
                .filter(|e| e.event == COMPLETION_HELD_EVENT)
                .count(),
            held_count
        );
        assert_eq!(
            after_post_replay
                .iter()
                .filter(|e| e.event == COMPLETION_HOLD_RECONCILED_EVENT)
                .count(),
            reconciled_count
        );
    }

    // Subcase D: Fresh intent vs proven publication — observed matching remote head H2
    // WITHOUT a proven pr_auto_fix_pushed write must NOT create a pending gate on first
    // admission and must NOT turn intent (even a pre-existing pending gate) into an
    // attributed pr_auto_fix_pushed record.
    {
        let (mut f, _, _) = supported_incident();
        let wt = branch_worktree(&f);
        configure_completion_hold_rules(
            &mut f,
            "[[completion.hold]]\nname = \"canon-security-paths\"\n\
             paths = [\"source.txt\", \"docs/standards/**\"]\n",
        );
        let original_hold = CompletionHold {
            rule: "canon-security-paths".into(),
            field: CompletionHoldField::Paths,
            pattern: "source.txt".into(),
            matched: "source.txt".into(),
            matched_task_id: None,
            run_id: f.source.run_id.clone(),
        };
        seed_completion_hold(&f, &original_hold);
        let admitted =
            run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", rework(&f)).unwrap();
        let repair_run_id = admitted["run_id"].as_str().unwrap().to_string();
        f.wait(&repair_run_id);
        f.start_actions(&repair_run_id);

        let branch = f.branch.clone();
        let h1 = commit_in_dir(
            &wt,
            &branch,
            &[("README.md", Some("clean h1\n"))],
            "source repair clean h1",
        );
        git(&wt, &["push", "--force", "-q", "origin", &branch]);
        record_run_push_checkpoint(&f, &repair_run_id, &branch, &h1);
        set_live_pr_head(&f, &h1);
        let forge = super::escalated_publication::green_forge(&mut f);
        forge.set(&h1, &["help-entrypoint"], &[], &[]);
        run_pr_promote(&f, &repair_run_id, &branch, Some("main"), Some(&h1));

        // Remote is moved to H2 externally (no pr_auto_fix_pushed recorded by this run).
        let h2 = commit_on_head_in_dir(
            &wt,
            &[("docs/standards/STD-02.md", Some("# External push\n"))],
            "unattributed matching head",
        );
        git(&wt, &["push", "-q", "origin", &branch]);
        set_live_pr_head(&f, &h2);
        forge.set(&h2, &["help-entrypoint"], &[], &[]);

        let input = landing_push_input(&f, &wt, &repair_run_id, &branch, &h1, Some(&h2));
        let engine_host = host(&f).with_run_id(&repair_run_id);

        // Fresh call with matching remote head must refuse BEFORE creating any gate or
        // minting pr_auto_fix_pushed.
        let err = execute_deterministic_action(
            &engine_host,
            "git_push",
            &json!({}),
            &input,
            false,
            &HashMap::new(),
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("push_lease_lost"),
            "observed matching remote without proven write must fail with push_lease_lost: {err}"
        );
        let after_fresh = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert_eq!(
            after_fresh
                .iter()
                .filter(|e| e.event == COMPLETION_HOLD_PENDING_EVENT)
                .count(),
            0,
            "lease must be validated before first pending-gate preparation"
        );
        assert!(
            pr_auto_fix_pushes(&after_fresh, "17").unwrap().is_empty(),
            "observed matching remote must never mint pr_auto_fix_pushed"
        );

        // Even with a pre-existing pending gate (intent without proven pr_auto_fix_pushed),
        // replay must STILL refuse and keep the pending gate active (fail closed).
        prepare_landing_push_completion_hold_for_head(&engine_host, &input, &h2).unwrap();
        let err2 = execute_deterministic_action(
            &engine_host,
            "git_push",
            &json!({}),
            &input,
            false,
            &HashMap::new(),
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err2.contains("push_lease_lost"),
            "pending-gate intent alone must not authorize attributed publication: {err2}"
        );
        let after_intent = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert!(
            pr_auto_fix_pushes(&after_intent, "17").unwrap().is_empty(),
            "intent alone must never turn into pr_auto_fix_pushed"
        );
        assert!(
            current_completion_hold(TaskStatus::Review, &after_intent)
                .is_some_and(|h| h.matched.contains("pending reassessment")),
            "pre-existing pending gate must remain fail-closed when push is unproven"
        );
    }

    // Subcase D: Source ref changing across the publication boundary (both before
    // preflight via expected_local_sha mismatch and between gate preparation and
    // writer.push) must refuse without publishing the changed head and stay fail-closed.
    {
        let (mut f, _, _) = supported_incident();
        let wt = branch_worktree(&f);
        configure_completion_hold_rules(
            &mut f,
            "[[completion.hold]]\nname = \"canon-security-paths\"\n\
             paths = [\"source.txt\", \"docs/standards/**\"]\n",
        );
        let original_hold = CompletionHold {
            rule: "canon-security-paths".into(),
            field: CompletionHoldField::Paths,
            pattern: "source.txt".into(),
            matched: "source.txt".into(),
            matched_task_id: None,
            run_id: f.source.run_id.clone(),
        };
        seed_completion_hold(&f, &original_hold);
        let admitted =
            run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", rework(&f)).unwrap();
        let repair_run_id = admitted["run_id"].as_str().unwrap().to_string();
        f.wait(&repair_run_id);
        f.start_actions(&repair_run_id);

        let branch = f.branch.clone();
        let h1 = commit_in_dir(
            &wt,
            &branch,
            &[("README.md", Some("clean h1\n"))],
            "source repair clean h1",
        );
        git(&wt, &["push", "--force", "-q", "origin", &branch]);
        record_run_push_checkpoint(&f, &repair_run_id, &branch, &h1);
        set_live_pr_head(&f, &h1);
        let forge = super::escalated_publication::green_forge(&mut f);
        forge.set(&h1, &["help-entrypoint"], &[], &[]);
        run_pr_promote(&f, &repair_run_id, &branch, Some("main"), Some(&h1));

        let h2 = commit_on_head_in_dir(&wt, &[("README.md", Some("reviewed h2\n"))], "h2");
        let input = landing_push_input(&f, &wt, &repair_run_id, &branch, &h1, Some(&h2));
        let engine_host = host(&f).with_run_id(&repair_run_id);

        // Mutate the local branch to H3 right after preparing the gate (across the
        // publication boundary before writer.push executes).
        let prepare_then_mutate = |pinned: &str| {
            prepare_landing_push_completion_hold_for_head(&engine_host, &input, pinned)?;
            let _h3 = commit_on_head_in_dir(
                &wt,
                &[("docs/standards/STD-02.md", Some("# Unverified race\n"))],
                "unverified head change",
            );
            Ok(())
        };
        let err = push_batch_changes_with_prepare(&engine_host, &input, Some(&prepare_then_mutate))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("no longer matches its validated head"),
            "writer must refuse source ref mutation across boundary, got: {err}"
        );
        let remote_now = git(
            &wt,
            &[
                "ls-remote",
                "--heads",
                "origin",
                &format!("refs/heads/{branch}"),
            ],
        );
        assert!(
            remote_now.starts_with(&h1),
            "unverified H3 must never reach remote; remote={remote_now}"
        );
        let after_race = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert!(
            pr_auto_fix_pushes(&after_race, "17").unwrap().is_empty(),
            "refused boundary race must not record pr_auto_fix_pushed"
        );
        assert!(
            current_completion_hold(TaskStatus::Review, &after_race)
                .is_some_and(|h| h.matched.contains("pending reassessment")),
            "pending gate must stay fail-closed after refused boundary race"
        );

        // Subsequent call with stale expected_local_sha = H2 while branch is at H3 also refuses.
        let err_preflight = execute_deterministic_action(
            &engine_host,
            "git_push",
            &json!({}),
            &input,
            false,
            &HashMap::new(),
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err_preflight.contains("moved from validated head"),
            "expected_local_sha mismatch must refuse before write, got: {err_preflight}"
        );
    }

    // Subcase E: Genuine third-party push moving origin/<branch> to an unrelated commit
    // is still rejected with push_lease_lost.
    {
        let (mut f, _, _) = supported_incident();
        let wt = branch_worktree(&f);
        configure_completion_hold_rules(
            &mut f,
            "[[completion.hold]]\nname = \"canon-security-paths\"\npaths = [\"source.txt\"]\n",
        );
        let admitted =
            run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", rework(&f)).unwrap();
        let repair_run_id = admitted["run_id"].as_str().unwrap().to_string();
        f.wait(&repair_run_id);
        f.start_actions(&repair_run_id);

        let branch = f.branch.clone();
        let h1 = commit_in_dir(
            &wt,
            &branch,
            &[("README.md", Some("h1\n"))],
            "source repair h1",
        );
        git(&wt, &["push", "--force", "-q", "origin", &branch]);
        record_run_push_checkpoint(&f, &repair_run_id, &branch, &h1);
        set_live_pr_head(&f, &h1);
        let forge = super::escalated_publication::green_forge(&mut f);
        forge.set(&h1, &["help-entrypoint"], &[], &[]);
        run_pr_promote(&f, &repair_run_id, &branch, Some("main"), Some(&h1));

        // Third party moves remote to foreign commit; local commits a different H2.
        let foreign =
            commit_on_head_in_dir(&wt, &[("foreign.txt", Some("foreign\n"))], "foreign commit");
        git(&wt, &["push", "-q", "origin", &branch]);
        set_live_pr_head(&f, &foreign);
        forge.set(&foreign, &["help-entrypoint"], &[], &[]);
        git(&wt, &["reset", "--hard", "-q", &h1]);
        let h2 = commit_on_head_in_dir(
            &wt,
            &[("README.md", Some("local h2\n"))],
            "local reviewer h2",
        );

        let input = landing_push_input(&f, &wt, &repair_run_id, &branch, &h1, Some(&h2));
        let err = execute_deterministic_action(
            &host(&f).with_run_id(&repair_run_id),
            "git_push",
            &json!({}),
            &input,
            false,
            &HashMap::new(),
            None,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("push_lease_lost"),
            "foreign remote move must still fail with push_lease_lost, got: {err}"
        );
    }
}

fn stopped_repair_and_cancelled_delivery_authenticate_actual_candidate_or_fail_closed() {
    // Subcase A: Repair fails AFTER successful `push` (publishing H1 touching
    // docs/standards/STD-02.md) and BEFORE pr_open/promote_tasks. Rules only hold
    // docs/standards/** (old H0 only touched source.txt and would NOT match!).
    // Updating task back to review authenticates H1 and holds under repair_run_id.
    {
        let (mut f, _, _) = supported_incident();
        let wt = branch_worktree(&f);
        configure_completion_hold_rules(
            &mut f,
            "[[completion.hold]]\nname = \"canon-security-paths\"\n\
             paths = [\"docs/standards/**\"]\n",
        );
        let original_hold = CompletionHold {
            rule: "canon-security-paths".into(),
            field: CompletionHoldField::Paths,
            pattern: "source.txt".into(),
            matched: "source.txt".into(),
            matched_task_id: None,
            run_id: f.source.run_id.clone(),
        };
        seed_completion_hold(&f, &original_hold);
        let admitted =
            run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", rework(&f)).unwrap();
        let repair_run_id = admitted["run_id"].as_str().unwrap().to_string();
        f.wait(&repair_run_id);
        f.start_actions(&repair_run_id);

        let branch = f.branch.clone();
        let h1 = commit_in_dir(
            &wt,
            &branch,
            &[(
                "docs/standards/STD-02.md",
                Some("# Published before pr_open fail\n"),
            )],
            "published before pr_open fail",
        );
        if let Some(mut st) = read_run_state(f.runtime.stored(), &repair_run_id).unwrap() {
            st.record_pipeline_output("worktree", json!({"job_run_id": repair_run_id}));
            st.record_pipeline_output("sync_base", json!({"base": "main", "head": f.branch}));
            st.record_pipeline_output("push", json!({"local_sha": h1}));
            write_run_state(f.runtime.stored(), &repair_run_id, &st).unwrap();
        }
        let mut run = show_job_run_observed(f.runtime.stored(), &repair_run_id).unwrap();
        run.state = JobRunState::Failed;
        run.pid = None;
        run.finished_at = Some(Utc::now());
        save_run(&f, &run);
        host(&f)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::Blocked),
                    job_run_id: Some(repair_run_id.clone()),
                    status_event: Some("workflow_run_failed".into()),
                    ..Default::default()
                },
            )
            .unwrap();

        // Update mock forge + live gh answer to report live PR #17 at H1.
        set_live_pr_head(&f, &h1);
        let forge = super::escalated_publication::green_forge(&mut f);
        forge.set(&h1, &["help-entrypoint"], &[], &[]);

        // `recover` must refuse because the repair run already published a replacement.
        let recover_err = run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            f.request("recover"),
        )
        .unwrap_err()
        .to_string();
        assert!(
            recover_err.contains("no verified stopped source-repair attempt")
                || recover_err.contains("source"),
            "recover must refuse post-push repair run, got: {recover_err}"
        );

        // Returning the blocked task to review (`--force`) must authenticate H1 and
        // attribute to repair_run_id.
        task::force_update_task_with_identity(
            &f.runtime,
            &f.task,
            TaskUpdateParams {
                status: Some(TaskStatus::Review),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        let hold = current_completion_hold(TaskStatus::Review, &history)
            .expect("published H1 touching protected path must remain held on return to review");
        assert_eq!(hold.rule, "canon-security-paths");
        assert_eq!(hold.matched, "docs/standards/STD-02.md");
        assert_eq!(
            hold.run_id, repair_run_id,
            "hold must bind to repair_run_id, never stale source_run_id"
        );
    }

    // Subcase B: Repair fails after `push` (even for an unprotected H1), but live forge
    // does NOT confirm H1 (mismatch / proof unavailable) -> MUST FAIL CLOSED under
    // repair_run_id rather than clearing against unverified or pre-repair SHA.
    {
        let (mut f, _, _) = supported_incident();
        let wt = branch_worktree(&f);
        configure_completion_hold_rules(
            &mut f,
            "[[completion.hold]]\nname = \"canon-security-paths\"\n\
             paths = [\"docs/standards/**\"]\n",
        );
        let original_hold = CompletionHold {
            rule: "canon-security-paths".into(),
            field: CompletionHoldField::Paths,
            pattern: "source.txt".into(),
            matched: "source.txt".into(),
            matched_task_id: None,
            run_id: f.source.run_id.clone(),
        };
        seed_completion_hold(&f, &original_hold);
        let admitted =
            run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", rework(&f)).unwrap();
        let repair_run_id = admitted["run_id"].as_str().unwrap().to_string();
        f.wait(&repair_run_id);
        f.start_actions(&repair_run_id);

        let branch = f.branch.clone();
        let clean_h1 = commit_in_dir(
            &wt,
            &branch,
            &[("README.md", Some("clean\n"))],
            "clean post-push head",
        );
        if let Some(mut st) = read_run_state(f.runtime.stored(), &repair_run_id).unwrap() {
            st.record_pipeline_output("worktree", json!({"job_run_id": repair_run_id}));
            st.record_pipeline_output("sync_base", json!({"base": "main", "head": f.branch}));
            st.record_pipeline_output("push", json!({"local_sha": clean_h1}));
            write_run_state(f.runtime.stored(), &repair_run_id, &st).unwrap();
        }
        let mut run = show_job_run_observed(f.runtime.stored(), &repair_run_id).unwrap();
        run.state = JobRunState::Failed;
        run.pid = None;
        run.finished_at = Some(Utc::now());
        save_run(&f, &run);
        host(&f)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::Blocked),
                    job_run_id: Some(repair_run_id.clone()),
                    status_event: Some("workflow_run_failed".into()),
                    ..Default::default()
                },
            )
            .unwrap();

        // Live forge still reports stale f.head != clean_h1 (mismatch -> exact proof unavailable).
        task::force_update_task_with_identity(
            &f.runtime,
            &f.task,
            TaskUpdateParams {
                status: Some(TaskStatus::Review),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        let hold = current_completion_hold(TaskStatus::Review, &history)
            .expect("unverified post-push return to review must fail closed");
        assert!(
            hold.matched.contains("unverified published candidate"),
            "expected fail-closed unverified hold, got: {hold:?}"
        );
        assert_eq!(hold.run_id, repair_run_id);
    }

    // Subcase C: Disagreement between observed PR base and locally resolved base
    // (both base-branch-name mismatch and remote-vs-local base commit divergence)
    // must preserve hold / fail closed under repair_run_id even when H1 looks clean.
    for diverge_remote_base_commit in [false, true] {
        let (mut f, _, _) = supported_incident();
        let wt = branch_worktree(&f);
        configure_completion_hold_rules(
            &mut f,
            "[[completion.hold]]\nname = \"canon-security-paths\"\n\
             paths = [\"docs/standards/**\"]\n",
        );
        let original_hold = CompletionHold {
            rule: "canon-security-paths".into(),
            field: CompletionHoldField::Paths,
            pattern: "source.txt".into(),
            matched: "source.txt".into(),
            matched_task_id: None,
            run_id: f.source.run_id.clone(),
        };
        seed_completion_hold(&f, &original_hold);
        let admitted =
            run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", rework(&f)).unwrap();
        let repair_run_id = admitted["run_id"].as_str().unwrap().to_string();
        f.wait(&repair_run_id);
        f.start_actions(&repair_run_id);

        let branch = f.branch.clone();
        let clean_h1 = commit_in_dir(
            &wt,
            &branch,
            &[("README.md", Some("clean against stale local main\n"))],
            "clean post-push head",
        );
        if let Some(mut st) = read_run_state(f.runtime.stored(), &repair_run_id).unwrap() {
            st.record_pipeline_output("worktree", json!({"job_run_id": repair_run_id}));
            st.record_pipeline_output("sync_base", json!({"base": "main", "head": f.branch}));
            st.record_pipeline_output("push", json!({"local_sha": clean_h1}));
            write_run_state(f.runtime.stored(), &repair_run_id, &st).unwrap();
        }
        let mut run = show_job_run_observed(f.runtime.stored(), &repair_run_id).unwrap();
        run.state = JobRunState::Failed;
        run.pid = None;
        run.finished_at = Some(Utc::now());
        save_run(&f, &run);
        host(&f)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::Blocked),
                    job_run_id: Some(repair_run_id.clone()),
                    status_event: Some("workflow_run_failed".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        set_live_pr_head(&f, &clean_h1);

        if diverge_remote_base_commit {
            // Advance origin's refs/heads/main from a separate clone without updating
            // f.repo's refs/remotes/origin/main or refs/heads/main.
            let origin_url = git(&f.repo, &["ls-remote", "--get-url", "origin"]);
            let other = f._root.path().join("other-clone");
            git(
                &f.repo,
                &["clone", "-q", &origin_url, other.to_str().unwrap()],
            );
            git(&other, &["config", "user.name", "Fixture"]);
            git(&other, &["config", "user.email", "fixture@example.com"]);
            git(&other, &["checkout", "-q", "main"]);
            std::fs::write(other.join("base-advance.txt"), "origin base moved\n").unwrap();
            git(&other, &["add", "base-advance.txt"]);
            git(&other, &["commit", "-qm", "advance origin main"]);
            git(&other, &["push", "-q", "origin", "main"]);
        } else {
            // Observed PR base branch disagrees with checkpoint base ("main").
            set_live_pr_base(&f, "release");
        }

        task::force_update_task_with_identity(
            &f.runtime,
            &f.task,
            TaskUpdateParams {
                status: Some(TaskStatus::Review),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        let hold = current_completion_hold(TaskStatus::Review, &history)
            .expect("base disagreement must fail closed and preserve completion_hold");
        assert!(
            hold.matched.contains("unverified published candidate"),
            "expected fail-closed base disagreement hold (diverge={diverge_remote_base_commit}), \
             got: {hold:?}"
        );
        assert_eq!(hold.run_id, repair_run_id);
    }

    // Subcase D: Cancelled post-worktree source_repair with observed merged replacement
    // delivery (`block_on_run_failure.rs`) fetches remote diff evidence OUTSIDE the task
    // write lock (verified via OS flock check inside remote.origin.uploadpack) and
    // evaluates the observed merged commit under repair_run_id.
    {
        let (mut f, _, _) = supported_incident();
        configure_completion_hold_rules(
            &mut f,
            "[[completion.hold]]\nname = \"canon-security-paths\"\n\
             paths = [\"docs/standards/**\"]\n",
        );
        let original_hold = CompletionHold {
            rule: "canon-security-paths".into(),
            field: CompletionHoldField::Paths,
            pattern: "source.txt".into(),
            matched: "source.txt".into(),
            matched_task_id: None,
            run_id: f.source.run_id.clone(),
        };
        seed_completion_hold(&f, &original_hold);
        let admitted =
            run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", rework(&f)).unwrap();
        let repair_run_id = admitted["run_id"].as_str().unwrap().to_string();
        f.wait(&repair_run_id);
        f.start_actions(&repair_run_id);

        // Create the merged replacement commit in a separate clone and push to origin so
        // f.repo does NOT have H1/M locally and MUST run `git fetch` to read the diff.
        let origin_url = git(&f.repo, &["ls-remote", "--get-url", "origin"]);
        let merger = f._root.path().join("merger-clone");
        git(
            &f.repo,
            &["clone", "-q", &origin_url, merger.to_str().unwrap()],
        );
        git(&merger, &["config", "user.name", "Fixture"]);
        git(&merger, &["config", "user.email", "fixture@example.com"]);
        git(&merger, &["checkout", "-q", "-B", "main", "origin/main"]);
        let h1 = commit_in_dir(
            &merger,
            "orbit/repair-merged-candidate",
            &[("docs/standards/STD-02.md", Some("# Merged replacement\n"))],
            "merged replacement commit",
        );
        git(&merger, &["checkout", "-q", "main"]);
        git(
            &merger,
            &[
                "merge",
                "--no-ff",
                "-q",
                "-m",
                "Merge PR #17",
                "orbit/repair-merged-candidate",
            ],
        );
        let merge_commit = git(&merger, &["rev-parse", "HEAD"]);
        git(
            &merger,
            &[
                "push",
                "-q",
                "origin",
                "main",
                "orbit/repair-merged-candidate",
            ],
        );

        // Install a remote.origin.uploadpack wrapper that proves the task bundle's
        // exclusive write lock is NOT held when `git fetch` executes.
        let registry = orbit_store::maintenance::task_registry::TaskRegistryStore::open(
            &orbit_store::maintenance::task_registry::task_registry_path(
                &f.runtime.base().global_root(),
            ),
        )
        .unwrap();
        let bundle = registry
            .canonical_task_bundle_path(&f.runtime.base().workspace_id().unwrap(), &f.task)
            .unwrap();
        let target = orbit_store::test_support::bundle_lock_target(&bundle);
        let lock_name = target.file_name().unwrap().to_str().unwrap();
        let lock_file = target.with_file_name(format!(".{lock_name}.lock"));
        let probe_log = f._root.path().join("uploadpack-probe.log");
        let probe_script = f._root.path().join("uploadpack-probe.sh");
        std::fs::write(
            &probe_script,
            format!(
                "#!/bin/sh\n\
                 PATH=\"$PATH:/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin\"\n\
                 export PATH\n\
                 if python3 -c 'import fcntl, sys; f=open(sys.argv[1], \"a+\"); \
                 fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)' '{}'; then\n\
                   echo uploadpack_unlocked >> '{}'\n\
                 else\n\
                   echo uploadpack_locked >> '{}'\n\
                   exit 99\n\
                 fi\n\
                 exec git upload-pack \"$@\"\n",
                lock_file.display(),
                probe_log.display(),
                probe_log.display(),
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&probe_script).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&probe_script, perms).unwrap();
        }
        git(
            &f.repo,
            &[
                "remote",
                "set-url",
                "origin",
                &format!("file://{origin_url}"),
            ],
        );
        git(
            &f.repo,
            &[
                "config",
                "remote.origin.uploadpack",
                probe_script.to_str().unwrap(),
            ],
        );

        // Mark post-worktree + pr_open + non-blocking cancellation policy so
        // block_on_run_failure returns the task to review via cancelled_review_update.
        let now = Utc::now();
        host(&f)
            .complete_job_run_step(
                &repair_run_id,
                &JobRunStepParams {
                    step_index: 0,
                    target_type: JobTargetType::Activity,
                    target_id: "worktree".into(),
                    state: JobRunState::Success,
                    started_at: now,
                    finished_at: now,
                    duration_ms: Some(1),
                    exit_code: Some(0),
                    lock_wait_ms: None,
                    agent_response_json: None,
                    error_code: None,
                    error_message: None,
                },
            )
            .unwrap();
        if let Some(mut st) = read_run_state(f.runtime.stored(), &repair_run_id).unwrap() {
            st.record_pipeline_output("worktree", json!({"job_run_id": repair_run_id}));
            st.record_pipeline_output("pr_open", json!({"pr_number": "17"}));
            st.task_cancellation_policy = Some(TaskCancellationPolicy {
                block: false,
                note: "operator cancelled after merge".into(),
                provenance: None,
            });
            write_run_state(f.runtime.stored(), &repair_run_id, &st).unwrap();
        }
        host(&f)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    job_run_id: Some(repair_run_id.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
        let merged_forge = MergedReplacementForge {
            merged: MergedPullRequest {
                pull: ForgePullRequest {
                    number: 17,
                    head_branch: "orbit/repair-merged-candidate".into(),
                    body: format!("Orbit-Task: {}", f.task),
                    author: "orbit-bot".into(),
                },
                url: "https://github.com/owner/repository/pull/17".into(),
                base_branch: "main".into(),
                head_sha: h1,
                merge_commit,
                merged_at: Utc::now(),
            },
        };
        let rt_with_merged =
            orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(merged_forge));

        finalize_job_run_with_reservation_cleanup(
            &rt_with_merged,
            &repair_run_id,
            JobRunState::Cancelled,
            Utc::now(),
            None,
            TaskReservationReleaseReason::RunTerminal,
        )
        .unwrap();

        let probe_output = std::fs::read_to_string(&probe_log)
            .expect("pre-lock fetch must have invoked uploadpack");
        assert!(
            probe_output.contains("uploadpack_unlocked"),
            "git fetch must run outside the task write lock: {probe_output}"
        );
        let task = get_task(&f, &f.task);
        assert_eq!(task.status, TaskStatus::Review);
        let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        let hold = current_completion_hold(task.status, &history)
            .expect("cancelled repair with merged protected delivery must hold on observed diff");
        assert_eq!(hold.rule, "canon-security-paths");
        assert_eq!(hold.matched, "docs/standards/STD-02.md");
        assert_eq!(hold.run_id, repair_run_id);
    }
}

crate::scenario_table!(
    completion_hold_continuity_scenarios,
    orb44948_fresh_pilot_held_review_source_repair_same_protected_paths_and_replay,
    orb44948_changed_paths_reassesses_new_protected_path_cleared_path_and_fail_closed_unreadable,
    cancelled_interrupted_and_failed_source_repair_preserve_hold,
    unheld_review_task_source_repair_stays_unaffected,
    landing_push_pending_gate_survives_interruption_and_reconciles_idempotently,
    stopped_repair_and_cancelled_delivery_authenticate_actual_candidate_or_fail_closed,
);
