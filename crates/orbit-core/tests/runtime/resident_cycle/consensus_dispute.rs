//! Disputes of peer settlements and leader elections.

use orbit_engine::RunLifecycle as _;
use orbit_types::task::{
    DECISION_ANSWERED_EVENT, DECISION_REQUESTED_EVENT, DecisionRequestState, TaskHistoryEntry,
};
use orbit_types::workflow::{
    CONSENSUS_BALLOT_EVENT, CONSENSUS_PEER_ACTOR, ConsensusCallState, ConsensusList,
    ELECTION_KEPT_PROVENANCE,
};

use super::consensus_reader::{
    close_cycle, fixture_operator, held, held_call, request, seated, select_workspace,
};
use super::*;

fn call(fx: &Fixture, id: &str, answer: &str, note: Option<&str>) -> Result<Value, String> {
    let mut input = json!({"id": id, "answer": answer});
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
    let home_seat = fx.runtime.workspace_label();
    std::fs::write(
        fx.global.join("config.toml"),
        format!(
            "[consensus]\nshadow = false\nleader = [{home_seat:?}]\n[consensus.tools]\nleader_approval = [\"orbit.task.update\"]\n[resident.seats]\n{home_seat:?} = \"sol\"\nother = \"sol\"\nswing = \"sol\"\nresting = \"sol\"\n"
        ),
    )
    .unwrap();
    fx.runtime = OrbitRuntime::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap();
    let (peers, _root) =
        super::drain_status_read::add_host_workspaces(&mut fx, &["other", "swing", "resting"]);
    let home_rt = fx.runtime.clone();
    let store = home_rt.sqlite_store().unwrap();

    let (_, home) = seated(&fx, &home_seat, "Leader's work");
    let started = Utc::now();
    let run = fx.cycle_run(&home, "dispute-leader-first");
    let brief = fx.begin_cycle(&run, started);
    close_cycle(&fx, &brief, &run);

    select_workspace(&mut fx, peers[0].clone());
    let (watched, requester) = seated(&fx, "other", "Requester's work");
    let requester_run = fx.cycle_run(&requester, "dispute-requester");
    fx.begin_cycle(&requester_run, Utc::now());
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
    assert_eq!(silent.resolution.unwrap().answer_id, home_seat);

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
