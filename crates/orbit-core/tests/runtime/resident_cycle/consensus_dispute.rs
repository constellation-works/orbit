//! Disputes of peer settlements and leader elections.

use orbit_engine::RunLifecycle as _;
use orbit_types::task::{
    ConsensusResolutionSource, DECISION_ANSWERED_EVENT, DECISION_REQUESTED_EVENT,
    DecisionRequestState, TaskHistoryEntry,
};
use orbit_types::workflow::{
    CONSENSUS_BALLOT_EVENT, CONSENSUS_PEER_ACTOR, CONSENSUS_TAG_ADDED_EVENT, ConsensusCallRoute,
    ConsensusCallState, ConsensusList, ConsensusTagAddition, ELECTION_KEPT_PROVENANCE,
    RESIDENT_MANDATE_ARTIFACT,
};

use super::consensus_reader::{
    close_cycle, fixture_operator, held, held_call, record_model, request, seated, select_workspace,
};
use super::*;

pub(super) fn call(
    fx: &Fixture,
    id: &str,
    answer: &str,
    note: Option<&str>,
) -> Result<Value, String> {
    let mut input = json!({"id": id, "answer": answer});
    if let Some(note) = note {
        input["note"] = json!(note);
    }
    fx.agent_call("orbit.decision.answer", input)
}

fn call_checked(
    fx: &Fixture,
    id: &str,
    answer: &str,
    note: Option<&str>,
    watched: &str,
) -> Result<Value, String> {
    let mut input = json!({
        "id": id,
        "answer": answer,
        "checked": [{"id": watched, "confirmed": "The record is checked."}],
    });
    if let Some(note) = note {
        input["note"] = json!(note);
    }
    fx.agent_call("orbit.decision.answer", input)
}

#[test]
fn disputes_move_settlements_up_and_elections_replace_the_leader() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::consensus_dispute::disputes_move_settlements_up_and_elections_replace_the_leader",
    ) {
        return;
    }
    let mut fx = fixture();
    let home_seat = fx.runtime.base().workspace_label();
    std::fs::write(
        fx.global.join("config.toml"),
        format!(
            "[consensus]\nshadow = false\nleader = [{home_seat:?}]\n[consensus.tools]\nleader_approval = [\"orbit.task.update\"]\n[resident.seats]\n{home_seat:?} = \"sol\"\nother = \"sol\"\nswing = \"sol\"\nresting = \"sol\"\n"
        ),
    )
    .unwrap();
    fx.runtime = orbit_core::composition::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap();
    let (peers, _root) =
        super::drain_status_read::add_host_workspaces(&mut fx, &["other", "swing", "resting"]);
    let home_rt = fx.runtime.clone();
    let store = home_rt.stored().sqlite_store().unwrap();

    let (_, home) = seated(&fx, &home_seat, "Leader's work");
    let started = Utc::now();
    let run = fx.cycle_run(&home, "dispute-leader-first");
    let brief = fx.begin_cycle(&run, started);
    close_cycle(&fx, &brief, &run);

    select_workspace(&mut fx, peers[0].clone());
    let (watched, requester) = seated(&fx, "other", "Requester's work");
    let requester_run = fx.cycle_run(&requester, "dispute-requester");
    fx.begin_cycle(&requester_run, Utc::now());
    record_model(&fx, &requester_run, "gpt-5.4");
    let ran_call = held_call(&watched, "The first result is ready.");
    let ran_id = held(&fx, &requester_run, &ran_call);
    let pending_call = held_call(&watched, "The second result is ready.");
    let pending_id = held(&fx, &requester_run, &pending_call);
    let undisputed_id = held(
        &fx,
        &requester_run,
        &held_call(&watched, "The third result is ready."),
    );

    select_workspace(&mut fx, home_rt.clone());
    let home_run = fx.cycle_run(&home, "dispute-leader-reads");
    let home_brief = fx.begin_cycle(&home_run, started + Duration::minutes(11));
    let term = store.consensus_lease().unwrap().unwrap().term;
    fx.as_brokered_cycle(&home, &home_run, || {
        for id in [&ran_id, &pending_id] {
            fx.agent_call(
                "orbit.decision.answer",
                json!({
                    "id": id, "term": term, "answer": "approve",
                    "checked": [{"id": watched, "confirmed": "The result is recorded."}]
                }),
            )
            .unwrap();
        }
    });

    select_workspace(&mut fx, peers[0].clone());
    fx.as_cycle_agent(&requester_run, || {
        fx.agent_call("orbit.task.update", ran_call.clone())
            .unwrap();
    });

    select_workspace(&mut fx, peers[1].clone());
    let (_, swing) = seated(&fx, "swing", "Swing seat's work");
    let swing_run = fx.cycle_run(&swing, "dispute-swing");
    fx.begin_cycle(&swing_run, Utc::now());
    fx.as_brokered_cycle(&swing, &swing_run, || {
        let error = call(
            &fx,
            &undisputed_id,
            "elect",
            Some("The leader approves too fast."),
        )
        .unwrap_err();
        assert!(error.contains("consensus_election_refused"), "{error}");
        let moved = call(
            &fx,
            &pending_id,
            "dispute",
            Some("The evidence is a day old."),
        )
        .unwrap();
        assert_eq!(moved["consensus_call"]["route"]["list"], "quorum_approval");
        call(
            &fx,
            &ran_id,
            "dispute",
            Some("It ran before the check finished."),
        )
        .unwrap();
    });

    // A call that had not run moved up one list and lost its approval.
    let pending = request(&peers[0], &pending_id);
    let pending_call_record = pending.consensus_call.as_ref().unwrap();
    assert_eq!(pending.state, DecisionRequestState::Open);
    assert_eq!(
        pending_call_record.route.list,
        ConsensusList::QuorumApproval
    );
    assert_eq!(pending_call_record.state, ConsensusCallState::Open);
    // A call that ran is unchanged and carries the dispute as a mark.
    let ran = request(&peers[0], &ran_id);
    let ran_record = ran.consensus_call.as_ref().unwrap();
    assert_eq!(ran_record.state, ConsensusCallState::Executed);
    assert_eq!(ran_record.route.list, ConsensusList::LeaderApproval);
    assert!(ran_record.disputes[0].ran);
    select_workspace(&mut fx, peers[0].clone());
    // Resident history keeps the dispute evidence without model families, in
    // the scalar history and in the full task; the operator keeps the audit
    // fields.
    let family_free = |note: &str| {
        for field in ["requester_family", "reader_family", "same_family"] {
            assert!(!note.contains(field), "{field} in {note}");
        }
    };
    let dispute_notes = |history: &Value| -> Vec<String> {
        history
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["event"] == "consensus_dispute")
            .map(|entry| {
                entry["note"]
                    .as_str()
                    .expect("dispute note is JSON text")
                    .to_string()
            })
            .collect()
    };
    fx.as_cycle_agent(&requester_run, || {
        let history = fx
            .agent_call(
                "orbit.task.show",
                json!({"id": requester, "field": "history"}),
            )
            .unwrap();
        let full = fx
            .agent_call("orbit.task.show", json!({"id": requester}))
            .unwrap();
        for notes in [dispute_notes(&history), dispute_notes(&full["history"])] {
            assert_eq!(notes.len(), 2, "{history}");
            for note in &notes {
                family_free(note);
                let parsed: Value = serde_json::from_str(note).unwrap();
                assert!(parsed["reason"].is_string(), "{parsed}");
                assert!(
                    parsed["route"]["reader"].is_null()
                        || parsed["route"]["reader"]["requester"].is_string()
                );
            }
        }
    });
    let operator_history = fx.operator_call(
        "orbit.task.show",
        json!({"id": requester, "field": "history"}),
    );
    assert!(
        dispute_notes(&operator_history)
            .iter()
            .any(|note| note.contains("requester_family")),
        "{operator_history}"
    );
    let digest = fx.operator_call("orbit.resident.digest", json!({}));
    let disputes = digest["consensus_disputes"].as_array().unwrap();
    assert!(
        disputes.iter().any(|row| row["request_id"] == ran_id
            && row["ran"] == true
            && row["moved_to"].is_null()),
        "{digest}"
    );
    assert_eq!(held(&fx, &requester_run, &pending_call), pending_id);

    // The election: one at a time and once in six hours per seat, never a
    // vote for oneself, and a split keeps the incumbent.
    select_workspace(&mut fx, peers[1].clone());
    let election = fx.as_brokered_cycle(&swing, &swing_run, || {
        let election = call(
            &fx,
            &pending_id,
            "elect",
            Some("The leader approves too fast."),
        )
        .unwrap();
        assert_eq!(
            election["consensus_decision"]["election"]["incumbent"],
            home_seat
        );
        let again = call(&fx, &pending_id, "elect", Some("Still too fast.")).unwrap_err();
        assert!(again.contains("consensus_election_open"), "{again}");
        election["id"].as_str().unwrap().to_string()
    });
    select_workspace(&mut fx, peers[2].clone());
    let (_, resting) = seated(&fx, "resting", "Resting seat's work");
    let resting_run = fx.cycle_run(&resting, "dispute-resting");
    fx.begin_cycle(&resting_run, Utc::now());
    let ballot = |id: &str, seat: &str| {
        json!({
            "id": id, "answer": seat,
            "checked": [{"id": pending_id, "confirmed": "The dispute is recorded."}]
        })
    };
    fx.as_brokered_cycle(&resting, &resting_run, || {
        let own = fx
            .agent_call("orbit.decision.answer", ballot(&election, "resting"))
            .unwrap_err();
        assert!(own.contains("consensus_self_vote"), "{own}");
        fx.agent_call("orbit.decision.answer", ballot(&election, "other"))
            .unwrap();
    });
    select_workspace(&mut fx, peers[0].clone());
    fx.as_brokered_cycle(&requester, &requester_run, || {
        fx.agent_call("orbit.decision.answer", ballot(&election, "resting"))
            .unwrap();
    });
    select_workspace(&mut fx, home_rt.clone());
    fx.as_brokered_cycle(&home, &home_run, || {
        fx.agent_call("orbit.decision.answer", ballot(&election, "swing"))
            .unwrap();
    });
    let split = request(&peers[1], &election);
    let kept = split.resolution.as_ref().unwrap();
    assert_eq!(kept.answer_id, home_seat);
    assert_eq!(kept.provenance.as_deref(), Some(ELECTION_KEPT_PROVENANCE));
    assert_eq!(
        kept.consensus_source,
        Some(ConsensusResolutionSource::ElectionIncumbentKept)
    );
    let lease = store.consensus_lease().unwrap().unwrap();
    assert_eq!(
        (lease.seat.as_str(), lease.term),
        (home_seat.as_str(), term)
    );

    // An election in which nobody else votes keeps the incumbent too.
    select_workspace(&mut fx, peers[1].clone());
    let mut silent = serde_json::to_value(&split).unwrap();
    let old_at = Utc::now() - Duration::hours(2) - Duration::seconds(1);
    silent["id"] = json!("dr-silent-election-fixture");
    silent["raised_at"] = json!(old_at);
    silent["state"] = json!("open");
    silent["resolution"] = Value::Null;
    silent["consensus_decision"]["route"]["panel"]["opened_at"] = json!(old_at);
    fx.append_history(&swing, DECISION_REQUESTED_EVENT, silent.to_string());
    let silent = request(&peers[1], "dr-silent-election-fixture");
    assert_eq!(silent.state, DecisionRequestState::Answered);
    let silent_kept = silent.resolution.as_ref().unwrap();
    assert_eq!(silent_kept.answer_id, home_seat);
    assert_eq!(
        silent_kept.consensus_source,
        Some(ConsensusResolutionSource::ElectionIncumbentKept)
    );

    // Persisted incumbent-kept fixtures — both pre-change (provenance-only,
    // no `consensus_source`) and typed-only (no `provenance`) — cannot be
    // disputed, re-installed on ballot retry, or reversed.
    let fixture_at = Utc::now();
    for (suffix, answer_note) in [
        (
            "legacy",
            json!({
                "answer_id": "resting",
                "answered_by": CONSENSUS_PEER_ACTOR,
                "provenance": ELECTION_KEPT_PROVENANCE,
                "answered_at": fixture_at,
            }),
        ),
        (
            "typed",
            json!({
                "answer_id": "resting",
                "answered_by": CONSENSUS_PEER_ACTOR,
                "consensus_source": {"kind": "election_incumbent_kept"},
                "answered_at": fixture_at,
            }),
        ),
    ] {
        // 1) Non-election consensus decision with incumbent-kept resolution:
        //    reaches `dispute.rs`'s `peer_settled` guard (refused) and cannot
        //    be reversed.
        let non_election_id = format!("dr-kept-non-election-{suffix}");
        let mut non_election = serde_json::to_value(&split).unwrap();
        non_election["id"] = json!(non_election_id);
        non_election["state"] = json!("open");
        non_election["resolution"] = Value::Null;
        non_election["consensus_decision"]["election"] = Value::Null;
        non_election["consensus_decision"]["route"]["panel"]["opened_at"] = json!(fixture_at);
        let mut non_election_answer = answer_note.clone();
        non_election_answer["request_id"] = json!(non_election_id);
        fx.append_history(&swing, DECISION_REQUESTED_EVENT, non_election.to_string());
        fx.append_history(
            &swing,
            DECISION_ANSWERED_EVENT,
            non_election_answer.to_string(),
        );
        fx.as_brokered_cycle(&swing, &swing_run, || {
            let refused =
                call(&fx, &non_election_id, "dispute", Some("Try disputing.")).unwrap_err();
            assert!(
                refused.contains("consensus_dispute_refused")
                    && refused.contains("only a request settled by a seat can be disputed"),
                "{refused}"
            );
        });

        // 2) Election request with a resting-voted ballot at the live term:
        //    retrying resting's ballot runs `install_winner`, which must skip
        //    installation because `consensus_resolution_source()` is
        //    `ElectionIncumbentKept`.
        let election_fixture_id = format!("dr-kept-election-{suffix}");
        let mut kept_election = serde_json::to_value(&split).unwrap();
        kept_election["id"] = json!(election_fixture_id);
        kept_election["state"] = json!("open");
        kept_election["resolution"] = Value::Null;
        kept_election["consensus_decision"]["route"]["panel"]["opened_at"] = json!(fixture_at);
        let mut election_answer = answer_note;
        election_answer["request_id"] = json!(election_fixture_id);
        fx.append_history(&swing, DECISION_REQUESTED_EVENT, kept_election.to_string());
        orbit_core::test_support::EngineHost::new(&fx.runtime)
            .apply_task_automation_update(
                &swing,
                orbit_engine::TaskAutomationUpdate {
                    append_history: vec![
                        TaskHistoryEntry::new(
                            fixture_at,
                            CONSENSUS_PEER_ACTOR,
                            CONSENSUS_BALLOT_EVENT,
                        )
                        .with_operation_id(Some(election_fixture_id.clone()))
                        .with_note(Some(
                            json!({
                                "request_id": election_fixture_id,
                                "reader": "resting",
                                "answer_id": "resting",
                                "checked": [{"id": pending_id, "confirmed": "Fixture."}],
                                "lease_term": term,
                                "at": fixture_at,
                            })
                            .to_string(),
                        )),
                        TaskHistoryEntry::new(
                            fixture_at,
                            CONSENSUS_PEER_ACTOR,
                            DECISION_ANSWERED_EVENT,
                        )
                        .with_operation_id(Some(election_fixture_id.clone()))
                        .with_note(Some(election_answer.to_string())),
                    ],
                    ..Default::default()
                },
            )
            .unwrap();
        select_workspace(&mut fx, peers[2].clone());
        fx.as_brokered_cycle(&resting, &resting_run, || {
            let retried = fx
                .agent_call(
                    "orbit.decision.answer",
                    ballot(&election_fixture_id, "other"),
                )
                .unwrap();
            assert_eq!(retried["state"], "answered", "{retried}");
        });
        assert_eq!(
            store.consensus_lease().unwrap().unwrap(),
            lease,
            "install_winner must not install an ElectionIncumbentKept ({suffix}) resolution"
        );
        select_workspace(&mut fx, peers[1].clone());
    }

    // The operator cannot reverse an incumbent-kept election, split,
    // timed out, or persisted (legacy or typed): there is no stored
    // reversible answer to re-open, so the call is refused and writes
    // no reversal history [ORB-33606].
    let operator = fixture_operator(&fx);
    for (id, expected_answer) in [
        (election.as_str(), home_seat.as_str()),
        ("dr-silent-election-fixture", home_seat.as_str()),
        ("dr-kept-non-election-legacy", "resting"),
        ("dr-kept-non-election-typed", "resting"),
        ("dr-kept-election-legacy", "resting"),
        ("dr-kept-election-typed", "resting"),
    ] {
        let task_id = request(&peers[1], id).task_id;
        let history_before = task::get_task_history(peers[1].stored(), &task_id)
            .unwrap()
            .len();
        let refused = task::reverse_decision_answer(&operator, id, "human:fixture")
            .unwrap_err()
            .to_string();
        assert!(refused.contains("nothing was changed"), "{refused}");
        assert!(refused.contains("incumbent"), "{refused}");
        let history_after = task::get_task_history(peers[1].stored(), &task_id)
            .unwrap()
            .len();
        assert_eq!(history_after, history_before);
        let after = request(&peers[1], id);
        assert_eq!(after.state, DecisionRequestState::Answered);
        assert_eq!(after.resolution.unwrap().answer_id, expected_answer);
    }

    fx.as_brokered_cycle(&swing, &swing_run, || {
        let soon = call(&fx, &pending_id, "elect", Some("Still too fast.")).unwrap_err();
        assert!(soon.contains("consensus_election_cooldown"), "{soon}");
    });

    // A winner takes a new term and keeps it against the preferred seat.
    select_workspace(&mut fx, peers[0].clone());
    let won = fx.as_brokered_cycle(&requester, &requester_run, || {
        call(
            &fx,
            &pending_id,
            "elect",
            Some("The leader approves too fast."),
        )
        .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    });
    select_workspace(&mut fx, peers[1].clone());
    fx.as_brokered_cycle(&swing, &swing_run, || {
        fx.agent_call("orbit.decision.answer", ballot(&won, "resting"))
            .unwrap();
    });
    // The settling ballot commits but its run stops before the lease
    // changes: the request is answered and the old lease stands.
    let before = store.consensus_lease().unwrap().unwrap();
    select_workspace(&mut fx, peers[0].clone());
    let at = Utc::now();
    let settled = |event: &str, note: Value| {
        TaskHistoryEntry::new(at, CONSENSUS_PEER_ACTOR, event)
            .with_operation_id(Some(won.clone()))
            .with_note(Some(note.to_string()))
    };
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &requester,
            orbit_engine::TaskAutomationUpdate {
                append_history: vec![
                    settled(
                        CONSENSUS_BALLOT_EVENT,
                        json!({
                            "request_id": won, "reader": home_seat, "answer_id": "resting",
                            "checked": [
                                {"id": pending_id, "confirmed": "The dispute is recorded."}
                            ],
                            "lease_term": before.term, "at": at,
                        }),
                    ),
                    settled(
                        DECISION_ANSWERED_EVENT,
                        json!({
                            "request_id": won, "answer_id": "resting",
                            "answered_by": CONSENSUS_PEER_ACTOR,
                            "provenance": "quorum panel", "answered_at": at,
                        }),
                    ),
                ],
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        request(&peers[0], &won).state,
        DecisionRequestState::Answered
    );
    assert_eq!(store.consensus_lease().unwrap().unwrap(), before);
    // Retrying the ballot installs the recorded winner once, and a second
    // retry leaves the term where the first put it.
    select_workspace(&mut fx, home_rt.clone());
    for _ in 0..2 {
        let retried = fx.as_brokered_cycle(&home, &home_run, || {
            fx.agent_call("orbit.decision.answer", ballot(&won, "resting"))
                .unwrap()
        });
        assert_eq!(retried["state"], "answered", "{retried}");
        let lease = store.consensus_lease().unwrap().unwrap();
        assert_eq!(lease.term, before.term + 1);
        assert_eq!(lease.seat, "resting");
    }
    let elected = store.consensus_lease().unwrap().unwrap();
    assert_eq!(
        (elected.seat.as_str(), elected.mandate.as_str()),
        ("resting", resting.as_str())
    );
    assert!(elected.term > term && elected.elected());
    close_cycle(&fx, &home_brief, &home_run);
    let next_run = fx.cycle_run(&home, "dispute-leader-returns");
    fx.begin_cycle(&next_run, started + Duration::minutes(22));
    assert_eq!(store.consensus_lease().unwrap().unwrap(), elected);

    // The operator naming a leader ends an open election.
    let open = fx.as_brokered_cycle(&home, &next_run, || {
        call(
            &fx,
            &pending_id,
            "elect",
            Some("The leader approves too fast."),
        )
        .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    });
    let core = orbit_core::composition::core_for_command(fixture_operator(&fx));
    use orbit_core::app::consensus_policy::{self, Command, Outcome};

    // A shift whose deadline has passed still reads active until the expiry
    // routine records its stop. Naming it is refused before the open
    // election is touched: the lease and the election both stand, so the
    // operator can retry once a nameable seat is chosen.
    select_workspace(&mut fx, peers[0].clone());
    let mut lapsed =
        resident::show_resident_mandate(&fx.runtime, &requester).unwrap()["mandate"].clone();
    lapsed["deadline"] = json!(Utc::now() - Duration::minutes(1));
    fx.update_task(
        &requester,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                RESIDENT_MANDATE_ARTIFACT,
                lapsed.to_string(),
            )],
            ..Default::default()
        },
    );
    select_workspace(&mut fx, home_rt.clone());
    let refused = consensus_policy::exec(&core, Command::Lead("other".to_string()))
        .err()
        .expect("a seat past its deadline cannot be named");
    assert!(refused.to_string().contains("no active shift"), "{refused}");
    assert_eq!(store.consensus_lease().unwrap().unwrap(), elected);
    assert_eq!(request(&home_rt, &open).state, DecisionRequestState::Open);

    let Outcome::LeaderNamed(named) =
        consensus_policy::exec(&core, Command::Lead(home_seat.clone())).unwrap()
    else {
        panic!("expected a named leader");
    };
    assert_eq!(named.seat, home_seat);
    assert!(named.term > elected.term);
    assert_eq!(
        request(&home_rt, &open).state,
        DecisionRequestState::Superseded
    );

    // A ballot that would have decided the ended election arrives after the
    // operator named the leader: it is refused, and the lease stays as named.
    select_workspace(&mut fx, peers[2].clone());
    for voter in ["other", "swing"] {
        let late = fx.as_brokered_cycle(&resting, &resting_run, || {
            fx.agent_call("orbit.decision.answer", ballot(&open, voter))
                .unwrap_err()
        });
        assert!(late.contains("consensus_voter_refused"), "{late}");
    }
    assert_eq!(store.consensus_lease().unwrap().unwrap(), named);
    assert_eq!(
        request(&home_rt, &open).state,
        DecisionRequestState::Superseded
    );
}

#[test]
fn action_word_seat_names_are_reachable_on_election_ballots() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::consensus_dispute::action_word_seat_names_are_reachable_on_election_ballots",
    ) {
        return;
    }
    let mut fx = fixture();
    let home_seat = fx.runtime.base().workspace_label();
    std::fs::write(
        fx.global.join("config.toml"),
        format!(
            "[consensus]\nshadow = false\nleader = [{home_seat:?}]\n[consensus.tools]\nleader_approval = [\"orbit.task.update\"]\n[consensus.decisions]\noperator_only = [\"operator\"]\n[resident.seats]\n{home_seat:?} = \"sol\"\nelect = \"sol\"\ndispute = \"sol\"\nappeal = \"sol\"\n"
        ),
    )
    .unwrap();
    fx.runtime = orbit_core::composition::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap();
    let (peers, _root) =
        super::drain_status_read::add_host_workspaces(&mut fx, &["elect", "dispute", "appeal"]);
    let home_rt = fx.runtime.clone();
    let store = home_rt.stored().sqlite_store().unwrap();

    let (_, home) = seated(&fx, &home_seat, "Leader's work");
    let started = Utc::now();
    let home_run = fx.cycle_run(&home, "action-seats-leader");
    let home_brief = fx.begin_cycle(&home_run, started);
    close_cycle(&fx, &home_brief, &home_run);

    select_workspace(&mut fx, peers[2].clone());
    let (watched, appeal_mandate) = seated(&fx, "appeal", "Appeal seat's work");
    let appeal_run = fx.cycle_run(&appeal_mandate, "action-seats-appeal");
    fx.begin_cycle(&appeal_run, Utc::now());
    let pending_id = held(
        &fx,
        &appeal_run,
        &held_call(&watched, "Pending result for dispute and election."),
    );
    let declined_id = held(
        &fx,
        &appeal_run,
        &held_call(&watched, "Declined result for appeal."),
    );

    select_workspace(&mut fx, home_rt.clone());
    let home_reads = fx.cycle_run(&home, "action-seats-leader-reads");
    fx.begin_cycle(&home_reads, started + Duration::minutes(11));
    let term = store.consensus_lease().unwrap().unwrap().term;
    fx.as_brokered_cycle(&home, &home_reads, || {
        fx.agent_call(
            "orbit.decision.answer",
            json!({
                "id": pending_id, "term": term, "answer": "approve",
                "checked": [{"id": watched, "confirmed": "The result is recorded."}]
            }),
        )
        .unwrap();
        fx.agent_call(
            "orbit.decision.answer",
            json!({
                "id": declined_id, "term": term, "answer": "decline",
                "checked": [{"id": watched, "confirmed": "The result is incomplete."}]
            }),
        )
        .unwrap();
    });

    // Appeal and dispute commands still work when seats share their names.
    select_workspace(&mut fx, peers[2].clone());
    fx.as_brokered_cycle(&appeal_mandate, &appeal_run, || {
        call(&fx, &declined_id, "appeal", None).unwrap();
    });
    assert!(request(&peers[2], &declined_id).awaits_operator());

    select_workspace(&mut fx, peers[1].clone());
    let (_, dispute_mandate) = seated(&fx, "dispute", "Dispute seat's work");
    let dispute_run = fx.cycle_run(&dispute_mandate, "action-seats-dispute");
    fx.begin_cycle(&dispute_run, Utc::now());
    fx.as_brokered_cycle(&dispute_mandate, &dispute_run, || {
        let moved = call(&fx, &pending_id, "dispute", Some("The evidence is stale.")).unwrap();
        assert_eq!(moved["consensus_call"]["route"]["list"], "quorum_approval");
    });

    select_workspace(&mut fx, peers[0].clone());
    let (_, elect_mandate) = seated(&fx, "elect", "Elect seat's work");
    let elect_run = fx.cycle_run(&elect_mandate, "action-seats-elect");
    fx.begin_cycle(&elect_run, Utc::now());

    let ballot = |id: &str, candidate: &str| {
        json!({
            "id": id, "answer": candidate,
            "checked": [{"id": pending_id, "confirmed": "The dispute is recorded."}]
        })
    };

    // First election called by `appeal`: every action-word candidate (`appeal`,
    // `dispute`, `elect`) can be selected by a checked ballot, while voting
    // for one's own seat is refused.
    select_workspace(&mut fx, peers[2].clone());
    let split_id = fx.as_brokered_cycle(&appeal_mandate, &appeal_run, || {
        call(
            &fx,
            &pending_id,
            "elect",
            Some("The leader approves too fast."),
        )
        .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    });
    select_workspace(&mut fx, home_rt.clone());
    fx.as_brokered_cycle(&home, &home_reads, || {
        fx.agent_call("orbit.decision.answer", ballot(&split_id, "appeal"))
            .unwrap();
    });
    select_workspace(&mut fx, peers[0].clone());
    fx.as_brokered_cycle(&elect_mandate, &elect_run, || {
        let own = fx
            .agent_call("orbit.decision.answer", ballot(&split_id, "elect"))
            .unwrap_err();
        assert!(own.contains("consensus_self_vote"), "{own}");
        fx.agent_call("orbit.decision.answer", ballot(&split_id, "dispute"))
            .unwrap();
    });
    select_workspace(&mut fx, peers[1].clone());
    fx.as_brokered_cycle(&dispute_mandate, &dispute_run, || {
        let own = fx
            .agent_call("orbit.decision.answer", ballot(&split_id, "dispute"))
            .unwrap_err();
        assert!(own.contains("consensus_self_vote"), "{own}");
        let mut with_note = ballot(&split_id, "elect");
        with_note["note"] = json!("Selecting candidate named elect.");
        fx.agent_call("orbit.decision.answer", with_note).unwrap();
    });
    let split = request(&peers[2], &split_id);
    assert_eq!(split.state, DecisionRequestState::Answered);
    assert_eq!(split.resolution.as_ref().unwrap().answer_id, home_seat);
    assert_eq!(
        split.resolution.as_ref().unwrap().provenance.as_deref(),
        Some(ELECTION_KEPT_PROVENANCE)
    );

    // Second election called by `dispute`: `appeal` cannot vote for itself,
    // and checked ballots elect `elect` as the new leader.
    select_workspace(&mut fx, peers[1].clone());
    let won_id = fx.as_brokered_cycle(&dispute_mandate, &dispute_run, || {
        call(&fx, &pending_id, "elect", Some("Trying another vote.")).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    });
    select_workspace(&mut fx, peers[2].clone());
    fx.as_brokered_cycle(&appeal_mandate, &appeal_run, || {
        // A panel voter cannot retag the election off its quorum route.
        let retag = fx
            .agent_call(
                "orbit.decision.answer",
                json!({"id": won_id, "answer": "add_tag", "add_tag": "operator"}),
            )
            .unwrap_err();
        assert!(retag.contains("consensus_tag_refused"), "{retag}");
        let own = fx
            .agent_call("orbit.decision.answer", ballot(&won_id, "appeal"))
            .unwrap_err();
        assert!(own.contains("consensus_self_vote"), "{own}");
        fx.agent_call("orbit.decision.answer", ballot(&won_id, "elect"))
            .unwrap();
    });
    // A tag row recorded before the fence, from a peer, moves no route on the
    // election: the panel stays open for the remaining ballot.
    select_workspace(&mut fx, peers[1].clone());
    let legacy = ConsensusTagAddition {
        request_id: won_id.clone(),
        tag: "operator".into(),
        reader: "appeal".into(),
        route: Some(ConsensusCallRoute {
            list: ConsensusList::OperatorOnly,
            decided_by: "tag".into(),
            leader_term: None,
            to_operator: true,
            reader: None,
            panel: None,
        }),
    };
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &dispute_mandate,
            orbit_engine::TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(
                        Utc::now(),
                        CONSENSUS_PEER_ACTOR,
                        CONSENSUS_TAG_ADDED_EVENT,
                    )
                    .with_operation_id(Some(won_id.clone()))
                    .with_note(Some(json!(legacy).to_string())),
                ],
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        request(&peers[1], &won_id).consensus_route().unwrap().list,
        ConsensusList::QuorumApproval
    );
    select_workspace(&mut fx, home_rt.clone());
    fx.as_brokered_cycle(&home, &home_reads, || {
        fx.agent_call("orbit.decision.answer", ballot(&won_id, "elect"))
            .unwrap();
    });
    let won = request(&peers[1], &won_id);
    assert_eq!(won.state, DecisionRequestState::Answered);
    assert_eq!(won.resolution.as_ref().unwrap().answer_id, "elect");
    let lease = store.consensus_lease().unwrap().unwrap();
    assert_eq!(lease.seat, "elect");
    assert!(lease.elected());
}

#[test]
fn checked_evidence_keeps_held_call_commands() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::consensus_dispute::checked_evidence_keeps_held_call_commands",
    ) {
        return;
    }
    let mut fx = fixture();
    let home_seat = fx.runtime.base().workspace_label();
    std::fs::write(
        fx.global.join("config.toml"),
        format!(
            "[consensus]\nshadow = false\nleader = [{home_seat:?}]\n[consensus.tools]\nleader_approval = [\"orbit.task.update\"]\n[resident.seats]\n{home_seat:?} = \"sol\"\nother = \"sol\"\nswing = \"sol\"\nresting = \"sol\"\n"
        ),
    )
    .unwrap();
    fx.runtime = orbit_core::composition::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap();
    let (peers, _root) =
        super::drain_status_read::add_host_workspaces(&mut fx, &["other", "swing", "resting"]);
    let home_rt = fx.runtime.clone();
    let store = home_rt.stored().sqlite_store().unwrap();

    let (_, home) = seated(&fx, &home_seat, "Leader's work");
    let started = Utc::now();
    let home_run = fx.cycle_run(&home, "checked-held-leader");
    let home_brief = fx.begin_cycle(&home_run, started);
    close_cycle(&fx, &home_brief, &home_run);

    select_workspace(&mut fx, peers[0].clone());
    let (watched, requester) = seated(&fx, "other", "Requester's work");
    let requester_run = fx.cycle_run(&requester, "checked-held-requester");
    fx.begin_cycle(&requester_run, Utc::now());
    record_model(&fx, &requester_run, "gpt-5.4");
    let declined_id = held(
        &fx,
        &requester_run,
        &held_call(&watched, "Declined result for appeal."),
    );
    let approved_id = held(
        &fx,
        &requester_run,
        &held_call(&watched, "Approved result for dispute."),
    );
    let undisputed_id = held(
        &fx,
        &requester_run,
        &held_call(&watched, "Approved result never disputed."),
    );

    select_workspace(&mut fx, home_rt.clone());
    let home_reads = fx.cycle_run(&home, "checked-held-leader-reads");
    fx.begin_cycle(&home_reads, started + Duration::minutes(11));
    let term = store.consensus_lease().unwrap().unwrap().term;
    fx.as_brokered_cycle(&home, &home_reads, || {
        for (id, answer) in [
            (&declined_id, "decline"),
            (&approved_id, "approve"),
            (&undisputed_id, "approve"),
        ] {
            fx.agent_call(
                "orbit.decision.answer",
                json!({
                    "id": id, "term": term, "answer": answer,
                    "checked": [{"id": watched, "confirmed": "The result is recorded."}]
                }),
            )
            .unwrap();
        }
    });

    // A seat that did not request the held call cannot appeal it, even with
    // checked evidence. It can dispute the approved call, and an election on
    // an undisputed citation is refused while a disputed one opens.
    select_workspace(&mut fx, peers[1].clone());
    let (_, swing) = seated(&fx, "swing", "Swing seat's work");
    let swing_run = fx.cycle_run(&swing, "checked-held-swing");
    fx.begin_cycle(&swing_run, Utc::now());
    fx.as_brokered_cycle(&swing, &swing_run, || {
        let refused = call_checked(&fx, &declined_id, "appeal", None, &watched).unwrap_err();
        assert!(refused.contains("consensus_appeal_refused"), "{refused}");
        let undisputed = call_checked(
            &fx,
            &undisputed_id,
            "elect",
            Some("The leader approves too fast."),
            &watched,
        )
        .unwrap_err();
        assert!(
            undisputed.contains("consensus_election_refused"),
            "{undisputed}"
        );
        let moved = call_checked(
            &fx,
            &approved_id,
            "dispute",
            Some("The evidence is a day old."),
            &watched,
        )
        .unwrap();
        assert_eq!(moved["consensus_call"]["route"]["list"], "quorum_approval");
    });

    // The requester's checked appeal returns its declined call to the operator.
    select_workspace(&mut fx, peers[0].clone());
    fx.as_brokered_cycle(&requester, &requester_run, || {
        call_checked(&fx, &declined_id, "appeal", None, &watched).unwrap();
    });
    assert!(request(&peers[0], &declined_id).awaits_operator());

    // The disputed call's checked election opens as a command, not a ballot.
    select_workspace(&mut fx, peers[1].clone());
    let elected = fx.as_brokered_cycle(&swing, &swing_run, || {
        call_checked(
            &fx,
            &approved_id,
            "elect",
            Some("Call an election on the disputed result."),
            &watched,
        )
        .unwrap()
    });
    let election = elected["id"].as_str().unwrap().to_string();
    let opened = request(&peers[1], &election);
    assert!(opened.consensus_election().is_some());
    assert_eq!(opened.state, DecisionRequestState::Open);
}

#[test]
fn disputing_an_old_no_approval_settlement_opens_a_fresh_leader_window() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::consensus_dispute::disputing_an_old_no_approval_settlement_opens_a_fresh_leader_window",
    ) {
        return;
    }
    let mut fx = fixture();
    let home_seat = fx.runtime.base().workspace_label();
    std::fs::write(
        fx.global.join("config.toml"),
        format!(
            "[consensus]\nshadow = false\nleader = [{home_seat:?}]\n[consensus.decisions]\nno_approval = [\"routine\"]\n[resident.seats]\n{home_seat:?} = \"sol\"\nother = \"sol\"\nswing = \"sol\"\n"
        ),
    )
    .unwrap();
    fx.runtime = orbit_core::composition::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap();
    let (peers, _root) =
        super::drain_status_read::add_host_workspaces(&mut fx, &["other", "swing"]);
    let home_rt = fx.runtime.clone();

    let (_, home) = seated(&fx, &home_seat, "Leader's work");
    let started = Utc::now();
    let run = fx.cycle_run(&home, "window-leader-first");
    let brief = fx.begin_cycle(&run, started);
    close_cycle(&fx, &brief, &run);

    // The requester settles a no-approval decision, which the fixture then
    // ages past the leader review window before anyone disputes it.
    select_workspace(&mut fx, peers[0].clone());
    let (_, requester) = seated(&fx, "other", "Requester's work");
    let requester_run = fx.cycle_run(&requester, "window-requester");
    fx.begin_cycle(&requester_run, Utc::now());
    let raised = fx.as_brokered_cycle(&requester, &requester_run, || {
        fx.agent_call(
            "orbit.decision.raise",
            json!({
                "task_id": requester,
                "gate": "consensus_decision",
                "question": "When should the notes be filed?",
                "tags": ["routine"],
                "options": [
                    {
                        "label": "Start now",
                        "consequence": "Use today's window.",
                        "recommended": true
                    },
                    {"label": "Wait a day", "consequence": "Use tomorrow's window."}
                ]
            }),
        )
        .unwrap()
    });
    let template = request(&peers[0], raised["id"].as_str().unwrap());
    assert_eq!(template.state, DecisionRequestState::Answered);
    let aged_id = "dr-aged-no-approval-fixture";
    let original_expiry = Utc::now() + Duration::minutes(15);
    let aged_at = original_expiry - Duration::hours(72);
    let mut aged = serde_json::to_value(&template).unwrap();
    aged["id"] = json!(aged_id);
    aged["raised_at"] = json!(aged_at);
    aged["expires_at"] = json!(original_expiry);
    aged["state"] = json!("open");
    aged["resolution"] = Value::Null;
    let mut settlement = serde_json::to_value(template.resolution.as_ref().unwrap()).unwrap();
    settlement["request_id"] = json!(aged_id);
    settlement["answered_at"] = json!(aged_at);
    fx.append_history_at(
        &requester,
        DECISION_REQUESTED_EVENT,
        aged.to_string(),
        aged_at,
    );
    fx.append_history_at(
        &requester,
        DECISION_ANSWERED_EVENT,
        settlement.to_string(),
        aged_at,
    );
    let old = request(&peers[0], aged_id);
    assert_eq!(old.state, DecisionRequestState::Answered);
    assert_eq!(
        old.consensus_route().unwrap().list,
        ConsensusList::NoApproval
    );

    select_workspace(&mut fx, peers[1].clone());
    let (_, swing) = seated(&fx, "swing", "Swing seat's work");
    let swing_run = fx.cycle_run(&swing, "window-swing");
    fx.begin_cycle(&swing_run, Utc::now());
    fx.as_brokered_cycle(&swing, &swing_run, || {
        call(
            &fx,
            aged_id,
            "dispute",
            Some("The filing date was a guess."),
        )
        .unwrap();
    });

    // The dispute moved the decision onto the leader list and the leader is
    // woken for it although the settlement itself is hours old.
    let disputed = request(&peers[0], aged_id);
    assert_eq!(disputed.state, DecisionRequestState::Open);
    let route = disputed.consensus_route().unwrap();
    assert_eq!(route.list, ConsensusList::LeaderApproval);
    assert!(!route.to_operator, "{route:?}");

    // Replay the successful dispute on a second request at a controlled
    // earlier time. Its original expiry is now past, but fell inside the
    // review interval, so the real leader brief must still include it.
    let replay_id = "dr-expired-during-review-fixture";
    let replay_at = Utc::now() - Duration::minutes(30);
    let replay_raised_at = replay_at + Duration::minutes(15) - Duration::hours(72);
    aged["id"] = json!(replay_id);
    aged["raised_at"] = json!(replay_raised_at);
    aged["expires_at"] = json!(replay_at + Duration::minutes(15));
    settlement["request_id"] = json!(replay_id);
    settlement["answered_at"] = json!(replay_raised_at);
    let mut replay_dispute = serde_json::to_value(&disputed.consensus_disputes()[0]).unwrap();
    replay_dispute["request_id"] = json!(replay_id);
    replay_dispute["at"] = json!(replay_at);
    select_workspace(&mut fx, peers[0].clone());
    fx.append_history_at(
        &requester,
        DECISION_REQUESTED_EVENT,
        aged.to_string(),
        replay_raised_at,
    );
    fx.append_history_at(
        &requester,
        DECISION_ANSWERED_EVENT,
        settlement.to_string(),
        replay_raised_at,
    );
    peers[0]
        .stored()
        .stores()
        .task_history()
        .update_task_history(
            &requester,
            orbit_store::contract::TaskHistoryUpdateParams {
                actor: CONSENSUS_PEER_ACTOR.into(),
                append_history: vec![
                    TaskHistoryEntry::new(
                        replay_at,
                        CONSENSUS_PEER_ACTOR,
                        orbit_types::workflow::CONSENSUS_DISPUTE_EVENT,
                    )
                    .with_note(Some(replay_dispute.to_string())),
                ],
                ..Default::default()
            },
        )
        .unwrap();
    select_workspace(&mut fx, home_rt.clone());
    let home_run = fx.cycle_run(&home, "window-leader-reads");
    let home_brief = fx.begin_cycle(&home_run, started + Duration::minutes(11));
    let wake = home_brief["open_requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == aged_id)
        .unwrap_or_else(|| panic!("the leader was not woken for the dispute: {home_brief}"));
    assert_eq!(wake["addressed_seat"], home_seat);
    assert!(
        home_brief["open_requests"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| { entry["id"] == replay_id && entry["addressed_seat"] == home_seat }),
        "leader must receive the request after its original expiry: {home_brief}"
    );

    // The operator only gets it once a full leader interval has run from the
    // dispute, not from the original raise.
    let task = task::get_task(peers[0].stored(), &requester).unwrap();
    let history = task::get_task_history(peers[0].stored(), &requester).unwrap();
    let disputed_at = disputed.consensus_disputes()[0].at;
    let window = Duration::hours(orbit_types::workflow::CONSENSUS_READER_TIMEOUT_HOURS);
    assert!(disputed_at < original_expiry && original_expiry < disputed_at + window);
    let read = |at| {
        orbit_types::task::decision_requests_from_history(&task, &history, None, at)
            .into_iter()
            .find(|request| request.id == aged_id)
            .unwrap()
    };
    let inside = read(disputed_at + window - Duration::minutes(1));
    assert!(original_expiry < disputed_at + window - Duration::minutes(1));
    assert_eq!(inside.state, DecisionRequestState::Open);
    assert_eq!(
        inside.consensus_route().unwrap().list,
        ConsensusList::LeaderApproval
    );
    assert!(inside.consensus_route().unwrap().reader.is_some());
    assert!(inside.consensus_verdicts().is_empty());
    assert!(!inside.consensus_route().unwrap().to_operator);
    let past = read(disputed_at + window);
    assert!(past.consensus_route().unwrap().to_operator);
    assert!(past.awaits_operator());
    assert_eq!(
        read(disputed_at + Duration::hours(72)).state,
        DecisionRequestState::Expired
    );
}

#[test]
fn operator_naming_fences_elections_opened_during_naming() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::consensus_dispute::operator_naming_fences_elections_opened_during_naming",
    ) {
        return;
    }
    let mut fx = fixture();
    let home_seat = fx.runtime.base().workspace_label();
    std::fs::write(
        fx.global.join("config.toml"),
        format!(
            "[consensus]\nshadow = false\nleader = [{home_seat:?}]\n[consensus.tools]\nleader_approval = [\"orbit.task.update\"]\n[resident.seats]\n{home_seat:?} = \"sol\"\nother = \"sol\"\nswing = \"sol\"\nresting = \"sol\"\n"
        ),
    )
    .unwrap();
    fx.runtime = orbit_core::composition::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap();
    let (peers, _root) =
        super::drain_status_read::add_host_workspaces(&mut fx, &["other", "swing", "resting"]);
    let home_rt = fx.runtime.clone();
    let store = home_rt.stored().sqlite_store().unwrap();

    let (_, home) = seated(&fx, &home_seat, "Leader's work");
    let started = Utc::now();
    let home_run = fx.cycle_run(&home, "naming-fence-leader");
    let home_brief = fx.begin_cycle(&home_run, started);
    close_cycle(&fx, &home_brief, &home_run);

    select_workspace(&mut fx, peers[0].clone());
    let (watched, requester) = seated(&fx, "other", "Requester's work");
    let requester_run = fx.cycle_run(&requester, "naming-fence-requester");
    fx.begin_cycle(&requester_run, Utc::now());
    let pending_id = held(
        &fx,
        &requester_run,
        &held_call(&watched, "Pending result for naming fence test."),
    );

    select_workspace(&mut fx, home_rt.clone());
    let home_reads = fx.cycle_run(&home, "naming-fence-leader-reads");
    fx.begin_cycle(&home_reads, started + Duration::minutes(11));
    let term = store.consensus_lease().unwrap().unwrap().term;
    fx.as_brokered_cycle(&home, &home_reads, || {
        fx.agent_call(
            "orbit.decision.answer",
            json!({
                "id": pending_id, "term": term, "answer": "approve",
                "checked": [{"id": watched, "confirmed": "The result is recorded."}]
            }),
        )
        .unwrap();
    });

    select_workspace(&mut fx, peers[1].clone());
    let (_, swing) = seated(&fx, "swing", "Swing seat's work");
    let swing_run = fx.cycle_run(&swing, "naming-fence-swing");
    fx.begin_cycle(&swing_run, Utc::now());
    fx.as_brokered_cycle(&swing, &swing_run, || {
        call(&fx, &pending_id, "dispute", Some("Needs panel review.")).unwrap();
    });

    select_workspace(&mut fx, peers[2].clone());
    let (_, resting) = seated(&fx, "resting", "Resting seat's work");
    let resting_run = fx.cycle_run(&resting, "naming-fence-resting");
    fx.begin_cycle(&resting_run, Utc::now());

    let ballot = |id: &str, seat: &str| {
        json!({
            "id": id, "answer": seat,
            "checked": [{"id": pending_id, "confirmed": "The dispute is recorded."}]
        })
    };

    // 1. An election opened before naming observes the pre-naming incumbent, is
    // withdrawn by operator naming, and its deciding ballot cannot replace it.
    select_workspace(&mut fx, peers[1].clone());
    let pre_naming = fx.as_brokered_cycle(&swing, &swing_run, || {
        let opened = call(
            &fx,
            &pending_id,
            "elect",
            Some("Pre-naming election against home seat."),
        )
        .unwrap();
        assert_eq!(
            opened["consensus_decision"]["election"]["incumbent"],
            home_seat
        );
        opened["id"].as_str().unwrap().to_string()
    });
    select_workspace(&mut fx, peers[2].clone());
    fx.as_brokered_cycle(&resting, &resting_run, || {
        fx.agent_call("orbit.decision.answer", ballot(&pre_naming, "swing"))
            .unwrap();
    });

    use orbit_core::app::consensus_policy::{self, Command, Outcome};
    select_workspace(&mut fx, home_rt.clone());
    let core = orbit_core::composition::core_for_command(fixture_operator(&fx));
    let Outcome::LeaderNamed(named_other) =
        consensus_policy::exec(&core, Command::Lead("other".to_string())).unwrap()
    else {
        panic!("expected a named leader");
    };
    assert_eq!(named_other.seat, "other");
    assert_eq!(
        request(&peers[1], &pre_naming).state,
        DecisionRequestState::Superseded
    );
    select_workspace(&mut fx, peers[0].clone());
    let late = fx.as_brokered_cycle(&requester, &requester_run, || {
        fx.agent_call("orbit.decision.answer", ballot(&pre_naming, "swing"))
            .unwrap_err()
    });
    assert!(late.contains("consensus_voter_refused"), "{late}");
    assert_eq!(store.consensus_lease().unwrap().unwrap(), named_other);

    // 2. An interrupted settling ballot recorded at the pre-naming term
    // cannot replace an operator naming even when the operator re-names the
    // same seat that already held the lease.
    select_workspace(&mut fx, peers[2].clone());
    let interrupted = fx.as_brokered_cycle(&resting, &resting_run, || {
        let opened = call(
            &fx,
            &pending_id,
            "elect",
            Some("Pre-naming election with interrupted settlement."),
        )
        .unwrap();
        assert_eq!(
            opened["consensus_decision"]["election"]["incumbent"],
            "other"
        );
        opened["id"].as_str().unwrap().to_string()
    });
    select_workspace(&mut fx, peers[1].clone());
    fx.as_brokered_cycle(&swing, &swing_run, || {
        fx.agent_call("orbit.decision.answer", ballot(&interrupted, &home_seat))
            .unwrap();
    });
    select_workspace(&mut fx, peers[2].clone());
    let at = Utc::now();
    let settled = |event: &str, note: Value| {
        TaskHistoryEntry::new(at, CONSENSUS_PEER_ACTOR, event)
            .with_operation_id(Some(interrupted.clone()))
            .with_note(Some(note.to_string()))
    };
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &resting,
            orbit_engine::TaskAutomationUpdate {
                append_history: vec![
                    settled(
                        CONSENSUS_BALLOT_EVENT,
                        json!({
                            "request_id": interrupted, "reader": "other",
                            "answer_id": home_seat,
                            "checked": [{
                                "id": pending_id,
                                "confirmed": "The dispute is recorded."
                            }],
                            "lease_term": named_other.term, "at": at,
                        }),
                    ),
                    settled(
                        DECISION_ANSWERED_EVENT,
                        json!({
                            "request_id": interrupted, "answer_id": home_seat,
                            "answered_by": CONSENSUS_PEER_ACTOR,
                            "provenance": "quorum panel", "answered_at": at,
                        }),
                    ),
                ],
                ..Default::default()
            },
        )
        .unwrap();
    select_workspace(&mut fx, home_rt.clone());
    let Outcome::LeaderNamed(renamed_other) =
        consensus_policy::exec(&core, Command::Lead("other".to_string())).unwrap()
    else {
        panic!("expected a named leader");
    };
    assert_eq!(renamed_other.seat, "other");
    assert!(renamed_other.term > named_other.term);
    select_workspace(&mut fx, peers[0].clone());
    let retry = fx.as_brokered_cycle(&requester, &requester_run, || {
        fx.agent_call("orbit.decision.answer", ballot(&interrupted, &home_seat))
            .unwrap()
    });
    assert_eq!(retry["state"], "answered");
    assert_eq!(store.consensus_lease().unwrap().unwrap(), renamed_other);

    // 3. Deterministic ordering fixture: a resident tries to open an election
    // between the operator's withdrawal scan and lease write. The naming fence
    // holds it until the lease write completes, so the surviving election
    // observes the newly named incumbent (`resting`) and can settle normally.
    use orbit_core::test_support::{
        with_election_open_arrival_signal, with_operator_naming_withdrawal_checkpoint,
    };
    use std::sync::{Arc, Mutex, mpsc};
    select_workspace(&mut fx, home_rt.clone());
    let (start_tx, start_rx) = mpsc::channel();
    let (arrived_tx, arrived_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let done_rx = Arc::new(Mutex::new(done_rx));
    let (named_resting, surviving) = fx.as_brokered_cycle(&home, &home_reads, || {
        std::thread::scope(|scope| {
            let caller_rt = home_rt.clone();
            let cited = pending_id.clone();
            // Checked evidence on a held call is still an election call, so
            // it must wait on the naming fence like an unchecked one.
            let evidence = watched.clone();
            let resident_handle = scope.spawn(move || {
                start_rx.recv().unwrap();
                let res = super::call(
                    &caller_rt,
                    "orbit.decision.answer",
                    json!({
                        "id": cited,
                        "answer": "elect",
                        "note": "Concurrent election across naming.",
                        "checked": [{"id": evidence, "confirmed": "The result is recorded."}]
                    }),
                    McpCapability::Agent,
                );
                let _ = done_tx.send(());
                res
            });
            with_election_open_arrival_signal(&home_rt.base().global_root(), arrived_tx, || {
                let hook_done_rx = Arc::clone(&done_rx);
                let Outcome::LeaderNamed(named) = with_operator_naming_withdrawal_checkpoint(
                    move || {
                        start_tx.send(()).unwrap();
                        arrived_rx
                            .recv_timeout(std::time::Duration::from_secs(30))
                            .expect("resident reaches the naming fence");
                        assert!(
                            hook_done_rx
                                .lock()
                                .unwrap()
                                .recv_timeout(std::time::Duration::from_millis(150))
                                .is_err(),
                            "election must wait on the naming fence until the lease write commits"
                        );
                    },
                    || consensus_policy::exec(&core, Command::Lead("resting".to_string())).unwrap(),
                ) else {
                    panic!("expected a named leader");
                };
                let surviving = resident_handle
                    .join()
                    .expect("resident thread joins cleanly")
                    .expect("resident opens election after naming releases");
                (named, surviving)
            })
        })
    });
    assert_eq!(named_resting.seat, "resting");
    assert!(named_resting.term > renamed_other.term);
    assert_eq!(surviving["state"], "open", "{surviving}");
    assert_eq!(
        surviving["consensus_decision"]["election"]["incumbent"], "resting",
        "{surviving}"
    );
    assert_eq!(store.consensus_lease().unwrap().unwrap(), named_resting);

    let surviving_id = surviving["id"].as_str().unwrap().to_string();
    select_workspace(&mut fx, peers[0].clone());
    fx.as_brokered_cycle(&requester, &requester_run, || {
        fx.agent_call("orbit.decision.answer", ballot(&surviving_id, &home_seat))
            .unwrap();
    });
    select_workspace(&mut fx, peers[1].clone());
    fx.as_brokered_cycle(&swing, &swing_run, || {
        fx.agent_call("orbit.decision.answer", ballot(&surviving_id, &home_seat))
            .unwrap();
    });
    let settled_surviving = request(&home_rt, &surviving_id);
    assert_eq!(settled_surviving.state, DecisionRequestState::Answered);
    let elected_lease = store.consensus_lease().unwrap().unwrap();
    assert_eq!(elected_lease.seat, home_seat);
    assert!(elected_lease.elected());
    assert!(elected_lease.term > named_resting.term);
}

#[test]
fn operator_naming_keeps_elections_when_the_shift_lapses_before_commit() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::consensus_dispute::operator_naming_keeps_elections_when_the_shift_lapses_before_commit",
    ) {
        return;
    }
    let mut fx = fixture();
    let home_seat = fx.runtime.base().workspace_label();
    std::fs::write(
        fx.global.join("config.toml"),
        format!(
            "[consensus]\nshadow = false\nleader = [{home_seat:?}]\n[consensus.tools]\nleader_approval = [\"orbit.task.update\"]\n[resident.seats]\n{home_seat:?} = \"sol\"\nother = \"sol\"\nswing = \"sol\"\nresting = \"sol\"\n"
        ),
    )
    .unwrap();
    fx.runtime = orbit_core::composition::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap();
    let (peers, _root) =
        super::drain_status_read::add_host_workspaces(&mut fx, &["other", "swing", "resting"]);
    let home_rt = fx.runtime.clone();
    let store = home_rt.stored().sqlite_store().unwrap();

    let (_, home) = seated(&fx, &home_seat, "Leader's work");
    let started = Utc::now();
    let home_run = fx.cycle_run(&home, "lapse-leader");
    let home_brief = fx.begin_cycle(&home_run, started);
    close_cycle(&fx, &home_brief, &home_run);

    select_workspace(&mut fx, peers[0].clone());
    let (watched, requester) = seated(&fx, "other", "Requester's work");
    let requester_run = fx.cycle_run(&requester, "lapse-requester");
    fx.begin_cycle(&requester_run, Utc::now());
    let pending_id = held(
        &fx,
        &requester_run,
        &held_call(&watched, "Pending result for lapse test."),
    );

    select_workspace(&mut fx, home_rt.clone());
    let home_reads = fx.cycle_run(&home, "lapse-leader-reads");
    fx.begin_cycle(&home_reads, started + Duration::minutes(11));
    let term = store.consensus_lease().unwrap().unwrap().term;
    fx.as_brokered_cycle(&home, &home_reads, || {
        fx.agent_call(
            "orbit.decision.answer",
            json!({
                "id": pending_id, "term": term, "answer": "approve",
                "checked": [{"id": watched, "confirmed": "The result is recorded."}]
            }),
        )
        .unwrap();
    });

    select_workspace(&mut fx, peers[1].clone());
    let (_, swing) = seated(&fx, "swing", "Swing seat's work");
    let swing_run = fx.cycle_run(&swing, "lapse-swing");
    fx.begin_cycle(&swing_run, Utc::now());
    fx.as_brokered_cycle(&swing, &swing_run, || {
        call(&fx, &pending_id, "dispute", Some("Needs panel review.")).unwrap();
    });

    select_workspace(&mut fx, peers[2].clone());
    let (_, resting) = seated(&fx, "resting", "Resting seat's work");
    let resting_run = fx.cycle_run(&resting, "lapse-resting");
    fx.begin_cycle(&resting_run, Utc::now());

    let ballot = |id: &str, seat: &str| {
        json!({
            "id": id, "answer": seat,
            "checked": [{"id": pending_id, "confirmed": "The dispute is recorded."}]
        })
    };
    select_workspace(&mut fx, peers[1].clone());
    let open = fx.as_brokered_cycle(&swing, &swing_run, || {
        call(
            &fx,
            &pending_id,
            "elect",
            Some("Election the operator ends."),
        )
        .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string()
    });
    select_workspace(&mut fx, peers[2].clone());
    fx.as_brokered_cycle(&resting, &resting_run, || {
        fx.agent_call("orbit.decision.answer", ballot(&open, "swing"))
            .unwrap();
    });
    let before = store.consensus_lease().unwrap().unwrap();

    use orbit_core::app::consensus_policy::{self, Command, Outcome};
    use orbit_core::test_support::with_operator_naming_preflight_checkpoint;
    select_workspace(&mut fx, home_rt.clone());
    let core = orbit_core::composition::core_for_command(fixture_operator(&fx));
    let refused_lead = |seat: &str, hook: Box<dyn FnOnce()>| {
        let refused = with_operator_naming_preflight_checkpoint(hook, || {
            consensus_policy::exec(&core, Command::Lead(seat.to_string()))
        })
        .err()
        .expect("a shift that stops being nameable before the lease commits is refused");
        assert!(refused.to_string().contains("no active shift"), "{refused}");
        assert_eq!(store.consensus_lease().unwrap().unwrap(), before);
        assert_eq!(request(&peers[1], &open).state, DecisionRequestState::Open);
    };
    let control = |rt: &Run, task_id: &str, action: &str| {
        super::call(
            rt,
            "orbit.resident.control",
            json!({"task_id": task_id, "action": action, "reason": "Operator maintenance"}),
            McpCapability::Operator,
        )
        .unwrap();
    };

    // The seat is nameable at preflight, then its shift is paused, stopped
    // or taken over before naming locks it: the election and lease stand.
    for action in ["pause", "takeover", "stop"] {
        let (rt, task_id, lapse) = (peers[0].clone(), requester.clone(), action.to_string());
        refused_lead("other", Box::new(move || control(&rt, &task_id, &lapse)));
        let undo = match action {
            "pause" => "resume",
            "takeover" => "release",
            _ => continue,
        };
        control(&peers[0], &requester, undo);
    }

    // The resting seat's deadline passes between preflight and the lease.
    let mut lapsed =
        resident::show_resident_mandate(&peers[2], &resting).unwrap()["mandate"].clone();
    lapsed["deadline"] = json!(Utc::now() - Duration::seconds(1));
    let (rt, task_id) = (peers[2].clone(), resting.clone());
    refused_lead(
        "resting",
        Box::new(move || {
            task::update_task_as_human(
                &rt,
                &task_id,
                TaskUpdateParams {
                    upsert_artifacts: vec![TaskArtifact::from_text(
                        RESIDENT_MANDATE_ARTIFACT,
                        lapsed.to_string(),
                    )],
                    ..Default::default()
                },
                "human:daniel".into(),
            )
            .unwrap();
        }),
    );

    // A retry on a nameable seat ends the election and fences its ballots.
    let Outcome::LeaderNamed(named) =
        consensus_policy::exec(&core, Command::Lead(home_seat.clone())).unwrap()
    else {
        panic!("expected a named leader");
    };
    assert_eq!(named.seat, home_seat);
    assert!(named.term > before.term);
    assert_eq!(
        request(&peers[1], &open).state,
        DecisionRequestState::Superseded
    );
    let late = fx.as_brokered_cycle(&home, &home_reads, || {
        fx.agent_call("orbit.decision.answer", ballot(&open, "swing"))
            .unwrap_err()
    });
    assert!(late.contains("consensus_voter_refused"), "{late}");
    assert_eq!(store.consensus_lease().unwrap().unwrap(), named);
}
