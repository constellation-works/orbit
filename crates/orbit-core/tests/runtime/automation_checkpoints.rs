use chrono::{DateTime, Utc};
use orbit_common::{process, test_env};
use orbit_store::Store;
use orbit_types::workflow::automation::recovery::{
    AutomationStall, CoverageDebt, RecoveryRecord, ResetRecord,
};
use orbit_types::workflow::automation::{
    AutomationState, BatchAttempt, BatchState, BatchWaiver, CoverageBatch, CoverageClass,
    Delivery as AutomationDelivery, DeliveryTrigger, SourceRevision,
};
use std::process::Command;

//  Automation checkpoints through public composition, a separate store area
//  from task admission and readiness. Mutable fixtures run in isolated children.

fn automation_isolated(test: &str) -> bool {
    const MARKER: &str = "ORBIT_TEST_AUTOMATION_STORE_CHILD";
    if std::env::var(MARKER).as_deref() == Ok(test) {
        return false;
    }
    let home = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    test_env::clear_inherited_authority(|key| {
        command.env_remove(key);
    });
    command
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(MARKER, test)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .current_dir(home.path());
    let output =
        process::run_bounded_capped(&mut command, test_env::CHILD_TEST_DEADLINE, 64 * 1024)
            .expect("run isolated automation fixture");
    test_env::assert_child_test_passed(test, output.status, output.stdout, output.stderr);
    true
}

fn now() -> DateTime<Utc> {
    "2026-01-01T00:00:00Z".parse().unwrap()
}

#[derive(Clone, Copy, Debug)]
enum Write {
    Commit,
    Recover,
    Stall,
    Reset,
    Waive,
}

fn baseline() -> AutomationState {
    let revision = SourceRevision {
        commit: "base".into(),
        tree: "base-tree".into(),
    };
    AutomationState {
        members: None,
        consumer: "fixture/legacy".into(),
        epoch: "epoch".into(),
        trigger: Some(DeliveryTrigger {
            owner_machine: None,
            branch: "fixture-branch".into(),
            threshold: 1,
            max_wait_minutes: 10,
            coverage: CoverageClass::LandedCodeReviewV1,
            max_items: 1,
            retries: 0,
            security_policy: None,
        }),
        repository: "fixture-repo".into(),
        branch: "fixture-branch".into(),
        generation: 0,
        baseline: revision.clone(),
        observed: revision.clone(),
        covered: revision,
        pending_commits: vec![],
        pending: vec![],
        waived: vec![],
        excluded: vec![],
        unresolved: Default::default(),
        associations: Default::default(),
        lookup_retries: Default::default(),
        risk_classifications: Default::default(),
        security_lookahead: None,
        active: None,
        stall: None,
    }
}

fn failed_batch(state: &mut AutomationState) {
    let after = SourceRevision {
        commit: "landing".into(),
        tree: "landing-tree".into(),
    };
    let delivery = AutomationDelivery {
        key: "delivery".into(),
        repository: state.repository.clone(),
        branch: state.branch.clone(),
        before: state.baseline.clone(),
        after: after.clone(),
        commits: vec![after.commit.clone()],
        task_ids: vec![],
        unattributed: None,
        evidence_reference: "fixture-evidence".into(),
        evidence_digest: "fixture-digest".into(),
        landed_at: now(),
    };
    state.pending_commits = delivery.commits.clone();
    state.pending = vec![delivery.clone()];
    state.observed = after.clone();
    state.active = Some(BatchAttempt {
        batch: CoverageBatch {
            schema_version: 1,
            id: "batch".into(),
            consumer: state.consumer.clone(),
            epoch: state.epoch.clone(),
            repository: state.repository.clone(),
            branch: state.branch.clone(),
            coverage: CoverageClass::LandedCodeReviewV1,
            from_exclusive: state.baseline.clone(),
            through_inclusive: after,
            commits: delivery.commits.clone(),
            deliveries: vec![delivery],
            exclusions: vec![],
            created_at: now(),
            max_attempts: 1,
            retry_until: now(),
            security: None,
        },
        input_digest: "input-digest".into(),
        attempt: 1,
        action_key: "action-key".into(),
        action_id: Some("action".into()),
        state: BatchState::Failed,
        reason: Some("fixture-failure".into()),
        retry_after: None,
        reissue: None,
    });
}

fn next_state(previous: &AutomationState, write: Write) -> AutomationState {
    let mut next = previous.clone();
    next.generation += 1;
    match write {
        Write::Recover => next.epoch = "adopted-epoch".into(),
        Write::Stall => {
            next.stall = Some(AutomationStall {
                reason: "fixture-stall".into(),
                since: now(),
                escalated_at: None,
                friction_id: None,
                divergence: None,
                crew_hold: None,
            });
        }
        Write::Waive => {
            next.active = None;
            next.waived.append(&mut next.pending);
        }
        Write::Commit | Write::Reset => {}
    }
    next
}

fn recovery(previous: &AutomationState, next: &AutomationState, write: Write) -> RecoveryRecord {
    RecoveryRecord {
        consumer: previous.consumer.clone(),
        previous_epoch: previous.epoch.clone(),
        epoch: next.epoch.clone(),
        previous_trigger: previous.trigger.clone(),
        trigger: next.trigger.clone(),
        adopted_settings: matches!(write, Write::Recover),
        reissued: None,
        replayed_history: None,
        reset: matches!(write, Write::Reset).then(|| ResetRecord {
            previous_generation: previous.generation,
            forgotten: CoverageDebt {
                baseline: previous.baseline.clone(),
                covered: previous.covered.clone(),
                observed: previous.observed.clone(),
                pending_deliveries: previous.pending.len(),
                pending_commits: previous.pending_commits.len(),
                unresolved: previous.unresolved.len(),
                waived: previous.waived.len(),
                excluded: previous.excluded.len(),
                receipts: 0,
            },
            abandoned_action: None,
            baseline: previous.baseline.clone(),
            released_refs: vec![],
            cleared_stall: previous.stall.clone(),
        }),
        friction_id: None,
        reason: "authorized fixture recovery".into(),
        by: "fixture-operator".into(),
        at: now(),
    }
}

fn apply(store: &Store, previous: &AutomationState, write: Write) -> bool {
    let next = next_state(previous, write);
    match write {
        Write::Commit => {
            store.write(|tx| orbit_automation::checkpoint::commit_state(tx, previous, &next, None))
        }
        Write::Recover => store.write(|tx| {
            orbit_automation::checkpoint::recover(
                tx,
                previous,
                &next,
                &recovery(previous, &next, write),
            )
        }),
        Write::Stall => store.write(|tx| orbit_automation::checkpoint::stall(tx, previous, &next)),
        Write::Reset => store.write(|tx| {
            orbit_automation::checkpoint::reset(tx, previous, &recovery(previous, previous, write))
        }),
        Write::Waive => store.write(|tx| {
            orbit_automation::checkpoint::waive(
                tx,
                previous,
                &next,
                &BatchWaiver {
                    batch_id: previous.active.as_ref().unwrap().batch.id.clone(),
                    reason: "authorized fixture waiver".into(),
                    by: "fixture-operator".into(),
                    at: now(),
                },
            )
        }),
    }
    .unwrap()
}

#[test]
fn consumer_writes_accept_legacy_json_and_refuse_stale_snapshots() {
    if automation_isolated(
        "automation_checkpoints::consumer_writes_accept_legacy_json_and_refuse_stale_snapshots",
    ) {
        return;
    }
    // One store serves every row: opening applies the whole migration
    // registry, and each row starts from the tables the writes touch emptied.
    let base = Store::open_in_memory().unwrap();
    let store = base.clone();
    for missing in [
        "excluded",
        "waived",
        "associations",
        "lookup_retries",
        "trigger.retries",
        "formatting",
        "field_order",
    ] {
        for write in [
            Write::Commit,
            Write::Recover,
            Write::Stall,
            Write::Reset,
            Write::Waive,
        ] {
            base.connection()
                .lock()
                .unwrap()
                .execute_batch(
                    "DELETE FROM automation_consumers;
                     DELETE FROM automation_recoveries;
                     DELETE FROM automation_waivers;
                     DELETE FROM automation_coverage;",
                )
                .unwrap();
            let mut expected = baseline();
            if matches!(write, Write::Waive) {
                failed_batch(&mut expected);
            }
            let mut json = serde_json::to_value(&expected).unwrap();
            match missing {
                "trigger.retries" => {
                    json["trigger"].as_object_mut().unwrap().remove("retries");
                }
                "formatting" | "field_order" => {}
                key => {
                    json.as_object_mut().unwrap().remove(key);
                }
            }
            // Reverse the stored key order explicitly: the workspace preserves
            // insertion order in JSON objects. The order-only control uses
            // compact JSON; the other cases also exercise pretty printing.
            let object = json.as_object_mut().unwrap();
            *object = std::mem::take(object).into_iter().rev().collect();
            let raw = if missing == "field_order" {
                serde_json::to_string(&json).unwrap()
            } else {
                serde_json::to_string_pretty(&json).unwrap()
            };
            base.connection()
                .lock()
                .unwrap()
                .execute(
                    "INSERT INTO automation_consumers VALUES (?1,?2,?3)",
                    rusqlite::params![expected.consumer, expected.generation, raw],
                )
                .unwrap();
            let previous = store
                .read()
                .and_then(|snapshot| snapshot.automation().state(&expected.consumer))
                .unwrap()
                .unwrap();
            assert_eq!(previous, expected, "{missing}: legacy snapshot decodes");

            let mut altered = previous.clone();
            altered.repository = "other-repository".into();
            assert!(
                !apply(&store, &altered, write),
                "{missing}/{write:?}: same generation does not authorize an altered snapshot"
            );
            assert_eq!(
                store
                    .read()
                    .and_then(|snapshot| snapshot.automation().state(&previous.consumer))
                    .unwrap(),
                Some(previous.clone())
            );
            assert!(
                store
                    .read()
                    .and_then(|snapshot| snapshot.automation().recoveries(&previous.consumer, 10))
                    .unwrap()
                    .is_empty()
            );
            assert!(
                store
                    .read()
                    .and_then(|snapshot| snapshot.automation().waivers(&previous.consumer, 10))
                    .unwrap()
                    .is_empty()
            );

            assert!(
                apply(&store, &previous, write),
                "{missing}/{write:?}: legacy checkpoint must advance"
            );
            let persisted = store
                .read()
                .and_then(|snapshot| snapshot.automation().state(&previous.consumer))
                .unwrap();
            if matches!(write, Write::Reset) {
                assert!(persisted.is_none());
            } else {
                assert_eq!(persisted, Some(next_state(&previous, write)));
            }
            assert!(
                !apply(&store, &previous, write),
                "{missing}/{write:?}: stale writer must change nothing"
            );
            assert_eq!(
                store
                    .read()
                    .and_then(|snapshot| snapshot.automation().state(&previous.consumer))
                    .unwrap(),
                persisted
            );
            let records = store
                .read()
                .and_then(|snapshot| snapshot.automation().recoveries(&previous.consumer, 10))
                .unwrap();
            let waivers = store
                .read()
                .and_then(|snapshot| snapshot.automation().waivers(&previous.consumer, 10))
                .unwrap();
            match write {
                Write::Recover => assert_eq!(
                    records,
                    vec![recovery(&previous, &next_state(&previous, write), write)]
                ),
                Write::Reset => {
                    assert_eq!(records, vec![recovery(&previous, &previous, write)]);
                    let mut replacement = baseline();
                    replacement.epoch = "replacement-epoch".into();
                    assert!(
                        store
                            .write(|tx| orbit_automation::checkpoint::initialize(tx, &replacement))
                            .unwrap()
                    );
                    assert!(
                        !apply(&store, &previous, write),
                        "a reset must not delete a new incarnation at the same generation"
                    );
                    assert_eq!(
                        store
                            .read()
                            .and_then(|snapshot| snapshot.automation().state(&previous.consumer))
                            .unwrap(),
                        Some(replacement)
                    );
                    assert_eq!(
                        store
                            .read()
                            .and_then(|snapshot| snapshot
                                .automation()
                                .recoveries(&previous.consumer, 10))
                            .unwrap(),
                        records
                    );
                }
                Write::Waive => {
                    assert_eq!(waivers.len(), 1);
                    assert_eq!(
                        waivers[0].batch_id,
                        previous.active.as_ref().unwrap().batch.id
                    );
                }
                Write::Commit | Write::Stall => assert!(records.is_empty() && waivers.is_empty()),
            }
        }
    }
}

/// Real-Git integration test at the public `evaluate_auto_task` boundary:
/// proves manual/unattributed commits, real `git mv` renames into and out of
/// trust boundaries, low-risk controls, and minted security-review task scope.
#[test]
fn scoped_security_review_evaluate_auto_task_real_git_fixture() {
    if automation_isolated(
        "automation_checkpoints::scoped_security_review_evaluate_auto_task_real_git_fixture",
    ) {
        return;
    }

    use orbit_types::task::{TaskComplexity, TaskPriority, TaskStatus, TaskType};
    use orbit_types::workflow::automation::{
        SecurityBoundary, SecurityRiskLevel, UNATTRIBUTED_MANUAL_COMMIT,
    };
    use orbit_types::workflow::{
        AUTO_TASK_SCHEMA_VERSION, AutoTaskDefinition, AutoTaskSchedule, AutoTaskTemplate,
        DedupePolicy,
    };

    let root = tempfile::TempDir::new_in(test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let repo = root.path().join("repo");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(repo.join(".orbit")).unwrap();
    std::fs::write(
        repo.join(".orbit/config.toml"),
        "[crews.fixture]\nmodel = \"fixture-model\"\nprovider = \"codex\"\nbackend = \"cli\"\n\
         [workflow]\ndefault_crew = \"fixture\"\n",
    )
    .unwrap();

    let git = |args: &[&str]| {
        let output = crate::git_test_support::command()
            .args(args)
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "Orbit Test")
            .env("GIT_AUTHOR_EMAIL", "orbit-test@example.com")
            .env("GIT_COMMITTER_NAME", "Orbit Test")
            .env("GIT_COMMITTER_EMAIL", "orbit-test@example.com")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };

    git(&["init", "-b", "main"]);
    std::fs::create_dir_all(repo.join("docs/guide")).unwrap();
    std::fs::create_dir_all(repo.join("crates/orbit-auth/src")).unwrap();
    std::fs::create_dir_all(repo.join("crates/orbit-exec/src")).unwrap();
    std::fs::write(repo.join(".gitignore"), ".orbit/\n").unwrap();
    std::fs::write(repo.join("README.md"), "# baseline\n").unwrap();
    std::fs::write(repo.join("docs/guide/note.md"), "initial\n").unwrap();
    std::fs::write(
        repo.join("crates/orbit-exec/src/old_runner.rs"),
        "fn run() {}\n",
    )
    .unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "baseline"]);

    let runtime = orbit_core::runtime::with_automation_machine_identity(
        orbit_core::runtime::with_host_resource_probe(
            orbit_core::composition::from_roots(&global, &repo.join(".orbit")).unwrap(),
            super::dispatch_admission::PressureProbe::calm(),
        ),
        Some("fixture-machine".into()),
    );

    let definition = AutoTaskDefinition {
        schema_version: AUTO_TASK_SCHEMA_VERSION,
        name: "delivery-security-review".into(),
        description: "Scoped security review fixture".into(),
        enabled: true,
        schedule: AutoTaskSchedule::deliveries(DeliveryTrigger {
            owner_machine: Some("fixture-machine".into()),
            branch: "main".into(),
            threshold: 5,
            max_wait_minutes: 10_080,
            coverage: CoverageClass::ScopedSecurityReviewV1,
            max_items: 20,
            retries: 1,
            security_policy: None,
        }),
        skip_if_unchanged: None,
        skip_unless_blocked_candidates: false,
        completion: None,
        template: AutoTaskTemplate {
            title: "Scoped security review".into(),
            description: "Review trust boundaries.".into(),
            acceptance_criteria: vec!["Attach security coverage evidence.".into()],
            task_type: TaskType::Chore,
            tags: vec!["security-review".into(), "no-diff-expected".into()],
            context_files: vec![],
            required_tools: vec![],
            crew: Some("fixture".into()),
            priority: TaskPriority::High,
            complexity: Some(TaskComplexity::Hard),
            status: TaskStatus::Backlog,
        },
        dedupe: DedupePolicy::SkipIfOpen,
        granted_tools: vec![],
        created_by: Some("system".into()),
        created_at: now().to_rfc3339(),
        updated_by: Some("system".into()),
        updated_at: now().to_rfc3339(),
    };

    let baselined =
        orbit_core::app::automation::evaluate_auto_task(&runtime, &definition, false, now())
            .unwrap();
    assert_eq!(baselined.reason, "baselined");

    // 1. Manual low-risk commit stays `low_risk_only` and mints zero tasks.
    std::fs::write(repo.join("README.md"), "# updated readme\n").unwrap();
    git(&["add", "README.md"]);
    git(&["commit", "-m", "manual readme edit"]);
    let low = orbit_core::app::automation::evaluate_auto_task(
        &runtime,
        &definition,
        false,
        now() + chrono::Duration::minutes(1),
    )
    .unwrap();
    assert_eq!(low.reason, "low_risk_only");
    let low_state = low.state.unwrap();
    assert!(low_state.active.is_none());
    assert_eq!(low_state.pending.len(), 1);
    assert_eq!(
        low_state.pending[0].unattributed.as_deref(),
        Some(UNATTRIBUTED_MANUAL_COMMIT)
    );
    assert_eq!(
        low_state.risk_classifications[&low_state.pending[0].key].risk,
        SecurityRiskLevel::LowRisk
    );

    // 2. Manual `git mv` across trust boundaries triggers immediately and mints a task.
    git(&["mv", "docs/guide/note.md", "crates/orbit-auth/src/gate.rs"]);
    git(&[
        "mv",
        "crates/orbit-exec/src/old_runner.rs",
        "docs/guide/archived_runner.txt",
    ]);
    git(&["commit", "-m", "manual rename across boundaries"]);
    let triggered = orbit_core::app::automation::evaluate_auto_task(
        &runtime,
        &definition,
        false,
        now() + chrono::Duration::minutes(2),
    )
    .unwrap();
    assert_eq!(triggered.reason, "security_boundary_triggered");
    let attempt = triggered.state.unwrap().active.unwrap();
    let scope = attempt.batch.security.as_ref().unwrap();
    assert_eq!(attempt.batch.commits.len(), 2);
    assert_eq!(
        scope.affected_boundaries,
        vec![
            SecurityBoundary::Authority,
            SecurityBoundary::CommandExecution,
        ]
    );
    assert_eq!(scope.commits[0].risk, SecurityRiskLevel::LowRisk);
    assert_eq!(scope.commits[1].risk, SecurityRiskLevel::TrustBoundary);
    assert_eq!(
        scope.commits[1].unattributed.as_deref(),
        Some(UNATTRIBUTED_MANUAL_COMMIT)
    );

    let task_id = attempt.action_id.expect("security review task minted");
    let minted = orbit_core::app::task::get_task(runtime.stored(), &task_id).unwrap();
    assert!(minted.description.contains("Security coverage contract:"));
    assert!(minted.description.contains("affected_boundaries"));
    assert!(
        minted
            .description
            .contains("never expose undisclosed finding details in public CI")
    );
}
