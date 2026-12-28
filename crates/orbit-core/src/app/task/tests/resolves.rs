//! Private history-read fault seam of the `resolves` side effects: the failure
//! must land exactly between a committed transition into done and its
//! post-commit effects, which no public boundary can time deterministically.

use chrono::Utc;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_store::contract::FrictionAddParams;
use orbit_types::record::{FrictionRecord, FrictionStatus};
use orbit_types::task::{
    FINAL_RECOVERY_COMPLETED_EVENT, FINAL_RECOVERY_DECIDED_EVENT, PullRequestDeliveryEvidence,
    RecordedFinalRecovery, ResolvesSideEffectRecord, ResolvesSideEffectState, TaskDecision,
    TaskHistoryEntry, TaskRelation, TaskRelationType, TaskStatus, pending_resolves_entries,
};
use orbit_types::workflow::RecoveryFault;
use orbit_types::workflow::handoff::{
    EXTERNAL_MERGE_SETTLED_EVENT, ExternalMergeSettlementEvidence,
};
use serde_json::json;

use super::task::{enter_isolated_child, test_runtime};
use crate::adapter::tool_execution::run_tool;
use crate::app::codebase::landed_diff_stats;
use crate::app::task;
use crate::app::task::EngineHostPort;
use crate::app::task::resolve::{FAIL_HISTORY_READ, append_system_history};
use crate::app::task::{TaskAddParams, TaskUpdateParams};
use crate::runtime::Run;
use crate::runtime::stored::friction::WorkspaceFrictions as FrictionStore;

/// The repaired read failure: relation targets stay owed through one failed
/// read, then resolve once with the delivery's own commit and PR, leaving an
/// already-resolved friction alone. IDs quoted only in text resolve nothing,
/// including one an older text scan left owed.
#[test]
fn landing_keeps_every_linked_target_through_a_failed_history_read() {
    if !enter_isolated_child(
        module_path!(),
        "landing_keeps_every_linked_target_through_a_failed_history_read",
    ) {
        return;
    }
    let (_root, runtime) = test_runtime();
    let frictions = FrictionStore::open(
        runtime.stored().sqlite_store().expect("store"),
        runtime.base().workspace_id().expect("workspace id"),
        crate::runtime::data_root(runtime.base()).join("frictions"),
    )
    .expect("friction store");
    let add = |status| {
        frictions
            .add(FrictionAddParams {
                actor: None,
                model: "codex".to_string(),
                title: None,
                body: "Original report".to_string(),
                tags: vec!["tooling".to_string()],
                status,
                during_task: None,
                applicable_workspace_ids: Vec::new(),
                created_at: Utc::now(),
            })
            .expect("add friction")
            .record
    };
    let described = add(FrictionStatus::Open);
    let criterion = add(FrictionStatus::Open);
    let related = add(FrictionStatus::Open);
    let triaged = add(FrictionStatus::Triaged);
    let settled = add(FrictionStatus::Resolved);
    let targets = [&related, &triaged];
    let quoted = [&described, &criterion];
    let show = |record: &FrictionRecord| -> FrictionRecord {
        frictions.show(&record.id).unwrap().unwrap().record
    };

    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Landing resolves its frictions".to_string(),
            description: format!("Background: {}.", described.id),
            acceptance_criteria: vec![format!("Friction {} is resolved.", criterion.id)],
            relations: [&related, &triaged, &settled]
                .map(|record| TaskRelation {
                    relation_type: TaskRelationType::Resolves,
                    target: record.id.clone(),
                    regression: None,
                })
                .to_vec(),
            plan: "1) implement 2) validate".to_string(),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .expect("add task");
    runtime
        .engine_host()
        .apply_task_automation_update(
            &task.id,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Review),
                ..Default::default()
            },
        )
        .expect("to review");
    let commit = "e".repeat(40);
    FAIL_HISTORY_READ.with(|fail| fail.set(true));
    runtime
        .engine_host()
        .apply_task_automation_update(
            &task.id,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Done),
                expected_status: Some(TaskStatus::Review),
                status_note: Some(format!(
                    "completion authorized; delivered by pull request #42 merged as {commit}"
                )),
                ..Default::default()
            },
        )
        .expect("the committed landing survives the failed read");
    assert_eq!(
        task::get_task(runtime.stored(), &task.id).unwrap().status,
        TaskStatus::Done
    );
    for target in targets {
        assert_eq!(
            show(target),
            *target,
            "nothing resolves without its evidence"
        );
    }

    let write = |comment: &str| {
        task::update_task_with_identity(
            &runtime,
            &task.id,
            TaskUpdateParams {
                comment: Some(comment.to_string()),
                ..Default::default()
            },
            Some("codex".to_string()),
            None,
        )
        .expect("write to the done task");
    };
    // A task landed under the retired text scan may still owe a quoted ID.
    append_system_history(
        runtime.stored(),
        &task.id,
        pending_resolves_entries(
            &[TaskRelation {
                relation_type: TaskRelationType::Resolves,
                target: described.id.clone(),
                regression: None,
            }],
            "system",
            Utc::now(),
        ),
    )
    .expect("record the older pending entry");

    write("A later write retries the landing's targets.");
    for target in quoted {
        assert_eq!(show(target), *target, "a quoted ID resolves nothing");
    }
    let history = task::get_task_history(runtime.stored(), &task.id).unwrap();
    assert!(
        history
            .iter()
            .filter_map(ResolvesSideEffectRecord::from_history_entry)
            .any(|record| record.target == described.id
                && record.state == ResolvesSideEffectState::Recovered),
        "{history:?}"
    );
    for target in targets {
        let resolved = show(target);
        assert_eq!(resolved.status, FrictionStatus::Resolved);
        assert_eq!(resolved.resolved_by_task.as_deref(), Some(task.id.as_str()));
        let appended = resolved.body.strip_prefix(&target.body).expect("body kept");
        assert!(
            appended.contains(&format!("commit {commit}; PR #42")),
            "{appended}"
        );
    }
    assert_eq!(show(&settled), settled);

    // Settled: a reopened target stays open, and its body gains nothing twice.
    let resolved_body = show(&related).body;
    run_tool(
        &runtime,
        "orbit.friction.update",
        json!({"id": related.id, "status": "open"}),
    )
    .expect("human reopens target");
    write("A write after settlement resolves nothing.");
    let reopened = show(&related);
    assert_eq!(reopened.status, FrictionStatus::Open);
    assert_eq!(reopened.body, resolved_body);
}

/// Both settlement writers emit this typed transition; its targets retain landing evidence.
#[test]
fn external_merge_resolves_linked_targets_with_landing_evidence() {
    if !enter_isolated_child(
        module_path!(),
        "external_merge_resolves_linked_targets_with_landing_evidence",
    ) {
        return;
    }
    let (_root, runtime) = test_runtime();
    let frictions = FrictionStore::open(
        runtime.stored().sqlite_store().expect("store"),
        runtime.base().workspace_id().expect("workspace id"),
        crate::runtime::data_root(runtime.base()).join("frictions"),
    )
    .expect("friction store");
    let add = |status| {
        frictions
            .add(FrictionAddParams {
                actor: None,
                model: "codex".to_string(),
                title: None,
                body: "Original report".to_string(),
                tags: vec!["tooling".to_string()],
                status,
                during_task: None,
                applicable_workspace_ids: Vec::new(),
                created_at: Utc::now(),
            })
            .expect("add friction")
            .record
    };
    let described = add(FrictionStatus::Open);
    let criterion = add(FrictionStatus::Open);
    let related = add(FrictionStatus::Open);
    let triaged = add(FrictionStatus::Triaged);
    let settled = add(FrictionStatus::Resolved);
    let targets = [&related, &triaged];
    let quoted = [&described, &criterion];
    let show = |record: &FrictionRecord| -> FrictionRecord {
        frictions.show(&record.id).unwrap().unwrap().record
    };

    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Landing resolves its frictions".to_string(),
            description: format!("Background: {}.", described.id),
            acceptance_criteria: vec![format!("Friction {} is resolved.", criterion.id)],
            relations: [&related, &triaged, &settled]
                .map(|record| TaskRelation {
                    relation_type: TaskRelationType::Resolves,
                    target: record.id.clone(),
                    regression: None,
                })
                .to_vec(),
            plan: "1) implement 2) validate".to_string(),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .expect("add task");
    runtime
        .engine_host()
        .apply_task_automation_update(
            &task.id,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Review),
                ..Default::default()
            },
        )
        .expect("to review");
    let commit = "e".repeat(40);
    runtime
        .engine_host()
        .apply_task_automation_update(
            &task.id,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Done),
                expected_status: Some(TaskStatus::Review),
                status_event: Some(EXTERNAL_MERGE_SETTLED_EVENT.into()),
                status_note: Some(format!(
                    "settled from pull request #42, merged into agent-main at \
                     2026-12-19T00:00:00Z as {commit} outside Orbit"
                )),
                status_decision: Some(TaskDecision::ExternalMergeSettled(
                    ExternalMergeSettlementEvidence {
                        pr_number: 42,
                        base_branch: "agent-main".into(),
                        merge_commit: commit.clone(),
                    },
                )),
                ..Default::default()
            },
        )
        .expect("external merge settlement commits");
    assert_eq!(
        task::get_task(runtime.stored(), &task.id).unwrap().status,
        TaskStatus::Done
    );
    let write = |comment: &str| {
        task::update_task_with_identity(
            &runtime,
            &task.id,
            TaskUpdateParams {
                comment: Some(comment.to_string()),
                ..Default::default()
            },
            Some("codex".to_string()),
            None,
        )
        .expect("write to the done task");
    };
    for target in targets {
        let resolved = show(target);
        assert_eq!(resolved.status, FrictionStatus::Resolved);
        assert_eq!(resolved.resolved_by_task.as_deref(), Some(task.id.as_str()));
        let appended = resolved.body.strip_prefix(&target.body).expect("body kept");
        assert!(
            appended.contains(&format!("commit {commit}; PR #42")),
            "{appended}"
        );
    }
    assert_eq!(show(&settled), settled);
    for target in quoted {
        assert_eq!(show(target), *target, "a quoted ID resolves nothing");
    }
    let history = task::get_task_history(runtime.stored(), &task.id).unwrap();
    for target in targets {
        assert!(
            history
                .iter()
                .any(|entry| entry.event == "friction_resolved_on_landing"
                    && entry
                        .note
                        .as_deref()
                        .is_some_and(|note| note.contains(&target.id)
                            && note.contains(&commit)
                            && note.contains("pr=#42"))),
            "{history:?}"
        );
    }

    // Settled: a reopened target stays open, and its body gains nothing twice.
    let resolved_body = show(&related).body;
    run_tool(
        &runtime,
        "orbit.friction.update",
        json!({"id": related.id, "status": "open"}),
    )
    .expect("human reopens target");
    write("A write after settlement resolves nothing.");
    let reopened = show(&related);
    assert_eq!(reopened.status, FrictionStatus::Open);
    assert_eq!(reopened.body, resolved_body);

    assert_typed_pr_and_final_recovery_decisions_without_note(&runtime, &frictions);
}

/// A `PullRequestDelivered` decision with no note resolves linked frictions
/// with landing evidence and records a landing receipt; an empty or
/// abbreviated `merge_commit` yields neither. A `final_recovery_completed`
/// transition reads its commit from the paired `FinalRecovery` decision even
/// without a note.
fn assert_typed_pr_and_final_recovery_decisions_without_note(
    runtime: &Run,
    frictions: &FrictionStore,
) {
    let repo_root = runtime.base().paths().repo_root.clone();
    let repo = git2::Repository::init(&repo_root).expect("init git repo");
    let sig = git2::Signature::now("Orbit Fixture", "fixture@orbit.local").expect("signature");
    let commit_file = |content: &str, message: &str, parents: &[&git2::Commit<'_>]| {
        std::fs::write(repo_root.join("lib.rs"), content).expect("write file");
        let mut index = repo.index().expect("index");
        index.add_path(std::path::Path::new("lib.rs")).expect("add");
        let tree_id = index.write_tree().expect("write tree");
        let tree = repo.find_tree(tree_id).expect("find tree");
        repo.commit(Some("HEAD"), &sig, &sig, message, &tree, parents)
            .expect("commit")
    };
    let base_oid = commit_file("pub fn base() {}\n", "Base", &[]);
    let base_commit = repo.find_commit(base_oid).expect("base commit");
    let commit = commit_file(
        "pub fn base() {}\npub fn landing() {}\n",
        "Land typed PR",
        &[&base_commit],
    )
    .to_string();

    let add_friction = || {
        frictions
            .add(FrictionAddParams {
                actor: None,
                model: "codex".to_string(),
                title: None,
                body: "Original report".to_string(),
                tags: vec!["tooling".to_string()],
                status: FrictionStatus::Open,
                during_task: None,
                applicable_workspace_ids: Vec::new(),
                created_at: Utc::now(),
            })
            .expect("add friction")
            .record
    };
    let show = |record: &FrictionRecord| -> FrictionRecord {
        frictions.show(&record.id).unwrap().unwrap().record
    };
    let add_review_task = |title: &str, friction: &FrictionRecord| {
        let added = task::add_task(
            runtime,
            TaskAddParams {
                title: title.to_string(),
                relations: vec![TaskRelation {
                    relation_type: TaskRelationType::Resolves,
                    target: friction.id.clone(),
                    regression: None,
                }],
                plan: "1) implement 2) validate".to_string(),
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        )
        .expect("add task");
        runtime
            .engine_host()
            .apply_task_automation_update(
                &added.id,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::Review),
                    ..Default::default()
                },
            )
            .expect("to review");
        added.id
    };

    // 1. PullRequestDelivered with full SHA and no note resolves with landing
    // evidence and records a landing receipt.
    let f_valid = add_friction();
    let t_valid = add_review_task("Typed PR without note", &f_valid);
    runtime
        .engine_host()
        .apply_task_automation_update(
            &t_valid,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Done),
                expected_status: Some(TaskStatus::Review),
                status_note: None,
                status_decision: Some(TaskDecision::PullRequestDelivered(
                    PullRequestDeliveryEvidence {
                        pr_number: 42,
                        merge_commit: commit.clone(),
                    },
                )),
                ..Default::default()
            },
        )
        .expect("complete valid typed PR");
    let resolved_valid = show(&f_valid);
    assert_eq!(resolved_valid.status, FrictionStatus::Resolved);
    assert!(
        resolved_valid
            .body
            .contains(&format!("commit {commit}; PR #42")),
        "{}",
        resolved_valid.body
    );
    let history_valid = task::get_task_history(runtime.stored(), &t_valid).unwrap();
    assert!(
        history_valid
            .iter()
            .any(|entry| entry.event == "friction_resolved_on_landing"
                && entry
                    .note
                    .as_deref()
                    .is_some_and(|note| note.contains(&commit) && note.contains("pr=#42"))),
        "{history_valid:?}"
    );

    // 2. Empty and abbreviated merge_commit on PullRequestDelivered give
    // neither landing resolution evidence nor a landing receipt.
    let mut bad_tasks = Vec::new();
    for (title, pr_number, bad_commit) in [
        ("Typed PR empty commit", 43, String::new()),
        ("Typed PR abbreviated commit", 44, commit[..12].to_string()),
    ] {
        let friction = add_friction();
        let task_id = add_review_task(title, &friction);
        runtime
            .engine_host()
            .apply_task_automation_update(
                &task_id,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::Done),
                    expected_status: Some(TaskStatus::Review),
                    status_note: None,
                    status_decision: Some(TaskDecision::PullRequestDelivered(
                        PullRequestDeliveryEvidence {
                            pr_number,
                            merge_commit: bad_commit,
                        },
                    )),
                    ..Default::default()
                },
            )
            .expect("complete bad-commit typed PR");
        let after = show(&friction);
        assert_eq!(
            after.body, friction.body,
            "{title}: must not append landing commit/PR evidence"
        );
        let history = task::get_task_history(runtime.stored(), &task_id).unwrap();
        assert!(
            !history
                .iter()
                .any(|entry| entry.event == "friction_resolved_on_landing"),
            "{title}: must not record friction_resolved_on_landing: {history:?}"
        );
        bad_tasks.push(task_id);
    }

    let stats = landed_diff_stats(runtime.stored(), None).expect("read landed diff stats");
    assert!(
        stats
            .iter()
            .any(|row| row.task_id == t_valid && row.landed_commit == commit),
        "valid PullRequestDelivered without note must record a landing receipt: {stats:?}"
    );
    for bad_id in &bad_tasks {
        assert!(
            stats.iter().all(|row| row.task_id != *bad_id),
            "empty/abbreviated PullRequestDelivered must not record a landing receipt: {stats:?}"
        );
    }

    // 3. Final recovery completion reads its commit from the paired
    // RecordedFinalRecovery::Completed decision even with no note.
    let f_recovery = add_friction();
    let t_recovery = add_review_task("Typed final recovery without note", &f_recovery);
    append_system_history(
        runtime.stored(),
        &t_recovery,
        vec![
            TaskHistoryEntry::new(Utc::now(), "system", FINAL_RECOVERY_DECIDED_EVENT)
                .with_decision(Some(TaskDecision::FinalRecovery {
                    run_id: "jrun-final-rec".into(),
                    decision: "complete_no_diff".into(),
                    outcome: RecordedFinalRecovery::Completed {
                        status: TaskStatus::Done,
                        evidence_commit: commit.clone(),
                    },
                    fault: RecoveryFault::Unknown,
                    fault_evidence: String::new(),
                    fault_judged_by: None,
                })),
        ],
    )
    .expect("record final_recovery_decided");
    runtime
        .engine_host()
        .apply_task_automation_update(
            &t_recovery,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Done),
                expected_status: Some(TaskStatus::Review),
                status_event: Some(FINAL_RECOVERY_COMPLETED_EVENT.into()),
                status_note: None,
                status_decision: Some(TaskDecision::RunTransition {
                    run_id: "jrun-final-rec".into(),
                    failure: None,
                }),
                ..Default::default()
            },
        )
        .expect("complete final recovery");
    let resolved_recovery = show(&f_recovery);
    assert_eq!(resolved_recovery.status, FrictionStatus::Resolved);
    assert!(
        resolved_recovery
            .body
            .contains(&format!("commit {commit}; PR none")),
        "{}",
        resolved_recovery.body
    );
    let history_recovery = task::get_task_history(runtime.stored(), &t_recovery).unwrap();
    assert!(
        history_recovery
            .iter()
            .any(|entry| entry.event == "friction_resolved_on_landing"
                && entry
                    .note
                    .as_deref()
                    .is_some_and(|note| note.contains(&commit) && note.contains("pr=none"))),
        "{history_recovery:?}"
    );
}
