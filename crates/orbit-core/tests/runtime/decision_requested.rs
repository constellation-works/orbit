//! The `decision_requested` state trigger: an open decision request is
//! observed once per request (and binding), fires its notification
//! routine once, and its member settles when the request is answered or
//! superseded. Member state persisted before the variant existed still
//! loads and runs.

use chrono::{Duration, Utc};
use orbit_core::app::automation::{consumer_key, evaluate_routine};
use orbit_core::app::task;
use orbit_core::app::task::{FinalRecoveryCompletion, FinalRecoveryRequest};
use orbit_core::runtime::JobRuns;
use orbit_core::runtime::Run;
use orbit_core::runtime::context::ActorIdentity;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_store::contract::TaskDecisionSnapshot;
use orbit_types::task::{
    DECISION_WITHDRAWN_EVENT, DecisionAnswer, DecisionBinding, DecisionGate, DecisionRequest,
    DecisionRequestState, PluginApply, TaskArtifact, TaskHistoryEntry, TaskStatus,
};
use orbit_types::workflow::automation::members::{
    MemberAssessment, MemberAttempt, MemberState, StateMember, StateTriggerKind,
};
use orbit_types::workflow::{JobRunState, RoutineDefinition};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;

struct Fixture {
    _root: TempDir,
    global: PathBuf,
    repo: PathBuf,
    runtime: Run,
    jobs: Arc<JobRuns>,
    runs: std::cell::Cell<u32>,
}

impl Fixture {
    fn automation_runtime(&self) -> Run {
        orbit_core::runtime::with_automation_machine_identity(
            orbit_core::composition::from_roots(&self.global, &self.repo.join(".orbit")).unwrap(),
            Some("fixture-machine".into()),
        )
    }

    fn human(&self) -> Run {
        orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(&self.global, &self.repo.join(".orbit")).unwrap(),
            ActorIdentity::human("human:operator"),
        )
    }

    fn task(&self) -> String {
        let task = orbit_core::adapter::tool_execution::run_tool(
            &self.runtime,
            "orbit.task.add",
            json!({
                "title": "Decide an escalated block",
                "description": "Decision-requested fixture task.",
                "acceptance_criteria": ["Recovered."],
                "complexity": "low",
                "type": "chore",
                "workspace": self.repo.to_string_lossy(),
                "model": "codex"
            }),
        )
        .unwrap();
        let id = task["id"].as_str().unwrap().to_string();
        self.update(json!({"id": id, "plan": "1. Do it."}));
        self.update(json!({"id": id, "status": "backlog"}));
        id
    }

    fn update(&self, mut input: Value) {
        input["model"] = json!("codex");
        orbit_core::adapter::tool_execution::run_tool(&self.runtime, "orbit.task.update", input)
            .unwrap();
    }

    /// Start `task` and let final recovery escalate it as a two-option decision.
    fn escalate(&self, task: &str) {
        self.update(json!({"id": task, "status": "in_progress"}));
        self.runs.set(self.runs.get() + 1);
        let observed = task::final_recovery_revision(
            self.runtime.stored(),
            &task::get_task(self.runtime.stored(), task).unwrap(),
        )
        .unwrap();
        task::apply_final_recovery(
            &self.runtime,
            &FinalRecoveryRequest {
                task_id: task.to_string(),
                run_id: format!("jrun-decision-{}", self.runs.get()),
                observed,
                repo_root: self.repo.clone(),
                base_ref: "main".to_string(),
                completion: FinalRecoveryCompletion::Review,
                requeue_bound: Default::default(),
            },
            Some(&json!({
                "decision": "decide",
                "summary": "Criterion 2 contradicts the retired API.",
                "options": [
                    {
                        "summary": "Drop criterion 2",
                        "consequence": "the old API stays retired",
                        "rewrite": {"acceptance_criteria": ["Recovered."]},
                    },
                    {
                        "summary": "Keep the API",
                        "consequence": "the retirement is reverted",
                        "rewrite": {"acceptance_criteria": ["Recovered.", "The API answers."]},
                    },
                ],
                "recommended": 1,
            })),
        )
        .unwrap();
        assert_eq!(
            task::get_task(self.runtime.stored(), task).unwrap().status,
            TaskStatus::Blocked
        );
    }

    /// The one open decision request `escalate` raised on `task`'s episode.
    fn raise_request(&self, task: &str) -> orbit_types::task::DecisionRequest {
        let requests = task::get_task_decision_requests(&self.runtime, task).unwrap();
        assert_eq!(requests.len(), 1, "{requests:?}");
        assert_eq!(
            requests[0].state,
            orbit_types::task::DecisionRequestState::Open
        );
        requests[0].clone()
    }

    fn install_job(&self) {
        let jobs = self.global.join("resources/jobs");
        let activities = self.global.join("resources/activities");
        std::fs::create_dir_all(&jobs).unwrap();
        std::fs::create_dir_all(&activities).unwrap();
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("assets/activities/pipeline_success_guard.yaml"),
            activities.join("pipeline_success_guard.yaml"),
        )
        .unwrap();
        std::fs::write(
            jobs.join("decision_request_pipeline.yaml"),
            "schemaVersion: 2\nkind: Job\nmetadata:\n  name: decision_request_pipeline\nspec:\n  state: enabled\n  kind: workflow\n  max_active_runs: 3\n  steps:\n    - id: notify\n      target: activity:pipeline_success_guard\n      default_input:\n        context: decision notification\n        result: {}\n",
        )
        .unwrap();
    }

    fn routine_state(&self) -> orbit_types::workflow::automation::AutomationState {
        let consumer = consumer_key(
            self.automation_runtime().stored(),
            "routine",
            "decision-request-fixture",
        )
        .unwrap();
        self.runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .read()
            .and_then(|snapshot| snapshot.automation().state(&consumer))
            .unwrap()
            .unwrap()
    }

    fn plugin_holder(&self, plugin: &str) -> String {
        let task = task::add_task(
            &self.runtime,
            task::TaskAddParams {
                title: format!("Decisions raised by plugin {plugin}"),
                description: format!("Holds human decision requests raised by plugin {plugin}."),
                tags: vec![format!("plugin-request:{plugin}")],
                status: Some(TaskStatus::Someday),
                system_created: true,
                ..task::TaskAddParams::default()
            },
        )
        .unwrap();
        task.id
    }

    fn raise_plugin_request(
        &self,
        task_id: &str,
        plugin: &str,
        subject: &str,
        revision: &str,
        raised_at: chrono::DateTime<Utc>,
    ) -> DecisionRequest {
        let actor = format!("plugin:{plugin}");
        let request = DecisionRequest::new(
            task_id.to_string(),
            DecisionGate::PluginRequest,
            vec![
                DecisionAnswer::plain("accept", "Accept", "Apply the plugin change"),
                DecisionAnswer::plain("reject", "Reject", "Leave the object unchanged"),
            ],
            DecisionBinding::PluginObject {
                plugin: plugin.to_string(),
                subject: subject.to_string(),
                revision: revision.to_string(),
                manifest_digest: "digest-v1".to_string(),
            },
            actor.clone(),
            raised_at,
        )
        .with_plugin_apply(PluginApply {
            plugin: plugin.to_string(),
            subject: subject.to_string(),
            tool: format!("{plugin}.apply"),
            manifest_digest: "digest-v1".to_string(),
            input: json!({"subject": subject}),
            revision: revision.to_string(),
            requested_by: None,
        });
        RunLifecycle::apply_task_automation_update(
            &orbit_core::test_support::EngineHost::new(&self.runtime),
            task_id,
            TaskAutomationUpdate {
                append_history: vec![request.history_entry(&actor)],
                ..Default::default()
            },
        )
        .unwrap();
        request
    }

    fn withdraw_plugin_request(&self, task_id: &str, plugin: &str, request_id: &str) {
        let actor = format!("plugin:{plugin}");
        RunLifecycle::apply_task_automation_update(
            &orbit_core::test_support::EngineHost::new(&self.runtime),
            task_id,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(Utc::now(), actor, DECISION_WITHDRAWN_EVENT)
                        .with_note(Some(request_id.to_string())),
                ],
                ..Default::default()
            },
        )
        .unwrap();
    }

    fn seed_members(&self, members: MemberState) {
        let store = self.runtime.stored().sqlite_store().unwrap();
        let state = self.routine_state();
        let mut next = state.clone();
        next.generation += 1;
        next.members = Some(members);
        assert!(
            store
                .write(|tx| tx.automation().replace_state(&state, &next))
                .unwrap()
        );
    }

    /// The on-disk bundle of `task`, for damaging it out of band.
    fn bundle(&self, task: &str) -> PathBuf {
        use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
        TaskRegistryStore::open(&task_registry_path(&self.runtime.base().global_root()))
            .unwrap()
            .canonical_task_bundle_path(&self.runtime.base().workspace_id().unwrap(), task)
            .unwrap()
    }

    /// Give `task` an artifact whose blob [`Self::corrupt_bundle`] removes.
    fn attach_artifact(&self, task: &str) {
        task::update_task_with_identity(
            &self.runtime,
            task,
            task::TaskUpdateParams {
                upsert_artifacts: vec![TaskArtifact::from_text("checks/evidence.log", "passed")],
                ..Default::default()
            },
            None,
            Some("codex".into()),
        )
        .unwrap();
    }

    /// Remove `task`'s artifact blob, so its bundle reads as corrupt.
    /// Returns the blob path and bytes to repair it with.
    fn corrupt_bundle(&self, task: &str) -> (PathBuf, Vec<u8>) {
        let file = task::get_task_artifact_manifest(self.runtime.stored(), task)
            .unwrap()
            .remove(0);
        let path = self.bundle(task).join("artifacts").join(file.blob);
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        (path, bytes)
    }

    /// Leave an undecodable pilot receipt on backlog `task`.
    fn damage_pilot_evidence(&self, task: &str) {
        task::update_task_as_human(
            &self.runtime,
            task,
            task::TaskUpdateParams {
                comment: Some(format!("operation_id={:064x}\n{{\"assessment\":broken", 0)),
                ..Default::default()
            },
            "task-pilot".to_string(),
        )
        .unwrap();
    }

    fn evaluate(
        &self,
        dry_run: bool,
        now: chrono::DateTime<Utc>,
    ) -> orbit_types::workflow::automation::AutomationDiagnostic {
        evaluate_routine(
            &self.automation_runtime(),
            &decision_routine(),
            dry_run,
            now,
        )
        .unwrap()
    }

    fn members(&self) -> MemberState {
        self.routine_state().members.unwrap()
    }
}

fn fixture() -> Fixture {
    crate::scenarios::require_isolated_mutable_fixture("decision_requested::fixture");
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let repo = root.path().join("repo");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(repo.join(".orbit")).unwrap();
    std::fs::write(
        repo.join(".orbit/config.toml"),
        "[decision_channel]\nenabled = true\n",
    )
    .unwrap();
    let git = |args: &[&str]| {
        let status = crate::git_test_support::command()
            .args([
                "-c",
                "user.name=Orbit Test",
                "-c",
                "user.email=orbit-test@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(&repo)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".gitignore"), ".orbit/\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "seed"]);
    let runtime = orbit_core::composition::from_roots(&global, &repo.join(".orbit")).unwrap();
    let jobs = orbit_core::runtime::JobRuns::shared(
        runtime.stored().sqlite_store().unwrap(),
        runtime.base().workspace_id().unwrap(),
    );
    Fixture {
        _root: root,
        global,
        repo,
        runtime,
        jobs,
        runs: std::cell::Cell::new(0),
    }
}

fn decision_routine() -> RoutineDefinition {
    serde_json::from_value(json!({
        "schemaVersion": 1, "name": "decision-request-fixture", "enabled": true,
        "target": "job:decision_request_pipeline",
        "trigger": {"state": {
            "kind": "decision_requested", "owner_machine": "fixture-machine", "branch": "main",
            "debounce_minutes": 2, "max_wait_minutes": 10, "max_items": 50,
            "retries": 1, "deadline_minutes": 90,
        }},
    }))
    .unwrap()
}

/// Claim one already-pending `member_key` through the store's own transitions
/// with a real run bound to the claim (no pipeline worker is spawned).
fn claim_pending(fx: &Fixture, member_key: &str, now: chrono::DateTime<Utc>) -> String {
    use orbit_automation::delivery::digest;
    use orbit_store::contract::KeyedJobRunAdmission;

    let store = fx.runtime.stored().sqlite_store().unwrap();
    let state = fx.routine_state();
    let member = state.members.as_ref().unwrap().pending[member_key].clone();
    let nanos = now.timestamp_nanos_opt().unwrap_or(0);
    let id = digest(format!("attempt:{member_key}:{nanos}").as_bytes());
    let mut attempt = MemberAttempt {
        consumer: state.consumer.clone(),
        kind: StateTriggerKind::DecisionRequested,
        action_key: format!("automation:{id}:1"),
        id,
        member,
        members: Vec::new(),
        attempt: 1,
        max_attempts: 2,
        deadline: now + Duration::minutes(90),
        retry_after: now,
        action_id: None,
        exhausted: false,
    };
    attempt.members = vec![attempt.member.clone()];
    let mut claimed = state.clone();
    claimed.generation += 1;
    claimed.members.as_mut().unwrap().active = Some(attempt.clone());
    assert!(
        store
            .write(|tx| orbit_automation::checkpoint::commit_state(tx, &state, &claimed, None))
            .unwrap()
    );
    let KeyedJobRunAdmission::Admitted(run) = fx
        .jobs
        .insert_automation_job_run(
            "decision_request_pipeline",
            json!({"state_automation": attempt}),
            &attempt.action_key,
        )
        .unwrap()
    else {
        panic!("a fresh fixture attempt must admit its own run");
    };
    attempt.action_id = Some(run.run_id.clone());
    let mut acknowledged = claimed.clone();
    acknowledged.generation += 1;
    acknowledged.members.as_mut().unwrap().active = Some(attempt);
    assert!(
        store
            .write(|tx| orbit_automation::checkpoint::commit_state(
                tx,
                &claimed,
                &acknowledged,
                None
            ))
            .unwrap()
    );
    run.run_id
}

/// Observe `request_id` on `task`, prove a due pass would fire it under
/// `request_id`, then claim it through the store's own transitions with a real
/// run bound to the claim (the same manual claim the task-pilot fixtures use,
/// so no pipeline worker is spawned). Returns the run id.
fn fire(fx: &Fixture, task: &str, request_id: &str, now: chrono::DateTime<Utc>) -> String {
    let runtime = fx.automation_runtime();
    let routine = decision_routine();
    let observed = evaluate_routine(&runtime, &routine, false, now).unwrap();
    assert_eq!(observed.reason, "debouncing", "{observed:?}");
    let members = fx.members();
    assert!(members.pending.contains_key(request_id), "{members:?}");
    assert!(!members.pending.contains_key(task), "{members:?}");
    let due = evaluate_routine(&runtime, &routine, true, now + Duration::minutes(3)).unwrap();
    assert_eq!(due.reason, "would_fire", "{due:?}");
    assert_eq!(due.batch.len(), 1, "{due:?}");
    assert_eq!(due.batch[0].key, request_id);
    assert_eq!(due.batch[0].task_ids, vec![task.to_string()]);
    claim_pending(fx, request_id, now)
}

/// Finish `run_id` as `state` with a conclusively stopped owner: a child
/// that has already exited supplies its pid, as the delivery settlement
/// fixtures do, so owner liveness reads stopped without timing guesses.
fn stop_run(fx: &Fixture, run_id: &str, state: JobRunState) {
    let mut owner = crate::git_test_support::command()
        .args(["hash-object", "--stdin"])
        .current_dir(&fx.repo)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    fx.jobs
        .mark_job_run_running(run_id, Utc::now(), owner.id())
        .unwrap();
    drop(owner.stdin.take());
    assert!(owner.wait().unwrap().success());
    fx.jobs
        .finalize_job_run(run_id, state, Utc::now(), None)
        .unwrap();
}

fn an_open_request_fires_once_per_binding_and_does_not_refire() {
    let fx = fixture();
    fx.install_job();
    let task = fx.task();
    fx.escalate(&task);
    let request = fx.raise_request(&task);
    assert_eq!(
        serde_json::to_value(
            orbit_types::workflow::automation::members::StateTriggerKind::DecisionRequested
        )
        .unwrap(),
        json!("decision_requested")
    );

    let now = Utc::now();
    let run_id = fire(&fx, &task, &request.id, now);
    assert_eq!(fx.members().active.as_ref().unwrap().member.key, request.id);
    assert_eq!(
        fx.members().active.as_ref().unwrap().member.fingerprint,
        request.id
    );

    // A later pass while the run is in flight starts no second run.
    let runtime = fx.automation_runtime();
    let pending = evaluate_routine(
        &runtime,
        &decision_routine(),
        false,
        now + Duration::minutes(4),
    )
    .unwrap();
    assert_eq!(pending.reason, "batch_pending", "{pending:?}");
    assert_eq!(
        fx.members().active.as_ref().unwrap().action_id.as_deref(),
        Some(run_id.as_str())
    );

    // The run finishing with the request still open settles the member as
    // notified at the request's fingerprint; re-observation at the same
    // fingerprint fires nothing again.
    stop_run(&fx, &run_id, JobRunState::Success);
    evaluate_routine(
        &runtime,
        &decision_routine(),
        false,
        now + Duration::minutes(5),
    )
    .unwrap();
    let members = fx.members();
    assert!(members.active.is_none(), "{members:?}");
    assert!(members.pending.is_empty(), "{members:?}");
    assert!(members.failed.is_empty(), "{members:?}");
    assert!(!members.assessed.contains_key(&task), "{members:?}");
    assert_eq!(
        members.assessed[&request.id].resulting_fingerprint,
        request.id
    );
    let again = evaluate_routine(
        &runtime,
        &decision_routine(),
        false,
        now + Duration::minutes(6),
    )
    .unwrap();
    // A non-dry pass over an already-assessed request reports nothing new
    // and starts no attempt.
    assert_eq!(again.reason, "fresh", "{again:?}");
    assert!(again.batch.is_empty(), "{again:?}");
    assert!(
        fx.members().active.is_none(),
        "the same request never refires"
    );
}

fn a_member_settles_when_its_request_is_superseded_before_it_fires() {
    let fx = fixture();
    fx.install_job();
    let task = fx.task();
    fx.escalate(&task);
    let request = fx.raise_request(&task);
    let runtime = fx.automation_runtime();
    let now = Utc::now();
    evaluate_routine(&runtime, &decision_routine(), false, now).unwrap();
    assert!(fx.members().pending.contains_key(&request.id));
    assert!(!fx.members().pending.contains_key(&task));

    // Leaving the block episode supersedes the request (slice 1's rule).
    orbit_core::adapter::tool_execution::run_tool(
        &fx.human(),
        "orbit.task.update",
        json!({"id": task, "status": "backlog"}),
    )
    .unwrap();
    assert_eq!(
        task::get_task_decision_requests(&fx.runtime, &task).unwrap()[0].state,
        DecisionRequestState::Superseded
    );
    evaluate_routine(
        &runtime,
        &decision_routine(),
        false,
        now + Duration::minutes(3),
    )
    .unwrap();
    let members = fx.members();
    assert!(!members.pending.contains_key(&request.id), "{members:?}");
    assert!(members.active.is_none(), "a superseded request never fires");
}

fn an_active_member_settles_when_its_request_is_answered() {
    let fx = fixture();
    fx.install_job();
    let task = fx.task();
    fx.escalate(&task);
    let request = fx.raise_request(&task);
    let now = Utc::now();
    fire(&fx, &task, &request.id, now);

    RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(&fx.runtime),
        &task,
        TaskAutomationUpdate {
            append_history: vec![orbit_types::task::TaskHistoryEntry {
                actor: None,
                at: Utc::now(),
                by: "human:operator".into(),
                event: orbit_types::task::DECISION_ANSWERED_EVENT.into(),
                note: serde_json::to_string(&orbit_types::task::DecisionResolution {
                    actor: None,
                    request_id: request.id.clone(),
                    answer_id: "1".into(),
                    answered_by: "human:operator".into(),
                    provenance: None,
                    consensus_source: None,
                    note: None,
                    answered_at: Utc::now(),
                    precedent: None,
                    model: None,
                    confirmation: None,
                    apply: None,
                    act_apply: None,
                    allowed: None,
                })
                .ok(),
                from_status: None,
                to_status: None,
                operation_id: Some(request.id.clone()),
                decision: None,
                surface: None,
                caller: None,
            }],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        task::get_task_decision_requests(&fx.runtime, &task).unwrap()[0].state,
        orbit_types::task::DecisionRequestState::Answered
    );

    let runtime = fx.automation_runtime();
    evaluate_routine(
        &runtime,
        &decision_routine(),
        false,
        now + Duration::minutes(4),
    )
    .unwrap();
    let members = fx.members();
    assert!(members.active.is_none(), "{members:?}");
    assert!(members.pending.is_empty(), "{members:?}");
    assert!(members.failed.is_empty(), "{members:?}");
    assert!(
        !members.assessed.contains_key(&request.id),
        "an answered request is released, not marked notified: {members:?}"
    );
}

fn an_active_member_settles_when_its_request_is_superseded() {
    let fx = fixture();
    fx.install_job();
    let task = fx.task();
    fx.escalate(&task);
    let request = fx.raise_request(&task);
    let now = Utc::now();
    fire(&fx, &task, &request.id, now);
    orbit_core::adapter::tool_execution::run_tool(
        &fx.human(),
        "orbit.task.update",
        json!({"id": task, "status": "backlog"}),
    )
    .unwrap();
    let runtime = fx.automation_runtime();
    evaluate_routine(
        &runtime,
        &decision_routine(),
        false,
        now + Duration::minutes(4),
    )
    .unwrap();
    let members = fx.members();
    assert!(members.active.is_none(), "{members:?}");
    assert!(members.pending.is_empty(), "{members:?}");
    assert!(members.failed.is_empty(), "{members:?}");
    assert!(!members.assessed.contains_key(&request.id), "{members:?}");
}

fn member_state_from_before_the_variant_still_loads_and_runs() {
    let fx = fixture();
    fx.install_job();
    let runtime = fx.automation_runtime();
    let now = Utc::now();
    // Baseline the consumer so its epoch and branch match the routine.
    evaluate_routine(&runtime, &decision_routine(), false, now).unwrap();
    let state = fx.routine_state();
    let source = serde_json::to_value(&state.baseline).unwrap();
    // The pre-variant shape: pending/failed records naming only kinds and
    // fingerprints that existed before `decision_requested`.
    let old: MemberState = serde_json::from_value(json!({
        "pending": {
            "ORB-99999": {
                "key": "ORB-99999", "task_ids": ["ORB-99999"],
                "fingerprint": "old-episode", "source": source,
                "evidence": {"task_id": "ORB-99999"},
                "first_seen": "2020-01-01T00:00:00Z",
                "changed_at": "2020-01-01T00:00:00Z"
            }
        },
        "active": null,
        "failed": {
            "ORB-99999": {
                "consumer": state.consumer, "kind": "block_escalated",
                "id": "old-attempt",
                "member": {
                    "key": "ORB-99999", "task_ids": ["ORB-99999"],
                    "fingerprint": "older-episode", "source": source,
                    "evidence": {"task_id": "ORB-99999"},
                    "first_seen": "2020-01-01T00:00:00Z",
                    "changed_at": "2020-01-01T00:00:00Z"
                },
                "members": [], "attempt": 1, "max_attempts": 1,
                "deadline": "2020-01-02T00:00:00Z",
                "retry_after": "2020-01-01T00:00:00Z",
                "action_key": "automation:old-attempt:1",
                "action_id": null, "exhausted": true
            }
        },
        "assessed": {}, "withheld": {}, "scan_after": null
    }))
    .unwrap();
    assert_eq!(
        old.failed["ORB-99999"].kind,
        orbit_types::workflow::automation::members::StateTriggerKind::BlockEscalated,
        "a pre-variant failed attempt still deserializes"
    );
    let mut old = old;
    // A checkpoint may not invent failed records, so only the pending
    // pre-variant member is injected; the failed record above is loaded
    // and asserted, not rewritten.
    old.failed.clear();
    let mut next = state.clone();
    next.generation += 1;
    next.members = Some(old);
    let store = fx.runtime.stored().sqlite_store().unwrap();
    assert!(
        store
            .write(|tx| orbit_automation::checkpoint::commit_state(tx, &state, &next, None))
            .unwrap()
    );

    // The old pending member's task is gone, so evaluation runs and the
    // member retires instead of erroring or firing.
    let evaluated = evaluate_routine(&runtime, &decision_routine(), false, now).unwrap();
    assert!(evaluated.state.is_some(), "{evaluated:?}");
    assert!(
        !fx.members().pending.contains_key("ORB-99999"),
        "{:?}",
        fx.members()
    );
    assert!(fx.members().active.is_none());
}

fn a_notification_run_that_does_not_complete_leaves_its_member_to_retry() {
    let fx = fixture();
    fx.install_job();
    let task = fx.task();
    fx.escalate(&task);
    let request = fx.raise_request(&task);
    let runtime = fx.automation_runtime();
    let now = Utc::now();
    let run_id = fire(&fx, &task, &request.id, now);

    stop_run(&fx, &run_id, JobRunState::Failed);
    let routine = decision_routine();
    // The failed run spends one retry: the attempt stays claimed for its
    // next try after the backoff, with no failure record.
    let failed_at = now + Duration::minutes(5);
    let backoff = evaluate_routine(&runtime, &routine, false, failed_at).unwrap();
    assert_eq!(backoff.reason, "retry_backoff", "{backoff:?}");
    let members = fx.members();
    assert!(
        !members.assessed.contains_key(&request.id),
        "a failed notification is not recorded as sent: {members:?}"
    );
    assert!(!members.failed.contains_key(&request.id), "{members:?}");
    let active = members.active.clone().expect("the attempt retries");
    assert_eq!(active.attempt, 2, "{active:?}");
    assert!(active.action_id.is_none(), "{active:?}");
    assert!(!active.exhausted, "{active:?}");
    assert!(active.retry_after > failed_at, "{active:?}");

    // Before retry_after the attempt waits; after it the member re-fires.
    // The detached worker is substituted, so the retry run is only admitted.
    orbit_core::test_support::install_substitute_pipeline_worker(["sh", "-c", "exit 0"]);
    let early = evaluate_routine(
        &runtime,
        &routine,
        false,
        active.retry_after - Duration::seconds(1),
    )
    .unwrap();
    assert_eq!(early.reason, "retry_backoff", "{early:?}");
    assert!(fx.members().active.unwrap().action_id.is_none());
    let refired = evaluate_routine(&runtime, &routine, false, active.retry_after).unwrap();
    assert_eq!(refired.reason, "fired", "{refired:?}");
    assert!(
        refired.batch.iter().any(|member| member.key == request.id),
        "{refired:?}"
    );
    let retry_run = fx
        .members()
        .active
        .and_then(|active| active.action_id)
        .expect("the retry is bound to a new run");
    assert_ne!(retry_run, run_id);

    // The last allowed attempt failing exhausts the budget: only then is
    // the member recorded as failed at its fingerprint. The substitute
    // worker exits without claiming the retry run, and its startup observer
    // settles the run unsuccessfully; wait for that observer to finish.
    let repo_root = fx.runtime.base().paths().repo_root.clone();
    let worker = orbit_core::test_support::pipeline_workers_spawned(&repo_root)
        .into_iter()
        .find_map(|(run, pid)| (run == retry_run).then_some(pid))
        .expect("the retry run launched a worker");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !orbit_core::test_support::pipeline_worker_observer_completed(
        &repo_root, &retry_run, worker,
    ) {
        assert!(
            std::time::Instant::now() < deadline,
            "the retry worker's observer never finished"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let settled = fx.jobs.get_job_run(&retry_run).unwrap().unwrap();
    assert!(
        settled.state.is_terminal() && settled.state != JobRunState::Success,
        "{settled:?}"
    );
    evaluate_routine(
        &runtime,
        &routine,
        false,
        active.retry_after + Duration::minutes(1),
    )
    .unwrap();
    let members = fx.members();
    assert!(members.active.is_none(), "{members:?}");
    assert!(!members.assessed.contains_key(&request.id), "{members:?}");
    assert!(members.failed.contains_key(&request.id), "{members:?}");
}

fn no_member_is_observed_while_the_decision_channel_is_off() {
    let fx = fixture();
    fx.install_job();
    let task = fx.task();
    fx.escalate(&task);
    let request = fx.raise_request(&task);
    std::fs::write(
        fx.repo.join(".orbit/config.toml"),
        "[decision_channel]\nenabled = false\n",
    )
    .unwrap();
    evaluate_routine(
        &fx.automation_runtime(),
        &decision_routine(),
        false,
        Utc::now(),
    )
    .unwrap();
    let members = fx.members();
    assert!(!members.pending.contains_key(&request.id), "{members:?}");
    assert!(!members.pending.contains_key(&task), "{members:?}");
    assert!(members.active.is_none(), "{members:?}");
}

fn a_pending_member_does_not_fire_after_the_decision_channel_is_turned_off() {
    let fx = fixture();
    fx.install_job();
    let task = fx.task();
    fx.escalate(&task);
    let request = fx.raise_request(&task);
    let now = Utc::now();
    evaluate_routine(&fx.automation_runtime(), &decision_routine(), false, now).unwrap();
    assert!(fx.members().pending.contains_key(&request.id));
    std::fs::write(
        fx.repo.join(".orbit/config.toml"),
        "[decision_channel]\nenabled = false\n",
    )
    .unwrap();
    let due = evaluate_routine(
        &fx.automation_runtime(),
        &decision_routine(),
        true,
        now + Duration::minutes(3),
    )
    .unwrap();
    assert_ne!(due.reason, "would_fire", "{due:?}");
    assert!(due.batch.is_empty(), "{due:?}");
}

fn two_open_plugin_requests_on_one_holder_stay_independent() {
    let fx = fixture();
    fx.install_job();
    let holder = fx.plugin_holder("fixture");
    let now = Utc::now();
    let req1 = fx.raise_plugin_request(
        &holder,
        "fixture",
        "R-001",
        "rev-1",
        now - Duration::seconds(20),
    );
    let req2 = fx.raise_plugin_request(
        &holder,
        "fixture",
        "R-002",
        "rev-1",
        now - Duration::seconds(10),
    );
    assert_ne!(req1.id, req2.id);

    let runtime = fx.automation_runtime();
    let routine = decision_routine();

    // After one pass, both request ids are pending under their own keys;
    // neither key is the holder id, and each member's task_ids is [holder].
    let observed = evaluate_routine(&runtime, &routine, false, now).unwrap();
    assert_eq!(observed.reason, "debouncing", "{observed:?}");
    let members = fx.members();
    assert!(members.pending.contains_key(&req1.id), "{members:?}");
    assert!(members.pending.contains_key(&req2.id), "{members:?}");
    assert!(!members.pending.contains_key(&holder), "{members:?}");
    assert_eq!(members.pending[&req1.id].task_ids, vec![holder.clone()]);
    assert_eq!(members.pending[&req2.id].task_ids, vec![holder.clone()]);
    assert_eq!(members.pending[&req1.id].fingerprint, req1.id);
    assert_eq!(members.pending[&req2.id].fingerprint, req2.id);
    assert_eq!(members.pending[&req1.id].evidence["task_id"], holder);
    assert_eq!(members.pending[&req1.id].evidence["request_id"], req1.id);
    assert_eq!(members.pending[&req1.id].evidence["gate"], "plugin_request");

    // Assessing only the first (while the second is still debouncing) leaves
    // the first assessed at its fingerprint and leaves the second pending,
    // with no second attempt for the first.
    let run1 = claim_pending(&fx, &req1.id, now + Duration::seconds(30));
    stop_run(&fx, &run1, JobRunState::Success);
    evaluate_routine(&runtime, &routine, false, now + Duration::minutes(1)).unwrap();
    let members = fx.members();
    assert!(members.active.is_none(), "{members:?}");
    assert_eq!(members.assessed[&req1.id].resulting_fingerprint, req1.id);
    assert!(!members.pending.contains_key(&req1.id), "{members:?}");
    assert!(members.pending.contains_key(&req2.id), "{members:?}");
    assert!(!members.assessed.contains_key(&req2.id), "{members:?}");

    let due_only_second =
        evaluate_routine(&runtime, &routine, true, now + Duration::minutes(3)).unwrap();
    assert_eq!(due_only_second.reason, "would_fire", "{due_only_second:?}");
    assert_eq!(due_only_second.batch.len(), 1, "{due_only_second:?}");
    assert_eq!(due_only_second.batch[0].key, req2.id);

    // Retrying the second leaves the first's assessment untouched.
    let run2 = claim_pending(&fx, &req2.id, now + Duration::minutes(3));
    stop_run(&fx, &run2, JobRunState::Failed);
    let backoff = evaluate_routine(&runtime, &routine, false, now + Duration::minutes(4)).unwrap();
    assert_eq!(backoff.reason, "retry_backoff", "{backoff:?}");
    let members = fx.members();
    assert_eq!(members.assessed[&req1.id].resulting_fingerprint, req1.id);
    assert!(!members.pending.contains_key(&req1.id), "{members:?}");
    assert_eq!(members.active.as_ref().unwrap().member.key, req2.id);

    // Withdrawing only the second releases it without assessing it, and does
    // not re-queue the first.
    fx.withdraw_plugin_request(&holder, "fixture", &req2.id);
    evaluate_routine(&runtime, &routine, false, now + Duration::minutes(5)).unwrap();
    let members = fx.members();
    assert!(members.active.is_none(), "{members:?}");
    assert!(!members.pending.contains_key(&req2.id), "{members:?}");
    assert!(!members.assessed.contains_key(&req2.id), "{members:?}");
    assert!(!members.failed.contains_key(&req2.id), "{members:?}");
    assert_eq!(members.assessed[&req1.id].resulting_fingerprint, req1.id);
    assert!(!members.pending.contains_key(&req1.id), "{members:?}");

    // Raising a new revision of the second becomes pending once under the new
    // request id; a sibling still open at its assessed id does not enter
    // pending (as after a deduped re-raise).
    let req2_v2 = fx.raise_plugin_request(
        &holder,
        "fixture",
        "R-002",
        "rev-2",
        now + Duration::minutes(6),
    );
    assert_ne!(req2_v2.id, req2.id);
    let observed_v2 =
        evaluate_routine(&runtime, &routine, false, now + Duration::minutes(7)).unwrap();
    assert_eq!(observed_v2.reason, "debouncing", "{observed_v2:?}");
    let members = fx.members();
    assert!(members.pending.contains_key(&req2_v2.id), "{members:?}");
    assert!(!members.pending.contains_key(&req1.id), "{members:?}");
    assert_eq!(members.assessed[&req1.id].resulting_fingerprint, req1.id);

    // Superseding a pending (unclaimed) request via a newer revision releases
    // the older pending request without assessing it and queues only the new
    // revision, still leaving the assessed first untouched.
    let req2_v3 = fx.raise_plugin_request(
        &holder,
        "fixture",
        "R-002",
        "rev-3",
        now + Duration::minutes(7) + Duration::seconds(30),
    );
    evaluate_routine(&runtime, &routine, false, now + Duration::minutes(8)).unwrap();
    let members = fx.members();
    assert!(!members.pending.contains_key(&req2_v2.id), "{members:?}");
    assert!(!members.assessed.contains_key(&req2_v2.id), "{members:?}");
    assert!(members.pending.contains_key(&req2_v3.id), "{members:?}");
    assert!(!members.pending.contains_key(&req1.id), "{members:?}");
    assert_eq!(members.assessed[&req1.id].resulting_fingerprint, req1.id);
}

fn plugin_requests_on_in_progress_and_backlog_tasks_respect_status_scope() {
    let fx = fixture();
    fx.install_job();
    let now = Utc::now();

    // Two plugin requests on one backlog task stay independently pending.
    let backlog = fx.task();
    let b1 = fx.raise_plugin_request(
        &backlog,
        "fixture",
        "B-001",
        "rev-1",
        now - Duration::seconds(30),
    );
    let b2 = fx.raise_plugin_request(
        &backlog,
        "fixture",
        "B-002",
        "rev-1",
        now - Duration::seconds(20),
    );

    // An in-progress task with an open plugin_request is observed, while a
    // non-plugin request on an in-progress or someday task stays unobserved.
    let in_progress = fx.task();
    fx.update(json!({"id": in_progress, "status": "in_progress"}));
    let ip_plugin = fx.raise_plugin_request(
        &in_progress,
        "fixture",
        "IP-001",
        "rev-1",
        now - Duration::seconds(15),
    );
    let someday_non_plugin = task::add_task(
        &fx.runtime,
        task::TaskAddParams {
            title: "Someday human question".into(),
            description: "Non-plugin request on someday.".into(),
            status: Some(TaskStatus::Someday),
            ..task::TaskAddParams::default()
        },
    )
    .unwrap();
    let hidden_req = DecisionRequest::new(
        someday_non_plugin.id.clone(),
        DecisionGate::AgentRequest,
        vec![
            DecisionAnswer::plain("1", "Option one", "First choice"),
            DecisionAnswer::plain("2", "Option two", "Second choice"),
        ],
        DecisionBinding::TaskRevision {
            revision: someday_non_plugin.spec_digest(),
            status: TaskStatus::Someday,
            candidate: None,
        },
        "codex".into(),
        now - Duration::seconds(10),
    );
    RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(&fx.runtime),
        &someday_non_plugin.id,
        TaskAutomationUpdate {
            append_history: vec![hidden_req.history_entry("codex")],
            ..Default::default()
        },
    )
    .unwrap();

    let runtime = fx.automation_runtime();
    let routine = decision_routine();
    evaluate_routine(&runtime, &routine, false, now).unwrap();
    let members = fx.members();
    assert!(members.pending.contains_key(&b1.id), "{members:?}");
    assert!(members.pending.contains_key(&b2.id), "{members:?}");
    assert!(members.pending.contains_key(&ip_plugin.id), "{members:?}");
    assert!(
        !members.pending.contains_key(&hidden_req.id),
        "non-plugin requests outside the four core statuses stay unobserved: {members:?}"
    );
    assert!(!members.pending.contains_key(&backlog), "{members:?}");
    assert!(!members.pending.contains_key(&in_progress), "{members:?}");
}

fn legacy_task_keyed_pending_member_rekeys_and_preserves_debounce() {
    let fx = fixture();
    fx.install_job();
    let task = fx.task();
    fx.escalate(&task);
    let request = fx.raise_request(&task);
    let runtime = fx.automation_runtime();
    let routine = decision_routine();

    let t0 = chrono::DateTime::parse_from_rfc3339("2026-12-17T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let legacy_seen = t0 - Duration::minutes(1);

    // Initialize consumer baseline, then seed a legacy task-keyed pending
    // record whose fingerprint matches the open request id.
    evaluate_routine(&runtime, &routine, false, t0 - Duration::minutes(5)).unwrap();
    let source = fx.routine_state().baseline;
    let mut legacy = MemberState::default();
    legacy.pending.insert(
        task.clone(),
        StateMember {
            key: task.clone(),
            task_ids: vec![task.clone()],
            fingerprint: request.id.clone(),
            source,
            evidence: json!({"task_id": task, "request_id": request.id}),
            first_seen: legacy_seen,
            changed_at: legacy_seen,
            crew: None,
        },
    );
    fx.seed_members(legacy);

    // At t0 (1 minute after legacy changed_at, with debounce_minutes = 2),
    // migration rekeys to the request id, preserves timestamps, removes the
    // task-id key, does not assess the request, and keeps it debouncing.
    let migrated = evaluate_routine(&runtime, &routine, false, t0).unwrap();
    assert_eq!(migrated.reason, "debouncing", "{migrated:?}");
    let members = fx.members();
    assert!(!members.pending.contains_key(&task), "{members:?}");
    assert!(
        members.assessed.is_empty(),
        "migration must not assess: {members:?}"
    );
    let entry = members
        .pending
        .get(&request.id)
        .expect("rekeyed under request id");
    assert_eq!(entry.key, request.id);
    assert_eq!(entry.fingerprint, request.id);
    assert_eq!(entry.task_ids, vec![task.clone()]);
    assert_eq!(entry.first_seen, legacy_seen);
    assert_eq!(entry.changed_at, legacy_seen);
    assert_eq!(entry.evidence["request_id"], request.id);

    // One minute later (2 minutes after preserved changed_at), the migrated
    // member is due and fires under the request id.
    let due = evaluate_routine(&runtime, &routine, true, t0 + Duration::minutes(1)).unwrap();
    assert_eq!(due.reason, "would_fire", "{due:?}");
    assert_eq!(due.batch.len(), 1, "{due:?}");
    assert_eq!(due.batch[0].key, request.id);
    assert_eq!(due.batch[0].task_ids, vec![task]);
}

fn legacy_task_keyed_assessment_and_stale_records_migrate_cleanly() {
    let fx = fixture();
    fx.install_job();
    let now = Utc::now();

    let holder = fx.plugin_holder("fixture");
    let req1 = fx.raise_plugin_request(
        &holder,
        "fixture",
        "S-001",
        "rev-1",
        now - Duration::seconds(20),
    );
    let req2 = fx.raise_plugin_request(
        &holder,
        "fixture",
        "S-002",
        "rev-1",
        now - Duration::seconds(10),
    );

    let other_task = fx.task();
    let fresh_req = fx.raise_plugin_request(
        &other_task,
        "fixture",
        "O-001",
        "rev-1",
        now - Duration::seconds(5),
    );

    let runtime = fx.automation_runtime();
    let routine = decision_routine();
    evaluate_routine(&runtime, &routine, false, now - Duration::minutes(5)).unwrap();
    let source = fx.routine_state().baseline;

    // Seed a legacy task-keyed assessment matching req1 on `holder`, plus
    // stale task-keyed assessed and pending records on `other_task` matching
    // no open request.
    let original_assessment = MemberAssessment {
        input_fingerprint: req1.id.clone(),
        resulting_fingerprint: req1.id.clone(),
        ready: true,
        receipt_id: "legacy-receipt-1".into(),
    };
    let mut legacy = MemberState::default();
    legacy
        .assessed
        .insert(holder.clone(), original_assessment.clone());
    legacy.assessed.insert(
        other_task.clone(),
        MemberAssessment {
            input_fingerprint: "dr-stale-assessed".into(),
            resulting_fingerprint: "dr-stale-assessed".into(),
            ready: true,
            receipt_id: "legacy-stale-receipt".into(),
        },
    );
    legacy.pending.insert(
        other_task.clone(),
        StateMember {
            key: other_task.clone(),
            task_ids: vec![other_task.clone()],
            fingerprint: "dr-stale-pending".into(),
            source,
            evidence: json!({"task_id": other_task}),
            first_seen: now - Duration::minutes(10),
            changed_at: now - Duration::minutes(10),
            crew: None,
        },
    );
    fx.seed_members(legacy);

    // Migration rekeys req1's assessment, removes both task-id entries,
    // queues sibling req2 and fresh_req, and starts no duplicate for req1.
    let migrated = evaluate_routine(&runtime, &routine, false, now).unwrap();
    assert_eq!(migrated.reason, "debouncing", "{migrated:?}");
    let members = fx.members();
    assert!(!members.assessed.contains_key(&holder), "{members:?}");
    assert!(!members.assessed.contains_key(&other_task), "{members:?}");
    assert!(!members.pending.contains_key(&holder), "{members:?}");
    assert!(!members.pending.contains_key(&other_task), "{members:?}");
    assert_eq!(members.assessed.get(&req1.id), Some(&original_assessment));
    assert!(!members.pending.contains_key(&req1.id), "{members:?}");
    assert!(members.pending.contains_key(&req2.id), "{members:?}");
    assert!(members.pending.contains_key(&fresh_req.id), "{members:?}");

    let due = evaluate_routine(&runtime, &routine, true, now + Duration::minutes(3)).unwrap();
    assert_eq!(due.reason, "would_fire", "{due:?}");
    let due_keys: std::collections::BTreeSet<&str> =
        due.batch.iter().map(|entry| entry.key.as_str()).collect();
    assert!(
        !due_keys.contains(req1.id.as_str()),
        "rekeyed assessment suppresses duplicate attempt: {due:?}"
    );
    assert!(due_keys.contains(req2.id.as_str()), "{due:?}");
    assert!(due_keys.contains(fresh_req.id.as_str()), "{due:?}");
}

/// The retained record a member leaves when its attempts are exhausted.
fn exhausted_record(
    fx: &Fixture,
    member: &StateMember,
    now: chrono::DateTime<Utc>,
) -> MemberAttempt {
    MemberAttempt {
        consumer: fx.routine_state().consumer,
        kind: StateTriggerKind::DecisionRequested,
        id: format!("exhausted-{}", member.key),
        action_key: format!("automation:exhausted-{}:2", member.key),
        member: member.clone(),
        members: Vec::new(),
        attempt: 2,
        max_attempts: 2,
        deadline: now,
        retry_after: now,
        action_id: None,
        exhausted: true,
    }
}

fn assessment(request_id: &str) -> MemberAssessment {
    MemberAssessment {
        input_fingerprint: request_id.into(),
        resulting_fingerprint: request_id.into(),
        ready: true,
        receipt_id: format!("receipt-{request_id}"),
    }
}

fn unreadable_tasks_keep_their_indexed_members_while_healthy_requests_dispatch() {
    let fx = fixture();
    fx.install_job();
    let now = Utc::now();
    let corrupt = fx.task();
    let unreadable = fx.task();
    let raised = |task: &str, subject: &str| {
        fx.raise_plugin_request(task, "fixture", subject, "rev-1", now)
            .id
    };
    let pending = raised(&corrupt, "pending");
    let assessed = raised(&corrupt, "assessed");
    let withheld = raised(&corrupt, "withheld");
    let failed = raised(&corrupt, "failed");
    let pilot = raised(&unreadable, "pilot");

    fx.evaluate(false, now);
    let mut members = fx.members();
    for key in [&pending, &assessed, &withheld, &failed, &pilot] {
        assert!(members.pending.contains_key(key), "{members:?}");
        assert!(
            fx.runtime
                .stored()
                .stores()
                .tasks()
                .decision_request_task_id(key)
                .unwrap()
                .is_some(),
            "the observation indexes the owner"
        );
    }
    members.pending.remove(&assessed);
    members
        .assessed
        .insert(assessed.clone(), assessment(&assessed));
    members
        .withheld
        .insert(withheld.clone(), "held".to_string());
    let record = exhausted_record(&fx, &members.pending.remove(&failed).unwrap(), now);
    members.failed.insert(failed.clone(), record);
    // Attached before the damage, so only the blob removal differs.
    fx.attach_artifact(&corrupt);
    fx.seed_members(members.clone());

    fx.corrupt_bundle(&corrupt);
    fx.damage_pilot_evidence(&unreadable);
    let healthy = fx.task();
    let open = raised(&healthy, "healthy");

    // Absorbs the healthy request and keeps every damaged record.
    fx.evaluate(false, now + Duration::minutes(1));
    let after = fx.members();
    assert!(after.pending.contains_key(&open), "{after:?}");
    for key in [&pending, &withheld, &pilot] {
        assert_eq!(
            after.pending.get(key),
            members.pending.get(key),
            "{after:?}"
        );
    }
    assert_eq!(after.assessed, members.assessed, "{after:?}");
    assert_eq!(after.failed, members.failed, "{after:?}");
    assert_eq!(after.withheld, members.withheld, "{after:?}");

    // The damaged members are due too, and are held out of the batch.
    let due = fx.evaluate(true, now + Duration::minutes(5));
    assert_eq!(due.reason, "would_fire", "{due:?}");
    let keys: Vec<&str> = due.batch.iter().map(|entry| entry.key.as_str()).collect();
    assert_eq!(keys, [open.as_str()], "{due:?}");
}

fn unreadable_tasks_keep_their_unindexed_members_until_they_can_be_read() {
    let fx = fixture();
    fx.install_job();
    let now = Utc::now();
    let damaged = fx.task();
    let healthy = fx.task();
    fx.attach_artifact(&damaged);
    let raised = |task: &str, subject: &str| {
        fx.raise_plugin_request(task, "fixture", subject, "rev-1", now)
            .id
    };
    let pending = raised(&damaged, "pending");
    let assessed = raised(&damaged, "assessed");
    let failed = raised(&damaged, "failed");
    let legacy = raised(&damaged, "legacy");
    let closed_request = fx.raise_plugin_request(&healthy, "fixture", "closed", "rev-1", now);
    let closed = closed_request.id.clone();
    fx.withdraw_plugin_request(&healthy, "fixture", &closed);

    let (blob, bytes) = fx.corrupt_bundle(&damaged);
    fx.evaluate(false, now - Duration::minutes(5));
    // Replace the damaged task's owner rows: none of its own keys resolve,
    // and the closed key gets a second owner, so it must be listed too.
    let tasks = fx.runtime.stored().stores().tasks();
    assert!(
        tasks
            .record_task_decision_snapshots(&[TaskDecisionSnapshot {
                task_id: damaged.clone(),
                stamp: Default::default(),
                projection_key: String::new(),
                observed_at: now,
                requests: vec![closed_request],
                history: Vec::new(),
            }])
            .unwrap()
    );
    for key in [&pending, &assessed, &failed, &legacy, &closed] {
        assert_eq!(tasks.decision_request_task_id(key).unwrap(), None, "{key}");
    }
    let source = fx.routine_state().baseline;
    let member = |key: &str| StateMember {
        key: key.into(),
        task_ids: vec![damaged.clone()],
        fingerprint: key.into(),
        source: source.clone(),
        evidence: json!({"task_id": damaged, "request_id": key}),
        first_seen: now,
        changed_at: now,
        crew: None,
    };
    let mut members = MemberState::default();
    members.pending.insert(pending.clone(), member(&pending));
    members
        .assessed
        .insert(assessed.clone(), assessment(&assessed));
    members
        .failed
        .insert(failed.clone(), exhausted_record(&fx, &member(&failed), now));
    members
        .assessed
        .insert(damaged.clone(), assessment(&legacy));
    let mut seeded = members.clone();
    seeded.assessed.insert(closed.clone(), assessment(&closed));
    fx.seed_members(seeded);

    // The closed request is listed, so it retires; the rest cannot be
    // confirmed closed.
    fx.evaluate(false, now);
    let after = fx.members();
    assert_eq!(after.pending, members.pending, "{after:?}");
    assert_eq!(after.assessed, members.assessed, "{after:?}");
    assert_eq!(after.failed, members.failed, "{after:?}");

    std::fs::write(blob, bytes).unwrap();
    fx.withdraw_plugin_request(&damaged, "fixture", &pending);
    fx.evaluate(false, now + Duration::minutes(1));
    let repaired = fx.members();
    assert!(!repaired.pending.contains_key(&pending), "{repaired:?}");
    assert!(repaired.assessed.contains_key(&assessed), "{repaired:?}");
    assert!(repaired.assessed.contains_key(&legacy), "{repaired:?}");
    assert!(!repaired.assessed.contains_key(&damaged), "{repaired:?}");
}

fn a_task_that_lost_its_envelope_keeps_its_members() {
    let fx = fixture();
    fx.install_job();
    let now = Utc::now();
    let damaged = fx.task();
    let key = fx
        .raise_plugin_request(&damaged, "fixture", "pending", "rev-1", now)
        .id;
    fx.evaluate(false, now);
    let members = fx.members();
    assert!(members.pending.contains_key(&key), "{members:?}");

    // A finished task is outside the observation page, so only the recheck
    // of its retained member reads the damaged bundle.
    fx.update(json!({"id": damaged, "status": "rejected"}));
    std::fs::remove_file(fx.bundle(&damaged).join("task.yaml")).unwrap();
    fx.evaluate(false, now + Duration::minutes(1));
    assert_eq!(fx.members().pending, members.pending);
}

fn an_in_flight_notification_settles_when_its_task_becomes_unreadable() {
    let fx = fixture();
    fx.install_job();
    let now = Utc::now();
    let task = fx.task();
    fx.escalate(&task);
    let request = fx.raise_request(&task);
    fx.attach_artifact(&task);
    let run_id = fire(&fx, &task, &request.id, now);
    stop_run(&fx, &run_id, JobRunState::Success);
    let (blob, bytes) = fx.corrupt_bundle(&task);

    // A filesystem failure is not isolated: the evaluation fails. Root reads
    // any mode, so the denial is only provable as another user.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(&blob, bytes).unwrap();
        std::fs::set_permissions(&blob, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&blob).is_err() {
            let error = evaluate_routine(
                &fx.automation_runtime(),
                &decision_routine(),
                false,
                now + Duration::minutes(4),
            )
            .unwrap_err();
            assert!(fx.members().active.is_some(), "{error}");
        }
        std::fs::remove_file(&blob).unwrap();
    }

    fx.evaluate(false, now + Duration::minutes(5));
    let members = fx.members();
    assert!(members.active.is_none(), "{members:?}");
    assert!(members.assessed.contains_key(&request.id), "{members:?}");
}

crate::scenario_table!(
    mutable_scenarios,
    an_open_request_fires_once_per_binding_and_does_not_refire,
    a_member_settles_when_its_request_is_superseded_before_it_fires,
    an_active_member_settles_when_its_request_is_answered,
    an_active_member_settles_when_its_request_is_superseded,
    member_state_from_before_the_variant_still_loads_and_runs,
    a_notification_run_that_does_not_complete_leaves_its_member_to_retry,
    no_member_is_observed_while_the_decision_channel_is_off,
    a_pending_member_does_not_fire_after_the_decision_channel_is_turned_off,
    two_open_plugin_requests_on_one_holder_stay_independent,
    plugin_requests_on_in_progress_and_backlog_tasks_respect_status_scope,
    legacy_task_keyed_pending_member_rekeys_and_preserves_debounce,
    legacy_task_keyed_assessment_and_stale_records_migrate_cleanly,
    unreadable_tasks_keep_their_indexed_members_while_healthy_requests_dispatch,
    unreadable_tasks_keep_their_unindexed_members_until_they_can_be_read,
    a_task_that_lost_its_envelope_keeps_its_members,
    an_in_flight_notification_settles_when_its_task_becomes_unreadable,
);
