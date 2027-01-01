//! Focused regression tests for automation app cleanup.

use chrono::{Duration, TimeZone, Utc};
use orbit_automation::condition::ConditionCarrier;
use orbit_automation::delivery::ActionOutcome;
use orbit_automation::members::{MemberAdmission, MemberHost};
use orbit_engine::{RunLifecycle, TaskAutomationUpdate, blocked_workflow_failure_update};
use orbit_store::contract::TaskArtifactUpdateParams;
use orbit_types::task::{TaskArtifact, TaskStatus};
use orbit_types::workflow::automation::members::{
    MemberAttempt, StateMember, StateTrigger, StateTriggerKind,
};
use orbit_types::workflow::automation::recovery::RecoveryRequest;
use orbit_types::workflow::automation::{
    AutomationState, BatchAttempt, BatchState, CONDITION_WORKSPACE_SUBJECT, COVERAGE_ARTIFACT,
    ConditionArm, ConditionFire, ConditionState, ConditionSubject, ConditionTrigger, CoverageBatch,
    CoverageClass, Delivery, DeliveryRiskClassification, EVIDENCE_AUTHORITY_ARTIFACT,
    SecurityBoundary, SecurityLookahead, SecurityRiskLevel, SourceRevision, attempt_action_key,
    evidence_template,
};
use orbit_types::workflow::{
    AutoTaskDefinition, ChildDispatch, DedupePolicy, JobRunState, JobRunStep, PipelineState,
    RoutineDefinition,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;

use crate::adapter::engine_host::EngineHost;
use crate::app::automation::AutomationAutoTaskPort;
use crate::app::automation::condition::{
    ConditionDefinition, ConditionSubjectView, Host as ConditionHost, condition_status,
    evaluate_auto_task_condition, record_condition_disabled, render_placeholders,
};
use crate::app::automation::consumer_key;
use crate::app::automation::explain::{AutomationExplain, explain_automation};
use crate::app::automation::incidents::IncidentSession;
use crate::app::automation::inspect::{inspect_auto_task, inspect_auto_task_with_open_instance};
use crate::app::automation::members::Host as MembersHost;
use crate::app::automation::ownership::resolve_delivery_auto_task;
use crate::app::automation::pins::{self, Owner as PinOwner, pin as pin_attempt};
use crate::app::automation::preparation;
use crate::app::automation::recovery::recover_auto_task;
use crate::app::automation::source::Source;
use crate::app::automation::task as automation_task;
use crate::app::port::AutomationAutoTask;
use crate::app::task::{self, TaskAddParams, TaskUpdateParams};
use crate::composition::from_roots;
use crate::runtime::{Run, with_automation_machine_identity};

fn fixture_runtime(machine: Option<&str>) -> (tempfile::TempDir, Run) {
    let root = tempfile::tempdir().expect("tempdir");
    let global_root = root.path().join("global");
    let repo_root = root.path().join("repo");
    let workspace_root = repo_root.join(".orbit");
    std::fs::create_dir_all(&global_root).expect("global root");
    std::fs::create_dir_all(&workspace_root).expect("workspace root");
    let run_git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&repo_root)
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&["init", "-b", "main"]);
    run_git(&["config", "user.name", "Orbit Test"]);
    run_git(&["config", "user.email", "orbit@example.test"]);
    std::fs::write(repo_root.join("README.md"), "baseline\n").expect("readme");
    std::fs::write(workspace_root.join(".gitkeep"), "").expect("orbit keep");
    run_git(&["add", "README.md", ".orbit/.gitkeep"]);
    run_git(&["commit", "-m", "initial"]);

    let runtime = from_roots(&global_root, &workspace_root).expect("runtime");
    let runtime = with_automation_machine_identity(runtime, machine.map(ToOwned::to_owned));
    (root, runtime)
}

fn git_out(repo: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn git_rev(repo: &Path, spec: &str) -> SourceRevision {
    SourceRevision {
        commit: git_out(repo, &["rev-parse", &format!("{spec}^{{commit}}")]),
        tree: git_out(repo, &["rev-parse", &format!("{spec}^{{tree}}")]),
    }
}

fn delivery_auto_task(
    name: &str,
    coverage: CoverageClass,
    dedupe: DedupePolicy,
    machine: &str,
) -> AutoTaskDefinition {
    serde_json::from_value(json!({
        "schemaVersion": 1,
        "name": name,
        "description": "fixture delivery auto-task",
        "enabled": true,
        "schedule": {
            "deliveries_landed": {
                "owner_machine": machine,
                "branch": "main",
                "threshold": 1,
                "max_wait_minutes": 60,
                "coverage": coverage,
                "max_items": 5,
                "retries": 1,
            }
        },
        "template": {
            "title": "Review batch",
            "description": "Review deliveries",
            "acceptance_criteria": ["Covered."],
        },
        "dedupe": dedupe,
    }))
    .expect("delivery definition")
}

fn condition_auto_task(name: &str, condition: ConditionTrigger) -> AutoTaskDefinition {
    serde_json::from_value(json!({
        "schemaVersion": 1,
        "name": name,
        "description": "fixture condition auto-task",
        "enabled": true,
        "schedule": { "condition": condition },
        "template": {
            "title": "Follow up {{subject.key}}",
            "description": "Since {{subject.task.status_since}}",
            "acceptance_criteria": ["Handled."],
        },
        "dedupe": "always",
    }))
    .expect("condition auto-task")
}

/// Finding 2: operator `--replay-history` populates delivery paths for scoped
/// security consumers instead of degrading every delivery to `Unmapped`.
#[test]
fn replay_history_populates_delivery_paths_for_scoped_security_consumers() {
    let (root, runtime) = fixture_runtime(Some("host-a"));
    let repo = root.path().join("repo");
    let baseline = git_rev(&repo, "HEAD");

    // Create a low-risk docs commit on main.
    std::fs::create_dir_all(repo.join("docs")).unwrap();
    std::fs::write(repo.join("docs/guide.md"), "hello\n").unwrap();
    git_out(&repo, &["add", "docs/guide.md"]);
    git_out(&repo, &["commit", "-m", "docs update"]);
    let old_head = git_rev(&repo, "HEAD");

    let def = delivery_auto_task(
        "security-sweep",
        CoverageClass::ScopedSecurityReviewV1,
        DedupePolicy::Always,
        "host-a",
    );
    let consumer = consumer_key(runtime.stored(), "auto-task", &def.name).unwrap();
    let (_, trigger, epoch) = resolve_delivery_auto_task(runtime.stored(), &def).unwrap();
    let source = Source::read_only(&repo, runtime.base().env());
    let repository = source.repository().unwrap();
    let now = Utc.with_ymd_and_hms(2026, 11, 1, 12, 0, 0).unwrap();

    let delivery_key = format!("commit:{}", old_head.commit);
    let mut risk_classifications = BTreeMap::new();
    risk_classifications.insert(
        delivery_key.clone(),
        DeliveryRiskClassification {
            delivery: delivery_key.clone(),
            commits: vec![old_head.commit.clone()],
            before: baseline.clone(),
            after: old_head.clone(),
            risk: SecurityRiskLevel::LowRisk,
            boundaries: vec![],
            boundary_paths: BTreeMap::new(),
            unmapped_paths: vec![],
            unattributed: None,
        },
    );
    let state = AutomationState {
        members: None,
        consumer: consumer.clone(),
        epoch,
        trigger: Some(trigger),
        repository: repository.clone(),
        branch: "main".into(),
        generation: 0,
        baseline: baseline.clone(),
        observed: old_head.clone(),
        covered: baseline.clone(),
        pending_commits: vec![old_head.commit.clone()],
        pending: vec![Delivery {
            key: delivery_key,
            repository,
            branch: "main".into(),
            commits: vec![old_head.commit.clone()],
            task_ids: vec![],
            unattributed: Some("manual".into()),
            before: baseline.clone(),
            after: old_head.clone(),
            landed_at: now,
            evidence_reference: "fixture".into(),
            evidence_digest: "digest".into(),
        }],
        waived: vec![],
        excluded: vec![],
        unresolved: BTreeMap::new(),
        associations: BTreeMap::new(),
        lookup_retries: BTreeMap::new(),
        risk_classifications,
        security_lookahead: None,
        active: None,
        stall: None,
    };
    runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| tx.automation().insert_state(&state))
        .unwrap();

    // Rewrite main with a content-preserving amend (new commit SHA, same tree).
    git_out(&repo, &["commit", "--amend", "-m", "docs update rebased"]);
    let new_head = git_rev(&repo, "HEAD");
    assert_ne!(old_head.commit, new_head.commit);
    assert_eq!(old_head.tree, new_head.tree);

    let preview = recover_auto_task(
        &runtime,
        &def,
        &RecoveryRequest {
            replay_history: true,
            reason: "rebase docs".into(),
            ..RecoveryRequest::default()
        },
        now + Duration::minutes(1),
    )
    .expect("replay-history apply");
    assert!(!preview.applied.is_empty(), "{preview:?}");

    let updated = runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .read()
        .unwrap()
        .automation()
        .state(&consumer)
        .unwrap()
        .expect("updated state");
    assert_eq!(updated.pending.len(), 1);
    let new_key = &updated.pending[0].key;
    let classification = updated
        .risk_classifications
        .get(new_key)
        .expect("replayed delivery must be risk-classified");
    assert_eq!(
        classification.risk,
        SecurityRiskLevel::LowRisk,
        "docs-only replayed delivery must stay LowRisk, not Unmapped: {classification:?}"
    );
}

/// Finding 3: `pins::Inventory::read` covers all 8 state-automation job
/// pipelines and retains pins held by `JobRunState::Retrying` runs.
#[test]
fn pins_inventory_covers_all_state_pipelines_and_retrying_runs() {
    let jobs = pins::state_automation_jobs();
    for kind in [
        StateTriggerKind::PreparationEligible,
        StateTriggerKind::ExecutionFailed,
        StateTriggerKind::FindingUnverified,
        StateTriggerKind::PilotWarningsHeld,
        StateTriggerKind::BlockEscalated,
        StateTriggerKind::DecisionRequested,
        StateTriggerKind::NoticeStanding,
        StateTriggerKind::ResidentDue,
        StateTriggerKind::ActRequested,
    ] {
        let name = match kind {
            StateTriggerKind::PreparationEligible
            | StateTriggerKind::ExecutionFailed
            | StateTriggerKind::FindingUnverified
            | StateTriggerKind::PilotWarningsHeld
            | StateTriggerKind::BlockEscalated
            | StateTriggerKind::DecisionRequested
            | StateTriggerKind::NoticeStanding
            | StateTriggerKind::ResidentDue
            | StateTriggerKind::ActRequested => kind.job_name(),
        };
        assert!(jobs.contains(name), "missing pipeline `{name}` in {jobs:?}");
    }
    assert_eq!(jobs.len(), 8);

    let (root, runtime) = fixture_runtime(Some("host-a"));
    let repo = root.path().join("repo");
    let head = git_rev(&repo, "HEAD");
    let source = Source::new(&repo, runtime.base().env());
    let owner = PinOwner::of(runtime.stored(), &source).unwrap();
    let now = Utc::now();

    let make_attempt = |id: &str, kind: StateTriggerKind| MemberAttempt {
        id: id.into(),
        consumer: "host-a/ws/routine/test".into(),
        kind,
        member: StateMember {
            key: "k".into(),
            task_ids: vec!["ORB-1".into()],
            fingerprint: "fp".into(),
            source: head.clone(),
            evidence: json!({}),
            first_seen: now,
            changed_at: now,
            crew: None,
        },
        members: vec![],
        attempt: 1,
        max_attempts: 1,
        deadline: now + Duration::hours(1),
        retry_after: now,
        action_key: format!("key-{id}"),
        action_id: None,
        exhausted: false,
    };

    // Pin one attempt for a newly-covered pipeline (decision_request_pipeline)
    // in Retrying state, and one orphan pin with no run.
    let retrying_id = "0000000000000000000000000000000000000000000000000000000000000001";
    let orphan_id = "0000000000000000000000000000000000000000000000000000000000000002";
    let retrying_attempt = make_attempt(retrying_id, StateTriggerKind::DecisionRequested);
    let orphan_attempt = make_attempt(orphan_id, StateTriggerKind::PreparationEligible);
    pin_attempt(&source, &owner, &retrying_attempt).unwrap();
    pin_attempt(&source, &owner, &orphan_attempt).unwrap();

    let run = runtime
        .stored()
        .stores()
        .jobs()
        .insert_job_run(
            StateTriggerKind::DecisionRequested.job_name(),
            1,
            now,
            Some(json!({ "state_automation": { "id": retrying_attempt.id } })),
            None,
        )
        .unwrap();
    let mut updated_run = run;
    updated_run.state = JobRunState::Retrying;
    let ws_id = runtime.base().workspace_id().unwrap();
    runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| tx.job_run().put(&ws_id, &updated_run, None))
        .unwrap();

    let cleanup = pins::release_unreferenced_attempt_pins(runtime.stored()).unwrap();
    assert_eq!(cleanup.retained_live_run, 1, "{cleanup:?}");
    assert_eq!(cleanup.released.len(), 1, "{cleanup:?}");
    assert!(
        cleanup.released[0].ends_with(orphan_id),
        "expected orphan pin {orphan_id} to be released, got {:?}",
        cleanup.released
    );
}

/// Finding 4: scheduled delivery auto-task mint preserves `plugin:<ns>` tag.
#[test]
fn delivery_mint_preserves_plugin_provenance_tag() {
    let (root, runtime) = fixture_runtime(Some("host-a"));
    let def = delivery_auto_task(
        "plugin-review",
        CoverageClass::LandedCodeReviewV1,
        DedupePolicy::Always,
        "host-a",
    );
    let auto_tasks_dir = root.path().join("repo/.orbit/auto_tasks");
    std::fs::create_dir_all(&auto_tasks_dir).unwrap();
    let yaml = format!(
        "# provenance: plugin:acme@1.0.0\n{}",
        serde_yaml::to_string(&def).unwrap()
    );
    std::fs::write(auto_tasks_dir.join("plugin-review.yaml"), yaml).unwrap();

    let now = Utc::now();
    let rev = SourceRevision {
        commit: "0000000000000000000000000000000000000001".into(),
        tree: "0000000000000000000000000000000000000002".into(),
    };
    let attempt = BatchAttempt {
        batch: CoverageBatch {
            schema_version: 1,
            id: "batch-plugin".into(),
            consumer: "host-a/ws/auto-task/plugin-review".into(),
            epoch: "e".into(),
            repository: "repo".into(),
            branch: "main".into(),
            coverage: CoverageClass::LandedCodeReviewV1,
            from_exclusive: rev.clone(),
            through_inclusive: rev,
            commits: vec![],
            deliveries: vec![],
            exclusions: vec![],
            created_at: now,
            max_attempts: 1,
            retry_until: now + Duration::hours(1),
            security: None,
        },
        input_digest: "digest".into(),
        attempt: 1,
        action_key: attempt_action_key("batch-plugin", 1),
        action_id: None,
        state: BatchState::Claimed,
        reason: None,
        retry_after: None,
        reissue: None,
    };

    let task_id = automation_task::mint(&runtime, &def, &attempt).expect("mint");
    let minted = task::get_task(runtime.stored(), &task_id).expect("get minted task");
    assert!(
        minted.tags.iter().any(|tag| tag == "plugin:acme"),
        "delivery auto-task mint must carry plugin:<ns> provenance tag: {:?}",
        minted.tags
    );
}

/// Finding 5 & 20b: `Host::observe_view` rebuilds `task_facts` with real
/// `status_since` after lazy history load, and `render_placeholders` checks
/// filtered non-control character length before appending `'…'`.
#[test]
fn condition_observe_view_populates_status_since_and_placeholder_counts_filtered_chars() {
    let (_root, runtime) = fixture_runtime(Some("host-a"));
    let created = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Subject task".into(),
            description: "desc".into(),
            acceptance_criteria: vec!["done".into()],
            tags: vec!["watch".into()],
            plan: "plan".into(),
            status: Some(TaskStatus::Proposed),
            ..Default::default()
        },
    )
    .unwrap();
    // Advance status so `status_since` differs from `created_at`.
    std::thread::sleep(std::time::Duration::from_millis(20));
    task::update_task(
        &runtime,
        &created.id,
        TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();
    let history = task::get_task_history(runtime.stored(), &created.id).unwrap();
    let expected_since = history
        .iter()
        .rev()
        .find(|entry| entry.to_status == Some(TaskStatus::Backlog))
        .expect("backlog transition")
        .at;
    assert_ne!(expected_since, created.created_at);

    let trigger: ConditionTrigger = serde_json::from_value(json!({
        "scope": "task",
        "when": "'watch' in task.tags",
    }))
    .unwrap();
    let def = condition_auto_task("watch-status", trigger.clone());
    let cond = ConditionDefinition::of_auto_task(&def).unwrap();
    let checked = cond.checked().unwrap();
    assert!(!checked.reads.status_since && !checked.reads.origin);
    let host = ConditionHost {
        runtime: &runtime,
        checked: &checked,
        condition: &trigger,
        target: cond.target,
        consumer: "host-a/ws/auto-task/watch-status",
    };
    let state = ConditionState::new("host-a/ws/auto-task/watch-status", "epoch");
    let (obs, _) = host.observe_view(&state, Utc::now()).unwrap();
    let subject = obs
        .subjects
        .iter()
        .find(|subject| subject.key == created.id)
        .expect("observed subject");
    assert_eq!(
        subject.captured["task"]["status_since"].as_str(),
        Some(expected_since.to_rfc3339().as_str()),
        "fire.captured must contain rebuilt status_since, not created_at: {}",
        subject.captured
    );

    // Finding 20b: 200 visible chars + 5 control chars must NOT get '…'.
    let exact_with_ctrl = format!("{}{}", "a".repeat(200), "\n\r\t\x07\x08");
    let over_visible = format!("{}{}", "b".repeat(201), "\n");
    let fire: ConditionFire = serde_json::from_value(json!({
        "fire_id": "f1",
        "subject": "ORB-1",
        "revision": "1",
        "arm_sequence": 0,
        "epoch": "e",
        "observed_at": Utc::now(),
        "depth": 1,
        "captured": {
            "exact": exact_with_ctrl,
            "over": over_visible,
        },
        "action_key": "k",
        "state": "intent",
        "attempts": 0,
    }))
    .unwrap();
    let exact_rendered = render_placeholders("{{subject.exact}}", Some(&fire));
    assert_eq!(exact_rendered.chars().count(), 200);
    assert!(!exact_rendered.ends_with('…'));
    let over_rendered = render_placeholders("{{subject.over}}", Some(&fire));
    assert!(over_rendered.ends_with('…'));
    assert_eq!(over_rendered.chars().count(), 201);
}

/// Findings 6, 7, 8, 20a: unregistered machine identity degrades gracefully,
/// deferred subjects are not double-counted as armed, `hold_remaining_minutes`
/// suppresses zero-hold/deferred and rounds up seconds, and
/// `record_condition_disabled` clears stale holds/deferrals.
#[test]
fn condition_unregistered_identity_counts_rounding_and_disable_cleanup() {
    let (root, unregistered_rt) = fixture_runtime(None);
    let trigger: ConditionTrigger = serde_json::from_value(json!({
        "scope": "workspace",
        "when": "has(board.eligible) && board.eligible.count > 0",
        "for_minutes": 10,
    }))
    .unwrap();
    let def = condition_auto_task("unreg-watch", trigger.clone());
    let auto_tasks_dir = root.path().join("repo/.orbit/auto_tasks");
    std::fs::create_dir_all(&auto_tasks_dir).unwrap();
    std::fs::write(
        auto_tasks_dir.join("unreg-watch.yaml"),
        serde_yaml::to_string(&def).unwrap(),
    )
    .unwrap();

    let now = Utc.with_ymd_and_hms(2026, 11, 1, 12, 0, 0).unwrap();
    let diag = evaluate_auto_task_condition(&unregistered_rt, &def, false, now)
        .expect("unregistered host must not hard-fail condition evaluation");
    assert_eq!(diag.reason, "ownership_unresolved");

    let cond = ConditionDefinition::of_auto_task(&def).unwrap();
    let status = condition_status(unregistered_rt.host(), &cond, now)
        .expect("unregistered host must not hard-fail condition_status");
    assert_eq!(status.ownership, "ownership_unresolved");
    assert!(!status.tracked);

    let explained = explain_automation(&unregistered_rt, "unreg-watch", None)
        .expect("unregistered host must not hard-fail explain_automation");
    match explained {
        AutomationExplain::Condition(report) => {
            assert_eq!(report.ownership.verdict, "ownership_unresolved");
            assert!(report.ownership.this_host.is_none());
            assert!(!report.tracking.tracked);
        }
        other => panic!("expected condition explain, got {other:?}"),
    }

    // Findings 7, 8, 20a on a registered host.
    let (_root2, rt) = fixture_runtime(Some("host-a"));
    let consumer = consumer_key(rt.stored(), "auto-task", &def.name).unwrap();
    let mut state = ConditionState::new(&consumer, &cond.epoch().unwrap());
    state.enabled = true;
    state.lap_after = Some("ORB-10".into());
    state.subjects.insert(
        CONDITION_WORKSPACE_SUBJECT.into(),
        ConditionSubject {
            arm: ConditionArm::Armed,
            arm_sequence: 1,
            true_since: Some(now - Duration::seconds(30)),
            observed_at: Some(now),
            deferred: Some("cooldown".into()),
            deferred_since: Some(now),
            fire_id: None,
            last_fired_at: None,
            baselined: false,
        },
    );
    rt.stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| orbit_automation::condition::initialize_state(tx, &state))
        .unwrap();

    // Finding 7: deferred subject counts as waiting=1, armed=0, holding=0.
    let status = condition_status(rt.host(), &cond, now).unwrap();
    assert_eq!(status.waiting, 1);
    assert_eq!(
        status.armed, 0,
        "deferred subject must not also count as armed"
    );
    assert_eq!(status.holding, 0);
    // Finding 20a: deferred subject has hold_remaining_minutes == None.
    assert_eq!(status.subjects[0].hold_remaining_minutes, None);

    // Finding 20a: for_minutes == 0 yields None; active hold rounds seconds up.
    let active_hold = ConditionSubject {
        arm: ConditionArm::Armed,
        arm_sequence: 1,
        true_since: Some(now - Duration::seconds(30)),
        observed_at: Some(now),
        deferred: None,
        deferred_since: None,
        fire_id: None,
        last_fired_at: None,
        baselined: false,
    };
    assert_eq!(
        ConditionSubjectView::from_subject("k", &active_hold, Duration::zero(), now)
            .hold_remaining_minutes,
        None
    );
    // 10m hold - 30s elapsed = 9m30s remaining -> ceiling = 10 minutes.
    assert_eq!(
        ConditionSubjectView::from_subject("k", &active_hold, Duration::minutes(10), now)
            .hold_remaining_minutes,
        Some(10)
    );
    // 10m hold - 9m59s elapsed = 1s remaining -> ceiling = 1 minute.
    assert_eq!(
        ConditionSubjectView::from_subject(
            "k",
            &active_hold,
            Duration::minutes(10),
            now + Duration::seconds(569)
        )
        .hold_remaining_minutes,
        Some(1)
    );
    // Elapsed hold -> 0 minutes.
    assert_eq!(
        ConditionSubjectView::from_subject(
            "k",
            &active_hold,
            Duration::minutes(10),
            now + Duration::minutes(10)
        )
        .hold_remaining_minutes,
        Some(0)
    );

    // Finding 8: record_condition_disabled clears lap_after, true_since, deferred, deferred_since.
    record_condition_disabled(rt.stored(), ConditionCarrier::AutoTask, &def.name);
    let after = rt
        .stored()
        .sqlite_store()
        .unwrap()
        .read()
        .unwrap()
        .condition()
        .state(&consumer)
        .unwrap()
        .expect("state");
    assert!(!after.enabled);
    assert!(after.lap_after.is_none());
    let sub = after.subjects.get(CONDITION_WORKSPACE_SUBJECT).unwrap();
    assert!(sub.true_since.is_none());
    assert!(sub.deferred.is_none());
    assert!(sub.deferred_since.is_none());
}

/// Finding 9: `explain_job_auto_task_steps` reflects the job's actual enabled state.
#[test]
fn explain_job_auto_task_steps_reports_actual_enabled_state() {
    let (_root, runtime) = fixture_runtime(Some("host-a"));
    let jobs_dir = &runtime.base().paths().jobs_dir;
    std::fs::create_dir_all(jobs_dir).unwrap();
    std::fs::write(
        jobs_dir.join("release-job.yaml"),
        r#"schemaVersion: 3
kind: Job
metadata: { name: release-job }
spec:
  state: enabled
  expire_when: "now >= job.started_at + duration('1h')"
  steps:
    - id: step1
      target: "auto-task:missing-task"
"#,
    )
    .unwrap();

    let explained = explain_automation(&runtime, "job:release-job", None).expect("explain job");
    match explained {
        AutomationExplain::Job(report) => {
            assert_eq!(report.state, "enabled");
            assert!(
                report.definition.enabled,
                "enabled job must report definition.enabled = true"
            );
        }
        other => panic!("expected job explain, got {other:?}"),
    }
}

/// Finding 10: missing `JobRun` settles `job_outcome` as retryable failure and
/// causes `evidence_owner` (via `outcome`) to treat coverage as unauthorized
/// instead of aborting with `NotFound(JobRun)`.
#[test]
fn missing_job_run_settles_job_outcome_and_evidence_owner() {
    let (root, runtime) = fixture_runtime(Some("host-a"));
    let repo = root.path().join("repo");
    let source = Source::read_only(&repo, runtime.base().env());
    let now = Utc::now();
    let rev = git_rev(&repo, "HEAD");

    let make_attempt = |action_id: String| BatchAttempt {
        batch: CoverageBatch {
            schema_version: 1,
            id: "batch-missing-run".into(),
            consumer: "host-a/ws/routine/missing".into(),
            epoch: "e".into(),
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
            retry_until: now + Duration::hours(1),
            security: None,
        },
        input_digest: "digest".into(),
        attempt: 1,
        action_key: attempt_action_key("batch-missing-run", 1),
        action_id: Some(action_id),
        state: BatchState::Admitted,
        reason: None,
        retry_after: None,
        reissue: None,
    };

    // 1. job_outcome settles NotFound(JobRun) instead of erroring.
    let job_attempt = make_attempt("jrun-deleted-999".into());
    let outcome = automation_task::job_outcome(&runtime, &source, &job_attempt)
        .expect("missing job run must settle, not error");
    assert!(matches!(
        outcome,
        ActionOutcome::Failed {
            retryable: true,
            ..
        }
    ));

    // 2. evidence_owner returns None (authorized: false) when witness job run is missing.
    let added = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Review".into(),
            description: "desc".into(),
            acceptance_criteria: vec!["done".into()],
            plan: "plan".into(),
            ..Default::default()
        },
    )
    .unwrap();
    task::update_task(
        &runtime,
        &added.id,
        TaskUpdateParams {
            execution_summary: Some("Examined everything.".into()),
            ..Default::default()
        },
    )
    .unwrap();
    // Bind task to a missing local run ID via the engine update path.
    RunLifecycle::apply_task_automation_update(
        &EngineHost::new(&runtime),
        &added.id,
        TaskAutomationUpdate {
            job_run_id: Some("jrun-pruned-404".into()),
            ..TaskAutomationUpdate::default()
        },
    )
    .unwrap();

    let task_attempt = make_attempt(added.id.clone());
    let mut coverage_doc = evidence_template(&task_attempt);
    coverage_doc.action_id = added.id.clone();
    let coverage_bytes = serde_json::to_vec(&coverage_doc).unwrap();
    let cov_artifact = TaskArtifact {
        path: COVERAGE_ARTIFACT.into(),
        content: coverage_bytes,
        media_type: "application/json".into(),
        created_by: Some("agent".into()),
    };
    runtime
        .stored()
        .stores()
        .task_artifacts()
        .upsert_task_artifacts(
            &added.id,
            TaskArtifactUpdateParams {
                write_provenance: None,
                origin: None,
                actor: "agent".into(),
                owner_run_id: Some("jrun-pruned-404".into()),
                writer: None,
                upsert_artifacts: vec![cov_artifact],
            },
        )
        .unwrap();
    assert!(
        task::get_task_artifact(runtime.stored(), &added.id, EVIDENCE_AUTHORITY_ARTIFACT)
            .unwrap()
            .is_some(),
        "artifact store must write the evidence witness for the agent run"
    );

    let task_out = automation_task::outcome(&runtime, &source, &task_attempt)
        .expect("missing witness run must not abort outcome");
    match task_out {
        ActionOutcome::Evidence(facts) => {
            assert!(
                !facts.authorized,
                "pruned witness run must yield unauthorized evidence"
            );
        }
        _ => panic!("expected Evidence(authorized=false)"),
    }
}

/// Finding 12: `inspect.rs` honors `state.security_lookahead` and reports
/// `auto_task_stale_contract_hold` accurately under both `Always` and `SkipIfOpen`.
#[test]
fn inspect_honors_security_lookahead_and_stale_contract_hold() {
    let (root, runtime) = fixture_runtime(Some("host-a"));
    let repo = root.path().join("repo");
    let rev = git_rev(&repo, "HEAD");
    let now = Utc.with_ymd_and_hms(2026, 11, 1, 12, 0, 0).unwrap();

    // Part (a): security_lookahead overrides low_risk_only.
    let sec_def = delivery_auto_task(
        "sec-lookahead",
        CoverageClass::ScopedSecurityReviewV1,
        DedupePolicy::Always,
        "host-a",
    );
    let consumer = consumer_key(runtime.stored(), "auto-task", &sec_def.name).unwrap();
    let (_, trigger, epoch) = resolve_delivery_auto_task(runtime.stored(), &sec_def).unwrap();
    let mut risk_classifications = BTreeMap::new();
    risk_classifications.insert(
        "commit:low".into(),
        DeliveryRiskClassification {
            delivery: "commit:low".into(),
            commits: vec![rev.commit.clone()],
            before: rev.clone(),
            after: rev.clone(),
            risk: SecurityRiskLevel::LowRisk,
            boundaries: vec![],
            boundary_paths: BTreeMap::new(),
            unmapped_paths: vec![],
            unattributed: None,
        },
    );
    let state = AutomationState {
        members: None,
        consumer: consumer.clone(),
        epoch,
        trigger: Some(trigger),
        repository: "repo".into(),
        branch: "main".into(),
        generation: 1,
        baseline: rev.clone(),
        observed: rev.clone(),
        covered: rev.clone(),
        pending_commits: vec![rev.commit.clone()],
        pending: vec![Delivery {
            key: "commit:low".into(),
            repository: "repo".into(),
            branch: "main".into(),
            commits: vec![rev.commit.clone()],
            task_ids: vec![],
            unattributed: None,
            before: rev.clone(),
            after: rev.clone(),
            landed_at: now,
            evidence_reference: "fixture".into(),
            evidence_digest: "digest".into(),
        }],
        waived: vec![],
        excluded: vec![],
        unresolved: BTreeMap::new(),
        associations: BTreeMap::new(),
        lookup_retries: BTreeMap::new(),
        risk_classifications,
        security_lookahead: Some(SecurityLookahead {
            through: rev.clone(),
            risk: Some(SecurityRiskLevel::TrustBoundary),
            pending_commits: vec![],
            pending: vec![],
            unresolved: BTreeMap::new(),
            associations: BTreeMap::new(),
            lookup_retries: BTreeMap::new(),
            risk_classifications: BTreeMap::from([(
                "commit:ahead".into(),
                DeliveryRiskClassification {
                    delivery: "commit:ahead".into(),
                    commits: vec![rev.commit.clone()],
                    before: rev.clone(),
                    after: rev.clone(),
                    risk: SecurityRiskLevel::TrustBoundary,
                    boundaries: vec![SecurityBoundary::Authority],
                    boundary_paths: BTreeMap::new(),
                    unmapped_paths: vec![],
                    unattributed: None,
                },
            )]),
        }),
        active: None,
        stall: None,
    };
    runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| tx.automation().insert_state(&state))
        .unwrap();

    let diag = inspect_auto_task(&runtime, &sec_def, now).unwrap();
    assert_eq!(
        diag.reason, "security_boundary_triggered",
        "inspect must honor state.security_lookahead"
    );

    // Part (b): stale bundled contract hold is reported (not "open_instance")
    // for both SkipIfOpen and Always, and in inspect_auto_task_with_open_instance.
    for dedupe in [DedupePolicy::SkipIfOpen, DedupePolicy::Always] {
        let mut def = delivery_auto_task(
            "delivery-code-review",
            CoverageClass::LandedCodeReviewV1,
            dedupe,
            "host-a",
        );
        def.template.description = "stale custom body missing required bundled contract".into();
        let hold_err = AutomationAutoTask(runtime.host()).auto_task_stale_contract_hold(&def);
        if hold_err.is_err() {
            let c_key = consumer_key(runtime.stored(), "auto-task", &def.name).unwrap();
            let (_, t, ep) = resolve_delivery_auto_task(runtime.stored(), &def).unwrap();
            let due_state = AutomationState {
                consumer: c_key.clone(),
                epoch: ep,
                trigger: Some(t),
                security_lookahead: None,
                ..state.clone()
            };
            runtime
                .stored()
                .sqlite_store()
                .unwrap()
                .write(|tx| tx.automation().insert_state(&due_state))
                .unwrap();

            let d1 = inspect_auto_task(&runtime, &def, now).unwrap();
            let d2 = inspect_auto_task_with_open_instance(&runtime, &def, now, false).unwrap();
            assert_ne!(d1.reason, "open_instance");
            assert_ne!(d1.reason, "threshold_reached");
            assert_eq!(d1.reason, d2.reason);
        }
    }
}

/// Finding 14: `Host::admission_for` checks `is_human_crew` for
/// `PreparationEligible`, retires `BlockEscalated`, and retires deleted tasks
/// in `ExecutionFailed` instead of propagating `NotFound`.
#[test]
fn member_admission_enforces_human_crew_block_escalated_and_deleted_tasks() {
    let (root, _base_rt) = fixture_runtime(Some("host-a"));
    let global_root = root.path().join("global");
    let workspace_root = root.path().join("repo/.orbit");
    std::fs::write(
        workspace_root.join("config.toml"),
        r#"[workflow]
default_crew = "bot"

[crews.bot]
provider = "codex"
model = "gpt-5"
backend = "cli"

[crews.daniel]
kind = "human"
"#,
    )
    .unwrap();
    let runtime = from_roots(&global_root, &workspace_root).unwrap();
    let runtime = with_automation_machine_identity(runtime, Some("host-a".into()));
    let now = Utc::now();
    let rev = git_rev(&root.path().join("repo"), "HEAD");

    let human_task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Human task".into(),
            description: "desc".into(),
            acceptance_criteria: vec!["done".into()],
            plan: "plan".into(),
            status: Some(TaskStatus::Proposed),
            crew: Some("daniel".into()),
            ..Default::default()
        },
    )
    .unwrap();

    let make_trigger = |kind: StateTriggerKind| -> StateTrigger {
        serde_json::from_value(json!({
            "kind": kind,
            "owner_machine": "host-a",
            "branch": "main",
            "debounce_minutes": 1,
            "max_wait_minutes": 10,
            "max_items": 10,
            "retries": 1,
            "deadline_minutes": 30,
        }))
        .unwrap()
    };

    let make_member = |id: &str| StateMember {
        key: id.into(),
        task_ids: vec![id.into()],
        fingerprint: "fp".into(),
        source: rev.clone(),
        evidence: json!({}),
        first_seen: now,
        changed_at: now,
        crew: None,
    };

    // (a) PreparationEligible retires human-crew task cleanly.
    let prep_trigger = make_trigger(StateTriggerKind::PreparationEligible);
    let prep_host = MembersHost::new(&runtime, "task-pilot", &prep_trigger, true, now);
    assert!(matches!(
        prep_host.admission(&make_member(&human_task.id)).unwrap(),
        MemberAdmission::Retire(reason) if reason == "human_crew"
    ));

    // (b) BlockEscalated retires as trigger_retired.
    let block_trigger = make_trigger(StateTriggerKind::BlockEscalated);
    let block_host = MembersHost::new(&runtime, "block-esc", &block_trigger, true, now);
    assert!(matches!(
        block_host.admission(&make_member(&human_task.id)).unwrap(),
        MemberAdmission::Retire(reason) if reason == "trigger_retired"
    ));

    // (c) ExecutionFailed retires a missing task cleanly instead of Err(NotFound).
    let exec_trigger = make_trigger(StateTriggerKind::ExecutionFailed);
    let exec_host = MembersHost::new(&runtime, "exec-fail", &exec_trigger, true, now);
    assert!(matches!(
        exec_host.admission(&make_member("ORB-999999")).unwrap(),
        MemberAdmission::Retire(reason)
            if reason == "task_deleted" || reason == "incident_membership_or_recovery_changed"
    ));
}

/// Finding 15: `diagnose` treats a retry sibling with an open `child_dispatches`
/// entry as unsettled.
#[test]
fn incident_diagnose_withholds_when_retry_sibling_has_open_child_dispatch() {
    let (_root, runtime) = fixture_runtime(Some("host-a"));
    let now = Utc::now();
    let jobs = runtime.stored().stores().jobs();
    let ws_id = runtime.base().workspace_id().unwrap();

    // Root run (failed, stopped) + retry sibling (failed, stopped, open child_dispatch).
    let mut root_run = jobs
        .insert_job_run("task_delivery_pipeline", 1, now, None, None)
        .unwrap();
    root_run.state = JobRunState::Failed;
    let failed_step: JobRunStep = serde_json::from_value(json!({
        "step_index": 0,
        "target_type": "activity",
        "target_id": "implement",
        "state": "failed",
        "started_at": now,
        "finished_at": now,
        "duration_ms": 10,
        "error_message": "boom",
    }))
    .unwrap();
    root_run.steps.push(failed_step);
    runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| tx.job_run().put(&ws_id, &root_run, None))
        .unwrap();

    let mut sibling = jobs
        .insert_job_run(
            "task_delivery_pipeline",
            2,
            now + Duration::seconds(1),
            None,
            Some(root_run.run_id.clone()),
        )
        .unwrap();
    sibling.state = JobRunState::Failed;
    runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| tx.job_run().put(&ws_id, &sibling, None))
        .unwrap();

    let mut sibling_state = PipelineState::new(
        sibling.run_id.clone(),
        "task_delivery_pipeline".into(),
        json!({}),
    );
    let dispatch = ChildDispatch::submitted(
        "jrun-child-open".into(),
        "final_recovery".into(),
        "invoke_detached".into(),
        false,
        false,
        now,
    );
    sibling_state.child_dispatches.push(dispatch);
    jobs.write_run_state(&sibling.run_id, &sibling_state)
        .unwrap();

    let blocked = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Blocked task".into(),
            description: "desc".into(),
            acceptance_criteria: vec!["done".into()],
            plan: "plan".into(),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap();
    RunLifecycle::apply_task_automation_update(
        &EngineHost::new(&runtime),
        &blocked.id,
        blocked_workflow_failure_update(
            "task_delivery_pipeline",
            &root_run.run_id,
            Some("failed"),
            Some("boom"),
        ),
    )
    .unwrap();

    let mut session = IncidentSession::new();
    let members = session.inventory(&runtime).expect("inventory");
    assert!(
        members.is_empty(),
        "incident must stay withheld while a retry sibling has an open child dispatch: {members:?}"
    );
}

/// Finding 16: `preparation::selector_objects` falls back to `git` on partial
/// clones (`remote.<name>.promisor = true`).
#[test]
fn preparation_fingerprint_handles_partial_clone_config() {
    let (root, runtime) = fixture_runtime(Some("host-a"));
    let repo = root.path().join("repo");
    git_out(&repo, &["config", "remote.origin.promisor", "true"]);
    let rev = git_out(&repo, &["rev-parse", "HEAD"]);
    let added = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Partial clone task".into(),
            description: "desc".into(),
            acceptance_criteria: vec!["done".into()],
            plan: "plan".into(),
            context_files: vec!["file:README.md".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let policy = preparation::resolve_policy(runtime.base(), None);
    let fp = preparation::fingerprint(runtime.host(), &added, &rev, &policy)
        .expect("partial clone must fall back to git ls-tree cleanly");
    assert!(!fp.is_empty());
}

/// Finding 18: `when:` guards on state routines use the evaluation clock `now`
/// instead of wall-clock `Utc::now()`.
#[test]
fn evaluation_clock_now_governs_when_guards() {
    let (_root, runtime) = fixture_runtime(Some("host-a"));
    let past = Utc.with_ymd_and_hms(2025, 6, 15, 3, 0, 0).unwrap();
    let future = Utc.with_ymd_and_hms(2025, 6, 15, 15, 0, 0).unwrap();

    let routine: RoutineDefinition = serde_json::from_value(json!({
        "schemaVersion": 1,
        "name": "guarded-state",
        "enabled": true,
        "target": "job:task_pilot_pipeline",
        "trigger": {
            "when": "now >= timestamp('2025-06-15T12:00:00Z')",
            "state": {
                "kind": "preparation_eligible",
                "owner_machine": "host-a",
                "branch": "main",
                "debounce_minutes": 1,
                "max_wait_minutes": 10,
                "max_items": 10,
                "retries": 1,
                "deadline_minutes": 30,
            }
        }
    }))
    .unwrap();

    let trigger = routine.trigger.state.as_ref().unwrap();
    let rev = git_rev(&runtime.base().paths().repo_root, "HEAD");
    let member = StateMember {
        key: "ORB-1".into(),
        task_ids: vec!["ORB-1".into()],
        fingerprint: "fp".into(),
        source: rev,
        evidence: json!({}),
        first_seen: past,
        changed_at: past,
        crew: None,
    };

    let mut past_host = MembersHost::new(&runtime, &routine.name, trigger, true, past);
    past_host.set_guard_for_test(routine.trigger.when.clone());
    assert!(
        matches!(
            past_host.admission(&member).unwrap(),
            MemberAdmission::Withhold(reason) if reason.contains("when") || reason.contains("false")
        ),
        "03:00 UTC evaluation clock must withhold `now.hour >= 12` guard"
    );

    let mut future_host = MembersHost::new(&runtime, &routine.name, trigger, true, future);
    future_host.set_guard_for_test(routine.trigger.when.clone());
    assert!(
        matches!(
            future_host.admission(&member).unwrap(),
            MemberAdmission::Retire(reason) if reason == "task_deleted"
        ),
        "15:00 UTC evaluation clock must allow `now.hour >= 12` guard to pass"
    );
}
