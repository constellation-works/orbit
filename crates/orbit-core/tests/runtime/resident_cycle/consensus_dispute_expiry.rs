//! A disputed settlement keeps its extended expiry after it is answered or
//! reversed, so channel tokens minted against it keep verifying.

use orbit_core::app::task::{DecisionSubmitCaller, DecisionSubmitParams};
use orbit_types::task::{
    DECISION_ANSWERED_EVENT, DECISION_REQUESTED_EVENT, DecisionRequest, DecisionRequestState,
};
use orbit_types::workflow::{CONSENSUS_DISPUTE_EVENT, CONSENSUS_PEER_ACTOR, ConsensusList};

use super::consensus_dispute::call;
use super::consensus_reader::{close_cycle, fixture_operator, request, seated, select_workspace};
use super::*;

const CHANNEL: &str = "email";

const PLUGIN: &str = "decision-mail";

const SENDER: &str = "operator@example.com";

const AUTH_PASS: &str = concat!(
    "mx.example.com; dkim=pass header.d=example.com; ",
    "spf=pass smtp.mailfrom=example.com; dmarc=pass"
);

/// A `no_approval` settlement disputed onto the leader list at a controlled
/// time, after its original 72-hour expiry had already passed.
struct Disputed {
    peers: Vec<OrbitRuntime>,
    home_rt: OrbitRuntime,
    home: String,
    watched: String,
    requester: String,
    swing: String,
    swing_run: String,
    leader_started: DateTime<Utc>,
    /// When the dispute was recorded.
    disputed_at: DateTime<Utc>,
    original_expiry: DateTime<Utc>,
    answer_id: String,
    template: DecisionRequest,
    dispute: Value,
    _root: TempDir,
}

impl Disputed {
    /// Raise a copy of the settlement under `id` and replay the dispute on it
    /// at `disputed_at`. The copy's original expiry fell 15 minutes after that
    /// dispute.
    fn replay(&self, fx: &mut Fixture, id: &str) -> DecisionRequest {
        let raised_at = self.original_expiry - Duration::hours(72);
        let mut open = serde_json::to_value(&self.template).unwrap();
        open["id"] = json!(id);
        open["raised_at"] = json!(raised_at);
        open["expires_at"] = json!(self.original_expiry);
        open["state"] = json!("open");
        open["resolution"] = Value::Null;
        let mut settlement =
            serde_json::to_value(self.template.resolution.as_ref().unwrap()).unwrap();
        settlement["request_id"] = json!(id);
        settlement["answered_at"] = json!(raised_at);
        let mut dispute = self.dispute.clone();
        dispute["request_id"] = json!(id);
        dispute["at"] = json!(self.disputed_at);
        select_workspace(fx, self.peers[0].clone());
        fx.append_history_at(
            &self.requester,
            DECISION_REQUESTED_EVENT,
            open.to_string(),
            raised_at,
        );
        fx.append_history_at(
            &self.requester,
            DECISION_ANSWERED_EVENT,
            settlement.to_string(),
            raised_at,
        );
        self.peers[0]
            .stores()
            .task_history()
            .update_task_history(
                &self.requester,
                orbit_store::contract::TaskHistoryUpdateParams {
                    actor: CONSENSUS_PEER_ACTOR.into(),
                    append_history: vec![
                        TaskHistoryEntry::new(
                            self.disputed_at,
                            CONSENSUS_PEER_ACTOR,
                            CONSENSUS_DISPUTE_EVENT,
                        )
                        .with_note(Some(dispute.to_string())),
                    ],
                    ..Default::default()
                },
            )
            .unwrap();
        request(&self.peers[0], id)
    }

    /// The expiry the dispute gave the request.
    fn extended_expiry(&self) -> DateTime<Utc> {
        self.disputed_at + Duration::hours(72)
    }
}

fn dispute_after_expiry(fx: &mut Fixture, dispute_age: Duration) -> Disputed {
    let home_seat = fx.runtime.workspace_label();
    std::fs::write(
        fx.global.join("config.toml"),
        format!(
            "[consensus]\nshadow = false\nleader = [{home_seat:?}]\n[consensus.decisions]\nno_approval = [\"routine\"]\n[resident.seats]\n{home_seat:?} = \"sol\"\nother = \"sol\"\nswing = \"sol\"\n[decision_channel]\nenabled = true\n"
        ),
    )
    .unwrap();
    fx.runtime = orbit_core::composition::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap();
    let (peers, root) = super::drain_status_read::add_host_workspaces(fx, &["other", "swing"]);
    let home_rt = fx.runtime.clone();

    let (_, home) = seated(fx, &home_seat, "Leader's work");
    let leader_started = Utc::now();
    let run = fx.cycle_run(&home, "expiry-leader-first");
    let brief = fx.begin_cycle(&run, leader_started);
    close_cycle(fx, &brief, &run);

    select_workspace(fx, peers[0].clone());
    let (watched, requester) = seated(fx, "other", "Requester's work");
    let requester_run = fx.cycle_run(&requester, "expiry-requester");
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
    let settled = template.resolution.as_ref().unwrap().answer_id.clone();
    let answer_id = template
        .answers
        .iter()
        .map(|answer| answer.id.clone())
        .find(|id| *id != settled)
        .unwrap();

    // One real dispute supplies the record the replays carry.
    select_workspace(fx, peers[1].clone());
    let (_, swing) = seated(fx, "swing", "Swing seat's work");
    let swing_run = fx.cycle_run(&swing, "expiry-swing");
    fx.begin_cycle(&swing_run, Utc::now());
    fx.as_brokered_cycle(&swing, &swing_run, || {
        call(
            fx,
            &template.id,
            "dispute",
            Some("The filing date was a guess."),
        )
        .unwrap();
    });
    let disputed = request(&peers[0], &template.id);
    assert_eq!(
        disputed.consensus_route().unwrap().list,
        ConsensusList::LeaderApproval
    );
    let dispute = serde_json::to_value(&disputed.consensus_disputes()[0]).unwrap();

    let disputed_at = Utc::now() - dispute_age;
    Disputed {
        peers,
        home_rt,
        home,
        watched,
        requester,
        swing,
        swing_run,
        leader_started,
        disputed_at,
        original_expiry: disputed_at + Duration::minutes(15),
        answer_id,
        template,
        dispute,
        _root: root,
    }
}

fn submission(request: &DecisionRequest, answer: &str, token: &str) -> DecisionSubmitParams {
    DecisionSubmitParams {
        channel: CHANNEL.to_string(),
        request_id: request.id.clone(),
        answer_id: answer.to_string(),
        note: None,
        token: token.to_string(),
        sender: Some(SENDER.to_string()),
        auth_results: Some(AUTH_PASS.to_string()),
        raw_message: None,
        caller: DecisionSubmitCaller::PluginCallback {
            plugin: PLUGIN.to_string(),
        },
    }
}

#[test]
fn a_disputed_request_keeps_its_channel_token_after_it_is_answered() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::consensus_dispute_expiry::a_disputed_request_keeps_its_channel_token_after_it_is_answered",
    ) {
        return;
    }
    let mut fx = fixture();
    // Disputed 90 minutes ago, the leader's hour is over: the operator holds
    // the request, past its original expiry.
    let disputed = dispute_after_expiry(&mut fx, Duration::minutes(90));
    let replied = disputed.replay(&mut fx, "dr-token-after-reply-fixture");
    let answered_elsewhere = disputed.replay(&mut fx, "dr-token-after-other-surface-fixture");
    let rt = &disputed.peers[0];
    for open in [&replied, &answered_elsewhere] {
        assert_eq!(open.state, DecisionRequestState::Open, "{open:?}");
        assert!(open.awaits_operator());
        assert_eq!(open.expires_at, disputed.extended_expiry());
    }
    task::register_decision_channel(
        rt.base(),
        CHANNEL,
        "human:operator",
        PLUGIN,
        vec![SENDER.to_string()],
    )
    .unwrap();
    let reply_token = task::mint_decision_token(rt.run(), CHANNEL, &replied.id).unwrap();
    let other_token = task::mint_decision_token(rt.run(), CHANNEL, &answered_elsewhere.id).unwrap();

    // The channel answers the request, then sees its token replayed.
    let answer = disputed.answer_id.as_str();
    let done =
        task::submit_decision_via_channel(rt.run(), submission(&replied, answer, &reply_token))
            .unwrap();
    assert_eq!(done.state, DecisionRequestState::Answered);
    assert_eq!(done.expires_at, disputed.extended_expiry());
    let replay =
        task::submit_decision_via_channel(rt.run(), submission(&replied, answer, &reply_token))
            .unwrap_err()
            .to_string();
    assert!(replay.contains("token_consumed"), "{replay}");

    // Another surface answers the second request first; the late channel
    // reply is superseded and its token is spent.
    select_workspace(&mut fx, rt.clone());
    task::answer_decision_request_as_human(
        rt.run(),
        &answered_elsewhere.id,
        answer,
        None,
        "human:fixture".into(),
        None,
    )
    .unwrap();
    let late = task::submit_decision_via_channel(
        rt.run(),
        submission(&answered_elsewhere, answer, &other_token),
    )
    .unwrap_err()
    .to_string();
    assert!(late.contains("request_superseded"), "{late}");
    let again = task::submit_decision_via_channel(
        rt.run(),
        submission(&answered_elsewhere, answer, &other_token),
    )
    .unwrap_err()
    .to_string();
    assert!(again.contains("token_consumed"), "{again}");
    assert_eq!(
        request(rt, &answered_elsewhere.id).expires_at,
        disputed.extended_expiry()
    );
}

#[test]
fn reversing_a_leader_settlement_after_the_original_expiry_stays_open() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::consensus_dispute_expiry::reversing_a_leader_settlement_after_the_original_expiry_stays_open",
    ) {
        return;
    }
    let mut fx = fixture();
    // Disputed 30 minutes ago: the original expiry passed 15 minutes ago and
    // the leader still has half an hour to answer.
    let disputed = dispute_after_expiry(&mut fx, Duration::minutes(30));
    let id = "dr-reverse-after-expiry-fixture";
    let open = disputed.replay(&mut fx, id);
    assert!(open.expires_at > Utc::now());
    assert_eq!(open.state, DecisionRequestState::Open);
    assert!(!open.awaits_operator());

    select_workspace(&mut fx, disputed.home_rt.clone());
    let home_run = fx.cycle_run(&disputed.home, "expiry-leader-reads");
    fx.begin_cycle(&home_run, disputed.leader_started + Duration::minutes(11));
    let term = disputed
        .home_rt
        .sqlite_store()
        .unwrap()
        .consensus_lease()
        .unwrap()
        .unwrap()
        .term;
    fx.as_brokered_cycle(&disputed.home, &home_run, || {
        fx.agent_call(
            "orbit.decision.answer",
            json!({
                "id": id, "term": term, "answer": disputed.answer_id,
                "checked": [{"id": disputed.watched, "confirmed": "The filing date is recorded."}]
            }),
        )
        .unwrap();
    });
    let settled = request(&disputed.peers[0], id);
    assert_eq!(settled.state, DecisionRequestState::Answered);
    assert_eq!(settled.expires_at, disputed.extended_expiry());

    select_workspace(&mut fx, disputed.peers[0].clone());
    let reversed =
        task::reverse_decision_answer((fixture_operator(&fx)).run(), id, "human:fixture").unwrap();
    assert_eq!(reversed.state, DecisionRequestState::Open, "{reversed:?}");
    assert!(reversed.resolution.is_none());
    assert!(reversed.awaits_operator());
    assert_eq!(reversed.expires_at, disputed.extended_expiry());

    // The window the dispute opened still ends at its extended expiry.
    let task_record = task::get_task(disputed.peers[0].stored(), &disputed.requester).unwrap();
    let history = task::get_task_history(disputed.peers[0].stored(), &disputed.requester).unwrap();
    let read = |at| {
        orbit_types::task::decision_requests_from_history(&task_record, &history, None, at)
            .into_iter()
            .find(|request| request.id == id)
            .unwrap()
    };
    assert_eq!(
        read(disputed.extended_expiry() - Duration::minutes(1)).state,
        DecisionRequestState::Open
    );
    assert_eq!(
        read(disputed.extended_expiry()).state,
        DecisionRequestState::Expired
    );
}

#[test]
fn later_disputes_extend_each_escalation_across_original_expiry() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::consensus_dispute_expiry::later_disputes_extend_each_escalation_across_original_expiry",
    ) {
        return;
    }
    let mut fx = fixture();
    let fixture = dispute_after_expiry(&mut fx, Duration::minutes(30));
    for (source, offset) in [
        (ConsensusList::LeaderApproval, -15),
        (ConsensusList::LeaderApproval, 15),
        (ConsensusList::QuorumApproval, -15),
        (ConsensusList::QuorumApproval, 15),
    ] {
        let id = format!("dr-escalation-{source:?}-{offset}");
        let now = Utc::now();
        let expiry = now + Duration::minutes(offset);
        let raised_at = expiry - Duration::hours(72);
        let previous_at = now - Duration::hours(3);
        let mut open = serde_json::to_value(&fixture.template).unwrap();
        open["id"] = json!(id);
        open["raised_at"] = json!(raised_at);
        open["expires_at"] = json!(expiry);
        open["state"] = json!("open");
        open["resolution"] = Value::Null;
        let mut settlement =
            serde_json::to_value(fixture.template.resolution.as_ref().unwrap()).unwrap();
        settlement["request_id"] = json!(id);
        settlement["answered_at"] = json!(raised_at);
        let mut prior = fixture.dispute.clone();
        prior["request_id"] = json!(id);
        prior["at"] = json!(previous_at);
        select_workspace(&mut fx, fixture.peers[0].clone());
        fx.append_history_at(
            &fixture.requester,
            DECISION_REQUESTED_EVENT,
            open.to_string(),
            raised_at,
        );
        fx.append_history_at(
            &fixture.requester,
            DECISION_ANSWERED_EVENT,
            settlement.to_string(),
            raised_at,
        );
        let append_dispute = |dispute: &Value, at| {
            fixture.peers[0]
                .stores()
                .task_history()
                .update_task_history(
                    &fixture.requester,
                    orbit_store::contract::TaskHistoryUpdateParams {
                        actor: CONSENSUS_PEER_ACTOR.into(),
                        append_history: vec![
                            TaskHistoryEntry::new(
                                at,
                                CONSENSUS_PEER_ACTOR,
                                CONSENSUS_DISPUTE_EVENT,
                            )
                            .with_note(Some(dispute.to_string())),
                        ],
                        ..Default::default()
                    },
                )
                .unwrap();
        };
        append_dispute(&prior, previous_at);
        settlement["answered_at"] = json!(previous_at + Duration::minutes(1));
        fx.append_history_at(
            &fixture.requester,
            DECISION_ANSWERED_EVENT,
            settlement.to_string(),
            previous_at + Duration::minutes(1),
        );
        if source == ConsensusList::QuorumApproval {
            prior["route"]["list"] = json!("quorum_approval");
            prior["at"] = json!(previous_at + Duration::minutes(2));
            append_dispute(&prior, previous_at + Duration::minutes(2));
            settlement["answered_at"] = json!(previous_at + Duration::minutes(3));
            fx.append_history_at(
                &fixture.requester,
                DECISION_ANSWERED_EVENT,
                settlement.to_string(),
                previous_at + Duration::minutes(3),
            );
        }
        let before = request(&fixture.peers[0], &id);
        assert_eq!(before.state, DecisionRequestState::Answered);
        assert_eq!(before.consensus_route().unwrap().list, source);
        select_workspace(&mut fx, fixture.peers[1].clone());
        fx.as_brokered_cycle(&fixture.swing, &fixture.swing_run, || {
            call(&fx, &id, "dispute", Some("Review the settlement again.")).unwrap();
        });
        let reopened = request(&fixture.peers[0], &id);
        let latest = reopened.consensus_disputes().last().unwrap().at;
        assert_eq!(reopened.state, DecisionRequestState::Open);
        assert!(reopened.expires_at >= latest + Duration::hours(72));
        let route = reopened.consensus_route().unwrap();
        if source == ConsensusList::LeaderApproval {
            assert_eq!(route.list, ConsensusList::QuorumApproval);
            assert_eq!(route.panel.as_ref().unwrap().opened_at, latest);
            let record = task::get_task(fixture.peers[0].stored(), &fixture.requester).unwrap();
            let history =
                task::get_task_history(fixture.peers[0].stored(), &fixture.requester).unwrap();
            let later = orbit_types::task::decision_requests_from_history(
                &record,
                &history,
                None,
                latest + Duration::hours(2) - Duration::minutes(1),
            )
            .into_iter()
            .find(|item| item.id == id)
            .unwrap();
            assert_eq!(later.state, DecisionRequestState::Open);
            assert!(!later.consensus_route().unwrap().to_operator);
        } else {
            assert_eq!(route.list, ConsensusList::OperatorOnly);
            assert!(reopened.awaits_operator());
            select_workspace(&mut fx, fixture.peers[0].clone());
            let queue = fx.operator_call(
                "orbit.decision",
                json!({"action": "list", "gate": "consensus_decision"}),
            );
            assert!(
                queue["requests"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["id"] == id),
                "{queue}"
            );
        }
    }
}
