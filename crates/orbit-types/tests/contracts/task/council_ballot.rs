//! Stored act-council ballots and panels keep the wire form of the ballot
//! types that used to live under resident consensus.

use orbit_types::task::{ActCouncilBallot, BallotCheck, CouncilPanel};

/// A ballot note as history stores it on `act_council_ballot`: `run_id`
/// plus the flattened ballot fields. An absent lease term is omitted.
const RECORDED_BALLOT: &str = concat!(
    r#"{"run_id":"jrun-council","request_id":"dr-edfb8e30efbfdcb5","#,
    r#""reader":"member-1","answer_id":"approve","checked":[{"id":"ORB-1","#,
    r#""confirmed":"the diff matches the request"}],"note":"approved","#,
    r#""reader_family":"gemini","same_family":false,"at":"2026-12-19T00:00:00Z"}"#
);

/// A panel as a seated council stores it before any ballot: `ballots` is
/// omitted while empty, and `tally` is present.
const SEATED_PANEL: &str = concat!(
    r#"{"seats":["member-1","member-2"],"required":2,"#,
    r#""opened_at":"2026-12-19T00:00:00Z","tally":{}}"#
);

/// A panel after one ballot, the form folded back onto the council.
const RECORDED_PANEL: &str = concat!(
    r#"{"seats":["member-1","member-2"],"required":2,"#,
    r#""opened_at":"2026-12-19T00:00:00Z","ballots":[{"request_id":"#,
    r#""dr-edfb8e30efbfdcb5","reader":"member-1","answer_id":"approve","#,
    r#""checked":[{"id":"ORB-1","confirmed":"the diff matches the request"}],"#,
    r#""note":"approved","reader_family":"gemini","same_family":false,"#,
    r#""at":"2026-12-19T00:00:00Z"}],"tally":{"approve":1}}"#
);

#[test]
fn stored_act_council_ballot_round_trips_byte_identically() {
    let ballot: ActCouncilBallot = serde_json::from_str(RECORDED_BALLOT).expect("recorded ballot");
    assert_eq!(ballot.run_id, "jrun-council");
    assert_eq!(ballot.ballot.request_id, "dr-edfb8e30efbfdcb5");
    assert_eq!(ballot.ballot.reader, "member-1");
    assert_eq!(ballot.ballot.answer_id, "approve");
    assert_eq!(
        ballot.ballot.checked,
        vec![BallotCheck {
            id: "ORB-1".into(),
            confirmed: "the diff matches the request".into(),
        }]
    );
    assert_eq!(ballot.ballot.note.as_deref(), Some("approved"));
    assert_eq!(ballot.ballot.reader_family.as_deref(), Some("gemini"));
    assert_eq!(ballot.ballot.same_family, Some(false));
    assert!(ballot.ballot.lease_term.is_none());
    let encoded = serde_json::to_string(&ballot).expect("encode ballot");
    assert_eq!(encoded, RECORDED_BALLOT);
}

#[test]
fn stored_act_council_panel_round_trips_byte_identically() {
    let seated: CouncilPanel = serde_json::from_str(SEATED_PANEL).expect("seated panel");
    assert!(seated.ballots.is_empty());
    assert!(seated.tally.is_empty());
    assert_eq!(
        serde_json::to_string(&seated).expect("encode seated panel"),
        SEATED_PANEL
    );

    let panel: CouncilPanel = serde_json::from_str(RECORDED_PANEL).expect("recorded panel");
    assert_eq!(panel.seats, ["member-1", "member-2"]);
    assert_eq!(panel.required, 2);
    assert_eq!(panel.ballots.len(), 1);
    assert_eq!(panel.tally.get("approve").copied(), Some(1));
    assert_eq!(
        serde_json::to_string(&panel).expect("encode panel"),
        RECORDED_PANEL
    );
}
