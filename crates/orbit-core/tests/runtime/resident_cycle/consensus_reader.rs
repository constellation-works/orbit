//! The lease, addressed wake and reader settlement modes.

use orbit_types::task::{
    DECISION_ANSWERED_EVENT, DECISION_REQUESTED_EVENT, DecisionBinding, DecisionGate,
    DecisionRequest, DecisionRequestState, DecisionResolution,
};
use orbit_types::workflow::{ConsensusCallState, RESIDENT_MANDATE_ARTIFACT};

use super::*;

fn select_workspace(fx: &mut Fixture, rt: OrbitRuntime) {
    fx.repo = rt.shared_root().parent().unwrap().to_path_buf();
    fx.jobs = JobRuns::shared(rt.sqlite_store().unwrap(), rt.workspace_id().unwrap());
    fx.runtime = rt;
}

fn seated(fx: &Fixture, seat: &str, title: &str) -> (String, String) {
    let (watched, mandate) = fx.watched_mandate(title);
    let mut doc =
        resident::show_resident_mandate(&fx.runtime, &mandate).unwrap()["mandate"].clone();
    doc["seat"] = json!(seat);
    doc["workspaces"] = json!([seat]);
    fx.update_task(
        &mandate,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                RESIDENT_MANDATE_ARTIFACT,
                doc.to_string(),
            )],
            ..Default::default()
        },
    );
    (watched, mandate)
}

fn close_cycle(fx: &Fixture, brief: &Value, run: &str) {
    fx.checkpoint(brief, run);
    resident::finish_resident_cycle(&fx.runtime, run).unwrap();
    fx.stop_run(run, JobRunState::Success);
}

fn held(fx: &Fixture, run: &str, input: &Value) -> String {
    let error = fx
        .as_cycle_agent(run, || fx.agent_call("orbit.task.update", input.clone()))
        .unwrap_err();
    assert!(error.contains("consensus_held"), "{error}");
    let start = error.find("dr-").unwrap();
    error[start..]
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '-')
        .collect()
}

fn held_call(task: &str, comment: &str) -> Value {
    json!({
        "id": task,
        "comment": comment,
        "model": "codex",
        "consensus": {"reason": "Record the result.", "undo": "Post a correction."}
    })
}

fn record_model(fx: &Fixture, run: &str, model: &str) {
    let mut crew = fx.runtime.resolve_crew_for_task(Some("sol"), None).unwrap();
    crew.assignment.model = model.into();
    fx.jobs.record_job_run_crew(run, &crew).unwrap();
}

fn fixture_operator(fx: &Fixture) -> OrbitRuntime {
    let seed = orbit_common::Env::capture();
    let env = orbit_common::Env::from_vars(seed.utf8_vars().chain([("ORBIT_OPERATOR", "1")]));
    orbit_core::test_support::with_runtime_env(fx.runtime.clone(), env).with_actor(
        orbit_core::runtime::context::ActorIdentity::human("human:fixture"),
    )
}

fn record_operator_answer(fx: &Fixture, task_id: &str, request_id: &str, answer: &str) {
    let resolution = DecisionResolution {
        request_id: request_id.into(),
        answer_id: answer.into(),
        answered_by: "human:fixture".into(),
        answered_at: Utc::now(),
        provenance: None,
        note: None,
        precedent: None,
        model: None,
        confirmation: None,
        apply: None,
    };
    fx.append_history(
        task_id,
        DECISION_ANSWERED_EVENT,
        serde_json::to_string(&resolution).unwrap(),
    );
}

fn operator_queue_contains(fx: &Fixture, id: &str) -> bool {
    fx.operator_call(
        "orbit.decision",
        json!({"action": "list", "gate": "consensus_call"}),
    )["requests"]
        .as_array()
        .unwrap()
        .iter()
        .any(|request| request["id"] == id)
}

fn request(rt: &OrbitRuntime, id: &str) -> DecisionRequest {
    task::get_decision_request(rt, id).unwrap().unwrap()
}

#[test]
fn reader_term_and_self_answer_checks_preserve_shadow_and_live_settlement() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::consensus_reader::reader_term_and_self_answer_checks_preserve_shadow_and_live_settlement",
    ) {
        return;
    }
    assert_simultaneous_acquisition_is_exclusive();
    exercise_lease_transitions();
    for shadow in [true, false] {
        exercise_reader(shadow);
    }
}

fn exercise_reader(shadow: bool) {
    let mut fx = fixture();
    let reader_seat = fx.runtime.workspace_label();
    std::fs::write(
        fx.global.join("config.toml"),
        format!(
            "[consensus]\nshadow = {shadow}\n[consensus.tools]\nleader_approval = [\"orbit.task.update\"]\n[resident.seats]\n{reader_seat:?} = \"sol\"\nother = \"sol\"\n"
        ),
    ).unwrap();
    fx.runtime = OrbitRuntime::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap();
    let (_, requester_rt, _other) = super::drain_status_read::add_host_workspace(&mut fx);
    let reader_rt = fx.runtime.clone();
    let (_, reader) = seated(&fx, &reader_seat, "Reader's work");
    let first_start = Utc::now();
    let first = fx.cycle_run(&reader, "reader-first");
    let first_brief = fx.begin_cycle(&first, first_start);
    assert_eq!(first_brief["cycle_count"], 1, "{first_brief}");
    let store = reader_rt.sqlite_store().unwrap();
    let lease = store.consensus_lease().unwrap().unwrap();
    assert_eq!(lease.seat, reader_seat);
    assert_eq!(lease.term, 1);
    close_cycle(&fx, &first_brief, &first);

    select_workspace(&mut fx, requester_rt.clone());
    let (watched, requester) = seated(&fx, "other", "Requester's work");
    let requester_run = fx.cycle_run(&requester, "requester");
    let requester_brief = fx.begin_cycle(&requester_run, Utc::now());
    assert_eq!(requester_brief["cycle_count"], 1, "{requester_brief}");
    record_model(&fx, &requester_run, "gpt-5.4");
    let call = held_call(&watched, "The first result is ready.");
    let id = held(&fx, &requester_run, &call);
    let declined_call = held_call(&watched, "The second result is ready.");
    record_model(&fx, &requester_run, "claude-sonnet-4");
    let second = held(&fx, &requester_run, &declined_call);

    let answer = |id: &str, term, answer| {
        json!({
            "id": id, "term": term, "answer": answer,
            "checked": [{"id": watched, "confirmed": "The result is recorded."}]
        })
    };
    let self_error = fx.as_brokered_cycle(&requester, &requester_run, || {
        fx.agent_call("orbit.decision.answer", answer(&id, lease.term, "approve"))
            .unwrap_err()
    });
    assert!(self_error.contains("consensus_self_answer"), "{self_error}");
    assert_eq!(
        request(&requester_rt, &id).state,
        DecisionRequestState::Open
    );
    assert_eq!(operator_queue_contains(&fx, &id), shadow);

    let watched_task = task::get_task(&fx.runtime, &watched).unwrap();
    let mut explicit = DecisionRequest::new(
        watched.clone(),
        DecisionGate::AgentRequest,
        Vec::new(),
        DecisionBinding::TaskRevision {
            revision: watched_task.spec_digest(),
            status: watched_task.status,
            candidate: None,
        },
        "fixture".into(),
        Utc::now(),
    );
    explicit.addressed_seats.push(reader_seat.clone());
    fx.append_history(
        &watched,
        DECISION_REQUESTED_EVENT,
        serde_json::to_string(&explicit).unwrap(),
    );

    select_workspace(&mut fx, reader_rt.clone());
    let clock = fx
        .runtime
        .clone()
        .with_automation_machine_identity(Some("fixture-machine".into()));
    let due = |at| {
        evaluate_routine(&clock, &routine(), true, at)
            .unwrap()
            .state
            .and_then(|state| state.members)
            .is_some_and(|members| members.pending.contains_key(&reader))
    };
    assert!(!due(first_start + Duration::minutes(9)));
    assert!(due(first_start + Duration::minutes(11)));
    let reader_run = fx.cycle_run(&reader, "reader-answer");
    let brief = fx.begin_cycle(&reader_run, first_start + Duration::minutes(11));
    record_model(&fx, &reader_run, "gpt-5.4");
    let addressed = brief["open_requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|request| request["id"] == id)
        .unwrap();
    assert_eq!(addressed["addressed_seat"], reader_seat);
    assert_eq!(addressed["term"], lease.term);
    let addressed_requests = brief["open_requests"].as_array().unwrap();
    assert_eq!(
        addressed_requests
            .iter()
            .filter(|request| request["id"] == explicit.id)
            .count(),
        1,
    );
    assert!(
        brief["authority"]["wake_items"]
            .get(format!("addressed_decisions:{reader_seat}"))
            .is_some()
    );
    assert!(
        addressed["consensus_call"]["route"]["reader"]
            .get("requester_family")
            .is_none()
    );
    assert_eq!(store.consensus_lease().unwrap().unwrap().term, lease.term);

    fx.as_brokered_cycle(&reader, &reader_run, || {
        let error = fx
            .agent_call(
                "orbit.decision.answer",
                answer(&id, lease.term - 1, "approve"),
            )
            .unwrap_err();
        assert!(error.contains("consensus_term_stale"), "{error}");
        let error = fx
            .agent_call(
                "orbit.decision.answer",
                json!({
                    "id": id, "term": lease.term, "answer": "approve"
                }),
            )
            .unwrap_err();
        assert!(error.contains("consensus_checked_required"), "{error}");
        assert_eq!(
            request(&requester_rt, &id).state,
            DecisionRequestState::Open
        );
        let reply = fx
            .agent_call("orbit.decision.answer", answer(&id, lease.term, "approve"))
            .unwrap();
        assert_eq!(
            reply["consensus_call"]["verdicts"][0]["reader"],
            reader_seat
        );
        assert!(
            reply["consensus_call"]["verdicts"][0]
                .get("same_family")
                .is_none()
        );
        let choice = if shadow { "approve" } else { "decline" };
        fx.agent_call("orbit.decision.answer", answer(&second, lease.term, choice))
            .unwrap();
    });
    let answered = request(&requester_rt, &id);
    let call_record = answered.consensus_call.as_ref().unwrap();
    assert_eq!(call_record.verdicts.len(), 1);
    assert_eq!(call_record.verdicts[0].gate, answered.gate);
    assert_eq!(call_record.verdicts[0].term, lease.term);
    assert_eq!(call_record.verdicts[0].checked[0].id, watched);

    select_workspace(&mut fx, requester_rt);
    if shadow {
        assert!(answered.awaits_operator());
        assert_eq!(held(&fx, &requester_run, &call), id);
        record_operator_answer(&fx, &requester, &id, "approve");
        record_operator_answer(&fx, &requester, &second, "decline");
        let core = orbit_core::composition::core_for_command(fixture_operator(&fx));
        use orbit_core::app::consensus_policy::{self, Command, Outcome};
        let Outcome::Stats(stats) = consensus_policy::exec(&core, Command::Stats).unwrap() else {
            panic!("expected agreement statistics");
        };
        assert_eq!(
            stats["same_family"],
            json!({"matched": 1, "total": 1, "share": 1.0})
        );
        assert_eq!(
            stats["different_family"],
            json!({"matched": 0, "total": 1, "share": 0.0})
        );
    } else {
        assert!(answered.resolution.unwrap().is_automation_answer());
        fx.as_cycle_agent(&requester_run, || {
            fx.agent_call("orbit.task.update", call.clone()).unwrap();
            let replay = fx.agent_call("orbit.task.update", call).unwrap();
            assert_eq!(replay["resident_action"], "already_done");
        });
        let declined = second;
        fx.as_brokered_cycle(&requester, &requester_run, || {
            fx.agent_call(
                "orbit.decision.answer",
                json!({"id": declined, "answer": "appeal"}),
            )
            .unwrap();
        });
        assert!(request(&fx.runtime, &declined).awaits_operator());

        let reversed =
            task::reverse_decision_answer(&fixture_operator(&fx), &id, "human:fixture").unwrap();
        assert!(reversed.awaits_operator());
        assert!(reversed.resolution.is_none());

        let digest = fx.operator_call("orbit.resident.digest", json!({}));
        assert_eq!(digest["consensus_settlements"].as_array().unwrap().len(), 2);

        let timeout = held(&fx, &requester_run, &held_call(&watched, "A third result."));
        let mut old = request(&fx.runtime, &timeout);
        old.id.push_str("-fixture");
        old.raised_at -= Duration::hours(1);
        fx.append_history(
            &requester,
            DECISION_REQUESTED_EVENT,
            serde_json::to_string(&old).unwrap(),
        );
        let timed_out = request(&fx.runtime, &old.id);
        assert!(operator_queue_contains(&fx, &old.id));
        assert!(!operator_queue_contains(&fx, &timeout));
        assert_eq!(
            timed_out.consensus_call.unwrap().state,
            ConsensusCallState::ToOperator
        );
    }
}

fn exercise_lease_transitions() {
    let mut fx = fixture();
    let home_seat = fx.runtime.workspace_label();
    std::fs::write(
        fx.global.join("config.toml"),
        format!(
            "[consensus]\nleader = [\"other\", {home_seat:?}]\n[resident.seats]\n{home_seat:?} = \"sol\"\nother = \"sol\"\n"
        ),
    ).unwrap();
    fx.runtime = OrbitRuntime::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap();
    let (_, preferred_rt, _other) = super::drain_status_read::add_host_workspace(&mut fx);
    let store = fx.runtime.sqlite_store().unwrap();
    let (_, home) = seated(&fx, &home_seat, "First leader");
    let run = fx.cycle_run(&home, "first-leader");
    let brief = fx.begin_cycle(&run, Utc::now());
    assert_eq!(store.consensus_lease().unwrap().unwrap().term, 1);
    close_cycle(&fx, &brief, &run);

    select_workspace(&mut fx, preferred_rt);
    let (_, preferred) = seated(&fx, "other", "Preferred leader");
    let run = fx.cycle_run(&preferred, "preferred");
    let brief = fx.begin_cycle(&run, Utc::now());
    let lease = store.consensus_lease().unwrap().unwrap();
    assert_eq!(lease.seat, "other");
    assert_eq!(lease.mandate, preferred);
    assert_eq!(lease.term, 2);
    fx.checkpoint_with_outcome(&brief, &run, "handoff");
    resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
    fx.stop_run(&run, JobRunState::Success);
    assert_eq!(store.consensus_lease().unwrap().unwrap().expires_at_ms, 0);

    let (_, next) = seated(&fx, "other", "Next shift");
    let run = fx.cycle_run(&next, "next-shift");
    fx.begin_cycle(&run, Utc::now());
    let lease = store.consensus_lease().unwrap().unwrap();
    assert_eq!(lease.mandate, next);
    assert_eq!(lease.term, 3);
    let core = orbit_core::composition::core_for_command(fixture_operator(&fx));
    use orbit_core::app::consensus_policy::{self, Command, Outcome};
    let Outcome::LeaderNamed(named) =
        consensus_policy::exec(&core, Command::Lead(home_seat)).unwrap()
    else {
        panic!("expected a named leader");
    };
    assert_eq!(named.mandate, home);
    assert_eq!(named.term, 4);
}

fn assert_simultaneous_acquisition_is_exclusive() {
    use orbit_store::{ConsensusLease, Store};
    use std::sync::Barrier;

    let store = Store::open_in_memory().unwrap();
    let observed = Barrier::new(2);
    let wins = std::thread::scope(|scope| {
        let try_acquire = |seat: &str| {
            let before = store.consensus_lease().unwrap();
            observed.wait();
            assert!(before.is_none());
            store
                .compare_and_set_consensus_lease(
                    None,
                    &ConsensusLease {
                        seat: seat.into(),
                        mandate: seat.into(),
                        term: 1,
                        expires_at_ms: 100,
                    },
                )
                .unwrap()
        };
        let first = scope.spawn(move || try_acquire("first"));
        let second = scope.spawn(move || try_acquire("second"));
        [first.join().unwrap(), second.join().unwrap()]
    });
    assert_ne!(wins[0], wins[1]);
    assert_eq!(store.consensus_lease().unwrap().unwrap().term, 1);
}
