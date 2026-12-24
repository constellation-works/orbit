//! An owner run whose agent an Orbit upgrade refused mid-step did not judge
//! its task. The run ends `held` (`upgrade_pending`), finalization returns
//! the task to the backlog instead of blocking it, and admission takes it
//! again, so its next run resumes the candidate the failure handoff held.

use chrono::{Duration, Utc};
use fs2::FileExt;
use orbit_common::fs::generation::{
    Access, CompatibilityIdentity, GenerationGuard, LedgerCompatibility, ParticipantRequest,
    ParticipantRole, PendingSwitch,
};
use orbit_core::adapter::command::ToolEntryPoint;
use orbit_core::app::run::ReliabilityWindow;
use orbit_core::app::task;
use orbit_engine::RunLifecycle;
use orbit_store::contract::JobRunStepParams;
use orbit_types::task::TaskDecision;
use orbit_types::task::TaskStatus;
use orbit_types::tool::{McpCapability, ToolSessionContext};
#[cfg(unix)]
use orbit_types::workflow::ExecutorSandboxKind;
#[cfg(unix)]
use orbit_types::workflow::activity_job::{ActivityV2Spec, AgentLoopSpec, Provider};
use orbit_types::workflow::{
    AgentBlocker, HeldFailure, JobRunState, JobTargetType, UPGRADE_PENDING_ERROR_CODE,
    UPGRADE_PENDING_REQUEUED_EVENT, UPGRADE_READMISSION_EXHAUSTED_EVENT,
    UPGRADE_READMISSION_RESET_EVENT,
};
use serde_json::json;
use std::collections::BTreeMap;

use super::dispatch_admission::isolated;
#[cfg(unix)]
use super::provider_failure_hold::FakeCodex;
use super::provider_failure_hold::{Fixture, fixture};

const CREWS: &str = r#"[workflow]
default_crew = "sol"
medium_complexity_crews = ["sol"]

[crews.sol]
provider = "codex"
model = "sol-model"
"#;

fn hold_upgrade_refusal(fx: &Fixture, run: &str, message: &str) {
    let now = Utc::now();
    let host = orbit_core::test_support::EngineHost::new(&fx.runtime);
    host.complete_job_run_step(
        run,
        &JobRunStepParams {
            lock_wait_ms: None,
            step_index: 1,
            target_type: JobTargetType::Activity,
            target_id: "implement_one".to_string(),
            started_at: now,
            finished_at: now,
            duration_ms: Some(1),
            exit_code: Some(0),
            agent_response_json: None,
            state: JobRunState::Held,
            error_code: Some(UPGRADE_PENDING_ERROR_CODE.to_string()),
            error_message: Some(message.to_string()),
        },
    )
    .unwrap();
    host.finalize_job_run(run, JobRunState::Held, now, Some(1))
        .unwrap();
    assert_eq!(
        orbit_core::app::run::show_job_run(&fx.runtime, run)
            .unwrap()
            .state,
        JobRunState::Held
    );
}

#[test]
fn an_upgrade_refused_run_returns_its_task_to_the_backlog() {
    if !isolated("upgrade_pending_requeue::an_upgrade_refused_run_returns_its_task_to_the_backlog")
    {
        return;
    }
    let fx = fixture(CREWS);
    let task = fx.task("sol");
    let run = fx.admit(&task, "sol");
    let blocker = AgentBlocker {
        kind: "orbit_upgrade_admission_refused".to_string(),
        evidence: "every orbit command was refused".to_string(),
        requires_os: None,
    };
    hold_upgrade_refusal(&fx, &run, &blocker.step_failure_message());

    assert_eq!(fx.status(&task), TaskStatus::Backlog);
    let history = task::get_task_history(fx.runtime.stored(), &task).unwrap();
    let entry = history.last().expect("the requeue is recorded");
    assert_eq!(entry.event, UPGRADE_PENDING_REQUEUED_EVENT, "{entry:?}");
    assert_eq!(entry.to_status, Some(TaskStatus::Backlog), "{entry:?}");
    assert_eq!(
        entry.decision,
        Some(TaskDecision::AgentBlocked {
            blocker: blocker.clone()
        }),
        "the requeue records the declared blocker typed"
    );
    assert_eq!(
        entry.agent_blocker_kind(),
        Some("orbit_upgrade_admission_refused")
    );
    assert!(
        entry
            .note
            .as_deref()
            .is_some_and(|note| note.contains(&run)),
        "the requeue names the run: {entry:?}"
    );
    assert!(
        fx.admitted(&task, &["sol"]),
        "admission takes the task again, on the same crew"
    );
}

fn refusal() -> String {
    AgentBlocker {
        kind: "orbit_upgrade_admission_refused".to_string(),
        evidence: "every orbit command was refused".to_string(),
        requires_os: None,
    }
    .step_failure_message()
}

/// A live waiter's pending generation switch under `fx`'s global root, held
/// until the returned file is dropped.
fn pending_switch(fx: &Fixture) -> std::fs::File {
    let global = fx.runtime.base().paths().global_dir.clone();
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(global.join(".generation-pending.json"))
        .unwrap();
    file.lock_exclusive().unwrap();
    let compatibility = LedgerCompatibility {
        version: 1,
        writer_floor: 1,
        reader_floor: 1,
    };
    let switch = PendingSwitch {
        pid: 9999,
        role: ParticipantRole::Command,
        digest: "test-digest".into(),
        target: CompatibilityIdentity {
            store_schema: compatibility,
            task_registry: LedgerCompatibility::default(),
            workspace_layout: compatibility,
            features: BTreeMap::new(),
            feature_floors: BTreeMap::new(),
        },
        requested_at: Utc::now(),
        deadline: Utc::now() + chrono::Duration::seconds(60),
        refresh: false,
    };
    serde_json::to_writer(&file, &switch).unwrap();
    orbit_common::fs::io::sync_file(&file).unwrap();
    assert!(orbit_common::fs::generation::pending_switch(&global).is_some());
    file
}

fn settle(fx: &Fixture, switch: std::fs::File) {
    switch.unlock().unwrap();
    drop(switch);
    let global = fx.runtime.base().paths().global_dir.clone();
    std::fs::remove_file(global.join(".generation-pending.json")).unwrap();
}

fn events(fx: &Fixture, task: &str, event: &str) -> usize {
    task::get_task_history(fx.runtime.stored(), task)
        .unwrap()
        .iter()
        .filter(|entry| entry.event == event)
        .count()
}

/// [ORB-32026] Replaying ORB-31915: the same upgrade refusal on every
/// attempt. The first two return the task to the backlog; the third blocks
/// it with the candidate kept, so no fourth worker starts, a stale
/// finalization changes nothing, and exactly one attention item names the
/// attempts, the blocker, the candidate and the next safe action.
#[test]
fn the_third_upgrade_refusal_blocks_the_task_before_a_fourth_start() {
    if !isolated(
        "upgrade_pending_requeue::the_third_upgrade_refusal_blocks_the_task_before_a_fourth_start",
    ) {
        return;
    }
    let fx = fixture(CREWS);
    let task = fx.task("sol");
    let mut runs = Vec::new();
    for attempt in 1..=3 {
        assert!(fx.admitted(&task, &["sol"]), "attempt {attempt} starts");
        let run = fx.admit(&task, "sol");
        hold_upgrade_refusal(&fx, &run, &refusal());
        runs.push(run);
        let expected = if attempt < 3 {
            TaskStatus::Backlog
        } else {
            TaskStatus::Blocked
        };
        assert_eq!(fx.status(&task), expected, "attempt {attempt}");
    }
    assert!(!fx.admitted(&task, &["sol"]), "no fourth start");

    // A stale finalization of the exhausting run mints nothing.
    let _ = orbit_core::test_support::EngineHost::new(&fx.runtime).finalize_job_run(
        &runs[2],
        JobRunState::Held,
        Utc::now(),
        Some(1),
    );
    assert_eq!(fx.status(&task), TaskStatus::Blocked);
    assert_eq!(events(&fx, &task, UPGRADE_PENDING_REQUEUED_EVENT), 2);
    assert_eq!(events(&fx, &task, UPGRADE_READMISSION_EXHAUSTED_EVENT), 1);

    let attention =
        orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
            &fx.runtime,
            "orbit.attention",
            json!({"kind": "blocked"}),
            None,
            None,
            ToolEntryPoint::Mcp,
            ToolSessionContext {
                effective_capabilities: [McpCapability::Operator].into(),
                ..Default::default()
            },
        )
        .unwrap()
        .value;
    let items: Vec<_> = attention["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item.to_string().contains(&task))
        .collect();
    assert_eq!(items.len(), 1, "{attention:#}");
    let item = items[0].to_string();
    for run in &runs {
        assert!(item.contains(run.as_str()), "{run} in {item}");
    }
    for named in [
        "orbit_upgrade_admission_refused",
        "candidate: kept from run",
        "next: once the upgrade settles",
        "task requeue",
    ] {
        assert!(item.contains(named), "{named} in {item}");
    }
}

/// [ORB-32026] An operator's reasoned requeue of the exhausted task starts a
/// new audited episode, but only once compatibility is rechecked: while an
/// upgrade is still pending it is refused with nothing written. Before
/// exhaustion, admission defers a refused task while the upgrade is pending
/// and takes it once it settles.
#[test]
fn an_operator_reset_starts_a_new_episode_only_after_the_upgrade_settles() {
    if !isolated(
        "upgrade_pending_requeue::an_operator_reset_starts_a_new_episode_only_after_the_upgrade_settles",
    ) {
        return;
    }
    let fx = fixture(CREWS);
    let task = fx.task("sol");
    let run = fx.admit(&task, "sol");
    hold_upgrade_refusal(&fx, &run, &refusal());
    let switch = pending_switch(&fx);
    assert_eq!(
        fx.exclusion(&task, &["sol"])["reason"],
        "upgrade_pending",
        "a pending upgrade defers the requeued task"
    );
    settle(&fx, switch);
    assert!(fx.admitted(&task, &["sol"]), "a settled upgrade admits it");
    for _ in 0..2 {
        let run = fx.admit_exited(&task, "sol");
        hold_upgrade_refusal(&fx, &run, &refusal());
    }
    assert_eq!(fx.status(&task), TaskStatus::Blocked);

    let switch = pending_switch(&fx);
    let refused = task::requeue_task_as_operator(
        &fx.runtime,
        &task,
        "upgrade finished",
        task::OperatorRequeueDisposition::Resume,
        Some("operator"),
    )
    .unwrap_err();
    assert!(refused.to_string().contains("still waiting"), "{refused}");
    assert_eq!(fx.status(&task), TaskStatus::Blocked, "nothing changed");
    assert_eq!(events(&fx, &task, UPGRADE_READMISSION_RESET_EVENT), 0);

    settle(&fx, switch);
    task::requeue_task_as_operator(
        &fx.runtime,
        &task,
        "upgrade finished",
        task::OperatorRequeueDisposition::Resume,
        Some("operator"),
    )
    .unwrap();
    assert_eq!(fx.status(&task), TaskStatus::Backlog);
    let history = task::get_task_history(fx.runtime.stored(), &task).unwrap();
    let reset = history
        .iter()
        .find(|entry| entry.event == UPGRADE_READMISSION_RESET_EVENT)
        .expect("the reset is audited");
    assert_eq!(reset.by, "operator");
    assert!(
        reset
            .note
            .as_deref()
            .is_some_and(|note| note.contains("upgrade finished")),
        "{reset:?}"
    );

    // The new episode allows its own automatic retries.
    assert!(fx.admitted(&task, &["sol"]));
    let run = fx.admit(&task, "sol");
    hold_upgrade_refusal(&fx, &run, &refusal());
    assert_eq!(fx.status(&task), TaskStatus::Backlog);
}

/// A waiter's pending record, held but not yet readable: it is still being
/// published, or its content is corrupt.
fn unreadable_pending(fx: &Fixture) -> std::fs::File {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(
            fx.runtime
                .base()
                .paths()
                .global_dir
                .join(".generation-pending.json"),
        )
        .unwrap();
    file.lock_exclusive().unwrap();
    file
}

/// Set the newest migration the live participants carry that this binary's
/// writers do not keep. A high one is the refusal an in-activity writer meets
/// with no switch pending; 0 lifts it.
fn set_live_barrier(fx: &Fixture, floor: u32) {
    let path = fx
        .runtime
        .base()
        .paths()
        .global_dir
        .join(".generation-compat.json");
    let mut record: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    record["envelope"]["store_schema"]["max_writer_floor"] = json!(floor);
    orbit_common::fs::io::atomic_write_text(&path, &record.to_string()).unwrap();
}

/// A live registered participant of this build, held until dropped.
fn live_participant(fx: &Fixture) -> GenerationGuard {
    GenerationGuard::for_process(
        &orbit_common::EnvSnapshot::capture(),
        &fx.runtime.base().paths().global_dir,
        ParticipantRequest {
            identity: &orbit_core::app::host::compiled_compatibility(),
            role: ParticipantRole::Command,
            handover: None,
            access: Access::Write,
            in_activity: false,
        },
        || Ok(0),
    )
    .unwrap()
}

/// [ORB-32107] Compatibility that cannot be observed does not clear a
/// refused task: a held pending record that cannot be decoded, or live
/// participants that still refuse the binary with no switch pending, keep
/// readiness deferred and an operator's reset refused with nothing written.
#[test]
fn unobservable_or_refusing_compatibility_keeps_a_refused_task_deferred() {
    if !isolated(
        "upgrade_pending_requeue::unobservable_or_refusing_compatibility_keeps_a_refused_task_deferred",
    ) {
        return;
    }
    let fx = fixture(CREWS);
    let task = fx.task("sol");
    let run = fx.admit(&task, "sol");
    hold_upgrade_refusal(&fx, &run, &refusal());
    assert!(
        fx.admitted(&task, &["sol"]),
        "nothing stands in the way yet"
    );

    let held = unreadable_pending(&fx);
    let excluded = fx.exclusion(&task, &["sol"]);
    assert_eq!(excluded["reason"], "upgrade_pending", "{excluded}");
    assert!(
        excluded["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("could not be observed")),
        "{excluded}"
    );
    settle(&fx, held);
    assert!(fx.admitted(&task, &["sol"]), "a removed record clears it");

    let _participant = live_participant(&fx);
    set_live_barrier(&fx, 1_000_000);
    let excluded = fx.exclusion(&task, &["sol"]);
    assert_eq!(excluded["reason"], "upgrade_pending", "{excluded}");
    assert!(
        excluded["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("still refuse")),
        "{excluded}"
    );

    for _ in 0..2 {
        set_live_barrier(&fx, 0);
        let run = fx.admit_exited(&task, "sol");
        hold_upgrade_refusal(&fx, &run, &refusal());
    }
    assert_eq!(fx.status(&task), TaskStatus::Blocked);
    let reset = |fx: &Fixture| {
        task::requeue_task_as_operator(
            &fx.runtime,
            &task,
            "upgrade finished",
            task::OperatorRequeueDisposition::Resume,
            Some("operator"),
        )
    };
    let history_len = task::get_task_history(fx.runtime.stored(), &task)
        .unwrap()
        .len();
    let held = unreadable_pending(&fx);
    let refused = reset(&fx).unwrap_err();
    assert!(
        refused.to_string().contains("could not be observed"),
        "{refused}"
    );
    settle(&fx, held);
    set_live_barrier(&fx, 1_000_000);
    let refused = reset(&fx).unwrap_err();
    assert!(refused.to_string().contains("still refuse"), "{refused}");
    assert_eq!(fx.status(&task), TaskStatus::Blocked, "nothing changed");
    assert_eq!(
        task::get_task_history(fx.runtime.stored(), &task)
            .unwrap()
            .len(),
        history_len,
        "the history is untouched"
    );
    assert_eq!(events(&fx, &task, UPGRADE_READMISSION_RESET_EVENT), 0);

    set_live_barrier(&fx, 0);
    reset(&fx).unwrap();
    assert_eq!(fx.status(&task), TaskStatus::Backlog);
    assert_eq!(events(&fx, &task, UPGRADE_READMISSION_RESET_EVENT), 1);
    assert!(
        fx.admitted(&task, &["sol"]),
        "the cleared task is readmitted"
    );
}

#[test]
fn upgrade_pending_held_classification_is_local_only() {
    for (code, message) in [
        (
            Some(UPGRADE_PENDING_ERROR_CODE),
            Some("orbit.task.add was refused by upgrade admission"),
        ),
        (
            None,
            Some(
                "[upgrade_pending] kind=orbit_upgrade_admission_refused\n\
                 every orbit command was refused",
            ),
        ),
    ] {
        let held = HeldFailure::of_local(code, message);
        assert_eq!(held, Some(HeldFailure::UpgradePending));
        assert_eq!(
            held.map(HeldFailure::error_code),
            Some(UPGRADE_PENDING_ERROR_CODE)
        );
        assert_eq!(
            HeldFailure::of(code, message),
            None,
            "shared classification must not hold claimed leaves on upgrade_pending"
        );
        assert_eq!(
            HeldFailure::of_claimed_leaf(code, message),
            None,
            "claimed leaves keep their release-based accounting"
        );
    }
    assert_eq!(
        HeldFailure::of_local(Some("implementation_incomplete"), Some("remaining work")),
        None
    );
}

#[cfg(unix)]
#[test]
fn owner_local_upgrade_pending_run_ends_held_and_passes_parent_guards() {
    if !isolated(
        "upgrade_pending_requeue::owner_local_upgrade_pending_run_ends_held_and_passes_parent_guards",
    ) {
        return;
    }

    let fx = fixture(CREWS);
    let git = |repo: &std::path::Path, args: &[&str]| {
        let output = crate::git_test_support::run(repo, args).unwrap();
        assert!(output.success, "{args:?}: {}", output.stderr);
        output.stdout.trim().to_string()
    };
    git(&fx.repo, &["init", "-b", "main"]);
    git(
        &fx.repo,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ],
    );
    let origin = fx.repo.parent().unwrap().join("origin.git");
    std::fs::create_dir_all(&origin).unwrap();
    git(&origin, &["init", "--bare", "-q"]);
    git(
        &fx.repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&fx.repo, &["push", "-q", "origin", "main"]);

    let cli = FakeCodex::named(&fx.repo, "codex", "");
    let mut executor: orbit_types::resource::ExecutorResource =
        serde_yaml::from_str(include_str!("../../assets/executors/codex.yaml")).unwrap();
    executor.spec.command = Some(cli.path.display().to_string());
    executor.spec.sandbox = Some(ExecutorSandboxKind::Off);
    fx.runtime
        .stored()
        .upsert_executor_def(&executor.spec.into_executor_def(executor.metadata.name))
        .unwrap();

    let resources = fx.runtime.base().global_root().join("resources");
    let activities = resources.join("activities");
    std::fs::create_dir_all(&activities).unwrap();
    for (name, content) in [
        (
            "worktree_setup.yaml",
            include_str!("../../assets/activities/worktree_setup.yaml"),
        ),
        (
            "pr_failure_handoff.yaml",
            include_str!("../../assets/activities/pr_failure_handoff.yaml"),
        ),
    ] {
        std::fs::write(activities.join(name), content).unwrap();
    }
    let jobs = resources.join("jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    let agent = ActivityV2Spec::AgentLoop(AgentLoopSpec::for_provider(
        "implement the task".to_string(),
        Provider::Codex,
        30,
    ));
    let job = jobs.join("task_pr_pipeline.yaml");
    std::fs::write(
        &job,
        json!({
            "schemaVersion": 2,
            "kind": "Job",
            "metadata": {"name": "task_pr_pipeline"},
            "spec": {
                "state": "enabled",
                "kind": "workflow",
                "failure_activity": "pr_failure_handoff",
                "steps": [
                    {
                        "id": "worktree",
                        "target": "activity:worktree_setup",
                        "default_input": {
                            "task_ids": "{{ input.task_ids }}",
                            "base": "main",
                            "base_sync": "local"
                        }
                    },
                    {
                        "id": "implement_one",
                        "spec": agent,
                        "default_input": {
                            "workspace_path": "{{ steps.worktree.output.workspace_path }}",
                            "repo_root": "{{ steps.worktree.output.workspace_path }}"
                        }
                    }
                ]
            }
        })
        .to_string(),
    )
    .unwrap();

    let gate_parent = jobs.join("task_gate_pipeline.yaml");
    std::fs::write(
        &gate_parent,
        json!({
            "schemaVersion": 2,
            "kind": "Job",
            "metadata": {"name": "task_gate_pipeline"},
            "spec": {
                "state": "enabled",
                "steps": [{
                    "id": "require_child_success",
                    "spec": {
                        "type": "deterministic",
                        "action": "pipeline_success_guard",
                        "config": {}
                    },
                    "default_input": {
                        "context": "task_gate_pipeline child run",
                        "result": "{{ input.result }}"
                    }
                }]
            }
        })
        .to_string(),
    )
    .unwrap();
    let auto_parent = jobs.join("task_auto_pipeline.yaml");
    std::fs::write(
        &auto_parent,
        json!({
            "schemaVersion": 2,
            "kind": "Job",
            "metadata": {"name": "task_auto_pipeline"},
            "spec": {
                "state": "enabled",
                "steps": [{
                    "id": "require_gate_success",
                    "spec": {
                        "type": "deterministic",
                        "action": "pipeline_success_guard",
                        "config": {}
                    },
                    "default_input": {
                        "context": "task_auto_pipeline gate runs",
                        "results": "{{ input.results }}"
                    }
                }]
            }
        })
        .to_string(),
    )
    .unwrap();

    let run_reply = |reply: serde_json::Value| {
        std::fs::write(
            &cli.path,
            format!(
                "#!/bin/sh\ncat > /dev/null\nprintf 'partial candidate\\n' > candidate.txt\nprintf '%s\\n' '{reply}'\nexit 0\n"
            ),
        )
        .unwrap();
        let task_id = fx.task("sol");
        let outcome = orbit_core::app::run::run_job_v2_from_yaml(
            &fx.runtime,
            &job,
            json!({"task_ids": [task_id], "crew": "sol"}),
        )
        .unwrap();
        let stored = orbit_core::app::run::show_job_run(&fx.runtime, &outcome.run_id).unwrap();
        (task_id, stored)
    };

    let typed_reply = json!({
        "schemaVersion": 1,
        "status": "failed",
        "result": {},
        "error": {
            "code": "upgrade_pending",
            "message": concat!(
                "orbit.task.add was refused by upgrade admission: a store generation switch ",
                "(schema 110) is pending, so this managed activity must stop and report ",
                "upgrade_pending."
            )
        }
    });
    let marker_reply = json!({
        "schemaVersion": 1,
        "status": "success",
        "result": {
            "blocker": {
                "kind": "orbit_upgrade_admission_refused",
                "evidence": "every orbit command was refused"
            }
        },
        "error": null
    });

    for (label, reply) in [("typed", typed_reply), ("marker", marker_reply)] {
        let (task_id, stored) = run_reply(reply);
        assert_eq!(
            stored.state,
            JobRunState::Held,
            "{label}: {:?}",
            stored.steps
        );
        let diagnostic = stored.steps.last().expect("held diagnostic step");
        assert_eq!(
            diagnostic.error_code.as_deref(),
            Some(UPGRADE_PENDING_ERROR_CODE),
            "{label}: {diagnostic:?}"
        );
        assert_eq!(fx.status(&task_id), TaskStatus::Backlog, "{label}");
        let state = orbit_core::app::run::read_run_state(fx.runtime.stored(), &stored.run_id)
            .unwrap()
            .unwrap();
        let handoff = state
            .failure_activity_checkpoint
            .as_ref()
            .expect("pr_failure_handoff checkpoint");
        assert_eq!(
            handoff.output["decision"], "held_upgrade_pending",
            "{label}"
        );
        let history = task::get_task_history(fx.runtime.stored(), &task_id).unwrap();
        assert!(
            history.iter().any(|entry| entry.event == "candidate_held"),
            "{label}: candidate_held missing from {history:?}"
        );
        assert_eq!(
            history.last().map(|entry| entry.event.as_str()),
            Some(UPGRADE_PENDING_REQUEUED_EVENT),
            "{label}: {history:?}"
        );

        let deferred = orbit_core::app::audit::audit_failure_incidents(
            fx.runtime.stored(),
            &orbit_store::contract::FailureIncidentQuery::default(),
        )
        .unwrap()
        .incidents
        .into_iter()
        .filter(|incident| {
            incident.surface == orbit_store::contract::RUN_DEFERRED_SURFACE
                && incident.run_ids.contains(&stored.run_id)
        })
        .map(|incident| incident.class)
        .collect::<Vec<_>>();
        assert_eq!(
            deferred,
            [orbit_store::contract::FailureClass::Deferred],
            "{label}"
        );

        let waited = orbit_core::app::run::wait_pipeline_runs(
            &fx.runtime,
            std::slice::from_ref(&stored.run_id),
            1,
            1,
            None,
        )
        .unwrap();
        assert_eq!(
            waited.results[0].status,
            orbit_core::app::run::PipelineWaitStatus::Held,
            "{label}"
        );
        assert!(waited.results[0].error.is_none(), "{label}");

        let child_wait = serde_json::to_value(&waited.results[0]).unwrap();
        let gate = orbit_core::app::run::run_job_v2_from_yaml(
            &fx.runtime,
            &gate_parent,
            json!({"result": child_wait}),
        )
        .unwrap();
        assert!(gate.success, "{label}: {:?}", gate.message);
        assert_eq!(
            orbit_core::app::run::show_job_run(&fx.runtime, &gate.run_id)
                .unwrap()
                .state,
            JobRunState::Success,
            "{label}"
        );

        let auto = orbit_core::app::run::run_job_v2_from_yaml(
            &fx.runtime,
            &auto_parent,
            json!({"results": [{"status": "success", "run_id": gate.run_id}]}),
        )
        .unwrap();
        assert!(auto.success, "{label}: {:?}", auto.message);
        assert_eq!(
            orbit_core::app::run::show_job_run(&fx.runtime, &auto.run_id)
                .unwrap()
                .state,
            JobRunState::Success,
            "{label}"
        );
    }

    // Negative control: `implementation_incomplete` still fails the run and
    // fails its parent `pipeline_success_guard`.
    let control_reply = json!({
        "schemaVersion": 1,
        "status": "failed",
        "result": {"remaining_work": ["finish the edit"]},
        "error": {
            "code": "implementation_incomplete",
            "message": "session ended with remaining work"
        }
    });
    let (control_task, control_run) = run_reply(control_reply);
    assert_eq!(
        control_run.state,
        JobRunState::Failed,
        "{:?}",
        control_run.steps
    );
    assert_eq!(
        control_run
            .steps
            .last()
            .and_then(|s| s.error_code.as_deref()),
        Some("implementation_incomplete")
    );
    assert_eq!(fx.status(&control_task), TaskStatus::Blocked);
    let waited_control = orbit_core::app::run::wait_pipeline_runs(
        &fx.runtime,
        std::slice::from_ref(&control_run.run_id),
        1,
        1,
        None,
    )
    .unwrap();
    assert_eq!(
        waited_control.results[0].status,
        orbit_core::app::run::PipelineWaitStatus::Failed
    );
    let failed_gate = orbit_core::app::run::run_job_v2_from_yaml(
        &fx.runtime,
        &gate_parent,
        json!({"result": serde_json::to_value(&waited_control.results[0]).unwrap()}),
    )
    .unwrap_err();
    assert!(
        failed_gate
            .to_string()
            .contains("pipeline_success_guard` failed"),
        "{failed_gate}"
    );
    let failed_gates = orbit_core::app::run::list_job_runs(
        &fx.runtime,
        orbit_core::app::run::JobRunListParams {
            job_id: Some("task_gate_pipeline".to_string()),
            state: Some(JobRunState::Failed),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(failed_gates.len(), 1, "{failed_gates:?}");

    let reliability = orbit_core::app::run::pipeline_reliability(
        fx.runtime.host(),
        &ReliabilityWindow::ending_at(
            "fixture",
            Utc::now() + Duration::seconds(1),
            Duration::minutes(10),
        ),
    )
    .unwrap();
    let pr_row = reliability
        .job_runs
        .by_job
        .iter()
        .find(|row| row.job_id == "task_pr_pipeline")
        .expect("task_pr_pipeline reliability row");
    assert_eq!(pr_row.counts.held, 2, "{pr_row:?}");
    assert_eq!(pr_row.counts.failed, 1, "{pr_row:?}");
}
