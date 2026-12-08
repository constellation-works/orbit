//! Conditional final recovery through task admission and attention.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_core::adapter::command::ToolEntryPoint;
use orbit_core::app::routine::{
    DiscoveredWorkspaces, RoutineMachineIdentity, RoutineWorkspaceProvider, SweepOptions,
};
use orbit_core::runtime::task_pr_forge::{ForgePullRequest, TaskPrForge};
use orbit_core::test_support::{EngineHost, run_sweep_at};
use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_types::task::{DecisionRequestState, DecisionRiskTier, TaskHistoryEntry};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workflow::{
    FinalRecoveryAct, PROVIDER_FAILURE_HOLD_EVENT, ProviderFailureClass, ProviderFailureHold,
};
use orbit_types::workspace::{Workspace, WorkspaceStatus};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use super::*;

#[derive(Default)]
struct BaseForge(AtomicUsize);

impl TaskPrForge for BaseForge {
    fn base_branch_green(
        &self,
        _repo: &Path,
        branch: &str,
        _deadline: Instant,
    ) -> Result<Option<bool>, OrbitError> {
        assert_eq!(branch, "main");
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Some(true))
    }

    fn open_pull_requests(&self, _repo: &Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        panic!("the wait does not need to list pull requests")
    }

    fn authenticated_login(&self, _repo: &Path) -> Result<String, OrbitError> {
        panic!("the wait does not need a login")
    }

    fn close_pull_request(
        &self,
        _repo: &Path,
        _number: u64,
        _comment: &str,
    ) -> Result<(), OrbitError> {
        panic!("the wait does not mutate the forge")
    }
}

struct ClockWorkspace(OrbitRuntime);

impl RoutineWorkspaceProvider for ClockWorkspace {
    fn discover_workspaces(&self, _root: &Path) -> Result<DiscoveredWorkspaces, OrbitError> {
        Ok(DiscoveredWorkspaces {
            entries: vec![(
                Workspace {
                    id: self.0.workspace_id()?,
                    name: "recovery".into(),
                    retired_names: Vec::new(),
                    owner_machine_id: None,
                    git_remote: None,
                    ship_mode: None,
                    base_branch: "main".into(),
                    status: WorkspaceStatus::Active,
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                },
                self.0.clone(),
            )],
            ..Default::default()
        })
    }
}

fn requeue_after(rt: &OrbitRuntime, current: &Task, after: &str) -> FinalRecoveryOutcome {
    apply(
        rt,
        &request(
            rt,
            current,
            &rt.paths().repo_root,
            FinalRecoveryCompletion::Review,
        ),
        json!({
            "decision": "requeue",
            "after": after,
            "reason": "The failure is outside this candidate."
        }),
    )
}

fn admission(rt: &OrbitRuntime, id: &str) -> Result<Task, OrbitError> {
    RunLifecycle::admit_task_for_workflow(&EngineHost::new(rt), id, "worktree_setup")
}

fn attention(rt: &OrbitRuntime, id: &str) -> Value {
    rt.execute_tool_command_dispatch_with_session_context(
        "orbit.attention",
        json!({"kind": ["final_recovery_wait", "decision_open"], "task": id}),
        None,
        None,
        ToolEntryPoint::Mcp,
        ToolSessionContext {
            effective_capabilities: [McpCapability::Operator].into(),
            ..Default::default()
        },
    )
    .expect("query attention")
    .value
}

fn assert_wait(rt: &OrbitRuntime, task: &Task, after: &str) {
    assert_eq!(status(rt, &task.id), TaskStatus::Backlog);
    assert!(
        task::get_task_decision_requests(rt, &task.id)
            .unwrap()
            .is_empty()
    );
    let result = attention(rt, &task.id);
    let items = result["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{result}");
    assert_eq!(items[0]["kind"], "final_recovery_wait");
    assert_eq!(items[0]["detail"]["after"], after);
    assert!(
        !items[0]["refs"]
            .as_object()
            .unwrap()
            .contains_key("decision_id")
    );
    assert!(admission(rt, &task.id).is_err());
}

pub(super) fn dependency_wait_releases_when_the_blocking_task_is_done() {
    let (_root, rt) = test_runtime();
    let dependency = failed_task(&rt, "Dependency on the base");
    let waiting = failed_task(&rt, "Dependent delivery");
    let waiting = task::force_update_task_with_identity(
        &rt,
        &waiting.id,
        TaskUpdateParams {
            dependencies: Some(vec![dependency.id.clone()]),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    let after = format!("task: {}", dependency.id);
    assert_eq!(
        requeue_after(&rt, &waiting, &after),
        FinalRecoveryOutcome::Requeued
    );
    assert_wait(&rt, &waiting, &after);

    task::force_update_task_with_identity(
        &rt,
        &dependency.id,
        TaskUpdateParams {
            status: Some(TaskStatus::Done),
            execution_summary: Some("Delivered the dependency.".into()),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    assert!(
        attention(&rt, &waiting.id)["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        admission(&rt, &waiting.id).unwrap().status,
        TaskStatus::InProgress
    );
}

pub(super) fn provider_wait_reuses_the_named_provider_hold() {
    let (_root, rt) = test_runtime();
    let task = failed_task(&rt, "Provider hold delivery");
    let record_hold = |until| {
        let hold = ProviderFailureHold {
            class: ProviderFailureClass::Limit,
            provider: Some("codex".into()),
            account: None,
            excluded_crews: Vec::new(),
            machine: None,
            carried_crews: Vec::new(),
            not_before: until,
            run_id: "jrun-provider-limit".into(),
        };
        RunLifecycle::apply_task_automation_update(
            &EngineHost::new(&rt),
            &task.id,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(Utc::now(), "system", PROVIDER_FAILURE_HOLD_EVENT)
                        .with_note(Some(hold.text("Provider reset scheduled."))),
                ],
                ..Default::default()
            },
        )
        .unwrap()
    };
    record_hold(Utc::now() + Duration::hours(1));
    let current = task::get_task(&rt, &task.id).unwrap();
    assert_eq!(
        requeue_after(&rt, &current, "provider: codex"),
        FinalRecoveryOutcome::Requeued
    );
    assert_wait(&rt, &task, "provider: codex");
    // The provider reported a reset that is already past.
    record_hold(Utc::now() - Duration::seconds(1));
    assert_eq!(
        admission(&rt, &task.id).unwrap().status,
        TaskStatus::InProgress
    );
}

pub(super) fn base_wait_uses_only_cached_checks_for_admission() {
    let (_root, rt) = test_runtime();
    let forge = Arc::new(BaseForge::default());
    let rt = rt.with_task_pr_forge(forge.clone());
    let task = failed_task(&rt, "Wait on base checks");
    assert_eq!(
        requeue_after(&rt, &task, "base_green"),
        FinalRecoveryOutcome::Requeued
    );
    assert!(admission(&rt, &task.id).is_err());
    assert_eq!(forge.0.load(Ordering::SeqCst), 0);
    assert!(
        task::get_task_decision_requests(&rt, &task.id)
            .unwrap()
            .is_empty()
    );
    assert_wait(&rt, &task, "base_green");
    assert_eq!(forge.0.load(Ordering::SeqCst), 0);
    task::refresh_baseline_holds(&rt, None).unwrap();
    let result = attention(&rt, &task.id);
    assert_eq!(result["items"], json!([]), "{result}");
    assert_eq!(forge.0.load(Ordering::SeqCst), 1);
    assert_eq!(
        admission(&rt, &task.id).unwrap().status,
        TaskStatus::InProgress
    );
    assert_eq!(forge.0.load(Ordering::SeqCst), 1);
}

fn tick(rt: &OrbitRuntime, now: DateTime<Utc>) {
    run_sweep_at(
        &rt.global_root(),
        SweepOptions::default(),
        RoutineMachineIdentity {
            machine_id: "fixture".into(),
            machine_name: "fixture".into(),
        },
        &ClockWorkspace(rt.clone()),
        now,
    )
    .unwrap();
}

pub(super) fn expired_wait_raises_one_reversible_request_with_its_history() {
    let (_root, rt) = test_runtime();
    let dependency = failed_task(&rt, "Still outstanding");
    let task = failed_task(&rt, "Expired wait");
    let task = task::force_update_task_with_identity(
        &rt,
        &task.id,
        TaskUpdateParams {
            dependencies: Some(vec![dependency.id.clone()]),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    let after = format!("task: {}", dependency.id);
    assert_eq!(
        requeue_after(&rt, &task, &after),
        FinalRecoveryOutcome::Requeued
    );
    let wait = task::get_task_history(&rt, &task.id)
        .unwrap()
        .into_iter()
        .find(|entry| entry.event == "final_recovery_wait")
        .unwrap();
    assert!(
        task::get_task_decision_requests(&rt, &task.id)
            .unwrap()
            .is_empty()
    );
    let expires = wait.at + Duration::hours(24);
    tick(&rt, expires - Duration::milliseconds(1));
    assert_eq!(status(&rt, &task.id), TaskStatus::Backlog);

    tick(&rt, expires);
    tick(&rt, expires);
    assert_eq!(status(&rt, &task.id), TaskStatus::Blocked);
    let requests = task::get_task_decision_requests(&rt, &task.id).unwrap();
    let [request] = requests.as_slice() else {
        panic!("expected one request after expiry, got {requests:?}");
    };
    assert_eq!(request.state, DecisionRequestState::Open);
    assert_eq!(request.act, Some(FinalRecoveryAct::Reversible));
    assert_eq!(request.risk_tier, DecisionRiskTier::Reversible);
    let history = request.wait_history.join("\n");
    assert!(history.contains(&after));
    assert!(history.contains("The failure is outside this candidate."));
}

pub(super) fn requested_act_and_code_refusals_record_the_required_authority() {
    let (_root, rt) = test_runtime();
    for (decision, act, tier) in [
        (
            json!({
                "decision": "escalate",
                "diagnosis": "Expired credential.",
                "human_action": "Renew the credential.",
                "act": "authority"
            }),
            FinalRecoveryAct::Authority,
            DecisionRiskTier::Authority,
        ),
        (
            json!({
                "decision": "escalate",
                "diagnosis": "Crew cannot run.",
                "human_action": "Choose an eligible crew.",
                "act": "reversible"
            }),
            FinalRecoveryAct::Reversible,
            DecisionRiskTier::Reversible,
        ),
        (
            json!({"decision": "resume_run", "run_id": "unrelated", "reason": "Retry the run."}),
            FinalRecoveryAct::Reversible,
            DecisionRiskTier::Reversible,
        ),
    ] {
        let task = failed_task(&rt, "Escalation authority");
        let outcome = apply(
            &rt,
            &request(
                &rt,
                &task,
                &rt.paths().repo_root,
                FinalRecoveryCompletion::Review,
            ),
            decision,
        );
        assert!(matches!(outcome, FinalRecoveryOutcome::Escalated { .. }));
        let requests = task::get_task_decision_requests(&rt, &task.id).unwrap();
        assert_eq!(requests.len(), 1, "{requests:?}");
        assert_eq!(requests[0].act, Some(act));
        assert_eq!(requests[0].risk_tier, tier);
    }
}
