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
use orbit_types::task::{
    DECISION_SUPERSEDED_EVENT, DesktopMutationReceipt, TaskDecision, TaskHistoryEntry,
};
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

fn delivery_link(id: &str, status: Option<&str>) -> Value {
    let mut input = json!({
        "id": id,
        "delivery_pr": 42,
        "delivery_head": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    });
    if let Some(status) = status {
        input["status"] = json!(status);
    }
    act("orbit.task.update", input)
}

fn guarded_verdict(fx: &Fixture, id: &str, request_id: &str, complete: bool) -> Value {
    let mut input = json!({
        "workspace": fx.runtime.base().workspace_id().unwrap(),
        "request_id": request_id,
        "id": id,
        "expected_revision": "rev-1",
        "verdict": {
            "decision": "accept",
            "rationale": "Verified.",
            "expected_head": null,
            "expected_run_id": null,
            "evidence": ["execution_summary"],
            "criteria": [],
        },
    });
    if complete {
        input["complete"] = json!(true);
    }
    act("orbit.task.update", input)
}

fn record_desktop_mutation(fx: &Fixture, id: &str, decision: TaskDecision) {
    let entry = TaskHistoryEntry::new(Utc::now(), "human:operator", "desktop_mutation")
        .with_decision(Some(decision));
    EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            id,
            TaskAutomationUpdate {
                append_history: vec![entry],
                ..Default::default()
            },
        )
        .unwrap();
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

fn assert_withdrawn(fx: &Fixture, withdrawn: &[((String, String), String)]) {
    sweep(fx, false);
    for ((id, holder), reason) in withdrawn {
        let shown = decision(fx, DecisionVerb::Show, json!({"id": id}));
        assert_eq!(shown["state"], "superseded", "{shown}");
        assert_eq!(shown["superseded_reason"], reason.as_str(), "{shown}");
        assert_eq!(status(fx, holder), TaskStatus::Archived, "{shown}");
        assert_eq!(withdrawals(fx, holder), 1, "{shown}");
    }
}

fn the_owner_withdraws_delivery_links_and_guarded_verdicts_when_the_target_finishes() {
    let fx = Fixture::new();

    // Sweep after each terminal batch to stay under the per-filer open cap (5).
    for terminal in [TaskStatus::Done, TaskStatus::Archived, TaskStatus::Rejected] {
        let mut withdrawn = Vec::new();
        let link_target = fx.task("Delivery link in review", "sol");
        change_status(&fx, &link_target, TaskStatus::Review);
        let link_req = raise(&fx, &[vec![delivery_link(&link_target, None)]]);
        change_status(&fx, &link_target, terminal);
        withdrawn.push((
            link_req,
            format!("task {link_target} moved from review to {terminal}"),
        ));

        for complete in [false, true] {
            let verdict_target = fx.task("Verdict in review", "sol");
            change_status(&fx, &verdict_target, TaskStatus::Review);
            let verdict_req = raise(
                &fx,
                &[vec![guarded_verdict(
                    &fx,
                    &verdict_target,
                    &format!("verdict-{terminal}-{complete}"),
                    complete,
                )]],
            );
            change_status(&fx, &verdict_target, terminal);
            withdrawn.push((
                verdict_req,
                format!("task {verdict_target} moved from review to {terminal}"),
            ));
        }
        assert_withdrawn(&fx, &withdrawn);
    }

    let mut withdrawn = Vec::new();
    // Reconsidering a rejection to backlog alone is allowed, but a manual link
    // cannot land in backlog.
    let link_backlog = fx.task("Rejected link to backlog", "sol");
    change_status(&fx, &link_backlog, TaskStatus::Review);
    let link_backlog_req = raise(&fx, &[vec![delivery_link(&link_backlog, Some("backlog"))]]);
    change_status(&fx, &link_backlog, TaskStatus::Rejected);
    withdrawn.push((
        link_backlog_req,
        format!("task {link_backlog} moved from review to rejected"),
    ));

    // A receipt for a different request_id does not make the verdict replayable.
    let other_receipt = fx.task("Verdict with different receipt", "sol");
    change_status(&fx, &other_receipt, TaskStatus::Review);
    let other_receipt_req = raise(
        &fx,
        &[vec![guarded_verdict(
            &fx,
            &other_receipt,
            "verdict-new",
            true,
        )]],
    );
    record_desktop_mutation(
        &fx,
        &other_receipt,
        TaskDecision::DesktopMutation(DesktopMutationReceipt {
            request_id: "verdict-other".into(),
            payload_digest: "deadbeef".into(),
        }),
    );
    change_status(&fx, &other_receipt, TaskStatus::Done);
    withdrawn.push((
        other_receipt_req,
        format!("task {other_receipt} moved from review to done"),
    ));
    assert_withdrawn(&fx, &withdrawn);

    // Kept-open cases (5 total, within the per-filer open cap).
    let mut kept = Vec::new();
    // Reconsidering a rejection to in-progress is both allowed and linkable.
    let link_reopen = fx.task("Rejected link to in-progress", "sol");
    change_status(&fx, &link_reopen, TaskStatus::Review);
    kept.push((
        "rejected link to in-progress",
        raise(
            &fx,
            &[vec![delivery_link(&link_reopen, Some("in-progress"))]],
        ),
    ));
    change_status(&fx, &link_reopen, TaskStatus::Rejected);

    // Moving a delivery-link target between open states keeps the act open.
    let link_open = fx.task("Link moved to blocked", "sol");
    change_status(&fx, &link_open, TaskStatus::Review);
    kept.push((
        "open move",
        raise(&fx, &[vec![delivery_link(&link_open, None)]]),
    ));
    change_status(&fx, &link_open, TaskStatus::Blocked);

    // A task already done at raise time keeps its act open.
    let link_already_done = fx.task("Link raised on done", "sol");
    change_status(&fx, &link_already_done, TaskStatus::Review);
    change_status(&fx, &link_already_done, TaskStatus::Done);
    kept.push((
        "already done",
        raise(&fx, &[vec![delivery_link(&link_already_done, None)]]),
    ));

    // An already-applied receipt for the same request_id keeps the act open
    // so the operator press can replay it.
    let replayed = fx.task("Verdict with matching receipt", "sol");
    change_status(&fx, &replayed, TaskStatus::Review);
    kept.push((
        "matching receipt",
        raise(
            &fx,
            &[vec![guarded_verdict(
                &fx,
                &replayed,
                "verdict-replay",
                true,
            )]],
        ),
    ));
    record_desktop_mutation(
        &fx,
        &replayed,
        TaskDecision::DesktopMutation(DesktopMutationReceipt {
            request_id: "verdict-replay".into(),
            payload_digest: "deadbeef".into(),
        }),
    );
    change_status(&fx, &replayed, TaskStatus::Done);

    // An unreadable desktop_mutation entry defers withdrawal instead of
    // dropping the request.
    let unreadable = fx.task("Verdict with unreadable receipt", "sol");
    change_status(&fx, &unreadable, TaskStatus::Review);
    kept.push((
        "unreadable receipt",
        raise(
            &fx,
            &[vec![guarded_verdict(
                &fx,
                &unreadable,
                "verdict-unreadable",
                false,
            )]],
        ),
    ));
    record_desktop_mutation(
        &fx,
        &unreadable,
        TaskDecision::FieldsUpdated {
            documents: Vec::new(),
        },
    );
    change_status(&fx, &unreadable, TaskStatus::Done);

    sweep(&fx, false);
    for (case, (id, holder)) in &kept {
        let shown = decision(&fx, DecisionVerb::Show, json!({"id": id}));
        assert_eq!(shown["state"], "open", "{case}: {shown}");
        assert_eq!(status(&fx, holder), TaskStatus::Backlog, "{case}: {shown}");
        assert_eq!(withdrawals(&fx, holder), 0, "{case}: {shown}");
    }
}

/// Task bundle reads on this thread, from the store's read counters.
fn bundle_reads() -> u64 {
    orbit_store::test_support::canonical_bundle_reads()
        + orbit_store::test_support::lightweight_bundle_reads()
        + orbit_store::test_support::listing_bundle_reads()
}

/// Bundle reads of one owner sweep that withdraws an open act whose target
/// finished, beside `finished` other finished tasks.
fn withdrawal_sweep_bundle_reads(finished: usize) -> u64 {
    let fx = Fixture::new();
    let target = fx.task("Delivery in review", "sol");
    change_status(&fx, &target, TaskStatus::Review);
    let (request, holder) = raise(&fx, &[vec![update(&target, "done")]]);
    change_status(&fx, &target, TaskStatus::Done);
    for index in 0..finished {
        let other = fx.task(&format!("Finished {index}"), "sol");
        change_status(&fx, &other, TaskStatus::Done);
    }
    let before = bundle_reads();
    sweep(&fx, false);
    let reads = bundle_reads() - before;
    assert_eq!(
        decision(&fx, DecisionVerb::Show, json!({"id": request}))["state"],
        "superseded",
        "{finished} finished tasks"
    );
    assert_eq!(status(&fx, &holder), TaskStatus::Archived);
    reads
}

/// A finished task costs the owner's act withdrawal no bundle read: the sweep
/// reads the same bundles with 40 finished tasks as with 3.
fn an_owner_sweep_reads_no_more_bundles_for_finished_tasks_than_for_a_few() {
    assert_eq!(
        withdrawal_sweep_bundle_reads(40),
        withdrawal_sweep_bundle_reads(3),
        "withdrawal reads a finished task's bundle on every owner sweep"
    );
}

crate::scenario_table!(
    mutable_scenarios,
    the_owner_withdraws_completion_and_repair_when_the_target_finishes,
    the_owner_withdraws_delivery_links_and_guarded_verdicts_when_the_target_finishes,
    the_owner_keeps_requests_with_no_terminal_refusal_in_every_act_option,
    the_first_settlement_wins_when_the_owner_pass_and_an_answer_overlap,
    an_owner_sweep_reads_no_more_bundles_for_finished_tasks_than_for_a_few,
);
