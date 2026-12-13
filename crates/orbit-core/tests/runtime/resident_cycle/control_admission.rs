//! Manager control wins over a cycle that has only observed its mandate.

use orbit_common::OrbitError;
use orbit_core::app::resident;
use orbit_core::app::task;
use orbit_core::test_support::with_resident_cycle_admission_checkpoint;
use orbit_types::workflow::RESIDENT_CYCLE_GRANTED_EVENT;

use super::*;

#[test]
fn control_fences_admission_but_allows_an_admitted_cycle_to_finish() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::control_admission::control_fences_admission_but_allows_an_admitted_cycle_to_finish",
    ) {
        return;
    }
    for action in ["pause", "takeover", "stop"] {
        let fx = fixture();
        let watched = fx.task("Watched work");
        let assignment = || {
            let mandate = fx.mandate(&watched);
            task::update_task_as_human(
                fx.runtime.run(),
                &mandate,
                TaskUpdateParams {
                    plan: Some("Run cycles until stopped.".into()),
                    status: Some(TaskStatus::InProgress),
                    ..Default::default()
                },
                "human:daniel".into(),
            )
            .unwrap();
            fx.grant(&mandate, &["merge"]);
            mandate
        };
        let mandate = assignment();
        let run = fx.cycle_run(&mandate, "control-before-admission");
        let runtime = fx.runtime.clone();
        let controlled_mandate = mandate.clone();
        let admission = with_resident_cycle_admission_checkpoint(
            move || {
                // Observe already read Active, but has not published a live
                // cycle. Complete the competing public control call first.
                let controlled = call(
                    &runtime,
                    "orbit.resident.control",
                    json!({"task_id": controlled_mandate, "action": action,
                           "reason": "Control wins before publication"}),
                    McpCapability::Operator,
                )
                .unwrap();
                if action == "stop" {
                    assert_eq!(controlled["handoff"], "review");
                }
            },
            || resident::begin_resident_cycle(fx.runtime.run(), &run, Utc::now()),
        );
        assert!(
            matches!(admission, Err(OrbitError::PolicyDenied(_))),
            "{action}: a stale observe must not admit a cycle: {admission:?}"
        );
        let shown = resident::show_resident_mandate(fx.runtime.run(), &mandate).unwrap();
        assert_eq!(shown["control"]["last"]["action"], action, "{shown}");
        assert!(shown["live_cycle"].is_null(), "{action}: {shown}");
        assert!(
            task::get_task_history(fx.runtime.stored(), &mandate)
                .unwrap()
                .iter()
                .all(|entry| entry.event != RESIDENT_CYCLE_GRANTED_EVENT),
            "{action}: refused admission must not publish a frozen grant"
        );
        assert_eq!(
            resident::finish_resident_cycle(fx.runtime.run(), &run).unwrap()["finalized"],
            false
        );

        // Reverse the order: publication wins, so control must let the live
        // cycle checkpoint and finalize using its already frozen grant.
        let mandate = assignment();
        let run = fx.cycle_run(&mandate, "control-after-admission");
        let brief = resident::begin_resident_cycle(fx.runtime.run(), &run, Utc::now()).unwrap();
        assert_eq!(brief["cycle_count"], 1);
        let post_status = |at, title: &str| {
            orbit_core::test_support::with_notice_post_time(at, || {
                fx.as_cycle_agent(&run, || {
                    fx.agent_call(
                        "orbit.notice.post",
                        json!({"kind": "info", "title": title, "body": "Cycle status",
                               "dedupe_key": orbit_types::record::resident_status_notice_key(&mandate)}),
                    )
                    .unwrap()
                })
            })
        };
        let now = Utc::now();
        let first = post_status(now, "Watching work");
        let refreshed = post_status(now + Duration::minutes(1), "All quiet");
        assert_eq!(refreshed["notice"]["id"], first["notice"]["id"]);
        assert_eq!(refreshed["notice"]["title"], "All quiet");
        assert_eq!(
            refreshed["notice"]["expires_at"],
            json!(now + Duration::minutes(1 + 2 * 120)),
            "an active cycle refreshes the status with twice its heartbeat"
        );
        let controlled = call(
            &fx.runtime,
            "orbit.resident.control",
            json!({"task_id": mandate, "action": action,
                   "reason": "An admitted cycle may finish"}),
            McpCapability::Operator,
        )
        .unwrap();
        if action == "stop" {
            assert_eq!(controlled["handoff"], "cycle_live");
        }
        let final_status =
            resident::show_resident_mandate(fx.runtime.run(), &mandate).unwrap()["status_line"]
                .clone();
        assert_eq!(final_status["notice_id"], first["notice"]["id"]);
        let control_posted: DateTime<Utc> =
            serde_json::from_value(final_status["posted_at"].clone()).unwrap();
        assert_eq!(
            final_status["expires_at"],
            json!(control_posted + Duration::days(7)),
            "{action}: the final control line lasts seven days"
        );
        let posted = post_status(now + Duration::minutes(2), "Cycle finished quietly");
        assert_eq!(
            posted["notice"]["title"], final_status["title"],
            "{action}: the admitted cycle must leave the control line intact"
        );
        assert_eq!(posted["notice"]["expires_at"], final_status["expires_at"]);
        fx.checkpoint(&brief, &run);
        let finished = resident::finish_resident_cycle(fx.runtime.run(), &run).unwrap();
        assert_eq!(finished["finalized"], true, "{action}: {finished}");
        assert_eq!(finished["synthesized"], false, "{action}: {finished}");
        if action == "stop" {
            assert_eq!(finished["handoff"], "review");
        }
        let shown = resident::show_resident_mandate(fx.runtime.run(), &mandate).unwrap();
        assert!(shown["live_cycle"].is_null(), "{action}: {shown}");
        assert_eq!(shown["status_line"], final_status, "{action}: {shown}");
        let next_run = fx.cycle_run(&mandate, "control-holds-next-admission");
        let next = resident::begin_resident_cycle(fx.runtime.run(), &next_run, Utc::now()).unwrap();
        assert_eq!(next["cycle_count"], 0, "{action}: {next}");
        assert_eq!(
            next["skip_reason"], "mandate_not_active",
            "{action}: {next}"
        );
    }
}

#[test]
fn status_request_wake_between_observe_and_publication_reaches_the_admitted_cycle() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::control_admission::status_request_wake_between_observe_and_publication_reaches_the_admitted_cycle",
    ) {
        return;
    }
    let fx = fixture();
    let watched = fx.task("Watched work");
    let mandate = fx.mandate(&watched);
    task::update_task_as_human(
        fx.runtime.run(),
        &mandate,
        TaskUpdateParams {
            plan: Some("Run cycles until stopped.".into()),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();
    fx.grant(&mandate, &["merge"]);
    let run = fx.cycle_run(&mandate, "status-request-before-publication");
    let runtime = fx.runtime.clone();
    let controlled_mandate = mandate.clone();
    let brief = with_resident_cycle_admission_checkpoint(
        move || {
            call(
                &runtime,
                "orbit.resident.control",
                json!({"task_id": controlled_mandate, "action": "wake",
                       "reason": "Status please", "status_request": true}),
                McpCapability::Operator,
            )
            .unwrap();
        },
        || resident::begin_resident_cycle(fx.runtime.run(), &run, Utc::now()),
    )
    .unwrap();
    assert_eq!(brief["cycle_count"], 1, "{brief}");
    assert_eq!(brief["status_request"], true, "{brief}");
    let reasons: Vec<String> = brief["wake"]["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|reason| reason.as_str().map(str::to_string))
        .collect();
    assert!(reasons.contains(&"wake".to_string()), "{brief}");
    assert!(reasons.contains(&"status_request".to_string()), "{brief}");
    fx.checkpoint(&brief, &run);
    let finished = resident::finish_resident_cycle(fx.runtime.run(), &run).unwrap();
    assert_eq!(finished["finalized"], true, "{finished}");
    assert_eq!(finished["synthesized"], false, "{finished}");
}

#[test]
fn invalid_mandate_refuses_control_except_stop_without_history() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::control_admission::invalid_mandate_refuses_control_except_stop_without_history",
    ) {
        return;
    }
    let fx = fixture();
    let invalid = task::add_task(
        fx.runtime.run(),
        TaskAddParams {
            title: "[orchestration]: broken - sol".into(),
            tags: vec!["resident".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let shown = resident::show_resident_mandate(fx.runtime.run(), &invalid).unwrap();
    assert_eq!(shown["state"], "invalid", "{shown}");

    for action in ["pause", "resume", "wake", "takeover", "release"] {
        let before = task::get_task_history(fx.runtime.stored(), &invalid)
            .unwrap()
            .len();
        let refused = call(
            &fx.runtime,
            "orbit.resident.control",
            json!({"task_id": invalid, "action": action,
                   "reason": "An invalid mandate stays put"}),
            McpCapability::Operator,
        )
        .unwrap_err();
        assert!(
            refused.contains("resident_control_refused"),
            "{action}: refusal must name the control gate: {refused}"
        );
        assert!(
            refused.contains("invalid"),
            "{action}: refusal must name the invalid mandate state: {refused}"
        );
        let after = task::get_task_history(fx.runtime.stored(), &invalid)
            .unwrap()
            .len();
        assert_eq!(
            before, after,
            "{action}: a refused control must write no history"
        );
    }

    let stopped = call(
        &fx.runtime,
        "orbit.resident.control",
        json!({"task_id": invalid, "action": "stop",
               "reason": "Dispose of the broken mandate"}),
        McpCapability::Operator,
    )
    .unwrap();
    assert_eq!(stopped["state"], "ended", "{stopped}");
    assert_eq!(stopped["handoff"], "review", "{stopped}");
}

/// Admit one cycle and leave a scratch file in its managed checkout.
fn admit_cycle(
    fx: &super::Fixture,
    key: &str,
) -> (
    String,
    String,
    Value,
    std::path::PathBuf,
    std::path::PathBuf,
) {
    let watched = fx.task("Watched work");
    let mandate = fx.mandate(&watched);
    task::update_task_as_human(
        fx.runtime.run(),
        &mandate,
        TaskUpdateParams {
            plan: Some("Run cycles until stopped.".into()),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();
    fx.grant(&mandate, &["merge"]);
    let run = fx.cycle_run(&mandate, key);
    let brief = resident::begin_resident_cycle(fx.runtime.run(), &run, Utc::now()).unwrap();
    assert_eq!(brief["cycle_count"], 1, "{key}: {brief}");
    let workspace = brief["workspace_path"]
        .as_str()
        .unwrap_or_else(|| panic!("{key}: a due cycle names its managed worktree: {brief}"));
    let worktree = std::path::PathBuf::from(workspace);
    let scratch = worktree.join(".orbit/tmp/cycle-scratch.txt");
    std::fs::create_dir_all(scratch.parent().unwrap()).unwrap();
    std::fs::write(&scratch, key).unwrap();
    (mandate, run, brief, worktree, scratch)
}

fn control(fx: &super::Fixture, mandate: &str, action: &str, reason: &str) -> Value {
    call(
        &fx.runtime,
        "orbit.resident.control",
        json!({"task_id": mandate, "action": action, "reason": reason}),
        McpCapability::Operator,
    )
    .unwrap()
}

fn granted_cycles(fx: &super::Fixture, mandate: &str) -> usize {
    task::get_task_history(fx.runtime.stored(), mandate)
        .unwrap()
        .iter()
        .filter(|entry| entry.event == RESIDENT_CYCLE_GRANTED_EVENT)
        .count()
}

/// An observation after pause, takeover or stop keeps the worktree and
/// scratch of a cycle that is still live, and starts no new cycle. A
/// liveness lookup error keeps that checkout too. Finalizing the live
/// cycle still removes it, and the same observation removes it once the
/// admitted run has died.
#[test]
fn control_then_observe_keeps_a_live_worktree_and_still_drops_a_dead_one() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::control_admission::control_then_observe_keeps_a_live_worktree_and_still_drops_a_dead_one",
    ) {
        return;
    }
    let fx = fixture();
    for action in ["pause", "takeover", "stop"] {
        let (mandate, run, brief, worktree, scratch) =
            admit_cycle(&fx, &format!("live-before-{action}"));
        let controlled = control(
            &fx,
            &mandate,
            action,
            "An admitted cycle may finish in its checkout",
        );
        if action == "stop" {
            assert_eq!(controlled["handoff"], "cycle_live", "{controlled}");
        }
        assert_eq!(
            std::fs::read_to_string(&scratch).unwrap(),
            format!("live-before-{action}"),
            "{action}: control must not remove the live cycle's scratch"
        );

        let next_run = fx.cycle_run(&mandate, &format!("live-next-{action}"));
        let next = resident::begin_resident_cycle(fx.runtime.run(), &next_run, Utc::now()).unwrap();
        assert_eq!(next["cycle_count"], 0, "{action}: {next}");
        assert_eq!(
            next["skip_reason"], "mandate_not_active",
            "{action}: {next}"
        );
        if action == "stop" {
            assert_eq!(next["handoff"], "cycle_live", "{action}: {next}");
        }
        assert!(
            worktree.join(".git").exists(),
            "{action}: the next observation must keep the live cycle's worktree"
        );
        assert_eq!(
            std::fs::read_to_string(&scratch).unwrap(),
            format!("live-before-{action}"),
            "{action}: the next observation must keep the live cycle's scratch"
        );
        assert!(
            !fx.repo
                .join(format!(".orbit/state/worktrees/resident-{next_run}"))
                .exists(),
            "{action}: a skipped observation must not create a checkout"
        );
        assert_eq!(
            granted_cycles(&fx, &mandate),
            1,
            "{action}: a skipped observation must not grant a cycle"
        );
        let shown = resident::show_resident_mandate(fx.runtime.run(), &mandate).unwrap();
        assert_eq!(
            shown["live_cycle"]["run_id"],
            run.as_str(),
            "{action}: the admitted cycle stays live: {shown}"
        );

        fx.checkpoint(&brief, &run);
        let finished = resident::finish_resident_cycle(fx.runtime.run(), &run).unwrap();
        assert_eq!(finished["finalized"], true, "{action}: {finished}");
        assert!(
            !worktree.exists(),
            "{action}: finalize still removes the cycle worktree and scratch"
        );
    }

    // An unreadable run row is not a dead cycle. The observation fails
    // and the checkout stays, including its scratch.
    let (mandate, run, _brief, worktree, scratch) = admit_cycle(&fx, "lookup-error-after-pause");
    control(
        &fx,
        &mandate,
        "pause",
        "Pause before the run row is unreadable",
    );
    fx.set_run_state(&run, "not-a-state");
    let next_run = fx.cycle_run(&mandate, "lookup-error-after-pause-next");
    let error = resident::begin_resident_cycle(fx.runtime.run(), &next_run, Utc::now())
        .expect_err("a liveness lookup error must not be treated as a dead cycle");
    assert!(
        worktree.join(".git").exists(),
        "a liveness lookup error must keep the live cycle's worktree: {error}"
    );
    assert_eq!(
        std::fs::read_to_string(&scratch).unwrap(),
        "lookup-error-after-pause",
        "a liveness lookup error must keep the live cycle's scratch: {error}"
    );
    assert_eq!(granted_cycles(&fx, &mandate), 1, "{error}");

    // The run dies after pause. The next observation still removes the
    // checkout, because the captured cycle can no longer act.
    let (mandate, run, _brief, worktree, scratch) = admit_cycle(&fx, "dead-after-pause");
    control(&fx, &mandate, "pause", "Pause before the cycle dies");
    fx.stop_run(&run, orbit_types::workflow::JobRunState::Failed);
    assert!(
        scratch.is_file(),
        "stopping the run must not remove the checkout early"
    );
    let next_run = fx.cycle_run(&mandate, "dead-after-pause-next");
    let next = resident::begin_resident_cycle(fx.runtime.run(), &next_run, Utc::now()).unwrap();
    assert_eq!(next["cycle_count"], 0, "{next}");
    assert_eq!(next["skip_reason"], "mandate_not_active", "{next}");
    assert!(
        !worktree.exists(),
        "an observation of a paused dead cycle must remove its worktree and scratch"
    );
    assert_eq!(granted_cycles(&fx, &mandate), 1, "{next}");

    // Stop while the cycle is live, then the run dies before the next
    // observation. That observation still removes the checkout.
    let (mandate, run, _brief, worktree, scratch) = admit_cycle(&fx, "dead-after-stop");
    let controlled = control(&fx, &mandate, "stop", "Stop while the cycle is live");
    assert_eq!(controlled["handoff"], "cycle_live", "{controlled}");
    assert!(scratch.is_file(), "{controlled}");
    fx.stop_run(&run, orbit_types::workflow::JobRunState::Failed);
    let next_run = fx.cycle_run(&mandate, "dead-after-stop-next");
    let next = resident::begin_resident_cycle(fx.runtime.run(), &next_run, Utc::now()).unwrap();
    assert_eq!(next["cycle_count"], 0, "{next}");
    assert_eq!(next["skip_reason"], "mandate_not_active", "{next}");
    assert_eq!(next["handoff"], "review", "{next}");
    assert!(
        !worktree.exists(),
        "an observation after a stopped cycle dies must remove its worktree and scratch"
    );
    assert_eq!(granted_cycles(&fx, &mandate), 1, "{next}");
    let shown = resident::show_resident_mandate(fx.runtime.run(), &mandate).unwrap();
    assert!(
        shown["live_cycle"].is_null(),
        "a dead stopped cycle is closed: {shown}"
    );
}

/// An MCP session holding `capability`. The tool input's `model` is the
/// caller's self-reported attribution; it never adds a capability.
fn call_attributed(
    fx: &super::Fixture,
    input: Value,
    capability: McpCapability,
) -> Result<Value, String> {
    let env = orbit_common::Env::capture();
    orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context_and_env(
        (orbit_core::test_support::with_runtime_env(fx.runtime.clone(), env.clone())).run(),
        &env,
        orbit_core::adapter::command::ToolCommandCall {
            name: "orbit.resident.control",
            input,
            agent_override: None,
            model_override: None,
            entry_point: orbit_core::adapter::command::ToolEntryPoint::Mcp,
            session_context: orbit_types::tool::ToolSessionContext {
                effective_capabilities: [capability].into(),
                ..Default::default()
            },
        },
    )
    .map(|outcome| outcome.value)
    .map_err(|error| error.to_string())
}

/// A caller the process envelope cannot identify is refused a stop, whatever
/// role or session it names. A session that holds a capability may stop the
/// mandate, and the stop leaves the live cycle and its worker running and
/// records exactly who stopped it.
#[test]
fn stop_needs_an_identified_caller_and_leaves_live_work_running() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::control_admission::stop_needs_an_identified_caller_and_leaves_live_work_running",
    ) {
        return;
    }
    let fx = fixture();
    let (mandate, run, brief, worktree, scratch) = admit_cycle(&fx, "stop-authority");
    let control_events = |fx: &super::Fixture| {
        task::get_task_history(fx.runtime.stored(), &mandate)
            .unwrap()
            .iter()
            .filter(|entry| entry.event == "resident_control")
            .count()
    };
    let before = control_events(&fx);

    // The plain CLI route carries no capability. A role label or a session
    // id in the input is attribution and changes nothing.
    for extra in [
        json!({}),
        json!({"by_session": "captain-session"}),
        json!({"orchestrator": "captain"}),
    ] {
        let mut input = json!({"task_id": mandate, "action": "stop",
                               "reason": "Daniel ordered this stop"});
        input
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let refused = call_cli(&fx.runtime, "orbit.resident.control", input).unwrap_err();
        assert!(
            refused.contains("capability denied:") && refused.contains("holding [none]"),
            "{refused}"
        );
    }
    assert_eq!(control_events(&fx), before, "a refused stop writes nothing");
    let shown = resident::show_resident_mandate(fx.runtime.run(), &mandate).unwrap();
    assert_eq!(shown["live_cycle"]["run_id"], run.as_str(), "{shown}");
    assert!(shown["control"]["last"].is_null(), "{shown}");

    // A session that holds a capability stops it, attributed to that
    // session. The live cycle and its run finish on their own.
    let stopped = call_attributed(
        &fx,
        json!({"task_id": mandate, "action": "stop", "by_session": "captain-session",
               "model": "claude", "reason": "Daniel ordered this stop"}),
        McpCapability::Agent,
    )
    .unwrap();
    assert_eq!(stopped["state"], "ended", "{stopped}");
    assert_eq!(stopped["handoff"], "cycle_live", "{stopped}");
    assert_eq!(stopped["by"], "claude", "{stopped}");
    let shown = resident::show_resident_mandate(fx.runtime.run(), &mandate).unwrap();
    assert_eq!(shown["control"]["last"]["action"], "stop", "{shown}");
    assert_eq!(shown["control"]["last"]["by"], "claude", "{shown}");
    assert_eq!(
        shown["control"]["last"]["by_session"], "captain-session",
        "{shown}"
    );
    assert_eq!(
        shown["control"]["last"]["reason"], "Daniel ordered this stop",
        "{shown}"
    );
    assert_eq!(shown["live_cycle"]["run_id"], run.as_str(), "{shown}");
    assert_ne!(
        fx.run_state(&run),
        "cancelled",
        "a stop must not cancel the live run"
    );
    assert!(worktree.join(".git").exists());
    assert_eq!(
        std::fs::read_to_string(&scratch).unwrap(),
        "stop-authority",
        "a stop must not remove the live cycle's checkout"
    );
    fx.checkpoint(&brief, &run);
    let finished = resident::finish_resident_cycle(fx.runtime.run(), &run).unwrap();
    assert_eq!(finished["finalized"], true, "{finished}");

    // The audit trail keeps each refusal and the capability that admitted the
    // stop; the session id lives in the mandate's control history above.
    let rows = |status| {
        orbit_core::app::audit::list_audit_events(
            fx.runtime.stored(),
            None,
            Some("orbit.resident.control".to_string()),
            Some(status),
            None,
            10,
        )
        .unwrap()
    };
    let denied = rows(orbit_types::telemetry::AuditEventStatus::Denied);
    assert_eq!(denied.len(), 3, "{denied:?}");
    assert!(
        denied
            .iter()
            .all(|row| row.effective_capabilities.is_empty()),
        "{denied:?}"
    );
    let allowed = rows(orbit_types::telemetry::AuditEventStatus::Success);
    assert_eq!(allowed.len(), 1, "{allowed:?}");
    assert!(
        allowed[0]
            .effective_capabilities
            .contains(&McpCapability::Agent),
        "{allowed:?}"
    );
}

/// The published route table must state the override rule that the governance
/// resolver enforces: an unset or non-truthy `ORBIT_OPERATOR` gives a headless
/// CLI no capability (`governance.rs` pins the resolver side).
#[test]
fn resident_control_route_table_states_the_override_rule() {
    let site =
        include_str!("../../../../../website/src/content/docs/reference/resident-mandates.md");
    let text = site.split_whitespace().collect::<Vec<_>>().join(" ");
    for needle in [
        "| Terminal CLI: standard input and standard error are both terminals, the process declares no agent, and `ORBIT_OPERATOR` is unset or not truthy | `operator` | Yes |",
        "| CLI process with no agent declaration and `ORBIT_OPERATOR` set to a truthy value (see below), whatever its terminal | `operator` | Yes, audited |",
        "| Any other CLI process: no agent declaration, `ORBIT_OPERATOR` unset or not truthy, and not both standard streams on a terminal | None | No |",
        "to no capability, so `control` is refused.",
        "On a terminal with a truthy override, the override is the provenance",
    ] {
        assert!(
            text.contains(needle),
            "resident-mandates.md must state the override rule: {needle}"
        );
    }
}
