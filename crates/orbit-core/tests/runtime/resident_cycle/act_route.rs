//! A resident cycle raises a configuration change, an auto-task definition
//! and store GC as `orbit` acts through `orbit.decision` action `raise`.
//! While the act council is on it releases an auto-task definition, and Orbit
//! runs the call itself as `act:council`; a config change and store GC run on
//! the operator's approval.

use orbit_common::governance::decision::DecisionVerb;
use orbit_core::adapter::command::{self as dispatch, ToolCommandCall};
use orbit_core::app::auto_task::auto_task_show;
use orbit_core::app::task::{Command, Input};
use orbit_core::composition::core_for_command;
use orbit_core::runtime::context::ActorIdentity;
use orbit_engine::{Dispatch, PluginBrokerHandle};
use orbit_tools::ReservationOwnerContext;
use orbit_types::task::{
    ACT_COUNCIL_ACTOR, ACT_COUNCIL_JOB, DecisionActState, DecisionRequest, DecisionRequestState,
};
use orbit_types::tool::McpTransport;

use super::*;
use crate::decision_raise::council::{MEMBER_ACTIVITY, Seat, inspecting_executor, member_broker};

/// The council's one member, `judge`: of another family and model than the
/// raiser's, so it does not sit out.
const JUDGE: Seat = ("gemini", "gemini-judge");

const JUDGE_CREW: &str = "\n[crews.judge]\nprovider = \"gemini\"\nmodel = \"gemini-judge\"\n";

/// A fixture whose council is on and seats `judge` alone, with the shipped
/// member activity and store GC job.
fn council_fixture() -> Fixture {
    let mut fx = fixture();
    std::fs::write(
        fx.repo.join(".orbit/config.toml"),
        format!("{CONFIG}{JUDGE_CREW}"),
    )
    .unwrap();
    std::fs::write(
        fx.global.join("config.toml"),
        format!("{CONFIG}{JUDGE_CREW}\n[decision.council]\ncrews = [\"judge\"]\n"),
    )
    .unwrap();
    let routines = fx.repo.join(".orbit/routines");
    std::fs::create_dir_all(&routines).unwrap();
    std::fs::write(
        routines.join("act-council-fixture.yaml"),
        crate::decision_raise::council_routine(true).to_string(),
    )
    .unwrap();
    fx.runtime = orbit_core::composition::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap();
    let activities = fx.global.join("resources/activities");
    std::fs::create_dir_all(&activities).unwrap();
    std::fs::write(activities.join("act_council_member.yaml"), MEMBER_ACTIVITY).unwrap();
    let jobs = fx.global.join("resources/jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    std::fs::write(
        jobs.join("store_gc_pipeline.yaml"),
        include_str!("../../../assets/jobs/store_gc_pipeline.yaml"),
    )
    .unwrap();
    fx.runtime
        .stored()
        .upsert_executor_def(&inspecting_executor("gemini"))
        .unwrap();
    fx
}

/// Raise `act` from a live brokered cycle on a human-crew holder. Returns
/// the holder and the request.
fn raise_from_cycle(fx: &Fixture, label: &str, act: Value) -> (String, String) {
    let watched = fx.task("Act subject");
    let mandate = fx.mandate(&watched);
    let holder = fx.dk_task("Resident act", "Hold the resident's act", "Answered");
    let run = fx.cycle_run(&mandate, &format!("act-route-{label}"));
    fx.begin_cycle(&run, Utc::now());
    let raised = fx.as_brokered_cycle(&mandate, &run, || {
        fx.agent_call(
            "orbit.decision.raise",
            json!({
                "task_id": holder,
                "question": format!("Run the {label} act?"),
                "options": [
                    {
                        "label": "Run it",
                        "consequence": "Orbit makes the call.",
                        "recommended": true,
                        "acts": [act],
                    },
                    {"label": "Leave it", "consequence": "Nothing changes."},
                ],
                "model": "codex",
            }),
        )
    });
    let raised = raised.unwrap_or_else(|error| panic!("{label}: {error}"));
    resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
    (holder, raised["id"].as_str().unwrap().to_string())
}

/// Seat a council on `holder`'s request and cast `judge`'s approving ballot
/// through its member broker. Returns the ballot's reply.
fn approve_by_council(fx: &Fixture, holder: &str, request: &str, key: &str) -> Value {
    let admitted = fx
        .jobs
        .insert_automation_job_run(ACT_COUNCIL_JOB, json!({"task_ids": [holder]}), key)
        .unwrap();
    let KeyedJobRunAdmission::Admitted(run) = admitted else {
        panic!("a fresh run key admits its run");
    };
    let run = run.run_id;
    let seated = orbit_core::test_support::EngineHost::new(&fx.runtime)
        .run_deterministic(
            "act_council_seat",
            &json!({}),
            &json!({"task_ids": [holder], "workspace_path": fx.repo, "base_branch": "main"}),
            ToolContext {
                reservation_owner: Some(ReservationOwnerContext {
                    owner_run_id: run.clone(),
                    owner_metadata: None,
                }),
                ..ToolContext::default()
            },
        )
        .unwrap();
    assert_eq!(seated["seated"], true, "{seated}");
    assert_eq!(seated["approval"], "all", "{seated}");

    let host = [
        ("ORBIT_MANAGED_RUN_CONTEXT", Some("1")),
        ("ORBIT_RUN_ID", Some(run.as_str())),
    ];
    let broker = fx.with_tool_env(&host, || {
        let env = orbit_common::Env::capture();
        let rt = orbit_core::test_support::with_runtime_env(fx.runtime.clone(), env);
        member_broker(&rt, &run, JUDGE)
    });
    let socket = broker.socket_path().to_str().unwrap().to_string();
    let member = [
        ("ORBIT_MANAGED_RUN_CONTEXT", Some("1")),
        ("ORBIT_SESSION_ID", Some(run.as_str())),
        ("ORBIT_PLUGIN_BROKER", Some(socket.as_str())),
    ];
    let ballot = json!({
        "id": request,
        "answer": "approve",
        "checked": [{"id": request, "confirmed": "The stored call matches the card."}],
        "note": "Read the request and the records it names.",
    });
    fx.with_tool_env(&member, || {
        let (tool, input) = orbit_types::tool::tool_family_call("orbit.decision.answer", ballot);
        let env = orbit_common::Env::capture();
        let rt = orbit_core::test_support::with_runtime_env(fx.runtime.clone(), env.clone());
        dispatch::execute_tool_command_dispatch_with_session_context_and_env(
            &rt,
            &env,
            ToolCommandCall {
                name: &tool,
                input,
                agent_override: None,
                model_override: None,
                entry_point: ToolEntryPoint::Cli,
                session_context: ToolSessionContext {
                    transport: Some(McpTransport::Local),
                    ..Default::default()
                },
            },
        )
        .map(|outcome| outcome.value)
        .unwrap()
    })
}

/// Raise `act` from a cycle, check the card gives it to the council, release
/// it by the council and check the request was answered as `act:council`
/// with the act applied.
fn released_as_act_council(fx: &Fixture, label: &str, act: Value) {
    let (holder, request) = raise_from_cycle(fx, label, act);
    let shown = task::decision_request_shown(&fx.runtime, &request, None).unwrap();
    let card = &shown["answers"][0]["acts"][0]["card"]["approval"];
    assert_eq!(card["approval"], "all", "{label}: {card}");

    let ballot = approve_by_council(fx, &holder, &request, &format!("council-{label}"));
    assert_eq!(ballot["council"], "approved", "{label}: {ballot}");
    assert_eq!(ballot["request_state"], "answered", "{label}: {ballot}");
    let answered = task::get_decision_request(&fx.runtime, &request)
        .unwrap()
        .unwrap();
    assert_eq!(answered.state, DecisionRequestState::Answered, "{label}");
    let resolution = answered.resolution.as_ref().unwrap();
    assert_eq!(resolution.answered_by, ACT_COUNCIL_ACTOR, "{label}");
    let rows = &resolution.act_apply.as_ref().unwrap().rows;
    assert_eq!(
        rows[0].state,
        DecisionActState::Applied,
        "{label}: {rows:?}"
    );
}

/// The operator's own approval of `request`.
fn answer_as_operator(fx: &Fixture, request: &str) -> Box<DecisionRequest> {
    fx.with_tool_env(&[("ORBIT_OPERATOR", Some("1"))], || {
        let operator = orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap(),
            ActorIdentity::human("human:operator"),
        );
        let fields = json!({"id": request, "answer": "1"})
            .as_object()
            .unwrap()
            .clone();
        task::exec(
            &core_for_command(operator),
            Command::Decision(DecisionVerb::Answer, Input::new(fields)),
        )
        .and_then(|outcome| outcome.into_decision_request())
        .unwrap()
    })
}

/// A cycle raises a setting change as an act the card gives to the operator,
/// whose approval writes the key.
#[test]
fn a_cycle_raised_config_set_runs_on_the_operators_approval() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::act_route::a_cycle_raised_config_set_runs_on_the_operators_approval",
    ) {
        return;
    }
    let fx = council_fixture();
    let act = json!({
        "kind": "orbit",
        "tool": "orbit.config.set",
        "input": {"key": "workflow.default_crew", "value": "\"gem\"", "old_value": "\"sol\""},
        "reason": "Route new work to the free crew.",
    });
    let config = fx.repo.join(".orbit/config.toml");
    let before = std::fs::read_to_string(&config).unwrap();
    let (_holder, request) = raise_from_cycle(&fx, "config", act);
    let shown = task::decision_request_shown(&fx.runtime, &request, None).unwrap();
    let card = &shown["answers"][0]["acts"][0]["card"]["approval"];
    assert_eq!(card["approval"], "operator", "{card}");
    assert_eq!(std::fs::read_to_string(&config).unwrap(), before);

    answer_as_operator(&fx, &request);
    let written = std::fs::read_to_string(&config).unwrap();
    assert!(written.contains("default_crew = \"gem\""), "{written}");
}

#[test]
fn a_cycle_raised_auto_task_add_and_update_are_released_by_the_council() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::act_route::a_cycle_raised_auto_task_add_and_update_are_released_by_the_council",
    ) {
        return;
    }
    let fx = council_fixture();
    let add = json!({
        "kind": "orbit",
        "tool": "orbit.auto_task",
        "input": {
            "action": "add",
            "name": "resident-chore",
            "schedule": {"every_minutes": 60},
            "template": {"title": "Recurring work"},
            "description": "Added by the council",
        },
        "reason": "Keep the recurring work filed.",
    });
    released_as_act_council(&fx, "auto-task-add", add);
    let added = auto_task_show(fx.runtime.base(), "resident-chore")
        .unwrap()
        .expect("the approved add applied");
    assert_eq!(added.description, "Added by the council");
    assert_eq!(added.created_by.as_deref(), Some(ACT_COUNCIL_ACTOR));

    let update = json!({
        "kind": "orbit",
        "tool": "orbit.auto_task",
        "input": {
            "action": "update",
            "name": "resident-chore",
            "description": "Updated by the council",
        },
        "reason": "Say what the chore is for.",
    });
    released_as_act_council(&fx, "auto-task-update", update);
    let updated = auto_task_show(fx.runtime.base(), "resident-chore")
        .unwrap()
        .unwrap();
    assert_eq!(updated.description, "Updated by the council");
    assert_eq!(updated.updated_by.as_deref(), Some(ACT_COUNCIL_ACTOR));
}

/// A cycle raises store GC as an act the card gives to the operator, whose
/// approval runs it.
#[test]
fn a_cycle_raised_store_gc_runs_on_the_operators_approval() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::act_route::a_cycle_raised_store_gc_runs_on_the_operators_approval",
    ) {
        return;
    }
    orbit_core::test_support::install_substitute_pipeline_worker(["sh", "-c", "exit 0"]);
    let fx = council_fixture();
    let store_gc_runs = || -> i64 {
        let query = "SELECT COUNT(*) FROM job_runs WHERE job_id = 'store_gc_pipeline'";
        fx.db().query_row(query, [], |row| row.get(0)).unwrap()
    };
    let act = json!({
        "kind": "orbit",
        "tool": "orbit.pipeline.invoke",
        "input": {"job_name": "store_gc_pipeline", "input": {}},
        "reason": "Reclaim store space.",
    });
    let (_holder, request) = raise_from_cycle(&fx, "store-gc", act);
    let shown = task::decision_request_shown(&fx.runtime, &request, None).unwrap();
    let card = &shown["answers"][0]["acts"][0]["card"]["approval"];
    assert_eq!(card["approval"], "operator", "{card}");
    assert_eq!(store_gc_runs(), 0, "a raise runs nothing");

    let answered = answer_as_operator(&fx, &request);
    let rows = &answered
        .resolution
        .as_ref()
        .unwrap()
        .act_apply
        .as_ref()
        .unwrap()
        .rows;
    assert_eq!(rows[0].state, DecisionActState::Applied, "{rows:?}");
    assert_eq!(
        store_gc_runs(),
        1,
        "the approved invocation admitted one run"
    );
}

/// A cycle's direct store GC invocation is refused naming the act route,
/// with or without the `jobs` right, and admits no run. Without the right
/// the pipeline capability refuses it first, and names the same route.
#[test]
fn a_direct_store_gc_invocation_is_refused_naming_the_act_route() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::act_route::a_direct_store_gc_invocation_is_refused_naming_the_act_route",
    ) {
        return;
    }
    let fx = council_fixture();
    let workspace = fx.runtime.base().workspace_id().unwrap();
    let watched = fx.task("Store subject");
    for rights in [&["promote"][..], &["jobs"][..]] {
        let mandate = fx.mandate(&watched);
        fx.grant(&mandate, rights);
        let run = fx.cycle_run(&mandate, &format!("store-gc-direct-{}", rights[0]));
        fx.begin_cycle(&run, Utc::now());
        fx.as_brokered_shipped_cycle(&mandate, &run, || {
            let error = fx
                .agent_call(
                    "orbit.pipeline.invoke",
                    json!({"job_name": "store_gc_pipeline", "workspace": workspace, "input": {}}),
                )
                .unwrap_err();
            if rights == ["jobs"] {
                assert!(error.contains("resident_act_route"), "{rights:?}: {error}");
            }
            assert!(error.contains("`orbit` act"), "{rights:?}: {error}");
            assert!(error.contains("orbit.decision"), "{error}");
        });
        resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
    }
    let query = "SELECT COUNT(*) FROM job_runs WHERE job_id = 'store_gc_pipeline'";
    let runs: i64 = fx.db().query_row(query, [], |row| row.get(0)).unwrap();
    assert_eq!(runs, 0, "a refused invocation admits no run");
}
