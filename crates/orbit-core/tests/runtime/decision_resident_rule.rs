//! Which requests a resident may answer, over every gate and every kind of
//! answer. The undo mark and the recommendation's source are for a reader:
//! no value of either changes what this rule allows.

use chrono::Utc;
use orbit_core::test_support::resident_triage_refusal;
use orbit_types::task::{
    DecisionAction, DecisionAnswer, DecisionBinding, DecisionGate, DecisionMarks, DecisionOption,
    DecisionRecommendation, DecisionRecommendationSource, DecisionRequest, DecisionRewrite,
    DecisionUndo, DecisionUndoState,
};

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

/// Every kind of block-triage answer, and whether a resident may give it when
/// it is recommended and nothing riskier is offered beside it.
fn answers() -> Vec<(DecisionAnswer, bool)> {
    let option = |id: &str, action: Option<DecisionAction>| DecisionAnswer {
        option: Some(DecisionOption {
            summary: id.into(),
            rewrite: action.is_none().then(|| DecisionRewrite {
                description: Some("New text.".into()),
                acceptance_criteria: None,
            }),
            action,
        }),
        ..DecisionAnswer::plain(id, id, "Consequence.")
    };
    let split = DecisionAction::Split {
        title: "Part".into(),
        description: "Part.".into(),
        acceptance_criteria: vec!["Done.".into()],
    };
    vec![
        (DecisionAnswer::plain("dismiss", "Keep", "Nothing."), true),
        (DecisionAnswer::plain("other", "Other", "Unknown."), false),
        (option("text", None), true),
        (option("requeue", Some(DecisionAction::Requeue)), true),
        (option("re_pilot", Some(DecisionAction::RePilot)), true),
        (
            option(
                "crew",
                Some(DecisionAction::ChangeCrew { crew: "sol".into() }),
            ),
            true,
        ),
        (option("split", Some(split)), true),
        (option("land", Some(DecisionAction::Land)), false),
        (option("reject", Some(DecisionAction::Reject)), false),
        (option("archive", Some(DecisionAction::Archive)), false),
    ]
}

fn request(gate: DecisionGate, answer: &DecisionAnswer) -> DecisionRequest {
    let mut request = DecisionRequest::new(
        "ORB-1".into(),
        gate,
        vec![answer.clone()],
        DecisionBinding::BlockEpisode {
            episode: "2026-12-28T00:00:00Z".into(),
        },
        "final_recovery".into(),
        Utc::now(),
    )
    .with_category("ws_fixture");
    request.recommended = Some(answer.id.clone());
    request
}

/// Every combination of marks a read can leave on `request`.
fn marked(request: &DecisionRequest) -> Vec<DecisionRequest> {
    let answer = request.answers[0].id.clone();
    let mut found = Vec::new();
    for undo in [
        DecisionUndoState::Yes,
        DecisionUndoState::No,
        DecisionUndoState::NotStated,
    ] {
        for source in [
            None,
            Some(DecisionRecommendationSource::OrbitChecked),
            Some(DecisionRecommendationSource::AgentOpinion),
            Some(DecisionRecommendationSource::NotChecked),
        ] {
            let mut request = request.clone();
            request.marks = DecisionMarks {
                undo: [(
                    answer.clone(),
                    DecisionUndo {
                        state: undo,
                        sentence: "Sentence.".into(),
                    },
                )]
                .into(),
                recommendation: source.map(|source| DecisionRecommendation {
                    answer: answer.clone(),
                    source,
                    reason: "Reason.".into(),
                    checked_at: None,
                }),
            };
            found.push(request);
        }
    }
    found
}

#[test]
fn a_resident_may_answer_the_same_requests_whatever_their_marks_say() {
    for gate in GATES {
        for (answer, low_risk) in answers() {
            let request = request(gate, &answer);
            let allowed = resident_triage_refusal(&request).is_none();
            assert_eq!(
                allowed,
                low_risk && gate == DecisionGate::BlockTriage,
                "{gate:?} {}",
                answer.id
            );
            for marked in marked(&request) {
                assert_eq!(
                    resident_triage_refusal(&marked).is_none(),
                    allowed,
                    "{gate:?} {}: {:?}",
                    answer.id,
                    marked.marks
                );
            }
        }
    }
}
