//! A completion hold that a source repair carries is dropped only on a
//! changed-files answer from an exact head and an exact base commit. A local or
//! tracking branch ref is never proof that no rule matches.

use orbit_core::adapter::tool_execution::run_tool_as_human;
use orbit_core::app::task::{
    self, FinalRecoveryCompletion, FinalRecoveryRequest, TaskUpdateParams,
};
use orbit_engine::{RunLifecycle, TaskAutomationUpdate, execute_deterministic_action};
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{CompletionHold, CompletionHoldField, current_completion_hold};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;

use super::completion_hold_continuity::{
    branch_worktree, commit_in_dir, commit_on_head_in_dir, configure_completion_hold_rules,
    landing_push_input, record_run_push_checkpoint, seed_completion_hold, set_live_pr_head,
};
use super::inline_publication::{rework, supported_incident};
use super::pre_worktree_recovery::{
    canon_security_hold, seed_completion_hold_and_explicit_hold,
    seed_legacy_pre_worktree_failed_repair,
};
use super::published_owner::{get_task, host};
use super::*;

const SOURCE_RULES: &str =
    "[[completion.hold]]\nname = \"canon-security-paths\"\npaths = [\"source.txt\"]\n";

const GUARDED_RULES: &str =
    "[[completion.hold]]\nname = \"canon-security-paths\"\npaths = [\"guarded.txt\"]\n";

/// Point both base refs at `commit`.
fn set_base_refs(f: &Fixture, commit: &str) {
    for base in ["refs/heads/main", "refs/remotes/origin/main"] {
        git(&f.repo, &["update-ref", base, commit]);
    }
}

fn held_status(f: &Fixture) -> Option<CompletionHold> {
    let task = get_task(f, &f.task);
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    current_completion_hold(task.status, &history).cloned()
}

/// A task held on `rules` whose source repair has started.
fn running_repair(rules: &str, matched: &str) -> (Fixture, CompletionHold, String) {
    let (mut f, _, _) = supported_incident();
    configure_completion_hold_rules(&mut f, rules);
    let hold = CompletionHold {
        rule: "canon-security-paths".into(),
        field: CompletionHoldField::Paths,
        pattern: matched.into(),
        matched: matched.into(),
        matched_task_id: None,
        run_id: f.source.run_id.clone(),
    };
    seed_completion_hold(&f, &hold);
    let admitted = run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", rework(&f)).unwrap();
    let repair = admitted["run_id"].as_str().unwrap().to_string();
    f.start_actions(&repair);
    (f, hold, repair)
}

/// On the branch checked out in `dir`: a base commit that sets `guarded.txt`,
/// a later base commit that changes it, and a head on the later one that puts
/// it back. Against the earlier commit the head leaves the file alone; against
/// the later one, which is what the pull request shows, it changes it.
fn restored_protected_file(dir: &Path, branch: &str) -> (String, String, String) {
    let stale = commit_in_dir(dir, branch, &[("guarded.txt", Some("v0\n"))], "stale base");
    let real = commit_on_head_in_dir(dir, &[("guarded.txt", Some("v1\n"))], "real base");
    let head = commit_on_head_in_dir(
        dir,
        &[
            ("guarded.txt", Some("v0\n")),
            ("README.md", Some("repair\n")),
        ],
        "repair that restores the earlier contents",
    );
    (stale, real, head)
}

fn promote(f: &Fixture, repair: &str, head: &str, base_sha: Option<&str>, no_diff: bool) {
    host(f)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                job_run_id: Some(repair.to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    let mut input = json!({
        "job_run_id": repair,
        "completed_task_ids": [f.task],
        "workspace_path": f.repo,
    });
    if no_diff {
        input["no_diff_expected"] = json!(true);
        input["already_landed_checkpoint"] = json!({});
    } else {
        input["head"] = json!(f.branch);
        input["base"] = json!("main");
        input["base_ref"] = json!("main");
        input["base_sync"] = json!("remote");
        input["published_head_sha"] = json!(head);
        input["pr_number"] = json!("17");
        input["pr_url"] = json!("https://github.com/owner/repository/pull/17");
    }
    if let Some(sha) = base_sha {
        input["base_sha"] = json!(sha);
    }
    execute_deterministic_action(
        &host(f).with_run_id(repair),
        "pr_promote",
        &json!({}),
        &input,
        false,
        &HashMap::new(),
        None,
    )
    .unwrap();
}

/// `recover` restores the prior hold as it was in each branch that restores
/// one, whatever a base ref would say.
fn recover_keeps_the_prior_hold_without_reading_a_base() {
    for case in ["review", "in-progress", "blocked"] {
        let (mut f, _, _) = supported_incident();
        configure_completion_hold_rules(&mut f, SOURCE_RULES);
        let hold = canon_security_hold(&f.source.run_id);
        seed_completion_hold_and_explicit_hold(&f, &hold);
        seed_legacy_pre_worktree_failed_repair(&f, "repair-legacy", 1, case == "review");
        if case == "blocked" {
            host(&f)
                .apply_task_automation_update(
                    &f.task,
                    TaskAutomationUpdate {
                        status: Some(TaskStatus::Blocked),
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        // The base refs now hold the published head: its diff matches no rule.
        set_base_refs(&f, &f.head);

        let recovered = run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            f.request("recover"),
        )
        .unwrap();

        assert_eq!(recovered["status"], "review", "{case}: {recovered}");
        assert_eq!(held_status(&f), Some(hold), "{case}: {recovered}");
    }
}

/// Promotion evaluates the rules on the base commit `sync_base` pinned, and
/// without one it keeps the prior hold.
fn pr_promote_drops_a_carried_hold_only_on_the_pinned_base() {
    // A stale tracking ref hides a protected file that the pinned base shows.
    {
        let (f, _, repair) = running_repair(GUARDED_RULES, "guarded.txt");
        let (stale, real, head) = restored_protected_file(&f.repo, "restored");
        set_base_refs(&f, &stale);
        promote(&f, &repair, &head, Some(&real), false);
        let held = held_status(&f).expect("the pinned base shows the protected file");
        assert_eq!(held.matched, "guarded.txt");
        assert_eq!(held.run_id, repair);
    }
    // No pinned base, and a base ref that already holds the head.
    {
        let (f, hold, repair) = running_repair(SOURCE_RULES, "source.txt");
        set_base_refs(&f, &f.head);
        promote(&f, &repair, &f.head, None, false);
        assert_eq!(held_status(&f), Some(hold));
    }
    // A promotion that publishes nothing has no pair to answer from.
    {
        let (f, hold, repair) = running_repair(SOURCE_RULES, "source.txt");
        task::update_task_as_human(
            &f.runtime,
            &f.task,
            TaskUpdateParams {
                tags: Some(vec!["no-diff-expected".to_string()]),
                ..Default::default()
            },
            "operator".into(),
        )
        .unwrap();
        promote(&f, &repair, &f.head, None, true);
        assert_eq!(held_status(&f), Some(hold));
    }
}

/// The check after a reviewer's push follows the same rule.
fn landing_push_reconciliation_drops_a_carried_hold_only_on_the_pinned_base() {
    for pinned in [false, true] {
        let (mut f, _, repair) = running_repair(GUARDED_RULES, "guarded.txt");
        let wt = branch_worktree(&f);
        let branch = f.branch.clone();
        let (stale, real, h1) = restored_protected_file(&wt, &branch);
        git(&wt, &["push", "--force", "-q", "origin", &branch]);
        record_run_push_checkpoint(&f, &repair, &branch, &h1);
        set_live_pr_head(&f, &h1);
        let forge = super::escalated_publication::green_forge(&mut f);
        forge.set(&h1, &["help-entrypoint"], &[], &[]);
        set_base_refs(&f, &real);
        promote(&f, &repair, &h1, Some(&real), false);
        assert!(held_status(&f).is_some(), "the published head is held");

        let h2 = commit_on_head_in_dir(&wt, &[("notes.md", Some("reviewer\n"))], "reviewer");
        let mut input = landing_push_input(&f, &wt, &repair, &branch, &h1, Some(&h2));
        if pinned {
            input["base_sha"] = json!(real);
        } else {
            input.as_object_mut().unwrap().remove("base_sha");
        }
        set_base_refs(&f, &stale);
        execute_deterministic_action(
            &host(&f).with_run_id(&repair),
            "git_push",
            &json!({}),
            &input,
            false,
            &HashMap::new(),
            None,
        )
        .unwrap();

        let held =
            held_status(&f).unwrap_or_else(|| panic!("pinned={pinned}: the hold was dropped"));
        if pinned {
            assert_eq!(held.matched, "guarded.txt");
        }
    }
}

/// Final recovery reads no changed files, so a repaired task it returns to
/// review keeps its hold.
fn final_recovery_keeps_the_hold_a_repair_carries() {
    let (f, hold, repair) = running_repair(SOURCE_RULES, "source.txt");
    let observed = task::final_recovery_revision(
        f.runtime.stored(),
        &task::get_task(f.runtime.stored(), &f.task).unwrap(),
    )
    .unwrap();
    let decision: Value = json!({
        "decision": "complete_no_diff",
        "evidence_commit": f.base,
        "rationale": "the base already carries the change",
    });

    task::apply_final_recovery(
        &f.runtime,
        &FinalRecoveryRequest {
            task_id: f.task.clone(),
            run_id: repair,
            observed,
            repo_root: f.repo.clone(),
            base_ref: "main".to_string(),
            completion: FinalRecoveryCompletion::Review,
            requeue_bound: Default::default(),
        },
        Some(&decision),
    )
    .unwrap();

    assert_eq!(get_task(&f, &f.task).status, TaskStatus::Review);
    assert_eq!(held_status(&f), Some(hold));
}

/// Rules that read no paths still cannot answer "no match" on a diff that
/// cannot be read. The stopped-repair return, operator reconcile and a
/// cancelled local landing all take their answer from this evaluator.
fn an_unread_diff_is_never_no_match() {
    let (mut f, _, _) = supported_incident();
    configure_completion_hold_rules(
        &mut f,
        "[[completion.hold]]\nname = \"tagged\"\ntags = [\"never-tagged\"]\n",
    );
    let base = f.runtime.base();
    let evaluate = |from: &str| {
        orbit_engine::candidate_commit_completion_hold(
            base.env(),
            base.completion_hold_rules(),
            &get_task(&f, &f.task),
            &f.repo,
            from,
            &f.head,
            &f.source.run_id,
        )
        .unwrap()
    };

    assert_eq!(
        evaluate(&f.base),
        None,
        "a diff that was read matches no rule"
    );
    let unread = evaluate(&"0".repeat(40)).expect("an unread diff is no answer");
    assert!(
        unread.matched.starts_with("changed files unreadable"),
        "got: {unread:?}"
    );
}

crate::scenario_table!(
    carried_hold_evidence_scenarios,
    an_unread_diff_is_never_no_match,
    recover_keeps_the_prior_hold_without_reading_a_base,
    pr_promote_drops_a_carried_hold_only_on_the_pinned_base,
    landing_push_reconciliation_drops_a_carried_hold_only_on_the_pinned_base,
    final_recovery_keeps_the_hold_a_repair_carries,
);
