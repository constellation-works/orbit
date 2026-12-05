//! [ORB-32026] A claimed leaf whose agent an Orbit upgrade refused is
//! released into the owner's readmission episode for its task: the owner
//! counts each such release by claim, and the third with no progress blocks
//! the task under the breaker before any fourth claim, even though the
//! release budget alone would still have returned it to the backlog.

use orbit_core::app::task;
use orbit_types::workflow::{
    AgentBlocker, UPGRADE_PENDING_REQUEUED_EVENT, UPGRADE_READMISSION_EXHAUSTED_EVENT,
};

use super::*;

fn upgrade_refusal() -> String {
    AgentBlocker {
        kind: "orbit_upgrade_admission_refused".into(),
        evidence: "every orbit command was refused".into(),
        requires_os: None,
    }
    .step_failure_message()
}

fn upgrade_releases_spend_the_owners_readmission_episode() {
    let pair = Pair::with_crews(&[Some("sol")]);
    let task = pair.tasks[0].clone();
    let mut claims = Vec::new();
    for release in 1..=3 {
        let drain = pair.run_drain();
        let leaf = pair.running_leaf(&drain, 1);
        assert_eq!(pair.claimed_task(&leaf), task, "release {release}");
        claims.push(
            pair.admission(&leaf)
                .receipt
                .unwrap()
                .claim
                .unwrap()
                .claim_id,
        );
        pair.leaf_fails_at(&leaf, &upgrade_refusal(), Utc::now());
        let pass = pair.pass_over(&drain, json!({"window_expired": true}));
        let expected = if release < 3 { "backlog" } else { "blocked" };
        assert_eq!(
            pair.owner_status(&task),
            expected,
            "release {release}: {pass}"
        );
    }
    let history = task::get_task_history(&pair.wire.owner, &task).unwrap();
    let events = |event: &str| history.iter().filter(|entry| entry.event == event).count();
    assert_eq!(events(UPGRADE_PENDING_REQUEUED_EVENT), 2, "{history:#?}");
    assert_eq!(
        events(UPGRADE_READMISSION_EXHAUSTED_EVENT),
        1,
        "{history:#?}"
    );
    let note = history.last().and_then(|entry| entry.note.clone()).unwrap();
    for claim in &claims {
        assert!(note.contains(claim.as_str()), "{claim} in {note}");
    }
    assert!(note.contains("candidate: "), "{note}");
    assert!(note.contains("orbit task requeue"), "{note}");

    // A later pass starts no fourth leaf for the blocked task.
    let drain = pair.run_drain();
    pair.pass(&drain);
    assert!(
        pair.leaf_runs().len() == 3,
        "no fourth leaf: {:?}",
        pair.leaf_runs()
    );
}

crate::scenario_table!(
    upgrade_readmission_scenarios,
    upgrade_releases_spend_the_owners_readmission_episode
);
