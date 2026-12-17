//! Resident metrics at the tool boundary: a human write that undoes a
//! resident action recorded in a checkpoint is counted once as a reversal
//! of that action within the reversal window, and an interactive baseline
//! reports the measures it cannot derive as `not_derivable`, never zero.
//! A baseline whose references live in another workspace reads them through
//! their registered owner instead of failing `task_not_found` [ORB-21642].

use chrono::{DateTime, Duration, Utc};
use orbit_core::adapter::command::ToolEntryPoint;
use orbit_core::app::resident::{
    self, ResidentChannelCaller, ResidentControlAction, ResidentControlParams,
};
use orbit_core::app::task;
use orbit_core::app::task::AgentDecisionRaise;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::Run;
use orbit_core::runtime::context::ActorIdentity;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_types::identity::{RecordActor, RecordActorKind};
use orbit_types::task::{
    DecisionAnswer, DecisionBinding, DecisionGate, DecisionRequest, DecisionRiskTier, TaskArtifact,
    TaskComment, TaskDecision, TaskHistoryEntry, TaskRelation, TaskRelationType, TaskStatus,
    TaskWriteProvenance, TaskWriteSurface,
};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workflow::ResidentLiveCycle;
use serde_json::{Value, json};
use std::path::Path;

const CONFIG: &str = "[workflow]\ndefault_crew = \"sol\"\n\n[crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n\n[crews.dk]\nkind = \"human\"\ndescription = \"Daniel's own work\"\n";

fn runtime_at(root: &Path) -> Run {
    crate::scenarios::require_isolated_mutable_fixture("resident_metrics::runtime_at");
    let global = root.join("home/.orbit");
    let orbit = root.join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&orbit).unwrap();
    std::fs::write(orbit.join("config.toml"), CONFIG).unwrap();
    orbit_core::composition::from_roots(&global, &orbit).unwrap()
}

/// Runtime whose writes are attributed to a human, so a control write made
/// through `control_resident` carries the human writer label.
fn human_runtime_at(root: &Path) -> Run {
    orbit_core::runtime::with_actor(runtime_at(root), ActorIdentity::human("human:daniel"))
}

fn operator() -> ToolSessionContext {
    ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    }
}

fn call(runtime: &Run, tool: &str, input: Value) -> Result<Value, String> {
    orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
        runtime,
        tool,
        input,
        None,
        None,
        ToolEntryPoint::Mcp,
        operator(),
    )
    .map(|outcome| outcome.value)
    .map_err(|error| error.to_string())
}

fn metrics(runtime: &Run, input: Value) -> Value {
    call(runtime, "orbit.resident.metrics", input).unwrap()
}

fn dashboard_update(
    runtime: &Run,
    task_id: &str,
    params: TaskUpdateParams,
) -> Result<orbit_types::task::Task, orbit_common::OrbitError> {
    task::with_task_write_provenance(
        human_write_provenance("human:daniel", Some(TaskWriteSurface::Web)),
        || task::update_task_as_human(runtime, task_id, params, "human:daniel".into()),
    )
}

fn human_write_provenance(by: &str, surface: Option<TaskWriteSurface>) -> TaskWriteProvenance {
    let mut provenance = TaskWriteProvenance::new(surface, None);
    provenance.actor = Some(Box::new(RecordActor::new(RecordActorKind::Human, by)));
    provenance
}

fn mandate_with_watched(runtime: &Run) -> (String, String) {
    let workspace = runtime.base().workspace_id().unwrap();
    let watched = task::add_task(
        runtime,
        TaskAddParams {
            title: "leaf slice".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let id = task::add_task(
        runtime,
        TaskAddParams {
            title: "[orchestration]: scribe v2 - sol".into(),
            tags: vec!["resident".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let body = json!({
        "schema": "resident.mandate/v1",
        "goal": "Deliver the remaining scribe v2 slices",
        "exit_criteria": ["Every scribe-v2 task is done or rejected"],
        "workspaces": [workspace],
        "watch": {"tasks": [watched]},
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    task::update_task_as_human(
        runtime,
        &id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                body.to_string(),
            )],
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();
    (id, watched)
}

fn recovery_repeats_respect_report_window_and_ledger_evidence() {
    for (dead_has_action, result, expected) in
        [(true, "ok", 1), (false, "ok", 1), (true, "already_done", 0)]
    {
        let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let runtime = runtime_at(root.path());
        let (id, watched) = mandate_with_watched(&runtime);
        let now = Utc::now();
        let dead_at = now - Duration::hours(3);
        let recovery_at = now - Duration::hours(2);
        seed_cycle_grant(&runtime, &id, now - Duration::hours(4), "rcy-dead");
        let action = |result| {
            json!({
                "key": format!("resident:{id}:rcy-dead:1"),
                "kind": "promote", "subject": watched, "result": result, "ref": null
            })
        };
        let checkpoint = |cycle, recovery_of: Option<&str>, actions: Vec<Value>, outcome| {
            json!({
                "kind": "resident.checkpoint", "schema": 1, "mandate": id,
                "cycle": cycle, "run_id": format!("jrun-{cycle}"), "crew": "sol",
                "recovery_of": recovery_of,
                "wake": {"reasons": ["heartbeat"], "digest": format!("sha256:{}", "0".repeat(64))},
                "authority": {"rights": ["promote"], "observe_only": false, "narrowed_by": null},
                "actions": actions, "decisions": [], "requests": [], "notes": "",
                "next_wake": {"reason": "heartbeat", "not_before": "2030-01-01T00:00:00Z"},
                "continuity": "off", "outcome": outcome, "error": "cycle stopped", "probe": false
            })
        };
        let dead_actions = if dead_has_action {
            vec![action("ok")]
        } else {
            vec![]
        };
        seed_comment(
            &runtime,
            &id,
            dead_at,
            "system",
            &checkpoint("rcy-dead", None, dead_actions, "incomplete").to_string(),
        );
        seed_comment(
            &runtime,
            &id,
            recovery_at,
            "system",
            &checkpoint(
                "rcy-recovery",
                Some("rcy-dead"),
                vec![action(result)],
                "progress",
            )
            .to_string(),
        );

        for (since, count) in [
            (now - Duration::hours(4), expected),
            (now - Duration::minutes(150), expected),
            (now - Duration::hours(1), 0),
        ] {
            let report = metrics(&runtime, json!({"since": since.to_rfc3339()}));
            for section in [&report["mandates"][0], &report["totals"]] {
                assert_eq!(
                    section["recovery"]["repeated_actions"], count,
                    "dead_has_action={dead_has_action}, result={result}, since={since}: {report}"
                );
            }
        }
    }
}

fn human_write_undoes_checkpoint_action_once() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (id, watched) = mandate_with_watched(&runtime);

    // The resident promoted the watched task; the checkpoint records it.
    dashboard_update(
        &runtime,
        &watched,
        TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();
    let live = ResidentLiveCycle {
        cycle: "rcy-live".into(),
        run_id: "jrun-live".into(),
        expires_at: Utc::now() + Duration::hours(1),
    };
    resident::set_resident_live_cycle(&runtime, &id, None, Some(&live)).unwrap();
    let key = format!("resident:{id}:rcy-live:1");
    resident::append_resident_checkpoint(&runtime,
            &id,
            json!({"kind": "resident.checkpoint", "schema": 1, "mandate": id,
                "cycle": "rcy-live", "run_id": "jrun-live", "crew": "sol",
                "recovery_of": null,
                "wake": {"reasons": ["heartbeat"], "digest": format!("sha256:{}", "0".repeat(64))},
                "authority": {"rights": ["promote"], "observe_only": false, "narrowed_by": null},
                "actions": [{"key": key, "kind": "promote", "subject": watched, "result": "ok", "ref": null}],
                "decisions": [{"id": "d1", "summary": "Promote the leaf slice first",
                               "class": "routine", "reversible": true, "p_wrong": "low",
                               "rework_units": 1, "precedent": null}],
                "requests": [], "notes": "",
                "next_wake": {"reason": "heartbeat", "not_before": "2030-01-01T00:00:00Z"},
                "continuity": "off", "outcome": "progress", "probe": false}),
            Some("codex".into()),
            None,
        )
        .unwrap();
    resident::set_resident_live_cycle(&runtime, &id, Some("rcy-live"), None).unwrap();

    runtime
        .stored()
        .insert_invocation_trace_record(&orbit_store::contract::InvocationInsertParams {
            agent_execution_id: None,
            job_run_id: "jrun-live".into(),
            activity_id: "cycle".into(),
            agent: "codex".into(),
            provider: Some("codex".into()),
            account: None,
            model: Some("gpt-6.1-sol".into()),
            task_ids: vec![id.clone()],
            trace: orbit_types::telemetry::InvocationTrace {
                usage: orbit_types::telemetry::TokenUsage {
                    input: 100,
                    output: 20,
                    cache_read: 30,
                    cache_create: 0,
                    cache_create_1h: 0,
                },
                ..Default::default()
            },
        })
        .unwrap();
    let before = metrics(&runtime, json!({"mandate": id}));
    let usage = &before["mandates"][0]["usage"];
    assert_eq!(usage["progress"]["input_tokens"], 100, "{before}");
    assert_eq!(usage["total"]["output_tokens"], 20, "{before}");
    assert_eq!(usage["cycles"][0]["cache_read_tokens"], 30, "{before}");
    assert!(usage["progress"]["cost_usd"].as_f64().is_some(), "{before}");
    assert!(usage["idle"]["input_tokens"].is_null(), "{before}");
    assert_eq!(
        before["totals"]["usage"]["total"]["input_tokens"], 100,
        "{before}"
    );
    assert_eq!(before["mandates"][0]["reversals"]["total"], 2, "{before}");
    assert_eq!(
        before["mandates"][0]["reversals"]["reversed"], 0,
        "{before}"
    );
    assert_eq!(before["mandates"][0]["reversals"]["rate"], 0.0, "{before}");

    let idle = ResidentLiveCycle {
        cycle: "rcy-idle".into(),
        run_id: "jrun-idle".into(),
        expires_at: Utc::now() + Duration::hours(1),
    };
    resident::set_resident_live_cycle(&runtime, &id, None, Some(&idle)).unwrap();
    resident::append_resident_checkpoint(
        &runtime,
        &id,
        json!({
            "kind":"resident.checkpoint", "schema":1, "mandate":id, "cycle":"rcy-idle",
            "run_id":"jrun-idle", "crew":"sol", "recovery_of":null,
            "wake":{"reasons":["heartbeat"],"digest":format!("sha256:{}", "0".repeat(64))},
            "authority":{"rights":["promote"],"observe_only":false,"narrowed_by":null},
            "actions":[],"decisions":[],"requests":[],"notes":"",
            "next_wake":{"reason":"heartbeat","not_before":"2030-01-01T00:00:00Z"},
            "continuity":"off","outcome":"idle","probe":false
        }),
        Some("codex".into()),
        None,
    )
    .unwrap();
    resident::set_resident_live_cycle(&runtime, &id, Some("rcy-idle"), None).unwrap();
    let mixed = metrics(&runtime, json!({"mandate":id}));
    assert_eq!(
        mixed["mandates"][0]["usage"]["progress"]["input_tokens"], 100,
        "{mixed}"
    );
    assert_eq!(
        mixed["mandates"][0]["usage"]["idle"]["cycles"], 1,
        "{mixed}"
    );
    assert!(
        mixed["mandates"][0]["usage"]["idle"]["input_tokens"].is_null(),
        "{mixed}"
    );
    assert!(
        mixed["mandates"][0]["usage"]["total"]["input_tokens"].is_null(),
        "{mixed}"
    );
    assert!(
        mixed["mandates"][0]["usage"]["total"]["cost_usd"].is_null(),
        "{mixed}"
    );

    // Two human writes undo the same recorded action: a status write back
    // to `proposed`, and a relay naming the action key. Counted once.
    dashboard_update(
        &runtime,
        &watched,
        TaskUpdateParams {
            status: Some(TaskStatus::Proposed),
            ..Default::default()
        },
    )
    .unwrap();
    let status_reversal = metrics(&runtime, json!({"mandate": id}));
    assert_eq!(
        status_reversal["mandates"][0]["reversals"]["reversed"], 1,
        "{status_reversal}"
    );
    relay_reversal(&runtime, &id, &key);

    let after = metrics(&runtime, json!({"mandate": id}));
    let reversals = &after["mandates"][0]["reversals"];
    assert_eq!(reversals["total"], 2, "{after}");
    assert_eq!(
        reversals["reversed"], 1,
        "one reversal, counted once: {after}"
    );
    assert_eq!(reversals["rate"], 0.5, "{after}");
    assert_eq!(
        after["mandates"][0]["recovery"]["repeated_actions"], 0,
        "{after}"
    );
}

/// Post a human relay that names `reverses` on mandate `id`.
fn relay_reversal(runtime: &Run, id: &str, reverses: &str) {
    let answer = json!({"kind": "resident.answer", "schema": 1, "mandate": id,
        "request_id": null, "reverses": reverses,
        "quote": "undo that",
        "source": {"human": "daniel", "via": "cli", "session": null,
                   "said_at": Utc::now().to_rfc3339()},
        "relayed_by": null});
    task::update_task_as_human(
        runtime,
        id,
        TaskUpdateParams {
            comment: Some(answer.to_string()),
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();
}

/// With no human status write on the subject, only a relay's `reverses`
/// counts a reversal: one naming the action key reverses the action, one
/// naming the decision id reverses the decision.
fn relay_reverses_an_action_and_a_decision_without_a_status_write() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (id, watched) = mandate_with_watched(&runtime);
    let live = ResidentLiveCycle {
        cycle: "rcy-relay".into(),
        run_id: "jrun-relay".into(),
        expires_at: Utc::now() + Duration::hours(1),
    };
    resident::set_resident_live_cycle(&runtime, &id, None, Some(&live)).unwrap();
    let key = format!("resident:{id}:rcy-relay:1");
    resident::append_resident_checkpoint(
        &runtime,
        &id,
        json!({"kind": "resident.checkpoint", "schema": 1, "mandate": id,
            "cycle": "rcy-relay", "run_id": "jrun-relay", "crew": "sol",
            "recovery_of": null,
            "wake": {"reasons": ["heartbeat"], "digest": format!("sha256:{}", "0".repeat(64))},
            "authority": {"rights": ["promote"], "observe_only": false, "narrowed_by": null},
            "actions": [{"key": key, "kind": "promote", "subject": watched,
                         "result": "ok", "ref": null}],
            "decisions": [{"id": "d1", "summary": "Promote the leaf slice first",
                           "class": "routine", "reversible": true, "p_wrong": "low",
                           "rework_units": 1, "precedent": null}],
            "requests": [], "notes": "",
            "next_wake": {"reason": "heartbeat", "not_before": "2030-01-01T00:00:00Z"},
            "continuity": "off", "outcome": "progress", "probe": false}),
        Some("codex".into()),
        None,
    )
    .unwrap();
    resident::set_resident_live_cycle(&runtime, &id, Some("rcy-relay"), None).unwrap();

    let before = metrics(&runtime, json!({"mandate": id}));
    let reversals = &before["mandates"][0]["reversals"];
    assert_eq!(reversals["total"], 2, "{before}");
    assert_eq!(reversals["reversed"], 0, "{before}");

    // A relay naming an unknown key reverses nothing.
    relay_reversal(&runtime, &id, "resident:unknown:rcy-relay:9");
    let unrelated = metrics(&runtime, json!({"mandate": id}));
    assert_eq!(
        unrelated["mandates"][0]["reversals"]["reversed"], 0,
        "{unrelated}"
    );

    relay_reversal(&runtime, &id, &key);
    let action = metrics(&runtime, json!({"mandate": id}));
    let reversals = &action["mandates"][0]["reversals"];
    assert_eq!(reversals["reversed"], 1, "{action}");
    assert_eq!(reversals["reversed_subjects"], json!([key]), "{action}");

    relay_reversal(&runtime, &id, "d1");
    let decision = metrics(&runtime, json!({"mandate": id}));
    let reversals = &decision["mandates"][0]["reversals"];
    assert_eq!(reversals["total"], 2, "{decision}");
    assert_eq!(reversals["reversed"], 2, "{decision}");
    assert_eq!(reversals["rate"], 1.0, "{decision}");
    assert_eq!(
        reversals["reversed_subjects"],
        json!(["d1", key]),
        "{decision}"
    );
}

fn consensus_decisions_count_in_public_reversal_metrics() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (id, watched) = mandate_with_watched(&runtime);
    let at = Utc::now();
    let checkpoint = |cycle: &str, decisions: Value, actions: Value| {
        json!({
            "kind": "resident.checkpoint", "schema": 1, "mandate": id,
            "cycle": cycle, "run_id": format!("jrun-{cycle}"), "crew": "sol", "recovery_of": null,
            "wake": {"reasons": ["heartbeat"], "digest": format!("sha256:{}", "0".repeat(64))},
            "authority": {"rights": ["promote"], "observe_only": false, "narrowed_by": null},
            "actions": actions, "decisions": decisions, "requests": [], "notes": "",
            "next_wake": {"reason": "heartbeat", "not_before": "2030-01-01T00:00:00Z"},
            "continuity": "off", "outcome": "progress", "probe": false
        })
    };
    let consensus = |id| {
        json!({"id": id, "summary": "Choose a route", "tags": [],
        "answer": "proceed", "class": "routine"})
    };
    let answer = |subject: &str, when: DateTime<Utc>| {
        let record = json!({"kind": "resident.answer", "schema": 1, "mandate": id,
            "request_id": null, "reverses": subject, "quote": "undo that",
            "source": {"human": "daniel", "via": "cli", "session": null,
                       "said_at": when.to_rfc3339()}, "relayed_by": null});
        seed_comment(&runtime, &id, when, "human:daniel", &record.to_string());
    };
    let mut single = checkpoint("rcy-single", json!([]), json!([]));
    single["consensus_decisions"] = json!([consensus("c1")]);
    seed_comment(&runtime, &id, at, "system", &single.to_string());
    answer("c1", at + Duration::days(1));
    answer("c1", at + Duration::days(2));
    let report = metrics(&runtime, json!({"mandate": id}));
    for section in [&report["mandates"][0], &report["totals"]] {
        assert_eq!(section["reversals"]["total"], 1, "{report}");
        assert_eq!(section["reversals"]["reversed"], 1, "{report}");
        assert_eq!(
            section["reversals"]["reversed_subjects"],
            json!(["c1"]),
            "{report}"
        );
    }

    let key = format!("resident:{id}:rcy-mixed:1");
    let mut mixed = checkpoint(
        "rcy-mixed",
        json!([{"id": "d1", "summary": "Ordinary decision",
        "class": "routine", "reversible": true, "p_wrong": "low", "rework_units": 1,
        "precedent": null}]),
        json!([{"key": key, "kind": "promote", "subject": watched,
        "result": "ok", "ref": null}]),
    );
    // The same authoritative ID can appear in both arrays on a valid
    // checkpoint. `late` is distinct and deliberately remains unreversed.
    mixed["consensus_decisions"] =
        json!([consensus("d1"), consensus("late"), consensus("boundary")]);
    seed_comment(&runtime, &id, at, "system", &mixed.to_string());
    // Older checkpoint format omits the consensus field entirely.
    let legacy = checkpoint("rcy-legacy", json!([]), json!([]));
    seed_comment(&runtime, &id, at, "system", &legacy.to_string());
    answer("late", at + Duration::days(7) + Duration::seconds(1));
    answer("boundary", at + Duration::days(7));
    answer("d1", at + Duration::days(1));
    answer(&key, at + Duration::days(1));
    let report = metrics(&runtime, json!({"mandate": id}));
    for section in [&report["mandates"][0], &report["totals"]] {
        let reversals = &section["reversals"];
        assert_eq!(reversals["total"], 5, "{report}");
        assert_eq!(reversals["reversed"], 4, "{report}");
        assert_eq!(reversals["rate"], 0.8, "{report}");
        let subjects = reversals["reversed_subjects"].as_array().unwrap();
        for subject in ["c1", "boundary", "d1", key.as_str()] {
            assert_eq!(
                subjects.iter().filter(|item| *item == subject).count(),
                1,
                "{report}"
            );
        }
        assert!(!subjects.iter().any(|item| item == "late"), "{report}");
    }
}

fn baseline_marks_underivable_measures_not_derivable() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let baseline = task::add_task(
        &runtime,
        TaskAddParams {
            title: "[orchestration]: interactive scribe v2".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    dashboard_update(
        &runtime,
        &baseline,
        TaskUpdateParams {
            comment: Some("steering: hold the schema slice until Monday".into()),
            ..Default::default()
        },
    )
    .unwrap();

    let report = metrics(&runtime, json!({"baseline": baseline}));
    let baseline_report = &report["baseline"];
    assert_eq!(baseline_report["task_id"], baseline, "{report}");
    assert_eq!(baseline_report["reversals"], "not_derivable", "{report}");
    assert_eq!(
        baseline_report["reversal_rate"], "not_derivable",
        "{report}"
    );
    assert_eq!(baseline_report["recovery"], "not_derivable", "{report}");
    assert_eq!(
        baseline_report["recovery_cost"], "not_derivable",
        "{report}"
    );
    // Interventions are derivable from the interactive task's history.
    assert!(
        baseline_report["interventions"]["count"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "{report}"
    );
    assert_eq!(baseline_report["escalations"]["count"], 0, "{report}");
}

fn closed_interactive_baseline_bounds_related_task_events_to_active_span() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let related = task::add_task(
        &runtime,
        TaskAddParams {
            title: "interactive baseline related task".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let related_id = related.id.to_string();
    let baseline = task::add_task(
        &runtime,
        TaskAddParams {
            title: "closed interactive baseline".into(),
            relations: vec![TaskRelation {
                relation_type: TaskRelationType::RelatedTo,
                target: related.id,
                regression: None,
            }],
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap();
    let baseline_id = baseline.id.to_string();

    // The related task records events on both sides of the baseline's active
    // span, plus matching events while the baseline is active.
    let before = baseline.created_at - Duration::seconds(1);
    append_comment(
        &runtime,
        &related_id,
        before,
        "human:daniel",
        "before baseline",
    );
    seed_agent_decision_request(
        &runtime,
        &related_id,
        before,
        before + Duration::days(3),
        "Before the baseline started?",
    );

    let inside = Utc::now();
    append_comment(
        &runtime,
        &related_id,
        inside,
        "human:daniel",
        "inside baseline span",
    );
    let inside_request = seed_agent_decision_request(
        &runtime,
        &related_id,
        inside,
        inside + Duration::days(3),
        "During the baseline?",
    );

    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &baseline_id,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Review),
                ..Default::default()
            },
        )
        .unwrap();
    let closed_at = task::get_task_history(runtime.stored(), &baseline_id)
        .unwrap()
        .into_iter()
        .rev()
        .find(|entry| entry.to_status == Some(TaskStatus::Review))
        .unwrap()
        .at;
    let after = Utc::now();
    assert!(
        after > closed_at,
        "post-close event must follow {closed_at}"
    );
    append_comment(
        &runtime,
        &related_id,
        after,
        "human:daniel",
        "after baseline review",
    );
    seed_agent_decision_request(
        &runtime,
        &related_id,
        after,
        after + Duration::days(3),
        "After the baseline closed?",
    );

    let report = call(
        &runtime,
        "orbit.resident.metrics",
        json!({"baseline": baseline_id, "since": "21d"}),
    )
    .unwrap();
    let baseline_report = &report["baseline"];
    assert_eq!(baseline_report["active_days"], 1.0, "{report}");
    assert_eq!(baseline_report["interventions"]["count"], 1, "{report}");
    assert_eq!(
        baseline_report["interventions"]["items"][0]["task_id"], related_id,
        "{report}"
    );
    assert_eq!(
        baseline_report["interventions"]["items"][0]["at"],
        json!(inside),
        "{report}"
    );
    assert_eq!(
        baseline_report["interventions"]["per_mandate_day"], 1.0,
        "{report}"
    );
    assert_eq!(baseline_report["escalations"]["count"], 1, "{report}");
    assert_eq!(
        baseline_report["escalations"]["requests"],
        json!([inside_request.id]),
        "{report}"
    );
    assert_eq!(
        baseline_report["escalations"]["per_mandate_day"], 1.0,
        "{report}"
    );
}

fn task_creation_is_not_an_intervention_but_later_status_changes_are() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (id, watched) = mandate_with_watched(&runtime);

    let before = metrics(&runtime, json!({"mandate": id}));
    let interventions = &before["mandates"][0]["interventions"];
    assert_eq!(interventions["count"], 0, "{before}");
    assert_eq!(
        interventions["items"].as_array().unwrap().len(),
        0,
        "{before}"
    );

    dashboard_update(
        &runtime,
        &watched,
        TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();

    let after = metrics(&runtime, json!({"mandate": id}));
    let items = after["mandates"][0]["interventions"]["items"]
        .as_array()
        .unwrap();
    assert_eq!(items.len(), 1, "{after}");
    assert_eq!(items[0]["task_id"], watched, "{after}");
    assert_eq!(items[0]["kind"], "status_change", "{after}");
}

fn mandate_with_human_watched(runtime: &Run, leaf_title: &str) -> (String, String) {
    let workspace = runtime.base().workspace_id().unwrap();
    let watched = task::add_task(
        runtime,
        TaskAddParams {
            title: leaf_title.into(),
            crew: Some("dk".into()),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let id = task::add_task(
        runtime,
        TaskAddParams {
            title: format!("[orchestration]: scribe v2 - {leaf_title}"),
            tags: vec!["resident".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let body = json!({
        "schema": "resident.mandate/v1",
        "goal": "Deliver the remaining scribe v2 slices",
        "exit_criteria": ["Every scribe-v2 task is done or rejected"],
        "workspaces": [workspace],
        "watch": {"tasks": [watched]},
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    task::update_task_as_human(
        runtime,
        &id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                body.to_string(),
            )],
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();
    (id, watched)
}

fn totals_divide_per_mandate_day_by_summed_active_days() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (_id_a, watched_a) = mandate_with_human_watched(&runtime, "leaf alpha");
    let (_id_b, watched_b) = mandate_with_human_watched(&runtime, "leaf beta");

    // One human intervention per mandate: a steering comment on its watched task.
    for (watched, note) in [
        (watched_a.clone(), "steering: hold the alpha slice"),
        (watched_b.clone(), "steering: hold the beta slice"),
    ] {
        dashboard_update(
            &runtime,
            &watched,
            TaskUpdateParams {
                comment: Some(note.into()),
                ..Default::default()
            },
        )
        .unwrap();
    }

    // One resident escalation per mandate: an agent-raised decision on its
    // human-crew watched task, which the mandate's watch covers.
    for (index, watched) in [watched_a.clone(), watched_b.clone()].iter().enumerate() {
        task::raise_agent_decision_request(
            &runtime,
            AgentDecisionRaise {
                task_id: watched.clone(),
                question: format!("Which slice ships next for totals {index}?"),
                options: vec![
                    orbit_types::task::AgentDecisionOptionInput {
                        label: "Keep the slice".into(),
                        consequence: "No change.".into(),
                        risk_tier: None,
                        recommended: false,
                        acts: Vec::new(),
                    },
                    orbit_types::task::AgentDecisionOptionInput {
                        label: "Ship the slice".into(),
                        consequence: "The slice ships.".into(),
                        risk_tier: None,
                        recommended: true,
                        acts: Vec::new(),
                    },
                ],
                topic: Some("totals/check".into()),
                filer: "codex".into(),
            },
        )
        .unwrap();
    }

    let report = metrics(&runtime, json!({}));
    let mandates = report["mandates"].as_array().unwrap();
    assert_eq!(mandates.len(), 2, "{report}");
    for mandate in mandates {
        assert_eq!(mandate["escalations"]["count"], 1, "{report}");
        assert!(
            mandate["interventions"]["count"].as_u64().unwrap_or(0) >= 1,
            "each mandate records its steering comment: {report}"
        );
    }
    let summed_active_days: f64 = mandates
        .iter()
        .map(|mandate| mandate["active_days"].as_f64().unwrap())
        .sum();
    assert!(
        summed_active_days > 0.0,
        "mandates carry active days: {report}"
    );
    let window_days = report["window"]["days"].as_f64().unwrap();
    assert!(window_days > 0.0, "{report}");
    // The calendar window spans all mandates at once, so with two active
    // mandates it exceeds the summed mandate-days and separates the two
    // denominators.
    assert!(
        (window_days - summed_active_days).abs() > 1e-9,
        "window days ({window_days}) and summed mandate-days ({summed_active_days}) must differ to separate the rates: {report}"
    );
    let totals = &report["totals"];
    let total_interventions = totals["interventions"]["count"].as_u64().unwrap();
    let total_escalations = totals["escalations"]["count"].as_u64().unwrap();
    let summed_interventions: u64 = mandates
        .iter()
        .map(|mandate| mandate["interventions"]["count"].as_u64().unwrap())
        .sum();
    assert_eq!(total_interventions, summed_interventions, "{report}");
    assert_eq!(total_escalations, 2, "{report}");
    let expected_interventions_per_mandate_day = total_interventions as f64 / summed_active_days;
    let expected_escalations_per_mandate_day = total_escalations as f64 / summed_active_days;
    let expected_per_human_day = total_escalations as f64 / window_days;
    for (pointer, value, expected) in [
        (
            "totals interventions per_mandate_day",
            &totals["interventions"]["per_mandate_day"],
            expected_interventions_per_mandate_day,
        ),
        (
            "totals escalations per_mandate_day",
            &totals["escalations"]["per_mandate_day"],
            expected_escalations_per_mandate_day,
        ),
    ] {
        let actual = value.as_f64().unwrap();
        assert!(
            (actual - expected).abs() < 1e-9,
            "{pointer} is total count over summed mandate active days ({summed_active_days}): got {actual}, want {expected}: {report}"
        );
    }
    let actual_per_human_day = totals["escalations"]["per_human_day"].as_f64().unwrap();
    assert!(
        (actual_per_human_day - expected_per_human_day).abs() < 1e-9,
        "totals escalations per_human_day stays total count over window days ({window_days}): got {actual_per_human_day}, want {expected_per_human_day}: {report}"
    );
}

fn invalid_and_day_windows_at_tool_boundary() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    for window in ["999999999999d", "99999999d", "-5d"] {
        let error =
            orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
                &runtime,
                "orbit.resident.metrics",
                json!({"since": window}),
                None,
                None,
                ToolEntryPoint::Mcp,
                operator(),
            )
            .unwrap_err();
        assert!(
            matches!(&error, orbit_common::OrbitError::InvalidInput(message) if message.contains(window)),
            "expected invalid input naming {window}, got {error:?}"
        );
    }
    let report = metrics(&runtime, json!({"since": "7days"}));
    assert_eq!(report["window"]["days"], 7.0);
}

/// `since` strips one plural `s` only from a long unit name, so a non-plural
/// suffix such as `5ms` is refused rather than read as `5m`, while each long
/// plural keeps its window.
fn since_plural_suffix_accepts_long_units_and_refuses_other_s_suffixes() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    for window in ["5ms", "2hs", "3dss"] {
        let error =
            orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
                &runtime,
                "orbit.resident.metrics",
                json!({"since": window}),
                None,
                None,
                ToolEntryPoint::Mcp,
                operator(),
            )
            .unwrap_err();
        let orbit_common::OrbitError::InvalidInput(message) = &error else {
            panic!("expected invalid input for {window}, got {error:?}");
        };
        assert!(message.contains(window), "{window} not named: {message}");
    }
    for (window, seconds) in [
        ("7d", 7 * 86_400),
        ("24h", 86_400),
        ("30mins", 30 * 60),
        ("24hours", 24 * 3_600),
        ("7days", 7 * 86_400),
        ("2weeks", 14 * 86_400),
    ] {
        let report = metrics(&runtime, json!({"since": window}));
        let start: DateTime<Utc> =
            serde_json::from_value(report["window"]["start"].clone()).unwrap();
        let end: DateTime<Utc> = serde_json::from_value(report["window"]["end"].clone()).unwrap();
        assert_eq!((end - start).num_seconds(), seconds, "{window}: {report}");
    }
}

fn notice_checkpoint_references_are_filtered_without_hiding_bad_task_ids() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let workspace = runtime.base().workspace_id().unwrap();
    let mandate_id = task::add_task(
        &runtime,
        TaskAddParams {
            title: "[orchestration]: notice reference filtering".into(),
            tags: vec!["resident".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let malformed_watch = "not-a-task-in-watch";
    let missing_watch = "ORB-99999999992";
    let body = json!({
        "schema": "resident.mandate/v1",
        "goal": "Keep notice references out of task metrics",
        "exit_criteria": ["Notice actions do not create unreachable task references"],
        "workspaces": [workspace],
        "watch": {"tasks": [malformed_watch, missing_watch]},
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    task::update_task_as_human(
        &runtime,
        &mandate_id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                body.to_string(),
            )],
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();

    let cycle = "rcy-notice-references";
    let live = ResidentLiveCycle {
        cycle: cycle.into(),
        run_id: "jrun-notice-references".into(),
        expires_at: Utc::now() + Duration::hours(1),
    };
    resident::set_resident_live_cycle(&runtime, &mandate_id, None, Some(&live)).unwrap();
    let warn_key = format!(
        "{}warn:pr-412",
        orbit_types::record::resident_notice_key_prefix(&mandate_id)
    );
    let blocked_task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "[orchestration]: blocked escalation target".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    // A standing warn names its notice dedupe key; a warn-escalation of a
    // blocked task names that task instead.
    let actions = [
        ("notice.close", "ntc_action_kind".to_string()),
        ("promote", "ntc_action_subject".to_string()),
        ("promote", "not-a-task-in-action".to_string()),
        ("promote", "ORB-99999999991".to_string()),
        ("warn", warn_key.clone()),
        ("warn-covered", warn_key.clone()),
        ("warn-escalation", warn_key),
        ("warn-escalation", blocked_task.clone()),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (kind, subject))| {
        json!({
            "key": format!("resident:{mandate_id}:{cycle}:{}", index + 1),
            "kind": kind,
            "subject": subject,
            "result": "ok",
            "ref": null
        })
    })
    .collect::<Vec<_>>();
    resident::append_resident_checkpoint(
        &runtime,
        &mandate_id,
        json!({
            "kind": "resident.checkpoint",
            "schema": 1,
            "mandate": mandate_id,
            "cycle": cycle,
            "run_id": "jrun-notice-references",
            "crew": "sol",
            "recovery_of": null,
            "wake": {"reasons": ["heartbeat"], "digest": format!("sha256:{}", "0".repeat(64))},
            "authority": {"rights": ["promote"], "observe_only": false, "narrowed_by": null},
            "actions": actions,
            "decisions": [],
            "requests": [],
            "notes": "",
            "next_wake": {"reason": "heartbeat", "not_before": "2030-01-01T00:00:00Z"},
            "continuity": "off",
            "outcome": "progress",
            "probe": false
        }),
        Some("codex".into()),
        None,
    )
    .unwrap();
    resident::set_resident_live_cycle(&runtime, &mandate_id, Some(cycle), None).unwrap();
    // The blocked task resolves as a real reference: a human comment on it
    // counts as an intervention only while the escalation keeps it watched.
    append_comment(
        &runtime,
        &blocked_task,
        Utc::now(),
        "human:daniel",
        "Unblocked by hand.",
    );

    let digest = call(&runtime, "orbit.resident.digest", json!({"since": "1d"})).unwrap();
    let unreachable = digest["metrics"]["references"]["unreachable"]
        .as_array()
        .unwrap();
    assert_eq!(unreachable.len(), 4, "{digest}");
    for (task_id, reason) in [
        ("not-a-task-in-action", "invalid_id"),
        ("ORB-99999999991", "missing"),
        (malformed_watch, "invalid_id"),
        (missing_watch, "missing"),
    ] {
        assert!(
            unreachable
                .iter()
                .any(|reference| reference["task_id"] == task_id && reference["reason"] == reason),
            "expected {task_id} to remain unreachable with reason {reason}: {digest}"
        );
    }
    assert!(
        unreachable.iter().all(|reference| {
            reference["task_id"]
                .as_str()
                .is_none_or(|id| !id.starts_with("ntc_") && !id.starts_with("resident:"))
        }),
        "notice action kinds and standing-warn notice keys do not create task references: {digest}"
    );
    let interventions = digest["metrics"]["interventions"]["items"]
        .as_array()
        .unwrap();
    assert!(
        interventions
            .iter()
            .any(|item| item["task_id"] == blocked_task.as_str()),
        "the blocked-task escalation still resolves its real task: {digest}"
    );
}

/// [ORB-21642] An orchestration baseline lives in one workspace while its
/// work lives in owning workspaces. A related task registered in another
/// workspace on this machine used to fail the whole report with
/// `task_not_found`; it is now read through its registered owner, and its
/// human writes and agent-raised requests count.
fn baseline_reads_references_in_another_workspace() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let foreign_orbit = root.path().join("foreign/.orbit");
    std::fs::create_dir_all(&foreign_orbit).unwrap();
    std::fs::write(foreign_orbit.join("config.toml"), CONFIG).unwrap();
    let foreign =
        orbit_core::composition::from_roots(&root.path().join("home/.orbit"), &foreign_orbit)
            .unwrap();
    let foreign_id = task::add_task(
        &foreign,
        TaskAddParams {
            title: "owning-workspace slice".into(),
            crew: Some("dk".into()),
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    assert!(
        task::get_task(runtime.stored(), &foreign_id.to_string()).is_err(),
        "the fixture task must live outside the baseline's workspace"
    );

    let baseline = task::add_task(
        &runtime,
        TaskAddParams {
            title: "[orchestration]: interactive cross-workspace".into(),
            relations: vec![TaskRelation {
                relation_type: TaskRelationType::RelatedTo,
                target: foreign_id.clone(),
                regression: None,
            }],
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();

    // A human status write and an agent-raised decision request, both in
    // the owning workspace and after the baseline began.
    dashboard_update(
        &foreign,
        &foreign_id.to_string(),
        TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();
    task::raise_agent_decision_request(
        &foreign,
        AgentDecisionRaise {
            task_id: foreign_id.to_string(),
            question: "Which slice ships next across workspaces?".into(),
            options: vec![
                orbit_types::task::AgentDecisionOptionInput {
                    label: "Keep the slice".into(),
                    consequence: "No change.".into(),
                    risk_tier: None,
                    recommended: false,
                    acts: Vec::new(),
                },
                orbit_types::task::AgentDecisionOptionInput {
                    label: "Ship the slice".into(),
                    consequence: "The slice ships.".into(),
                    risk_tier: None,
                    recommended: true,
                    acts: Vec::new(),
                },
            ],
            topic: Some("baseline/cross-workspace".into()),
            filer: "codex".into(),
        },
    )
    .unwrap();

    let report = call(
        &runtime,
        "orbit.resident.metrics",
        json!({"baseline": baseline}),
    )
    .expect("a baseline with a cross-workspace reference reports instead of task_not_found");
    let baseline_report = &report["baseline"];
    assert_eq!(baseline_report["task_id"], baseline, "{report}");
    let foreign_refs = baseline_report["references"]["foreign"].as_array().unwrap();
    assert_eq!(foreign_refs.len(), 1, "{report}");
    assert_eq!(
        foreign_refs[0]["task_id"],
        foreign_id.to_string(),
        "{report}"
    );
    assert_eq!(
        baseline_report["references"]["unreachable"],
        json!([]),
        "{report}"
    );
    let items = baseline_report["interventions"]["items"]
        .as_array()
        .unwrap();
    let foreign_key = foreign_id.to_string();
    assert!(
        items
            .iter()
            .any(|item| item["task_id"] == foreign_key.as_str() && item["kind"] == "status_change"),
        "the owning workspace's human status write counts: {report}"
    );
    assert_eq!(
        baseline_report["escalations"]["count"], 1,
        "the owning workspace's agent-raised request counts: {report}"
    );
}

fn append_history(runtime: &Run, task_id: &str, entries: Vec<TaskHistoryEntry>) {
    orbit_core::test_support::EngineHost::new(runtime)
        .apply_task_automation_update(
            task_id,
            TaskAutomationUpdate {
                append_history: entries,
                ..Default::default()
            },
        )
        .unwrap();
}

fn append_comment(runtime: &Run, task_id: &str, at: DateTime<Utc>, by: &str, message: &str) {
    task::with_task_write_provenance(
        human_write_provenance(by, Some(TaskWriteSurface::Web)),
        || seed_comment(runtime, task_id, at, by, message),
    );
}

fn seed_comment(runtime: &Run, task_id: &str, at: DateTime<Utc>, by: &str, message: &str) {
    orbit_core::test_support::EngineHost::new(runtime)
        .apply_task_automation_update(
            task_id,
            TaskAutomationUpdate {
                append_comments: vec![TaskComment {
                    actor: None,
                    at,
                    by: by.into(),
                    message: message.into(),
                    operation_id: None,
                }],
                ..Default::default()
            },
        )
        .unwrap();
}

fn seed_cycle_grant(runtime: &Run, mandate_id: &str, at: DateTime<Utc>, cycle: &str) {
    let grant = json!({
        "cycle": cycle,
        "run_id": format!("jrun-{cycle}"),
        "rights": [],
        "workspaces": [runtime.base().workspace_id().unwrap()],
        "observe_only": true,
        "narrowed_by": null,
        "recovery_of": null,
        "digest": format!("sha256:{}", "0".repeat(64)),
        "reasons": ["first_cycle"],
    });
    append_history(
        runtime,
        mandate_id,
        vec![TaskHistoryEntry {
            actor: None,
            at,
            by: "system".into(),
            event: "resident_cycle_granted".into(),
            note: Some(grant.to_string()),
            from_status: None,
            to_status: None,
            operation_id: None,
            decision: None,
            surface: None,
            caller: None,
        }],
    );
}

fn seed_stop(runtime: &Run, mandate_id: &str, at: DateTime<Utc>) {
    let control = json!({
        "action": "stop",
        "state": "ended",
        "reason": "completed",
        "by": "human:daniel",
        "human_actor": true,
    });
    append_history(
        runtime,
        mandate_id,
        vec![TaskHistoryEntry {
            actor: Some(Box::new(RecordActor::new(
                RecordActorKind::Human,
                "human:daniel",
            ))),
            at,
            by: "human:daniel".into(),
            event: "resident_control".into(),
            note: Some(control.to_string()),
            from_status: None,
            to_status: None,
            operation_id: None,
            decision: None,
            surface: None,
            caller: None,
        }],
    );
}

fn seed_agent_decision_request(
    runtime: &Run,
    task_id: &str,
    raised_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    question: &str,
) -> DecisionRequest {
    let task = task::get_task(runtime.stored(), task_id).unwrap();
    let mut request = DecisionRequest::new(
        task_id.to_string(),
        DecisionGate::AgentRequest,
        vec![
            DecisionAnswer {
                id: "opt-1".into(),
                label: "Keep".into(),
                consequence: "No change.".into(),
                risk_tier: DecisionRiskTier::Routine,
                option: None,
                acts: Vec::new(),
            },
            DecisionAnswer {
                id: "opt-2".into(),
                label: "Ship".into(),
                consequence: "Ships.".into(),
                risk_tier: DecisionRiskTier::Routine,
                option: None,
                acts: Vec::new(),
            },
        ],
        DecisionBinding::TaskRevision {
            revision: task.spec_digest(),
            status: task.status,
            candidate: None,
        },
        "agent_request".into(),
        raised_at,
    );
    request.recommended = Some("opt-2".into());
    request.summary = Some(question.into());
    request.expires_at = expires_at;
    let mut entry = request.history_entry("codex");
    entry.at = raised_at;
    append_history(runtime, task_id, vec![entry]);
    request
}

fn tag_without_mandate_artifact_is_excluded_from_mandates_and_totals() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (real_id, watched) = mandate_with_watched(&runtime);
    dashboard_update(
        &runtime,
        &watched,
        TaskUpdateParams {
            comment: Some("steering: real mandate intervention".into()),
            ..Default::default()
        },
    )
    .unwrap();

    // A bug task tagged `resident` without a `resident/mandate.json` artifact,
    // plus its own human comment that must not leak into totals.
    let tag_only = task::add_task(
        &runtime,
        TaskAddParams {
            title: "resident bug task without mandate artifact".into(),
            tags: vec!["resident".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    dashboard_update(
        &runtime,
        &tag_only,
        TaskUpdateParams {
            comment: Some("unrelated bug note".into()),
            ..Default::default()
        },
    )
    .unwrap();

    let report = metrics(&runtime, json!({}));
    let mandates = report["mandates"].as_array().unwrap();
    assert_eq!(mandates.len(), 1, "{report}");
    assert_eq!(mandates[0]["task_id"], real_id, "{report}");
    assert_eq!(report["totals"]["interventions"]["count"], 1, "{report}");
}

fn ended_mandate_bounds_active_days_by_its_end() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let now = Utc::now();

    // 2-day ended mandate inside a 21-day window: activated 10d ago, stopped 8d ago.
    let (two_day_id, _) = mandate_with_watched(&runtime);
    seed_cycle_grant(&runtime, &two_day_id, now - Duration::days(10), "rcy-2d");
    seed_stop(&runtime, &two_day_id, now - Duration::days(8));

    // 9-hour ended mandate inside a 21-day window: activated 10d ago, ended by
    // deadline 9h later.
    let workspace = runtime.base().workspace_id().unwrap();
    let short_id = task::add_task(
        &runtime,
        TaskAddParams {
            title: "short 9h mandate".into(),
            tags: vec!["resident".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let deadline = now - Duration::days(10) + Duration::hours(9);
    let body = json!({
        "schema": "resident.mandate/v1",
        "goal": "Short mandate",
        "exit_criteria": ["Done"],
        "deadline": deadline,
        "workspaces": [workspace],
        "watch": {},
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    task::update_task_as_human(
        &runtime,
        &short_id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                body.to_string(),
            )],
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();
    seed_cycle_grant(&runtime, &short_id, now - Duration::days(10), "rcy-9h");

    // Assignment closed via Review 6d ago (activated 8d ago -> 2 active days).
    let (closed_id, _) = mandate_with_watched(&runtime);
    seed_cycle_grant(&runtime, &closed_id, now - Duration::days(8), "rcy-rev");
    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &closed_id,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Review),
                append_history: vec![TaskHistoryEntry {
                    actor: None,
                    at: now - Duration::days(6),
                    by: "system".into(),
                    event: "updated".into(),
                    note: None,
                    from_status: Some(TaskStatus::InProgress),
                    to_status: Some(TaskStatus::Review),
                    operation_id: None,
                    decision: None,
                    surface: None,
                    caller: None,
                }],
                ..Default::default()
            },
        )
        .unwrap();

    // Mandate that ended before the 21d window started (30d ago -> 25d ago):
    // must be omitted from the unfiltered 21d report.
    let (old_id, _) = mandate_with_watched(&runtime);
    seed_cycle_grant(&runtime, &old_id, now - Duration::days(30), "rcy-old");
    seed_stop(&runtime, &old_id, now - Duration::days(25));

    let report = metrics(&runtime, json!({"since": "21d"}));
    assert_eq!(report["window"]["days"], 21.0, "{report}");
    let mandates = report["mandates"].as_array().unwrap();
    assert_eq!(mandates.len(), 3, "{report}");
    let active_for = |id: &str| {
        mandates.iter().find(|m| m["task_id"] == id).unwrap()["active_days"]
            .as_f64()
            .unwrap()
    };
    assert_eq!(active_for(&two_day_id), 2.0, "{report}");
    assert_eq!(active_for(&short_id), 1.0, "{report}");
    assert_eq!(active_for(&closed_id), 2.0, "{report}");
}

fn interventions_and_escalations_outside_active_span_are_excluded() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = human_runtime_at(root.path());
    let now = Utc::now();
    let (mandate_id, watched) = mandate_with_human_watched(&runtime, "span leaf");

    let activated = now - Duration::days(10);
    let ended = now - Duration::days(8);
    seed_cycle_grant(&runtime, &mandate_id, activated, "rcy-span");
    seed_stop(&runtime, &mandate_id, ended);

    // Pre-activation edge (before activation).
    let before = activated - Duration::hours(12);
    append_comment(
        &runtime,
        &watched,
        before,
        "human:daniel",
        "before activation",
    );
    seed_agent_decision_request(
        &runtime,
        &watched,
        before,
        before + Duration::days(3),
        "Before activation?",
    );

    // Inside active span.
    let inside = activated + Duration::hours(12);
    append_comment(&runtime, &watched, inside, "human:daniel", "inside span");
    let inside_req = seed_agent_decision_request(
        &runtime,
        &watched,
        inside,
        now + Duration::days(3),
        "Inside span?",
    );

    // Post-end edge (after mandate ended).
    let after = ended + Duration::hours(12);
    append_comment(&runtime, &watched, after, "human:daniel", "after end");
    seed_agent_decision_request(
        &runtime,
        &watched,
        after,
        after + Duration::days(3),
        "After end?",
    );

    // Also verify real-time stop edge via `control_resident`.
    let (live_id, live_watched) = mandate_with_human_watched(&runtime, "live stop");
    dashboard_update(
        &runtime,
        &live_watched,
        TaskUpdateParams {
            comment: Some("in live span".into()),
            ..Default::default()
        },
    )
    .unwrap();
    resident::control_resident(
        &runtime,
        &ResidentChannelCaller::default(),
        ResidentControlParams {
            task_id: live_id.clone(),
            action: ResidentControlAction::Stop,
            reason: "done".into(),
            status_request: false,
            by_session: None,
        },
    )
    .unwrap();
    dashboard_update(
        &runtime,
        &live_watched,
        TaskUpdateParams {
            comment: Some("after control stop".into()),
            ..Default::default()
        },
    )
    .unwrap();

    let report = metrics(&runtime, json!({"since": "21d"}));
    let mandates = report["mandates"].as_array().unwrap();
    let backdated = mandates
        .iter()
        .find(|m| m["task_id"] == mandate_id)
        .unwrap();
    // The in-span comment, then the human stop that ends the span at its
    // boundary [ORB-26011].
    assert_eq!(backdated["interventions"]["count"], 2, "{backdated}");
    assert_eq!(
        backdated["interventions"]["items"][0]["at"],
        json!(inside),
        "{backdated}"
    );
    assert_eq!(
        backdated["interventions"]["items"][1]["at"],
        json!(ended),
        "{backdated}"
    );
    assert_eq!(backdated["escalations"]["count"], 1, "{backdated}");
    assert_eq!(
        backdated["escalations"]["requests"],
        json!([inside_req.id]),
        "{backdated}"
    );

    // The in-span human comment and the human stop: two interventions. The
    // stop itself was once dropped because it is a `resident_` event
    // [ORB-26011].
    let live = mandates.iter().find(|m| m["task_id"] == live_id).unwrap();
    assert_eq!(live["interventions"]["count"], 2, "{live}");
}

/// [ORB-26011] A human stop or takeover written through `control_resident`
/// is one manual intervention on its mandate. A human wake is not one, and
/// neither is a stop the clock writes as `system`.
fn human_stop_and_takeover_count_once_while_wake_and_system_stop_do_not() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = human_runtime_at(root.path());
    let (stopped, _) = mandate_with_human_watched(&runtime, "stop leaf");
    let (taken_over, _) = mandate_with_human_watched(&runtime, "takeover leaf");
    let (clock_ended, _) = mandate_with_human_watched(&runtime, "clock leaf");

    resident_control_write(&runtime, &stopped, ResidentControlAction::Wake);
    resident_control_write(&runtime, &stopped, ResidentControlAction::Stop);
    resident_control_write(&runtime, &taken_over, ResidentControlAction::Takeover);
    seed_clock_stop(&runtime, &clock_ended, Utc::now());

    let report = metrics(&runtime, json!({"since": "7d"}));
    let mandates = report["mandates"].as_array().unwrap();
    let interventions = |task_id: &str| {
        let mandate = mandates.iter().find(|m| m["task_id"] == task_id).unwrap();
        mandate["interventions"].clone()
    };

    let stop = interventions(&stopped);
    assert_eq!(stop["count"], 1, "{stop}");
    assert_eq!(stop["items"][0]["kind"], "stop", "{stop}");
    let takeover = interventions(&taken_over);
    assert_eq!(takeover["count"], 1, "{takeover}");
    assert_eq!(takeover["items"][0]["kind"], "takeover", "{takeover}");
    let clock = interventions(&clock_ended);
    assert_eq!(clock["count"], 0, "{clock}");
}

/// [ORB-26038] A custom human process actor label is counted from its
/// explicitly typed control record, while agent and system controls remain
/// excluded from the public metrics report.
fn custom_human_actor_control_counts_but_agent_and_system_controls_do_not() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (custom_human, _) = mandate_with_human_watched(&runtime, "custom human actor leaf");
    let (agent, _) = mandate_with_human_watched(&runtime, "agent actor leaf");
    let (system, _) = mandate_with_human_watched(&runtime, "system actor leaf");

    let custom_human_runtime =
        orbit_core::runtime::with_actor(runtime.clone(), ActorIdentity::human("alice"));
    resident_control_write(
        &custom_human_runtime,
        &custom_human,
        ResidentControlAction::Stop,
    );

    let agent_runtime =
        orbit_core::runtime::with_actor(runtime.clone(), ActorIdentity::agent("codex"));
    call(
        &agent_runtime,
        "orbit.resident.control",
        json!({"task_id": agent, "action": "takeover", "reason": "agent takeover"}),
    )
    .unwrap();
    seed_clock_stop(&runtime, &system, Utc::now());

    let report = metrics(&runtime, json!({"since": "7d"}));
    let interventions = |task_id: &str| {
        report["mandates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|mandate| mandate["task_id"] == task_id)
            .unwrap()["interventions"]
            .clone()
    };

    let custom_human_interventions = interventions(&custom_human);
    assert_eq!(custom_human_interventions["count"], 1, "{report}");
    assert_eq!(
        custom_human_interventions["items"][0]["kind"], "stop",
        "{report}"
    );
    assert_eq!(interventions(&agent)["count"], 0, "{report}");
    assert_eq!(interventions(&system)["count"], 0, "{report}");
}

fn resident_control_write(runtime: &Run, task_id: &str, action: ResidentControlAction) {
    resident::control_resident(
        runtime,
        &ResidentChannelCaller::default(),
        ResidentControlParams {
            task_id: task_id.into(),
            action,
            reason: "manual check".into(),
            status_request: false,
            by_session: None,
        },
    )
    .unwrap();
}

/// The entry the clock writes when a mandate deadline passes, inside the
/// mandate's active span.
fn seed_clock_stop(runtime: &Run, mandate_id: &str, at: DateTime<Utc>) {
    let control = json!({
        "action": "stop",
        "state": "ended",
        "reason": "deadline: the mandate deadline has passed",
        "by": "system",
    });
    append_history(
        runtime,
        mandate_id,
        vec![TaskHistoryEntry {
            actor: None,
            at,
            by: "system".into(),
            event: "resident_control".into(),
            note: Some(control.to_string()),
            from_status: None,
            to_status: None,
            operation_id: None,
            decision: None,
            surface: None,
            caller: None,
        }],
    );
}

fn standalone_request_holder_is_resolved_without_counting_other_requests() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (mandate, _) = mandate_with_watched(&runtime);
    let holder = task::add_task(
        &runtime,
        TaskAddParams {
            title: "unrelated request holder".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let now = Utc::now();
    seed_cycle_grant(&runtime, &mandate, now - Duration::days(3), "rcy-request");
    let old = seed_agent_decision_request(
        &runtime,
        &holder,
        now - Duration::days(2),
        now + Duration::days(1),
        "Outside window",
    );
    let unrelated = seed_agent_decision_request(
        &runtime,
        &holder,
        now - Duration::hours(2),
        now + Duration::days(1),
        "Unrelated",
    );
    let selected =
        seed_agent_decision_request(&runtime, &holder, now, now + Duration::days(1), "Selected");
    let record = |task: &str, decision: &str| {
        json!({
            "kind": "resident.request", "schema": 1, "mandate": mandate,
            "cycle": "rcy-request", "id": "q1", "decision_request": decision,
            "task": task, "class": "architecture", "question": "Which schema?",
            "recommended": "a", "blocking": false, "blocks": []
        })
    };
    for (index, (task, decision)) in [
        (&holder[..], &old.id[..]),
        (&holder, &selected.id),
        ("ORB-99999", "missing"),
    ]
    .into_iter()
    .enumerate()
    {
        seed_comment(
            &runtime,
            &mandate,
            now + Duration::seconds(index as i64),
            "system",
            &record(task, decision).to_string(),
        );
    }
    let assert_report = |report: &Value| {
        for section in [&report["mandates"][0], &report["totals"]] {
            let escalations = &section["escalations"];
            assert_eq!(escalations["count"], 1, "{report}");
            assert_eq!(escalations["open"], 1, "{report}");
            assert_eq!(escalations["requests"], json!([selected.id]), "{report}");
            assert!(
                !escalations["requests"].to_string().contains(&unrelated.id),
                "{report}"
            );
        }
        assert!(
            report["mandates"][0]["references"]["unreachable"]
                .to_string()
                .contains("ORB-99999"),
            "{report}"
        );
    };
    let since = (now - Duration::days(1)).to_rfc3339();
    assert_report(&metrics(&runtime, json!({"since": since})));
    let checkpoint = json!({
        "kind": "resident.checkpoint", "schema": 1, "mandate": mandate,
        "cycle": "rcy-request", "run_id": "jrun-request", "crew": "sol", "recovery_of": null,
        "wake": {"reasons": ["heartbeat"], "digest": format!("sha256:{}", "0".repeat(64))},
        "authority": {"rights": ["promote"], "observe_only": false, "narrowed_by": null},
        "actions": [], "decisions": [], "requests": [{
            "id": "q1", "decision_request": selected.id, "task": holder, "blocking": false
        }],
        "notes": "", "next_wake": {"reason": "heartbeat", "not_before": "2030-01-01T00:00:00Z"},
        "continuity": "off", "outcome": "progress", "error": null, "probe": false
    });
    seed_comment(
        &runtime,
        &mandate,
        now + Duration::seconds(4),
        "system",
        &checkpoint.to_string(),
    );
    assert_report(&metrics(&runtime, json!({"since": since})));
}

fn escalation_buckets_sum_to_count_and_per_human_day_uses_window_days() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let now = Utc::now();
    let workspace = runtime.base().workspace_id().unwrap();

    let mut leaves = Vec::new();
    for label in ["ans", "sup", "exp"] {
        leaves.push(
            task::add_task(
                &runtime,
                TaskAddParams {
                    title: format!("escalation leaf {label}"),
                    crew: Some("dk".into()),
                    ..Default::default()
                },
            )
            .unwrap()
            .id
            .to_string(),
        );
    }
    let mandate_id = task::add_task(
        &runtime,
        TaskAddParams {
            title: "[orchestration]: escalation buckets".into(),
            tags: vec!["resident".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let body = json!({
        "schema": "resident.mandate/v1",
        "goal": "Check escalation buckets and divisors",
        "exit_criteria": ["All checked"],
        "workspaces": [workspace],
        "watch": {"tasks": leaves},
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    task::update_task_as_human(
        &runtime,
        &mandate_id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                body.to_string(),
            )],
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();
    // Mandate active for ~2 days (47h59m < 48h, so ceil() is deterministically 2.0) inside a 21-day window.
    seed_cycle_grant(
        &runtime,
        &mandate_id,
        now - Duration::days(2) + Duration::minutes(1),
        "rcy-bkt",
    );

    // 1. Answered (raised and answered through the real decision APIs).
    let ans_req = task::raise_agent_decision_request(
        &runtime,
        AgentDecisionRaise {
            task_id: leaves[0].clone(),
            question: "Answered?".into(),
            options: vec![
                orbit_types::task::AgentDecisionOptionInput {
                    label: "Keep".into(),
                    consequence: "No change.".into(),
                    risk_tier: None,
                    recommended: false,
                    acts: Vec::new(),
                },
                orbit_types::task::AgentDecisionOptionInput {
                    label: "Ship".into(),
                    consequence: "Ships.".into(),
                    risk_tier: None,
                    recommended: true,
                    acts: Vec::new(),
                },
            ],
            topic: Some("buckets/answered".into()),
            filer: "codex".into(),
        },
    )
    .unwrap()
    .request;
    task::answer_decision_request_as_human(
        &runtime,
        &ans_req.id,
        &ans_req.answers[1].id,
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();

    // 2. Superseded + Open (raising a second request on the same task supersedes the first).
    let _sup_req = seed_agent_decision_request(
        &runtime,
        &leaves[1],
        Utc::now(),
        now + Duration::days(3),
        "Superseded?",
    );
    let _open_req = seed_agent_decision_request(
        &runtime,
        &leaves[1],
        Utc::now(),
        now + Duration::days(3),
        "Open?",
    );

    // 3. Expired unanswered.
    let _exp_req = seed_agent_decision_request(
        &runtime,
        &leaves[2],
        Utc::now(),
        now - Duration::hours(1),
        "Expired?",
    );

    resident::control_resident(
        &runtime,
        &ResidentChannelCaller::default(),
        ResidentControlParams {
            task_id: mandate_id,
            action: ResidentControlAction::Stop,
            reason: "done".into(),
            status_request: false,
            by_session: None,
        },
    )
    .unwrap();

    let report = metrics(&runtime, json!({"since": "21d"}));
    let window_days = report["window"]["days"].as_f64().unwrap();
    assert_eq!(window_days, 21.0, "{report}");

    for (label, section) in [
        ("mandate", &report["mandates"][0]["escalations"]),
        ("totals", &report["totals"]["escalations"]),
    ] {
        let count = section["count"].as_u64().unwrap();
        let answered = section["answered"].as_u64().unwrap();
        let open = section["open"].as_u64().unwrap();
        let expired_unanswered = section["expired_unanswered"].as_u64().unwrap();
        let superseded = section["superseded"].as_u64().unwrap();
        assert_eq!(count, 4, "{label}: {report}");
        assert_eq!(answered, 1, "{label}: {report}");
        assert_eq!(open, 1, "{label}: {report}");
        assert_eq!(expired_unanswered, 1, "{label}: {report}");
        assert_eq!(superseded, 1, "{label}: {report}");
        assert_eq!(
            answered + open + expired_unanswered + superseded,
            count,
            "{label}: {report}"
        );

        let per_mandate_day = section["per_mandate_day"].as_f64().unwrap();
        let per_human_day = section["per_human_day"].as_f64().unwrap();
        assert!(
            (per_mandate_day - 4.0 / 2.0).abs() < 1e-9,
            "{label}: {report}"
        );
        assert!(
            (per_human_day - 4.0 / 21.0).abs() < 1e-9,
            "{label}: {report}"
        );
        assert!(
            (per_mandate_day - per_human_day).abs() > 1e-9,
            "{label}: per_human_day must use human calendar days distinct from mandate days: {report}"
        );
    }
}

/// Automated drain promotions, agent-session writes and the comment and status
/// change that answering a decision request applies are not manual
/// interventions even under the operator's `human:` label, while a real human
/// comment and status change still count.
fn automated_and_decision_answer_writes_are_not_manual_interventions() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let now = Utc::now();
    let (mandate_id, watched) = mandate_with_human_watched(&runtime, "automated writes leaf");
    seed_cycle_grant(&runtime, &mandate_id, now - Duration::days(2), "rcy-auto");

    let status_entry = |at: DateTime<Utc>, event: &str, from, to| {
        let mut entry = TaskHistoryEntry::new(at, "human:daniel", event);
        entry.actor = human_write_provenance("human:daniel", None).actor;
        entry.surface = Some(TaskWriteSurface::Web);
        entry.from_status = Some(from);
        entry.to_status = Some(to);
        entry
    };

    // An auto drain promoting a resident-filed task under the operator label.
    let mut drain = status_entry(
        now - Duration::hours(10),
        "proposal_approved",
        TaskStatus::Proposed,
        TaskStatus::Backlog,
    );
    drain.decision = Some(TaskDecision::DrainApproved {
        drain_run_id: "jrun-drain".into(),
        operation_id: None,
    });

    // Answering a decision request: a comment, a status change and the
    // `decision_answered` record, all by the answerer.
    let answered_at = now - Duration::hours(8);
    let effect = status_entry(
        answered_at - Duration::seconds(1),
        "status_change",
        TaskStatus::Proposed,
        TaskStatus::Done,
    );
    let mut answered = TaskHistoryEntry::new(answered_at, "human:daniel", "decision_answered");
    answered.operation_id = Some("dr-answered".into());

    // The positive controls: a real status change and comment.
    let real_status = status_entry(
        now - Duration::hours(3),
        "status_change",
        TaskStatus::Backlog,
        TaskStatus::Proposed,
    );
    append_history(
        &runtime,
        &watched,
        vec![drain, effect, answered, real_status],
    );
    append_comment(
        &runtime,
        &watched,
        answered_at - Duration::seconds(1),
        "human:daniel",
        "Decision answer: Ship (`opt-2`) for decision request dr-answered via cli.\nShips.",
    );
    append_comment(
        &runtime,
        &watched,
        now - Duration::hours(2),
        "human:daniel",
        "real steering comment",
    );

    let report = metrics(&runtime, json!({"mandate": mandate_id, "since": "7d"}));
    let interventions = &report["mandates"][0]["interventions"];
    assert_eq!(interventions["count"], 2, "{report}");
    let kinds: Vec<_> = interventions["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| (item["at"].clone(), item["kind"].clone()))
        .collect();
    assert_eq!(
        kinds,
        vec![
            (json!(now - Duration::hours(3)), json!("status_change")),
            (json!(now - Duration::hours(2)), json!("comment")),
        ],
        "{report}"
    );
}

/// A control action an agent session wrote under the operator's `human:` label
/// is not a human intervention, while the same action from a human session is.
fn agent_session_control_under_human_label_is_not_a_manual_intervention() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = human_runtime_at(root.path());
    let (agent_stopped, _) = mandate_with_human_watched(&runtime, "agent session stop leaf");
    let (human_stopped, _) = mandate_with_human_watched(&runtime, "human session stop leaf");

    let mut agent_session = operator();
    agent_session.agent_session.provider = Some("anthropic".into());
    orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
        &runtime,
        "orbit.resident.control",
        json!({"task_id": agent_stopped, "action": "stop", "reason": "agent stop"}),
        None,
        None,
        ToolEntryPoint::Mcp,
        agent_session,
    )
    .unwrap();
    resident_control_write(&runtime, &human_stopped, ResidentControlAction::Stop);

    let history = task::get_task_history(runtime.stored(), &agent_stopped).unwrap();
    let control = history
        .iter()
        .find(|entry| entry.event == "resident_control")
        .unwrap();
    assert_eq!(control.by, "human:daniel", "{control:?}");
    assert_eq!(
        control.actor.as_ref().map(|actor| actor.actor_kind),
        Some(RecordActorKind::AgentSession),
        "{control:?}"
    );

    let report = metrics(&runtime, json!({"since": "7d"}));
    let interventions = |task_id: &str| {
        report["mandates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|mandate| mandate["task_id"] == task_id)
            .unwrap()["interventions"]
            .clone()
    };
    assert_eq!(interventions(&agent_stopped)["count"], 0, "{report}");
    assert_eq!(interventions(&human_stopped)["count"], 1, "{report}");
}

/// Agent-session relays count when unprompted, while request answers and
/// plain comments carrying a human-prefixed writer label do not.
fn agent_session_unprompted_relay_counts_but_other_agent_comments_do_not() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = human_runtime_at(root.path());
    let (mandate_id, watched) = mandate_with_human_watched(&runtime, "agent relay leaf");
    let workspace = runtime.base().workspace_id().unwrap();
    let relay_mandate = json!({
        "schema": "resident.mandate/v1",
        "goal": "Receive a relayed direction",
        "exit_criteria": ["The direction is recorded"],
        "workspaces": [workspace],
        "watch": {"tasks": []},
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    task::update_task_as_human(
        &runtime,
        &watched,
        TaskUpdateParams {
            tags: Some(vec!["resident".into()]),
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                relay_mandate.to_string(),
            )],
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();

    let mut agent_session = operator();
    agent_session.agent_session.provider = Some("anthropic".into());
    agent_session.origin_session_id = Some("manager-session-1".into());

    let relay = |request_id: Option<&str>, quote: &str| {
        orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
            &runtime,
            "orbit.resident.relay",
            json!({
                "task_id": watched,
                "quote": quote,
                "request_id": request_id,
                "source": {
                    "human": "daniel",
                    "via": "manager-session",
                    "session": "manager-session-1",
                    "said_at": Utc::now().to_rfc3339()
                }
            }),
            None,
            None,
            ToolEntryPoint::Mcp,
            agent_session.clone(),
        )
        .unwrap();
    };
    relay(None, "Keep the schema stable.");
    relay(Some("request-1"), "Use the requested schema.");

    let mut plain_actor = RecordActor::new(RecordActorKind::AgentSession, "human:daniel");
    plain_actor.session_id = Some("manager-session-1".into());
    plain_actor.provider = Some("anthropic".into());
    let mut plain_write = TaskWriteProvenance::new(
        Some(TaskWriteSurface::Mcp),
        Some("manager-session-1".into()),
    );
    plain_write.actor = Some(Box::new(plain_actor));
    task::with_task_write_provenance(plain_write, || {
        task::update_task_with_identity(
            &runtime,
            &watched,
            TaskUpdateParams {
                comment: Some("plain agent-session note with human writer label".into()),
                ..Default::default()
            },
            None,
            None,
        )
    })
    .unwrap();

    let comments = task::get_task_comments(runtime.stored(), &watched).unwrap();
    let answers: Vec<_> = comments
        .iter()
        .filter_map(|comment| {
            let record: Value = serde_json::from_str(&comment.message).ok()?;
            (record["kind"] == "resident.answer").then_some((comment, record))
        })
        .collect();
    assert_eq!(answers.len(), 2, "{comments:?}");
    assert_eq!(answers[0].1["request_id"], Value::Null);
    assert_eq!(answers[1].1["request_id"], "request-1");
    for (comment, _) in answers {
        assert_eq!(
            comment.actor.as_ref().map(|actor| actor.actor_kind),
            Some(RecordActorKind::AgentSession),
            "{comment:?}"
        );
    }
    let plain = comments
        .iter()
        .find(|comment| comment.message == "plain agent-session note with human writer label")
        .unwrap();
    assert_eq!(plain.by, "human:daniel", "{plain:?}");
    assert_eq!(
        plain.actor.as_ref().map(|actor| actor.actor_kind),
        Some(RecordActorKind::AgentSession),
        "{plain:?}"
    );

    let report = metrics(&runtime, json!({"since": "7d"}));
    let interventions = report["mandates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|mandate| mandate["task_id"] == mandate_id)
        .unwrap()["manual_interventions"]
        .clone();
    assert_eq!(interventions["count"], 1, "{report}");
    assert_eq!(
        interventions["items"].as_array().unwrap().len(),
        1,
        "{report}"
    );
    assert_eq!(interventions["items"][0]["task_id"], watched, "{report}");
    assert_eq!(
        interventions["items"][0]["kind"], "unprompted_relay",
        "{report}"
    );
}

fn owner_cli_claim_and_requeue_records_have_distinct_attribution() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = human_runtime_at(root.path());
    let (mandate, watched) = mandate_with_watched(&runtime);
    let dashboard = orbit_core::composition::core_for_session(
        runtime.clone(),
        orbit_core::app::Session::new(true),
    );
    let web_write = |verb, action| {
        task::exec(
            &dashboard,
            task::Command::dashboard(task::DashboardWrite {
                verb,
                target_id: Some(watched.clone()),
                caller: Some("dashboard-session".into()),
                role: None,
                model: None,
                detail: json!({}),
                origin: Default::default(),
                action,
            }),
        )
        .unwrap();
    };
    let web_comment = |message: &str| {
        web_write(
            "comment",
            task::DashboardAction::Comment {
                id: watched.clone(),
                message: message.into(),
                author: "human:daniel".into(),
            },
        );
    };
    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &watched,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Blocked),
                ..Default::default()
            },
        )
        .unwrap();
    web_comment("Retain the independent follow-up.");
    web_write(
        "requeue",
        task::DashboardAction::Requeue {
            id: watched.clone(),
            reason: "Apply the preserved change on the updated base.".into(),
            discard_candidate: true,
            actor: "human:daniel",
        },
    );
    web_comment("Check the second incident separately.");

    let write = |fields: Value, session| {
        orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
            &runtime,
            "orbit.task.update",
            fields,
            None,
            None,
            ToolEntryPoint::Cli,
            session,
        )
        .unwrap();
    };
    write(
        json!({"id": watched, "status": "in-progress", "plan": "Verify the repair."}),
        operator(),
    );
    write(json!({"id": watched, "comment": "CLI note."}), operator());
    let mut agent_session = operator();
    agent_session.write_surface = Some(TaskWriteSurface::Cli);
    agent_session.agent_session.provider = Some("anthropic".into());
    agent_session.origin_session_id = Some("captain-session".into());
    write(
        json!({"id": watched, "status": "backlog", "comment": "Agent note."}),
        agent_session,
    );
    let legacy_at = Utc::now();
    task::with_task_write_provenance(human_write_provenance("human:daniel", None), || {
        seed_comment(
            &runtime,
            &watched,
            legacy_at,
            "human:daniel",
            "operator requeue (candidate discarded): Repeat the earlier repair.",
        );
    });
    let mut legacy_requeue = TaskHistoryEntry::new(legacy_at, "human:daniel", "operator_requeued")
        .with_note(Some(
            "requeued to implement fresh: Repeat the earlier repair.".into(),
        ));
    legacy_requeue.actor = human_write_provenance("human:daniel", None).actor;
    legacy_requeue.surface = Some(TaskWriteSurface::Cli);
    append_history(&runtime, &watched, vec![legacy_requeue]);

    let report = metrics(&runtime, json!({"mandate": mandate}));
    let interventions = &report["mandates"][0]["interventions"];
    assert_eq!(interventions["count"], 3, "{report}");
    let items = interventions["items"].as_array().unwrap();
    assert_eq!(
        items
            .iter()
            .map(|event| event["kind"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["comment", "operator_requeued", "comment"],
        "{report}"
    );
    assert!(
        items.iter().all(|event| event["attribution"] == "human"),
        "{report}"
    );
    let events = interventions["raw_events"].as_array().unwrap();
    let requeue = events
        .iter()
        .position(|event| event["kind"] == "operator_requeued" && event["surface"] == "web")
        .unwrap();
    assert_eq!(events[requeue]["attribution"], "human", "{report}");
    assert_eq!(events[requeue]["caller"], "dashboard-session", "{report}");
    assert!(events[requeue]["operation_id"].is_string(), "{report}");
    assert!(
        events.iter().any(|event| {
            event["kind"] == "comment"
                && event["related_event"] == requeue
                && event["operation_id"] == events[requeue]["operation_id"]
        }),
        "{report}"
    );
    let legacy = events
        .iter()
        .position(|event| {
            event["kind"] == "operator_requeued" && event["attribution"] == "owner_cli"
        })
        .unwrap();
    assert!(
        events.iter().any(|event| {
            event["kind"] == "comment"
                && event["related_event"] == legacy
                && event["attribution"] == "uncertain"
        }),
        "{report}"
    );
    assert_eq!(interventions["raw_event_count"], events.len(), "{report}");
    for (kind, attribution) in [
        ("status_change", "owner_cli"),
        ("comment", "owner_cli"),
        ("comment", "agent"),
        ("status_change", "agent"),
        ("comment", "uncertain"),
    ] {
        assert!(
            events.iter().any(|event| {
                event["task_id"] == watched
                    && event["kind"] == kind
                    && event["attribution"] == attribution
            }),
            "missing {kind} / {attribution}: {report}"
        );
    }
    assert_eq!(report["totals"]["interventions"]["count"], 3, "{report}");
}

crate::scenario_table!(
    resident_metrics,
    invalid_and_day_windows_at_tool_boundary,
    since_plural_suffix_accepts_long_units_and_refuses_other_s_suffixes,
    notice_checkpoint_references_are_filtered_without_hiding_bad_task_ids,
    recovery_repeats_respect_report_window_and_ledger_evidence,
    human_write_undoes_checkpoint_action_once,
    relay_reverses_an_action_and_a_decision_without_a_status_write,
    consensus_decisions_count_in_public_reversal_metrics,
    baseline_marks_underivable_measures_not_derivable,
    closed_interactive_baseline_bounds_related_task_events_to_active_span,
    task_creation_is_not_an_intervention_but_later_status_changes_are,
    totals_divide_per_mandate_day_by_summed_active_days,
    baseline_reads_references_in_another_workspace,
    tag_without_mandate_artifact_is_excluded_from_mandates_and_totals,
    ended_mandate_bounds_active_days_by_its_end,
    interventions_and_escalations_outside_active_span_are_excluded,
    escalation_buckets_sum_to_count_and_per_human_day_uses_window_days,
    standalone_request_holder_is_resolved_without_counting_other_requests,
    human_stop_and_takeover_count_once_while_wake_and_system_stop_do_not,
    custom_human_actor_control_counts_but_agent_and_system_controls_do_not,
    automated_and_decision_answer_writes_are_not_manual_interventions,
    agent_session_control_under_human_label_is_not_a_manual_intervention,
    agent_session_unprompted_relay_counts_but_other_agent_comments_do_not,
    owner_cli_claim_and_requeue_records_have_distinct_attribution,
);
