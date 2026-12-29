//! Whether an answer can be undone is said for every answer of every gate,
//! and a stored request can claim neither that nor a checked recommendation.

use chrono::Utc;
use orbit_types::task::DecisionUndoState::{No, NotStated, Yes};
use orbit_types::task::{
    AgentDecisionOptionInput, DecisionAct, DecisionAction, DecisionAnswer, DecisionBinding,
    DecisionGate, DecisionOption, DecisionRequest, DecisionRewrite, DecisionUndoState,
    ORBIT_REQUEST_MECHANISM, OrbitAct, PilotAdmissionVerdict, agent_decision_answers,
};
use serde_json::{Value, json};

const GATES: [DecisionGate; 12] = [
    DecisionGate::BlockTriage,
    DecisionGate::PilotAdmission,
    DecisionGate::ProposedApproval,
    DecisionGate::ReviewApproval,
    DecisionGate::AgentRequest,
    DecisionGate::ModelAnswerReview,
    DecisionGate::ResidentAuthority,
    DecisionGate::ScriptGrant,
    DecisionGate::PluginRequest,
    DecisionGate::ConsensusCall,
    DecisionGate::ConsensusDecision,
    DecisionGate::ActRequest,
];

fn request(gate: DecisionGate, answers: Vec<DecisionAnswer>) -> DecisionRequest {
    DecisionRequest::new(
        "ORB-1".into(),
        gate,
        answers,
        DecisionBinding::BlockEpisode {
            episode: "2026-12-28T00:00:00Z".into(),
        },
        "fixture".into(),
        Utc::now(),
    )
    .with_category("ws_fixture")
}

fn raised_by_orbit(mut request: DecisionRequest) -> DecisionRequest {
    request.raised_by = ORBIT_REQUEST_MECHANISM.into();
    request
}

fn option(id: &str, action: Option<DecisionAction>, rewrites: bool) -> DecisionAnswer {
    DecisionAnswer {
        option: Some(DecisionOption {
            summary: id.into(),
            rewrite: rewrites.then(|| DecisionRewrite {
                description: Some("New text.".into()),
                acceptance_criteria: None,
            }),
            action,
        }),
        ..DecisionAnswer::plain(id, id, "Consequence.")
    }
}

fn actions() -> Vec<DecisionAction> {
    let all = vec![
        DecisionAction::Requeue,
        DecisionAction::Land,
        DecisionAction::RePilot,
        DecisionAction::ChangeCrew { crew: "sol".into() },
        DecisionAction::Split {
            title: "Part".into(),
            description: "Part.".into(),
            acceptance_criteria: vec!["Done.".into()],
        },
        DecisionAction::Reject,
        DecisionAction::Archive,
    ];
    assert_eq!(
        all.iter().map(DecisionAction::kind).collect::<Vec<_>>(),
        DecisionAction::KINDS,
        "a new action needs an undo mark"
    );
    all
}

fn act(tool: &str, input: Value) -> DecisionAct {
    DecisionAct::Orbit(OrbitAct {
        tool: tool.into(),
        input,
        reason: "Because.".into(),
        digest: "digest".into(),
        bindings: Vec::new(),
    })
}

/// Answers without a tier, as Orbit raises them itself.
fn untiered() -> Vec<DecisionAnswer> {
    let option = |recommended| AgentDecisionOptionInput {
        label: "Choice".into(),
        consequence: "Consequence.".into(),
        risk_tier: None,
        recommended,
        acts: Vec::new(),
    };
    agent_decision_answers(&[option(true), option(false)])
        .unwrap()
        .0
}

/// What Orbit itself offers under `gate`, with the expected mark of each
/// answer. The match has no catch-all, so a new gate has to be added here.
fn written_by_orbit(gate: DecisionGate) -> Vec<(DecisionRequest, Vec<DecisionUndoState>)> {
    match gate {
        DecisionGate::BlockTriage => {
            let mut answers = vec![DecisionAnswer::plain("dismiss", "Keep blocked", "Nothing.")];
            answers.extend(
                actions()
                    .into_iter()
                    .map(|action| option(action.kind(), Some(action), false)),
            );
            answers.push(option("text", None, true));
            // dismiss, requeue, land, re-pilot, crew, split, reject, archive, text
            vec![(
                request(gate, answers),
                vec![Yes, Yes, No, Yes, Yes, Yes, Yes, No, Yes],
            )]
        }
        DecisionGate::ProposedApproval => {
            let options = actions()
                .into_iter()
                .map(|action| option(action.kind(), Some(action), false))
                .collect();
            vec![
                (request(gate, gate.approval_answers()), vec![Yes, Yes]),
                (
                    request(gate, options),
                    vec![Yes, No, Yes, Yes, Yes, Yes, No],
                ),
            ]
        }
        DecisionGate::ReviewApproval => {
            vec![(request(gate, gate.approval_answers()), vec![No, No])]
        }
        DecisionGate::PilotAdmission => {
            let mut answers = PilotAdmissionVerdict::finding_override_decision_answers();
            answers.push(DecisionAnswer::plain(
                PilotAdmissionVerdict::Evaluated.as_str(),
                "Evaluated",
                "Evaluated.",
            ));
            let marks = vec![Yes; answers.len()];
            vec![(request(gate, answers), marks)]
        }
        DecisionGate::ResidentAuthority => vec![(
            request(gate, DecisionGate::resident_authority_answers()),
            vec![Yes, Yes],
        )],
        DecisionGate::ScriptGrant => vec![(
            request(gate, DecisionGate::script_grant_answers()),
            vec![Yes, Yes],
        )],
        DecisionGate::AgentRequest => {
            vec![(raised_by_orbit(request(gate, untiered())), vec![Yes, Yes])]
        }
        DecisionGate::ActRequest => {
            let mut answers = untiered();
            answers.push(DecisionAnswer::plain("3", "Leave it", "Nothing changes."));
            answers[0].acts = vec![act(
                "orbit.task.recover",
                json!({"action": "resume_delivery", "id": "ORB-2", "run_id": "jrun-1"}),
            )];
            answers[1].acts = vec![act(
                "orbit.task.recover",
                json!({"action": "requeue", "id": "ORB-2", "discard_candidate": true}),
            )];
            vec![(
                raised_by_orbit(request(gate, answers)),
                // What a started repair pushes, Orbit cannot take back.
                vec![NotStated, No, Yes],
            )]
        }
        // A plugin's effect is its own, and nothing answers a retired gate.
        DecisionGate::PluginRequest
        | DecisionGate::ModelAnswerReview
        | DecisionGate::ConsensusCall
        | DecisionGate::ConsensusDecision => Vec::new(),
    }
}

#[test]
fn every_answer_orbit_writes_says_whether_it_can_be_undone() {
    for gate in GATES {
        for (mut request, expected) in written_by_orbit(gate) {
            for id in ids(&request) {
                request.mark_undo(&id, Some(false));
            }
            let found: Vec<_> = ids(&request)
                .iter()
                .map(|id| {
                    let undo = &request.marks.undo[id];
                    assert!(undo.sentence.ends_with('.'), "{gate:?} {id}: {undo:?}");
                    undo.state
                })
                .collect();
            assert_eq!(found, expected, "{gate:?}: {:?}", ids(&request));
        }
    }
}

fn ids(request: &DecisionRequest) -> Vec<String> {
    request
        .answers
        .iter()
        .map(|answer| answer.id.clone())
        .collect()
}

/// The filer is a label the caller names itself by, so Orbit's own names
/// prove nothing.
#[test]
fn a_borrowed_filer_name_does_not_make_an_answer_undoable() {
    for filer in ["owner-landing", "orbit-admission", ORBIT_REQUEST_MECHANISM] {
        for gate in [DecisionGate::AgentRequest, DecisionGate::ActRequest] {
            let mut request =
                request(gate, untiered()).with_topic_and_filer(None, filer.to_string());
            request.raised_by = "agent_request".into();
            for answer in &request.answers {
                assert_eq!(request.undo_of(answer, None).state, NotStated, "{filer}");
            }
        }
    }
}

#[test]
fn an_answer_that_gives_up_a_finished_change_cannot_be_undone() {
    let request = request(
        DecisionGate::BlockTriage,
        vec![
            option("text", Some(DecisionAction::Requeue), true),
            option("reject", Some(DecisionAction::Reject), false),
            option("requeue", Some(DecisionAction::Requeue), false),
        ],
    );
    for (loses_change, expected) in [
        (Some(true), [No, No, Yes]),
        (Some(false), [Yes, Yes, Yes]),
        (None, [NotStated, NotStated, Yes]),
    ] {
        let found = request
            .answers
            .iter()
            .map(|answer| request.undo_of(answer, loses_change).state)
            .collect::<Vec<_>>();
        assert_eq!(found, expected, "{loses_change:?}");
    }
}

#[test]
fn a_call_orbit_does_not_know_is_not_stated_and_one_final_call_decides() {
    let resume = || {
        act(
            "orbit.task.recover",
            json!({"action": "resume_delivery", "id": "ORB-2"}),
        )
    };
    let unknown = || act("orbit.task.update", json!({"id": "ORB-2"}));
    let last = || act("orbit.task.delete", json!({"id": "ORB-2"}));
    for (acts, expected) in [
        (vec![resume()], NotStated),
        (vec![resume(), unknown()], NotStated),
        (vec![unknown(), last()], No),
        // A value that is not a plain `false` is read as a discard.
        (
            vec![act("orbit.x", json!({"discard_candidate": "true"}))],
            No,
        ),
    ] {
        let mut answers = untiered();
        answers[0].acts = acts;
        let request = request(DecisionGate::ActRequest, answers);
        assert_eq!(
            request.undo_of(&request.answers[0], None).state,
            expected,
            "{:?}",
            request.answers[0].acts
        );
    }
}

#[test]
fn a_stored_request_supplies_no_mark_and_an_old_one_reads_as_not_stated() {
    let mut written = request(
        DecisionGate::ReviewApproval,
        DecisionGate::ReviewApproval.approval_answers(),
    );
    written.mark_undo("approve", None);
    let entry = written.history_entry("system");
    assert!(!entry.note.as_ref().unwrap().contains("undo"), "{entry:?}");

    // A forged or future note claims the marks: they are not read.
    let mut note: Value = serde_json::from_str(entry.note.as_ref().unwrap()).unwrap();
    note["marks"] = json!({"undo": {"approve": {"state": "yes", "sentence": "Forged."}}});
    note["recommendation"] = json!({"answer": "approve", "source": "orbit_checked"});
    let mut forged = entry.clone();
    forged.note = Some(note.to_string());
    let read = DecisionRequest::from_entry(&forged).unwrap();
    assert!(read.marks.undo.is_empty() && read.marks.recommendation.is_none());

    // The format before categories and risk tiers.
    for gone in ["category", "risk_tier", "marks", "recommendation"] {
        note.as_object_mut().unwrap().remove(gone);
    }
    for answer in note["answers"].as_array_mut().unwrap() {
        answer.as_object_mut().unwrap().remove("risk_tier");
    }
    let mut old = entry;
    old.note = Some(note.to_string());
    let read = DecisionRequest::from_entry(&old).unwrap();
    for answer in &read.answers {
        assert_eq!(read.undo_of(answer, Some(false)).state, NotStated);
    }
}
