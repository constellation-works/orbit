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
use orbit_engine::{RunLifecycle, TaskAutomationUpdate, execute_deterministic_action};
use orbit_store::contract::{JobRunStepParams, TaskReservationReleaseReason};
use orbit_types::task::{TaskDecision, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    COMPLETION_HELD_EVENT, CompletionHold, CompletionHoldField, JobRunState, JobTargetType,
    current_completion_hold, source_repair_reservations, unresolved_source_repair_completion_hold,
};
use serde_json::{Value, json};
use std::collections::HashMap;

use super::inline_publication::{rework, supported_incident};
use super::published_owner::{get_task, host, save_run};
use super::*;

fn configure_completion_hold_rules(f: &mut Fixture, rules_toml: &str) {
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

fn seed_completion_hold(f: &Fixture, hold: &CompletionHold) {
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
    // Subcase A: Cancelled & interrupted pre-worktree source_repair runs restore review + hold.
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

        let task = get_task(&f, &f.task);
        assert_eq!(
            task.status,
            TaskStatus::Review,
            "pre-worktree {state} must restore review"
        );
        let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert_eq!(
            current_completion_hold(task.status, &history),
            Some(&hold),
            "pre-worktree {state} must restore completion_hold"
        );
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

crate::scenario_table!(
    completion_hold_continuity_scenarios,
    orb44948_fresh_pilot_held_review_source_repair_same_protected_paths_and_replay,
    orb44948_changed_paths_reassesses_new_protected_path_cleared_path_and_fail_closed_unreadable,
    cancelled_interrupted_and_failed_source_repair_preserve_hold,
    unheld_review_task_source_repair_stays_unaffected,
);
