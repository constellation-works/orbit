//! The deterministic blocked-task recheck through its public boundary: a
//! blocked task whose delivery pull request merged outside Orbit settles to
//! `done` without an agent, the recheck records why, and a task whose pull
//! request is still unmerged is left blocked for final recovery. A task whose
//! required checks pass again requeues only when a base-red failure of the
//! pull request's current head caused its current block.

use orbit_common::OrbitError;
use orbit_core::app::task;
use orbit_core::app::task::RecheckKind;
use orbit_core::runtime::task_pr_forge::{
    ForgePullRequest, MergedPullRequest, PullRequestBlockers, TaskPrForge,
};
use orbit_engine::RunLifecycle;
use orbit_engine::{TaskAutomationUpdate, blocked_workflow_failure_update};
use orbit_types::task::{TaskDecision, TaskHistoryEntry};
use orbit_types::workflow::{PR_AUTO_FIX_BASE_RED_EVENT, PrAutoFixBaseRed};
use serde_json::json;
use std::path::Path;
use std::sync::{Arc, Mutex};

use super::recovery_fixture::{Fixture, fixture, fixture_with_config};

/// A forge whose only pull request, #17, is merged (or not) as configured.
struct MergeForge {
    merged: Mutex<Option<MergedPullRequest>>,
}

impl TaskPrForge for MergeForge {
    fn open_pull_requests(&self, _: &Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        Ok(Vec::new())
    }

    fn merged_pull_requests(&self, _: &Path) -> Result<Vec<MergedPullRequest>, OrbitError> {
        Ok(self.merged.lock().unwrap().iter().cloned().collect())
    }

    fn authenticated_login(&self, _: &Path) -> Result<String, OrbitError> {
        Ok("orbit-bot".into())
    }

    fn close_pull_request(&self, _: &Path, _: u64, _: &str) -> Result<(), OrbitError> {
        Ok(())
    }
}

fn merged_delivery(task: &str, base: &str) -> MergedPullRequest {
    MergedPullRequest {
        pull: ForgePullRequest {
            number: 17,
            head_branch: format!("orbit/{task}-0123abcd"),
            body: format!("Delivers {task}."),
            author: "orbit-bot".into(),
        },
        url: "https://github.com/owner/repo/pull/17".into(),
        base_branch: base.into(),
        head_sha: "0123456789abcdef0123456789abcdef01234567".into(),
        merge_commit: "89abcdef0123456789abcdef0123456789abcdef".into(),
        merged_at: chrono::Utc::now(),
    }
}

fn a_blocked_task_whose_pull_request_merged_externally_settles_without_an_agent() {
    let mut fx = fixture();
    let task = fx.task(&[]);
    fx.record_pull_request(&task, 17);
    fx.escalate(&task);

    // Still unmerged: the recheck leaves the task blocked for final recovery.
    let forge = Arc::new(MergeForge {
        merged: Mutex::new(None),
    });
    fx.runtime = orbit_core::runtime::with_task_pr_forge(fx.runtime.clone(), forge.clone());
    assert!(task::recheck_blocked_tasks(&fx.runtime).unwrap().is_empty());
    assert_eq!(fx.status(&task), "blocked");

    // The operator merges the PR outside Orbit.
    *forge.merged.lock().unwrap() = Some(merged_delivery(&task, "main"));
    let settled = task::recheck_blocked_tasks(&fx.runtime).unwrap();
    assert_eq!(settled.len(), 1, "{settled:?}");
    assert_eq!(settled[0].task_id, task);
    assert_eq!(settled[0].kind, RecheckKind::ExternalMerge);
    assert!(
        settled[0].why.contains("#17") && settled[0].why.contains("89abcdef"),
        "{}",
        settled[0].why
    );
    assert_eq!(fx.status(&task), "done");

    // The settlement records why in history, once.
    let history = task::get_task_history(fx.runtime.stored(), &task).unwrap();
    let rechecked = history
        .iter()
        .filter(|entry| entry.event == "blocked_task_rechecked")
        .collect::<Vec<_>>();
    assert_eq!(rechecked.len(), 1, "{history:?}");
    let note = rechecked[0].note.as_deref().unwrap();
    assert!(
        note.starts_with("kind=external_merge why=") && note.contains("#17"),
        "{note}"
    );

    // Nothing is left to settle.
    assert!(task::recheck_blocked_tasks(&fx.runtime).unwrap().is_empty());
}

const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

/// A forge whose only pull request, #17, is open at `head` with its required
/// check `CI` passing.
struct GreenForge {
    head: String,
}

impl TaskPrForge for GreenForge {
    fn open_pull_requests(&self, _: &Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        Ok(Vec::new())
    }

    fn pull_request_blockers(
        &self,
        _: &Path,
        number: u64,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        Ok((number == 17).then(|| PullRequestBlockers {
            pull: ForgePullRequest {
                number,
                head_branch: "orbit/fixture".into(),
                body: String::new(),
                author: "orbit-bot".into(),
            },
            head_sha: self.head.clone(),
            conflicting: false,
            passed_required_checks: vec!["CI".into()],
            ..PullRequestBlockers::default()
        }))
    }

    fn authenticated_login(&self, _: &Path) -> Result<String, OrbitError> {
        Ok("orbit-bot".into())
    }

    fn close_pull_request(&self, _: &Path, _: u64, _: &str) -> Result<(), OrbitError> {
        Ok(())
    }
}

/// Persisted representations the blocked recheck must continue to open.
#[derive(Clone, Copy, Debug)]
enum BaseRedStorage {
    Typed,
    LegacyRich,
    LegacyMinimal,
}

const BASE_RED_STORAGE: [BaseRedStorage; 3] = [
    BaseRedStorage::Typed,
    BaseRedStorage::LegacyRich,
    BaseRedStorage::LegacyMinimal,
];

/// Record `head`'s failure as inherited from the base, as the auto-fix poll
/// does while a run is watching the pull request.
fn record_base_red(fx: &Fixture, task: &str, head: &str, storage: BaseRedStorage) {
    let (note, decision) = match storage {
        BaseRedStorage::Typed => (
            // The note asserts the opposite head: only the decision owns it.
            json!({"failed_head": if head == HEAD { "other-head" } else { HEAD }, "reason": "base_red"}),
            Some(TaskDecision::PrAutoFixBaseRed(
                PrAutoFixBaseRed::for_failed_head(head.into(), "base_red".into()),
            )),
        ),
        BaseRedStorage::LegacyRich => (
            json!({"failed_head": head, "landed_base": "base-tip", "base_branch": "agent-main",
                "source": "latest_push", "path": "known_red_base", "checks": [{"base_commit": "base-tip"}]}),
            None,
        ),
        BaseRedStorage::LegacyMinimal => (json!({"failed_head": head, "reason": "base_red"}), None),
    };
    RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(&fx.runtime),
        task,
        TaskAutomationUpdate {
            append_history: vec![TaskHistoryEntry {
                actor: None,
                at: chrono::Utc::now(),
                by: "system".into(),
                event: PR_AUTO_FIX_BASE_RED_EVENT.into(),
                note: Some(note.to_string()),
                from_status: None,
                to_status: None,
                operation_id: None,
                decision,
                surface: None,
                caller: None,
            }],
            ..Default::default()
        },
    )
    .unwrap();
}

/// A run of `task` that blocks it as a failed run does, after recording a
/// base-red failure for `base_red_head` when given.
fn run_blocks(fx: &Fixture, task: &str, base_red_head: Option<&str>, storage: BaseRedStorage) {
    fx.update(json!({"id": task, "status": "in_progress"}));
    if let Some(head) = base_red_head {
        record_base_red(fx, task, head, storage);
    }
    RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(&fx.runtime),
        task,
        blocked_workflow_failure_update(
            "task_delivery_pipeline",
            "jrun-fixture-1",
            Some("delivery_base_checks_pending"),
            Some("required checks also fail on the base"),
        ),
    )
    .unwrap();
    assert_eq!(fx.status(task), "blocked");
}

fn green_fixture(head: &str) -> Fixture {
    let mut fx = fixture();
    fx.runtime = orbit_core::runtime::with_task_pr_forge(
        fx.runtime.clone(),
        Arc::new(GreenForge {
            head: head.to_string(),
        }),
    );
    fx
}

fn a_base_red_block_on_the_current_head_requeues_once_the_checks_pass() {
    for storage in BASE_RED_STORAGE {
        let fx = green_fixture(HEAD);
        let task = fx.task(&[]);
        fx.record_pull_request(&task, 17);
        run_blocks(&fx, &task, Some(HEAD), storage);

        let before = task::get_task_history(fx.runtime.stored(), &task).unwrap();
        let held = before
            .iter()
            .find(|entry| entry.event == PR_AUTO_FIX_BASE_RED_EVENT)
            .unwrap();
        assert_eq!(
            PrAutoFixBaseRed::from_entry(held).unwrap().failed_head,
            HEAD,
            "{storage:?}"
        );
        let settled = task::recheck_blocked_tasks(&fx.runtime).unwrap();
        assert_eq!(settled.len(), 1, "{settled:?}");
        assert_eq!(settled[0].kind, RecheckKind::ChecksGreen);
        assert_eq!(fx.status(&task), "backlog");
        let history = task::get_task_history(fx.runtime.stored(), &task).unwrap();
        let retained = history
            .iter()
            .find(|entry| entry.event == PR_AUTO_FIX_BASE_RED_EVENT)
            .unwrap();
        assert_eq!(
            retained.note, held.note,
            "{storage:?}: recheck preserves persisted legacy bytes"
        );
        assert_eq!(retained.decision, held.decision);
        assert!(
            history
                .iter()
                .any(|entry| entry.event == "blocked_task_rechecked"
                    && entry
                        .note
                        .as_deref()
                        .is_some_and(|note| note.starts_with("kind=checks_green"))),
            "{history:?}"
        );
    }
}

fn a_block_that_base_red_history_did_not_cause_stays_blocked_with_green_checks() {
    for storage in BASE_RED_STORAGE {
        // Base-red evidence from an earlier run, then a block for another reason.
        let fx = green_fixture(HEAD);
        let earlier = fx.task(&[]);
        fx.record_pull_request(&earlier, 17);
        run_blocks(&fx, &earlier, Some(HEAD), storage);
        fx.update(json!({"id": earlier, "status": "backlog"}));
        run_blocks(&fx, &earlier, None, storage);

        // Base-red evidence for a head the pull request has since left.
        let moved = fx.task(&[]);
        fx.record_pull_request(&moved, 17);
        run_blocks(
            &fx,
            &moved,
            Some("fedcba9876543210fedcba9876543210fedcba98"),
            storage,
        );

        // Base-red evidence from an earlier run, then a final-recovery escalation.
        let escalated = fx.task(&[]);
        fx.record_pull_request(&escalated, 17);
        run_blocks(&fx, &escalated, Some(HEAD), storage);
        fx.update(json!({"id": escalated, "status": "backlog"}));
        fx.escalate(&escalated);

        assert!(task::recheck_blocked_tasks(&fx.runtime).unwrap().is_empty());
        for task in [&earlier, &moved, &escalated] {
            assert_eq!(fx.status(task), "blocked", "{task}");
        }
    }
}

fn superseded_delivery_attempts_are_archived_before_recovery() {
    use orbit_core::app::task::{TaskAddOptions, TaskAddParams};
    use orbit_types::workflow::automation::{
        AcceptedCoverage, AutomationState, BatchAttempt, BatchState, CoverageBatch, CoverageClass,
        SourceRevision, attempt_action_key,
    };

    for case in [
        "backoff",
        "minted",
        "receipt",
        "receipt_with_gap",
        "current",
        "exhausted",
    ] {
        let mut fx = fixture_with_config(
            r#"
[workflow]
default_crew = "implementer"
[workflow.purpose_crews]
final_recovery = ["implementer"]
[crews.implementer]
model = "implementer-model"
provider = "codex"
backend = "cli"
"#,
        );
        fx.runtime = orbit_core::runtime::with_automation_machine_identity(
            fx.runtime.clone(),
            Some("fixture-machine".into()),
        );
        let batch_id = format!("batch-{case}");
        let old_attempt = if case == "receipt_with_gap" { 2 } else { 1 };
        let key = attempt_action_key(&batch_id, old_attempt);
        let (old, _) = task::add_task_with_options(
            &fx.runtime,
            TaskAddParams {
                title: "Delivery automation attempt".into(),
                tags: vec!["auto-task:fixture".into()],
                system_created: true,
                ..Default::default()
            },
            TaskAddOptions {
                action_key: Some(&key),
                ..Default::default()
            },
        )
        .unwrap();
        fx.update(json!({"id": old.id, "plan": "Do the review."}));
        fx.update(json!({"id": old.id, "status": "backlog"}));
        run_blocks(&fx, &old.id, None, BaseRedStorage::Typed);
        let consumer =
            orbit_core::app::automation::consumer_key(fx.runtime.stored(), "auto-task", "fixture")
                .unwrap();
        let rev = SourceRevision {
            commit: "base".into(),
            tree: "tree".into(),
        };
        let now = chrono::Utc::now();
        let current = matches!(case, "current" | "exhausted");
        let attempt = BatchAttempt {
            batch: CoverageBatch {
                schema_version: 1,
                id: batch_id.clone(),
                consumer: consumer.clone(),
                epoch: "epoch".into(),
                repository: "repo".into(),
                branch: "main".into(),
                coverage: CoverageClass::LandedCodeReviewV1,
                from_exclusive: rev.clone(),
                through_inclusive: rev.clone(),
                commits: vec![],
                deliveries: vec![],
                exclusions: vec![],
                created_at: now,
                max_attempts: 2,
                retry_until: now + chrono::Duration::hours(1),
                security: None,
            },
            input_digest: "digest".into(),
            attempt: if current { 1 } else { 2 },
            action_key: attempt_action_key(&batch_id, if current { 1 } else { 2 }),
            action_id: if current {
                Some(old.id.clone())
            } else if case == "minted" {
                Some("retry-task".into())
            } else {
                None
            },
            state: if case == "exhausted" {
                BatchState::Exhausted
            } else if case == "minted" {
                BatchState::Admitted
            } else {
                BatchState::Claimed
            },
            reason: None,
            retry_after: Some(now + chrono::Duration::minutes(5)),
            reissue: None,
        };
        let state = AutomationState {
            members: None,
            consumer: consumer.clone(),
            epoch: "epoch".into(),
            trigger: None,
            repository: "repo".into(),
            branch: "main".into(),
            generation: 0,
            baseline: rev.clone(),
            observed: rev.clone(),
            covered: rev,
            pending_commits: vec![],
            pending: vec![],
            waived: vec![],
            excluded: vec![],
            unresolved: Default::default(),
            associations: Default::default(),
            lookup_retries: Default::default(),
            risk_classifications: Default::default(),
            security_lookahead: None,
            active: if matches!(case, "receipt" | "receipt_with_gap") {
                None
            } else {
                Some(attempt)
            },
            stall: None,
        };
        let retry_id = if matches!(case, "receipt" | "receipt_with_gap") {
            let key2 =
                attempt_action_key(&batch_id, if case == "receipt_with_gap" { 3 } else { 2 });
            let (retry, _) = task::add_task_with_options(
                &fx.runtime,
                TaskAddParams {
                    title: "Retry".into(),
                    system_created: true,
                    ..Default::default()
                },
                TaskAddOptions {
                    action_key: Some(&key2),
                    ..Default::default()
                },
            )
            .unwrap();
            Some(retry.id)
        } else {
            None
        };
        let store = fx.runtime.stored().sqlite_store().unwrap();
        store
            .write(|tx| {
                tx.automation().insert_state(&state)?;
                if let Some(retry_id) = &retry_id {
                    // Older receipts must remain discoverable beyond the first page.
                    for index in 0..101 {
                        tx.automation().insert_receipt(
                            &state,
                            &AcceptedCoverage {
                                batch_id: format!("unrelated-{index}"),
                                action_id: "other".into(),
                                input_digest: "digest".into(),
                                evidence_digest: "digest".into(),
                                evidence: vec![],
                                evidence_reference: "fixture".into(),
                                submitted_by: "fixture".into(),
                                accepted_at: now + chrono::Duration::seconds(index + 1),
                            },
                        )?;
                    }
                    tx.automation().insert_receipt(
                        &state,
                        &AcceptedCoverage {
                            batch_id: batch_id.clone(),
                            action_id: retry_id.clone(),
                            input_digest: "digest".into(),
                            evidence_digest: "digest".into(),
                            evidence: vec![],
                            evidence_reference: "fixture".into(),
                            submitted_by: "fixture".into(),
                            accepted_at: now,
                        },
                    )?;
                }
                Ok(())
            })
            .unwrap();
        let settled = if case == "backoff" {
            let tick = task::run_blocked_task_recovery_tick(&fx.runtime, now).unwrap();
            assert!(tick.skipped.is_none());
            assert!(tick.dispatched.is_empty());
            tick.rechecked
        } else {
            task::recheck_blocked_tasks(&fx.runtime).unwrap()
        };
        if current {
            assert_eq!(fx.status(&old.id), "blocked", "{case}");
            assert!(settled.is_empty(), "{case}: {settled:?}");
        } else {
            assert_eq!(fx.status(&old.id), "archived", "{case}");
            assert_eq!(settled[0].kind, RecheckKind::SupersededAutomationAttempt);
            let history = task::get_task_history(fx.runtime.stored(), &old.id).unwrap();
            assert!(history.iter().any(|entry| {
                entry.event == "blocked_task_rechecked"
                    && entry
                        .note
                        .as_deref()
                        .is_some_and(|note| note.contains("kind=superseded_automation_attempt"))
            }));
        }
    }
}

crate::scenario_table!(
    mutable_scenarios,
    superseded_delivery_attempts_are_archived_before_recovery,
    a_blocked_task_whose_pull_request_merged_externally_settles_without_an_agent,
    a_base_red_block_on_the_current_head_requeues_once_the_checks_pass,
    a_block_that_base_red_history_did_not_cause_stays_blocked_with_green_checks,
);
