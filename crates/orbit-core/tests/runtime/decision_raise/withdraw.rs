//! The owner's sweep withdraws open acts whose bound task has since finished.

use chrono::Utc;
use orbit_core::adapter::command::{
    ToolEntryPoint, execute_tool_command_dispatch_with_session_context,
};
use orbit_core::app::routine::{
    DiscoveredWorkspaces, RoutineMachineIdentity, RoutineWorkspaceProvider, SweepOptions,
};
use orbit_core::app::task::{with_act_withdrawal_checkpoint, with_decision_answer_checkpoint};
use orbit_core::test_support::fixture_engine::TaskAutomationUpdate;
use orbit_core::test_support::{EngineHost, run_sweep_at};
use orbit_engine::RunLifecycle;
use orbit_types::task::DECISION_SUPERSEDED_EVENT;
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workspace::{Workspace, WorkspaceStatus};
use std::path::Path;

use super::{
    DecisionRefusalCode, DecisionRequestState, DecisionVerb, Fixture, OrbitError, TaskStatus,
    Value, act, answer_as_operator, approve, core_for_command, json, status, task,
};
use crate::dispatch_admission::PressureProbe;

impl RoutineWorkspaceProvider for Fixture {
    fn discover_workspaces(&self, _: &Path) -> Result<DiscoveredWorkspaces, OrbitError> {
        Ok(DiscoveredWorkspaces {
            entries: vec![(
                Workspace {
                    id: self.runtime.base().workspace_id()?,
                    name: "fixture".into(),
                    retired_names: Vec::new(),
                    owner_machine_id: None,
                    git_remote: None,
                    ship_mode: None,
                    base_branch: "main".into(),
                    status: WorkspaceStatus::Active,
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                },
                self.runtime.clone(),
            )],
            ..Default::default()
        })
    }
}

fn sweep(fx: &Fixture, dry_run: bool) {
    let outcome = run_sweep_at(
        &fx.global,
        SweepOptions {
            dry_run,
            ..Default::default()
        },
        RoutineMachineIdentity {
            machine_id: "fixture".into(),
            machine_name: "fixture".into(),
        },
        fx,
        Utc::now(),
    )
    .unwrap();
    assert!(!outcome.deadline_exceeded, "sweep did not finish");
}

fn change_status(fx: &Fixture, id: &str, status: TaskStatus) {
    EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            id,
            TaskAutomationUpdate {
                status: Some(status),
                execution_summary: (status == TaskStatus::Done)
                    .then(|| "Finished elsewhere.".into()),
                ..Default::default()
            },
        )
        .unwrap();
}

fn update(id: &str, status: &str) -> Value {
    act("orbit.task.update", json!({"id": id, "status": status}))
}

fn repair(id: &str) -> Value {
    act(
        "orbit.task.recover",
        json!({
            "action": "resume_delivery",
            "id": id,
            "run_id": "fixture-delivery",
            "diagnosis": "The pull request needs repair."
        }),
    )
}

fn raise(fx: &Fixture, options: &[Vec<Value>]) -> (String, String) {
    let options: Vec<_> = options
        .iter()
        .enumerate()
        .map(|(index, acts)| {
            json!({
                "label": format!("Option {}", index + 1),
                "consequence": "Carry out the proposed calls.",
                "recommended": index == 0,
                "acts": acts,
            })
        })
        .collect();
    let raised = fx
        .raise(
            "codex",
            json!({"question": "Act on this delivery?", "options": options}),
        )
        .unwrap();
    (
        raised["id"].as_str().unwrap().into(),
        raised["task_id"].as_str().unwrap().into(),
    )
}

fn decision(fx: &Fixture, verb: DecisionVerb, input: Value) -> Value {
    task::exec(
        &core_for_command(fx.operator()),
        task::Command::Decision(verb, task::Input::new(input.as_object().unwrap().clone())),
    )
    .and_then(|outcome| outcome.into_answer())
    .unwrap()
}

fn attention(fx: &Fixture, input: Value) -> Value {
    execute_tool_command_dispatch_with_session_context(
        &fx.runtime,
        "orbit.attention",
        input,
        None,
        None,
        ToolEntryPoint::Mcp,
        ToolSessionContext {
            effective_capabilities: [McpCapability::Operator].into(),
            ..Default::default()
        },
    )
    .unwrap()
    .value
}

fn withdrawals(fx: &Fixture, holder: &str) -> usize {
    task::get_task_history(fx.runtime.stored(), holder)
        .unwrap()
        .iter()
        .filter(|entry| entry.event == DECISION_SUPERSEDED_EVENT)
        .count()
}

fn the_owner_withdraws_completion_and_repair_when_the_target_finishes() {
    let fx = Fixture::new();
    let target = fx.task("Delivery in review", "sol");
    change_status(&fx, &target, TaskStatus::Review);
    let complete = raise(&fx, &[vec![update(&target, "done")]]);
    let repair = raise(&fx, &[vec![repair(&target)]]);
    let alternatives = raise(
        &fx,
        &[
            vec![update(&target, "done")],
            vec![update(&target, "rejected")],
        ],
    );
    let done = format!("task {target} moved from review to done");
    let mut requests = vec![
        (complete, done.clone()),
        (repair, done.clone()),
        (alternatives, done),
    ];
    for terminal in [TaskStatus::Archived, TaskStatus::Rejected] {
        let closing = fx.task("Another delivery in review", "sol");
        change_status(&fx, &closing, TaskStatus::Review);
        let request = raise(&fx, &[vec![update(&closing, "done")]]);
        change_status(&fx, &closing, terminal);
        requests.push((
            request,
            format!("task {closing} moved from review to {terminal}"),
        ));
    }
    change_status(&fx, &target, TaskStatus::Done);
    let target_history = task::get_task_history(fx.runtime.stored(), &target).unwrap();

    // Reads and a dry sweep leave the requests open. For you uses the
    // operator-waiting view of the same Attention endpoint.
    sweep(&fx, true);
    for ((id, holder), _) in &requests {
        assert_eq!(
            decision(&fx, DecisionVerb::Show, json!({"id": id}))["state"],
            "open"
        );
        assert_eq!(status(&fx, holder), TaskStatus::Backlog);
        assert_eq!(withdrawals(&fx, holder), 0);
    }
    let list = |id: &str| {
        decision(&fx, DecisionVerb::List, json!({"gate": ["act_request"]}))["requests"]
            .as_array()
            .unwrap()
            .iter()
            .any(|request| request["id"] == id)
    };
    let waiting = |input, id: &str| {
        attention(&fx, input)["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["refs"]["decision_id"] == id)
    };
    let ((first, _), _) = &requests[0];
    assert!(list(first));
    assert!(waiting(json!({"awaits": ["operator"]}), first));
    assert!(waiting(json!({"kind": ["act_open"]}), first));

    sweep(&fx, false);
    sweep(&fx, false);
    for ((id, holder), reason) in &requests {
        let shown = decision(&fx, DecisionVerb::Show, json!({"id": id}));
        assert_eq!(shown["state"], "superseded", "{shown}");
        assert_eq!(shown["superseded_reason"], reason.as_str());
        assert!(shown["resolution"].is_null(), "{shown}");
        assert_eq!(status(&fx, holder), TaskStatus::Archived);
        assert_eq!(withdrawals(&fx, holder), 1);
        assert!(!list(id));
        assert!(!waiting(json!({"awaits": ["operator"]}), id));
        assert!(!waiting(json!({"kind": ["act_open"]}), id));
    }
    assert_eq!(
        task::get_task_history(fx.runtime.stored(), &target).unwrap(),
        target_history
    );
}

fn the_owner_keeps_requests_with_no_terminal_refusal_in_every_act_option() {
    for case in [
        "open move",
        "already done",
        "reconsider rejection",
        "finished task edit",
        "another option",
        "missing target",
        "held lock",
        "running worker",
        "busy host",
    ] {
        let mut fx = Fixture::new();
        let target = fx.task("Delivery", "sol");
        change_status(&fx, &target, TaskStatus::Review);
        let other = fx.task("Another delivery", "sol");
        if case == "already done" {
            change_status(&fx, &target, TaskStatus::Done);
        }
        let options = match case {
            "reconsider rejection" => vec![vec![update(&target, "backlog")]],
            "finished task edit" => vec![vec![act(
                "orbit.task.update",
                json!({"id": target, "comment": "Delivery confirmed."}),
            )]],
            "another option" => vec![
                vec![update(&target, "done")],
                vec![update(&other, "rejected")],
            ],
            "missing target" => vec![vec![update(&target, "done"), update(&other, "rejected")]],
            _ => vec![vec![update(&target, "done")]],
        };
        let (id, holder) = raise(&fx, &options);
        match case {
            "open move" => change_status(&fx, &target, TaskStatus::Blocked),
            "reconsider rejection" => change_status(&fx, &target, TaskStatus::Rejected),
            "finished task edit" | "another option" | "missing target" => {
                change_status(&fx, &target, TaskStatus::Done)
            }
            "held lock" => {
                let reserved = orbit_core::app::run::reserve_task_locks(
                    &fx.runtime,
                    json!({"task_ids": [target], "ttl_seconds": 600}),
                    None,
                    None,
                    None,
                )
                .unwrap();
                assert_eq!(reserved["reserved"], true, "{reserved}");
            }
            "running worker" => {
                let engine = EngineHost::new(&fx.runtime);
                let run = engine
                    .insert_job_run(
                        "delivery-fixture",
                        1,
                        Utc::now(),
                        Some(json!({"task_ids": [target]})),
                        None,
                    )
                    .unwrap();
                engine
                    .mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
                    .unwrap();
            }
            "busy host" => {
                let probe = PressureProbe::calm();
                fx.runtime =
                    orbit_core::runtime::with_host_resource_probe(fx.runtime, probe.clone());
                probe.sustain_memory(&fx.runtime, 95.0);
                assert!(fx.runtime.host().resource_admission().throttle.is_some());
            }
            _ => {}
        }
        if case == "missing target" {
            change_status(&fx, &other, TaskStatus::Rejected);
            task::delete_task_guarded(fx.runtime.stored(), &other, false).unwrap();
        }
        let before = decision(&fx, DecisionVerb::Show, json!({"id": id}));
        let history = task::get_task_history(fx.runtime.stored(), &holder).unwrap();
        sweep(&fx, false);
        let after = decision(&fx, DecisionVerb::Show, json!({"id": id}));
        assert_eq!(after["state"], "open", "{case}");
        assert_eq!(after, before, "{case}");
        assert_eq!(
            task::get_task_history(fx.runtime.stored(), &holder).unwrap(),
            history,
            "{case}"
        );
        assert_eq!(status(&fx, &holder), TaskStatus::Backlog, "{case}");
    }
}

fn the_first_settlement_wins_when_the_owner_pass_and_an_answer_overlap() {
    let _operator = orbit_common::test_env::scoped([("ORBIT_OPERATOR", Some("1"))]);
    for answer_first in [true, false] {
        let fx = std::rc::Rc::new(Fixture::new());
        let target = fx.task("Delivery", "sol");
        change_status(&fx, &target, TaskStatus::Review);
        let (id, holder) = raise(&fx, &[vec![update(&target, "done")]]);
        change_status(&fx, &target, TaskStatus::Done);
        let competing = fx.clone();
        if answer_first {
            let answered_id = id.clone();
            with_act_withdrawal_checkpoint(
                move || {
                    let answered = answer_as_operator(&competing, &answered_id, "2").unwrap();
                    assert_eq!(answered.state, DecisionRequestState::Answered);
                },
                || sweep(&fx, false),
            );
            assert_eq!(status(&fx, &holder), TaskStatus::Done);
            assert_eq!(withdrawals(&fx, &holder), 0);
        } else {
            let error = with_decision_answer_checkpoint(
                move || sweep(&competing, false),
                || approve(&fx, &id),
            )
            .unwrap_err();
            assert!(
                matches!(
                    error,
                    OrbitError::DecisionRefused {
                        code: DecisionRefusalCode::RequestSuperseded,
                        ..
                    }
                ),
                "{error}"
            );
            assert_eq!(status(&fx, &holder), TaskStatus::Archived);
            assert_eq!(withdrawals(&fx, &holder), 1);
        }
    }
}

crate::scenario_table!(
    mutable_scenarios,
    the_owner_withdraws_completion_and_repair_when_the_target_finishes,
    the_owner_keeps_requests_with_no_terminal_refusal_in_every_act_option,
    the_first_settlement_wins_when_the_owner_pass_and_an_answer_overlap,
);
