//! The lease, addressed wake and reader settlement modes.

use orbit_types::task::{
    ConsensusResolutionSource, DECISION_ANSWERED_EVENT, DECISION_REQUESTED_EVENT, DecisionBinding,
    DecisionGate, DecisionRequest, DecisionRequestState, DecisionResolution,
};
use orbit_types::workflow::{CONSENSUS_PEER_ACTOR, ConsensusCallState, RESIDENT_MANDATE_ARTIFACT};

use super::*;

pub(super) fn select_workspace(fx: &mut Fixture, rt: Run) {
    fx.repo = rt.base().shared_root().parent().unwrap().to_path_buf();
    fx.jobs = JobRuns::shared(
        rt.stored().sqlite_store().unwrap(),
        rt.base().workspace_id().unwrap(),
    );
    fx.runtime = rt;
}

pub(super) fn seated(fx: &Fixture, seat: &str, title: &str) -> (String, String) {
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

pub(super) fn close_cycle(fx: &Fixture, brief: &Value, run: &str) {
    fx.checkpoint(brief, run);
    resident::finish_resident_cycle(&fx.runtime, run).unwrap();
    fx.stop_run(run, JobRunState::Success);
}

pub(super) fn held(fx: &Fixture, run: &str, input: &Value) -> String {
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

pub(super) fn held_call(task: &str, comment: &str) -> Value {
    json!({
        "id": task,
        "comment": comment,
        "model": "codex",
        "consensus": {"reason": "Record the result.", "undo": "Post a correction."}
    })
}

pub(super) fn record_model(fx: &Fixture, run: &str, model: &str) {
    let mut crew = fx
        .runtime
        .host()
        .resolve_crew_for_task(Some("sol"), None)
        .unwrap();
    crew.assignment.model = model.into();
    fx.jobs.record_job_run_crew(run, &crew).unwrap();
}

pub(super) fn fixture_operator(fx: &Fixture) -> Run {
    let seed = orbit_common::Env::capture();
    let env = orbit_common::Env::from_vars(seed.utf8_vars().chain([("ORBIT_OPERATOR", "1")]));
    orbit_core::runtime::with_actor(
        orbit_core::test_support::with_runtime_env(fx.runtime.clone(), env),
        orbit_core::runtime::context::ActorIdentity::human("human:fixture"),
    )
}

fn record_operator_answer(fx: &Fixture, task_id: &str, request_id: &str, answer: &str) {
    let resolution = DecisionResolution {
        actor: None,
        request_id: request_id.into(),
        answer_id: answer.into(),
        answered_by: "human:fixture".into(),
        answered_at: Utc::now(),
        provenance: None,
        consensus_source: None,
        note: None,
        precedent: None,
        model: None,
        confirmation: None,
        apply: None,
        act_apply: None,
        allowed: None,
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

pub(super) fn request(rt: &Run, id: &str) -> DecisionRequest {
    task::get_decision_request(rt, id).unwrap().unwrap()
}

#[test]
fn quorum_counts_the_panel_and_seals_ballots() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::consensus_reader::quorum_counts_the_panel_and_seals_ballots",
    ) {
        return;
    }
    for (quorum, shadow, group_size) in [
        ("majority", false, 4),
        ("all", false, 4),
        ("majority", true, 4),
        ("majority", false, 2),
    ] {
        exercise_quorum(quorum, shadow, group_size);
    }
}

fn exercise_quorum(quorum: &str, shadow: bool, group_size: usize) {
    let mut fx = fixture();
    let first_seat = fx.runtime.base().workspace_label();
    let more_seats = if group_size == 4 {
        "swing = \"sol\"\nresting = \"sol\"\n"
    } else {
        ""
    };
    let config = format!(
        "[consensus]\nshadow = {shadow}\nquorum = {quorum:?}\n[consensus.tools]\nquorum_approval = [\"orbit.task.update\"]\n[consensus.decisions]\nno_approval = [\"routine\"]\nquorum_approval = [\"review\"]\noperator_only = [\"operator\"]\n[resident.seats]\n{first_seat:?} = \"sol\"\nother = \"sol\"\n{more_seats}"
    );
    std::fs::write(fx.global.join("config.toml"), config).unwrap();
    fx.runtime = orbit_core::composition::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap();
    let (peers, _root) =
        super::drain_status_read::add_host_workspaces(&mut fx, &["other", "swing", "resting"]);
    let requester_rt = peers[0].clone();
    let swing_rt = peers[1].clone();
    let first_rt = fx.runtime.clone();

    let (_, first) = seated(&fx, &first_seat, "First voter's work");
    let started = Utc::now();
    let initial_run = fx.cycle_run(&first, "quorum-baseline");
    let initial_brief = fx.begin_cycle(&initial_run, started);
    let term = first_rt
        .stored()
        .sqlite_store()
        .unwrap()
        .consensus_lease()
        .unwrap()
        .unwrap()
        .term;
    close_cycle(&fx, &initial_brief, &initial_run);

    select_workspace(&mut fx, requester_rt.clone());
    let (watched, requester) = seated(&fx, "other", "Requester's work");
    let requester_run = fx.cycle_run(&requester, "quorum-requester");
    let brief = fx.begin_cycle(&requester_run, Utc::now());
    record_model(&fx, &requester_run, "gpt-5.4");
    let held_id = held(
        &fx,
        &requester_run,
        &held_call(&watched, "The work is ready."),
    );
    let raise = |fx: &Fixture, question: &str, tags: &[&str]| {
        fx.as_brokered_cycle(&requester, &requester_run, || {
            fx.agent_call(
                "orbit.decision.raise",
                json!({
                    "task_id": requester,
                    "gate": "consensus_decision",
                    "question": question,
                    "tags": tags,
                    "options": [
                        {
                            "label": "Start now",
                            "consequence": "Use today's window.",
                            "recommended": true
                        },
                        {"label": "Wait a day", "consequence": "Use tomorrow's window."},
                        {"label": "Wait a week", "consequence": "Use next week's window."}
                    ]
                }),
            )
        })
    };
    let unknown = raise(&fx, "When should the work start?", &["revieww"]).unwrap_err();
    assert!(
        unknown.contains("consensus_tag_unknown") && unknown.contains("review"),
        "{unknown}"
    );
    let leader = raise(&fx, "When should the inspection start?", &[]).unwrap();
    assert_eq!(
        leader["consensus_decision"]["route"]["list"],
        "leader_approval"
    );
    let leader_id = leader["id"].as_str().unwrap();
    let tagged = raise(&fx, "When should the work start?", &["routine", "review"]).unwrap();
    let tagged_id = tagged["id"].as_str().unwrap();
    assert_eq!(
        tagged["consensus_decision"]["route"]["list"],
        "quorum_approval"
    );
    let immediate = raise(&fx, "When should notes be filed?", &["routine"]).unwrap();
    assert_eq!(immediate["state"], "answered");
    let immediate_id = immediate["id"].as_str().unwrap();
    let immediate_resolution = request(&fx.runtime, immediate_id).resolution.unwrap();
    assert_eq!(
        immediate_resolution.provenance.as_deref(),
        Some("seat other")
    );
    assert_eq!(
        immediate_resolution.consensus_source,
        Some(ConsensusResolutionSource::Seat {
            seat: "other".into()
        })
    );
    if group_size == 2 {
        let long_text = "🧭".repeat(570);
        for index in 1..=3 {
            let question = format!("Schedule inspection {index}? {long_text}");
            assert_eq!(
                raise(&fx, &question, &["routine"]).unwrap()["state"],
                "answered"
            );
        }
        let question = format!("Schedule inspection 4? {long_text}");
        let error = raise(&fx, &question, &["routine"]).unwrap_err();
        assert!(error.contains("consensus_decision_limit"), "{error}");
    }
    let checkpoint = fx.write_checkpoint(&brief, &requester_run, json!({"outcome": "idle"}));
    assert_eq!(
        checkpoint["checkpoint"]["consensus_decisions"][0]["id"],
        immediate_id
    );
    let digest = fx.operator_call("orbit.resident.digest", json!({}));
    assert!(
        digest["decisions_awaiting_veto"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["decision"] == immediate_id)
    );
    if group_size == 2 {
        let decisions = &checkpoint["checkpoint"]["consensus_decisions"];
        assert_eq!(decisions.as_array().unwrap().len(), 4);
        assert!(serde_json::to_vec(decisions).unwrap().len() <= 8 * 1024);
        assert!(operator_queue_contains(&fx, &held_id));
        assert!(request(&fx.runtime, tagged_id).awaits_operator());
        return;
    }

    let ballot = |id: &str, answer: &str| {
        json!({
            "id": id,
            "answer": answer,
            "checked": [{"id": watched, "confirmed": "The result is recorded."}]
        })
    };
    let self_answer = fx
        .as_brokered_cycle(&requester, &requester_run, || {
            fx.agent_call("orbit.decision.answer", ballot(&held_id, "approve"))
        })
        .unwrap_err();
    assert!(
        self_answer.contains("consensus_self_answer"),
        "{self_answer}"
    );

    if quorum == "majority" && !shadow {
        // Seed records whose original seat differs from their current mandate.
        // Keep the caller's admitted workspace and seat valid in the fixture.
        for (source, id) in [
            (leader_id, "dr-0000000000000001"),
            (tagged_id, "dr-0000000000000002"),
        ] {
            let mut recorded = request(&fx.runtime, source);
            recorded.id = id.into();
            recorded.summary = Some("Fixture decision from the mandate's previous seat.".into());
            let route = &mut recorded.consensus_decision.as_mut().unwrap().route;
            route.reader.as_mut().unwrap().requester = first_seat.clone();
            if let Some(panel) = route.panel.as_mut() {
                panel.seats.retain(|seat| seat != &first_seat);
                panel.seats.push("other".into());
            }
            fx.append_history(
                &requester,
                DECISION_REQUESTED_EVENT,
                serde_json::to_string(&recorded).unwrap(),
            );
            let error = fx
                .as_brokered_cycle(&requester, &requester_run, || {
                    let mut input = ballot(id, "1");
                    input["term"] = json!(term);
                    fx.agent_call("orbit.decision.answer", input)
                })
                .unwrap_err();
            assert!(error.contains("consensus_self_answer"), "{error}");
        }
    }

    select_workspace(&mut fx, first_rt.clone());
    let first_run = fx.cycle_run(&first, "quorum-first");
    let first_brief = fx.begin_cycle(&first_run, started + Duration::minutes(11));
    assert!(
        first_brief["authority"]["wake_items"]
            .get(format!("addressed_decisions:{first_seat}"))
            .is_some()
    );
    assert!(
        first_brief["open_requests"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == held_id && entry["addressed_seat"] == first_seat)
    );
    fx.as_brokered_cycle(&first, &first_run, || {
        let retagged = fx
            .agent_call(
                "orbit.decision.answer",
                json!({
                    "id": leader_id, "answer": "add_tag", "add_tag": "operator", "term": term,
                }),
            )
            .unwrap();
        assert_eq!(retagged["consensus_decision"]["tags"], json!(["operator"]));
        assert_eq!(
            retagged["consensus_decision"]["route"]["list"],
            "operator_only"
        );

        let first_reply = fx
            .agent_call("orbit.decision.answer", ballot(&held_id, "approve"))
            .unwrap();
        assert_eq!(first_reply["state"], "open");
        let panel = &first_reply["consensus_call"]["route"]["panel"];
        assert_eq!(panel["seats"].as_array().unwrap().len(), 3);
        assert!(panel.get("ballots").is_none() && panel.get("tally").is_none());
        let duplicate = fx
            .agent_call("orbit.decision.answer", ballot(&held_id, "approve"))
            .unwrap_err();
        assert!(duplicate.contains("consensus_voter_refused"), "{duplicate}");
        fx.agent_call("orbit.decision.answer", ballot(tagged_id, "1"))
            .unwrap();
    });

    select_workspace(&mut fx, swing_rt);
    let (_, swing) = seated(&fx, "swing", "Second voter's work");
    let swing_run = fx.cycle_run(&swing, "quorum-swing");
    let swing_brief = fx.begin_cycle(&swing_run, Utc::now());
    let addressed = swing_brief["open_requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == held_id)
        .unwrap();
    assert_eq!(addressed["addressed_seat"], "swing");
    assert!(
        addressed["consensus_call"]["route"]["panel"]
            .get("ballots")
            .is_none()
    );
    fx.as_brokered_cycle(&swing, &swing_run, || {
        fx.agent_call("orbit.decision.answer", ballot(&held_id, "approve"))
            .unwrap();
        fx.agent_call("orbit.decision.answer", ballot(tagged_id, "2"))
            .unwrap();
    });

    select_workspace(&mut fx, requester_rt);
    let retagged = raise(&fx, "When should the inspection start?", &[]).unwrap();
    assert_eq!(retagged["id"], leader_id);
    assert_eq!(
        retagged["consensus_decision"]["route"]["list"],
        "operator_only"
    );
    let error = raise(&fx, "When should the inspection start?", &["review"]).unwrap_err();
    assert!(
        error.contains("consensus_decision_already_open") && error.contains(leader_id),
        "{error}"
    );
    let result = request(&fx.runtime, &held_id);
    let panel = result
        .consensus_call
        .as_ref()
        .unwrap()
        .route
        .panel
        .as_ref()
        .unwrap();
    assert_eq!(panel.tally["approve"], 2);
    assert_eq!(panel.ballots.len(), 2);
    let settles = quorum == "majority" && !shadow;
    assert_eq!(result.state == DecisionRequestState::Answered, settles);
    assert_eq!(
        request(&fx.runtime, tagged_id).awaits_operator(),
        shadow || quorum == "all"
    );
    if settles {
        let resolution = result.resolution.as_ref().unwrap();
        assert_eq!(resolution.provenance.as_deref(), Some("quorum panel"));
        assert_eq!(
            resolution.consensus_source,
            Some(ConsensusResolutionSource::QuorumPanel)
        );
        // Append pre-change (no `consensus_source`) and typed-only (no `provenance`)
        // quorum-panel fixtures to verify both digest and blinded views.
        let answered_at = resolution.answered_at;
        for (fixture_id, resolution_json) in [
            (
                "dr-legacy-quorum-fixture",
                json!({
                    "request_id": "dr-legacy-quorum-fixture",
                    "answer_id": "approve",
                    "answered_by": CONSENSUS_PEER_ACTOR,
                    "provenance": "quorum panel",
                    "answered_at": answered_at,
                }),
            ),
            (
                "dr-typed-quorum-no-prov",
                json!({
                    "request_id": "dr-typed-quorum-no-prov",
                    "answer_id": "approve",
                    "answered_by": CONSENSUS_PEER_ACTOR,
                    "consensus_source": {"kind": "quorum_panel"},
                    "answered_at": answered_at,
                }),
            ),
        ] {
            let mut recorded = serde_json::to_value(&result).unwrap();
            recorded["id"] = json!(fixture_id);
            recorded["state"] = json!("open");
            recorded["resolution"] = Value::Null;
            fx.append_history(&requester, DECISION_REQUESTED_EVENT, recorded.to_string());
            fx.append_history(
                &requester,
                DECISION_ANSWERED_EVENT,
                resolution_json.to_string(),
            );
        }
        let digest = fx.operator_call("orbit.resident.digest", json!({}));
        let settlements = digest["consensus_settlements"].as_array().unwrap();
        for expected_id in [
            held_id.as_str(),
            "dr-legacy-quorum-fixture",
            "dr-typed-quorum-no-prov",
        ] {
            assert!(
                settlements
                    .iter()
                    .any(|row| row["request_id"] == expected_id && row["reader"] == "quorum panel"),
                "expected quorum settlement `{expected_id}` in digest: {settlements:?}"
            );
        }
    }

    fx.as_cycle_agent(&requester_run, || {
        let shown = fx
            .agent_call("orbit.decision.show", json!({"id": held_id}))
            .unwrap();
        let panel = &shown["consensus_call"]["route"]["panel"];
        assert_eq!(panel.get("ballots").is_some(), settles);
        assert_eq!(panel.get("tally").is_some(), settles);
        if settles {
            for (check_id, expected_reader) in [
                (held_id.as_str(), "quorum panel"),
                ("dr-legacy-quorum-fixture", "quorum panel"),
                ("dr-typed-quorum-no-prov", "quorum panel"),
                (immediate_id, "other"),
            ] {
                let blinded = fx
                    .agent_call("orbit.decision.show", json!({"id": check_id}))
                    .unwrap();
                assert_eq!(
                    blinded["resolution"]["answered_by"], expected_reader,
                    "blinded show for {check_id}: {blinded}"
                );
                assert!(blinded["resolution"].get("provenance").is_none());
                assert!(blinded["resolution"].get("consensus_source").is_none());
            }
        }
        let history = fx
            .agent_call(
                "orbit.task.show",
                json!({"id": requester, "field":"history"}),
            )
            .unwrap();
        if settles {
            for (check_id, expected_reader) in [
                (held_id.as_str(), "quorum panel"),
                ("dr-legacy-quorum-fixture", "quorum panel"),
                ("dr-typed-quorum-no-prov", "quorum panel"),
                (immediate_id, "other"),
            ] {
                let entry = history
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|entry| {
                        entry["event"] == DECISION_ANSWERED_EVENT
                            && entry["note"]
                                .as_str()
                                .and_then(|note| serde_json::from_str::<Value>(note).ok())
                                .is_some_and(|parsed| parsed["request_id"] == check_id)
                    })
                    .unwrap_or_else(|| {
                        panic!("missing decision_answered for {check_id} in {history}")
                    });
                assert_eq!(entry["by"], expected_reader);
                let parsed: Value = serde_json::from_str(entry["note"].as_str().unwrap()).unwrap();
                assert_eq!(parsed["answered_by"], expected_reader);
                assert!(parsed.get("provenance").is_none());
                assert!(parsed.get("consensus_source").is_none());
            }
        }
        assert!(
            !history
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["event"] == "consensus_ballot")
        );
        let tagged: Vec<_> = history
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["event"] == "consensus_tag_added")
            .collect();
        assert!(
            !tagged.is_empty(),
            "escalating add_tag must leave a consensus_tag_added entry: {history}"
        );
        for entry in &tagged {
            let note = entry["note"].as_str().expect("tag note is JSON text");
            assert!(!note.contains("requester_family"), "{note}");
            assert!(!note.contains("reader_family"), "{note}");
            assert!(!note.contains("same_family"), "{note}");
            let parsed: Value = serde_json::from_str(note).unwrap();
            assert!(
                parsed["route"]["reader"].get("requester_family").is_none(),
                "{parsed}"
            );
        }
        let full = fx
            .agent_call("orbit.task.show", json!({"id": requester}))
            .unwrap();
        let full_tagged: Vec<_> = full["history"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["event"] == "consensus_tag_added")
            .collect();
        assert!(
            !full_tagged.is_empty(),
            "full task show must also carry the tag addition: {full}"
        );
        for entry in full_tagged {
            let note = entry["note"].as_str().expect("tag note is JSON text");
            assert!(!note.contains("requester_family"), "{note}");
            assert!(!note.contains("reader_family"), "{note}");
            assert!(!note.contains("same_family"), "{note}");
        }
    });
    let operator_history = fx.operator_call(
        "orbit.task.show",
        json!({"id": requester, "field": "history"}),
    );
    let operator_tagged: Vec<_> = operator_history
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["event"] == "consensus_tag_added")
        .collect();
    assert!(
        !operator_tagged.is_empty(),
        "operator history must keep the tag addition: {operator_history}"
    );
    assert!(
        operator_tagged.iter().any(|entry| entry["note"]
            .as_str()
            .is_some_and(|note| note.contains("requester_family"))),
        "{operator_history}"
    );

    select_workspace(&mut fx, peers[2].clone());
    let (_, resting) = seated(&fx, "resting", "Third voter's work");
    let resting_run = fx.cycle_run(&resting, "quorum-third");
    fx.begin_cycle(&resting_run, Utc::now());
    fx.as_brokered_cycle(&resting, &resting_run, || {
        if !settles {
            let third = fx
                .agent_call("orbit.decision.answer", ballot(&held_id, "approve"))
                .unwrap();
            assert_eq!(third["state"] == "answered", !shadow);
        }
        if quorum == "majority" {
            fx.agent_call("orbit.decision.answer", ballot(tagged_id, "3"))
                .unwrap();
        }
    });
    select_workspace(&mut fx, peers[0].clone());
    let escalated = request(&fx.runtime, tagged_id);
    assert!(escalated.awaits_operator());
    let tally = &escalated
        .consensus_route()
        .unwrap()
        .panel
        .as_ref()
        .unwrap()
        .tally;
    assert_eq!(tally.len(), if quorum == "majority" { 3 } else { 2 });

    if shadow {
        record_operator_answer(&fx, &requester, &held_id, "decline");
        assert_eq!(
            request(&fx.runtime, &held_id).resolution.unwrap().answer_id,
            "decline"
        );
    }
    let mut old = serde_json::to_value(request(&fx.runtime, tagged_id)).unwrap();
    let old_at = Utc::now() - Duration::hours(2) - Duration::seconds(1);
    old["id"] = json!("dr-quorum-timeout-fixture");
    old["raised_at"] = json!(old_at);
    old["consensus_decision"]["route"]["panel"]["opened_at"] = json!(old_at);
    old["consensus_decision"]["route"]["to_operator"] = json!(false);
    fx.append_history(&requester, DECISION_REQUESTED_EVENT, old.to_string());
    let expired_panel = request(&fx.runtime, "dr-quorum-timeout-fixture");
    assert!(expired_panel.awaits_operator());
    assert!(
        expired_panel
            .consensus_route()
            .unwrap()
            .panel
            .as_ref()
            .unwrap()
            .tally
            .is_empty()
    );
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
    let reader_seat = fx.runtime.base().workspace_label();
    std::fs::write(
        fx.global.join("config.toml"),
        format!(
            "[consensus]\nshadow = {shadow}\n[consensus.tools]\nleader_approval = [\"orbit.task.update\"]\n[resident.seats]\n{reader_seat:?} = \"sol\"\nother = \"sol\"\n"
        ),
    ).unwrap();
    fx.runtime = orbit_core::composition::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap();
    let (_, requester_rt, _other) = super::drain_status_read::add_host_workspace(&mut fx);
    let reader_rt = fx.runtime.clone();
    let (_, reader) = seated(&fx, &reader_seat, "Reader's work");
    let first_start = Utc::now();
    let first = fx.cycle_run(&reader, "reader-first");
    let first_brief = fx.begin_cycle(&first, first_start);
    assert_eq!(first_brief["cycle_count"], 1, "{first_brief}");
    let store = reader_rt.stored().sqlite_store().unwrap();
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

    let watched_task = task::get_task(fx.runtime.stored(), &watched).unwrap();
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
    let clock = orbit_core::runtime::with_automation_machine_identity(
        fx.runtime.clone(),
        Some("fixture-machine".into()),
    );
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
        let resolution = answered.resolution.as_ref().unwrap();
        assert!(resolution.is_automation_answer());
        assert_eq!(
            resolution.provenance.as_deref(),
            Some(format!("seat {reader_seat}").as_str())
        );
        assert_eq!(
            resolution.consensus_source,
            Some(ConsensusResolutionSource::Seat {
                seat: reader_seat.clone()
            })
        );
        // Append pre-change (no `consensus_source`) and typed-only (no `provenance`)
        // seat-settled fixtures and verify blinded views project the seat name.
        for (fixture_id, resolution_json) in [
            (
                "dr-legacy-seat-fixture",
                json!({
                    "request_id": "dr-legacy-seat-fixture",
                    "answer_id": "approve",
                    "answered_by": CONSENSUS_PEER_ACTOR,
                    "provenance": format!("seat {reader_seat}"),
                    "answered_at": resolution.answered_at,
                }),
            ),
            (
                "dr-typed-seat-no-prov",
                json!({
                    "request_id": "dr-typed-seat-no-prov",
                    "answer_id": "approve",
                    "answered_by": CONSENSUS_PEER_ACTOR,
                    "consensus_source": {"kind": "seat", "seat": reader_seat},
                    "answered_at": resolution.answered_at,
                }),
            ),
        ] {
            let mut recorded = serde_json::to_value(&answered).unwrap();
            recorded["id"] = json!(fixture_id);
            recorded["state"] = json!("open");
            recorded["resolution"] = Value::Null;
            fx.append_history(&requester, DECISION_REQUESTED_EVENT, recorded.to_string());
            fx.append_history(
                &requester,
                DECISION_ANSWERED_EVENT,
                resolution_json.to_string(),
            );
        }
        fx.as_cycle_agent(&requester_run, || {
            for check_id in [
                id.as_str(),
                "dr-legacy-seat-fixture",
                "dr-typed-seat-no-prov",
            ] {
                let blinded = fx
                    .agent_call("orbit.decision.show", json!({"id": check_id}))
                    .unwrap();
                assert_eq!(
                    blinded["resolution"]["answered_by"], reader_seat,
                    "blinded show for {check_id}: {blinded}"
                );
                assert!(blinded["resolution"].get("provenance").is_none());
                assert!(blinded["resolution"].get("consensus_source").is_none());
            }
            let history = fx
                .agent_call(
                    "orbit.task.show",
                    json!({"id": requester, "field": "history"}),
                )
                .unwrap();
            for check_id in [
                id.as_str(),
                "dr-legacy-seat-fixture",
                "dr-typed-seat-no-prov",
            ] {
                let entry = history
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|entry| {
                        entry["event"] == DECISION_ANSWERED_EVENT
                            && entry["note"]
                                .as_str()
                                .and_then(|note| serde_json::from_str::<Value>(note).ok())
                                .is_some_and(|parsed| parsed["request_id"] == check_id)
                    })
                    .unwrap_or_else(|| {
                        panic!("missing decision_answered for {check_id} in {history}")
                    });
                assert_eq!(entry["by"], reader_seat);
                let parsed: Value = serde_json::from_str(entry["note"].as_str().unwrap()).unwrap();
                assert_eq!(parsed["answered_by"], reader_seat);
                assert!(parsed.get("provenance").is_none());
                assert!(parsed.get("consensus_source").is_none());
            }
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
    let home_seat = fx.runtime.base().workspace_label();
    std::fs::write(
        fx.global.join("config.toml"),
        format!(
            "[consensus]\nleader = [\"other\", {home_seat:?}]\n[resident.seats]\n{home_seat:?} = \"sol\"\nother = \"sol\"\n"
        ),
    ).unwrap();
    fx.runtime = orbit_core::composition::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap();
    let (_, preferred_rt, _other) = super::drain_status_read::add_host_workspace(&mut fx);
    let store = fx.runtime.stored().sqlite_store().unwrap();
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
                        elected_term: None,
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
