//! [ORB-32026] A claimed leaf whose agent an Orbit upgrade refused is
//! released into the owner's readmission episode for its task: the owner
//! counts each such release by claim, and the third with no progress blocks
//! the task under the breaker before any fourth claim.
//!
//! [ORB-32108] That third release also spends the 2-in-24h claim budget.
//! The episode blocks the task once, keeps the leaf's candidate, and records
//! the budget cutoff on that release alone. After an operator reset those
//! releases do not fill the next window. A stricter hold on a later release
//! still blocks.

use orbit_core::app::task;
use orbit_types::task::CLAIM_CANDIDATE_KEPT_EVENT;
use orbit_types::workflow::{
    AgentBlocker, UPGRADE_PENDING_REQUEUED_EVENT, UPGRADE_READMISSION_EXHAUSTED_EVENT,
    UPGRADE_READMISSION_RESET_EVENT,
};

use super::*;

const KEPT_HEAD: &str = "abc123def456";

const KEPT_BRANCH: &str = "orbit/task";

const TRANSIENT_RELEASE: &str = "[transient_failure] the network dropped";

const ENVIRONMENT_HOLD: &str = "[validation_environment] required validation 'make ci-fast' \
     could not run: python3 lacks tomllib";

fn upgrade_refusal() -> String {
    AgentBlocker {
        kind: "orbit_upgrade_admission_refused".into(),
        evidence: "every orbit command was refused".into(),
        requires_os: None,
    }
    .step_failure_message()
}

/// One claimed release of `task`, optionally with a prepared head the
/// settlement should keep.
fn release_once(pair: &Pair, task: &str, error: &str, keep_head: bool) -> String {
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    assert_eq!(pair.claimed_task(&leaf), task, "{error}");
    if keep_head {
        let mut state = orbit_core::app::run::read_run_state(pair.follower.stored(), &leaf)
            .unwrap()
            .unwrap();
        state.pipeline["prepare_branch"] = json!({
            "head": KEPT_BRANCH,
            "head_sha": KEPT_HEAD,
            "base": "main",
            "base_sha": "b0",
        });
        orbit_core::app::run::write_run_state(pair.follower.stored(), &leaf, &state).unwrap();
    }
    let claim = pair
        .admission(&leaf)
        .receipt
        .unwrap()
        .claim
        .unwrap()
        .claim_id;
    pair.leaf_fails_at(&leaf, error, Utc::now());
    pair.pass_over(&drain, json!({"window_expired": true}));
    claim
}

fn history_events(pair: &Pair, task: &str, event: &str) -> usize {
    task::get_task_history(pair.wire.owner.stored(), task)
        .unwrap()
        .iter()
        .filter(|entry| entry.event == event)
        .count()
}

fn budget_cutoffs(pair: &Pair) -> Vec<String> {
    pair.owner_claims()
        .into_iter()
        .filter(|claim| claim["release"]["budget_exhausted"].as_bool() == Some(true))
        .map(|claim| {
            claim["claim"]["claim_id"]
                .as_str()
                .expect("claim id")
                .to_string()
        })
        .collect()
}

fn upgrade_releases_spend_the_owners_readmission_episode() {
    let pair = Pair::with_crews(&[Some("sol")]);
    let task = pair.tasks[0].clone();
    let mut claims = Vec::new();
    for release in 1..=3 {
        let claim = release_once(&pair, &task, &upgrade_refusal(), release == 3);
        claims.push(claim);
        let expected = if release < 3 { "backlog" } else { "blocked" };
        assert_eq!(pair.owner_status(&task), expected, "release {release}");
    }
    let history = task::get_task_history(pair.wire.owner.stored(), &task).unwrap();
    let events = |event: &str| history.iter().filter(|entry| entry.event == event).count();
    assert_eq!(events(UPGRADE_PENDING_REQUEUED_EVENT), 2, "{history:#?}");
    assert_eq!(
        events(UPGRADE_READMISSION_EXHAUSTED_EVENT),
        1,
        "{history:#?}"
    );
    // The budget is the cutoff on this release, not a second block event.
    assert_eq!(events("claim_release_budget_exhausted"), 0, "{history:#?}");
    assert_eq!(events(CLAIM_CANDIDATE_KEPT_EVENT), 1, "{history:#?}");
    let note = history
        .iter()
        .rev()
        .find(|entry| entry.event == UPGRADE_READMISSION_EXHAUSTED_EVENT)
        .and_then(|entry| entry.note.clone())
        .unwrap();
    for claim in &claims {
        assert!(note.contains(claim.as_str()), "{claim} in {note}");
    }
    assert!(note.contains(KEPT_HEAD), "{note}");
    assert!(note.contains(KEPT_BRANCH), "{note}");
    assert!(note.contains("orbit task requeue"), "{note}");

    let exhausting = pair.owner_claim(claims.last().unwrap());
    assert_eq!(exhausting["claim"]["phase"], "failed", "{exhausting}");
    assert_eq!(
        exhausting["last_event"], UPGRADE_READMISSION_EXHAUSTED_EVENT,
        "{exhausting}"
    );
    assert_eq!(
        exhausting["preserved_candidate"]["candidate"]["head_sha"], KEPT_HEAD,
        "{exhausting}"
    );
    assert_eq!(
        exhausting["preserved_candidate"]["candidate"]["branch"], KEPT_BRANCH,
        "{exhausting}"
    );
    assert_eq!(
        budget_cutoffs(&pair),
        vec![claims[2].clone()],
        "the overlapping release is the only budget cutoff"
    );

    // A later pass starts no fourth leaf for the blocked task.
    let drain = pair.run_drain();
    pair.pass(&drain);
    assert!(
        pair.leaf_runs().len() == 3,
        "no fourth leaf: {:?}",
        pair.leaf_runs()
    );

    task::requeue_task_as_operator(
        pair.wire.owner.run(),
        &task,
        "upgrade settled",
        task::OperatorRequeueDisposition::Resume,
        Some("operator"),
    )
    .expect("operator reset");
    assert_eq!(pair.owner_status(&task), "backlog");
    assert_eq!(
        history_events(&pair, &task, UPGRADE_READMISSION_RESET_EVENT),
        1
    );

    // Releases already spent on the overlapping hold do not fill the new window.
    let transient = release_once(&pair, &task, TRANSIENT_RELEASE, false);
    assert_eq!(
        pair.owner_status(&task),
        "backlog",
        "old releases do not block"
    );
    let settled = pair.owner_claim(&transient);
    assert_eq!(settled["claim"]["phase"], "revoked", "{settled}");
    assert_eq!(settled["last_event"], "claim_released", "{settled}");
    assert_eq!(settled["release"]["class"], "transient", "{settled}");
    assert_ne!(
        settled["release"]["budget_exhausted"].as_bool(),
        Some(true),
        "{settled}"
    );
    assert_eq!(budget_cutoffs(&pair), vec![claims[2].clone()]);

    // An environment failure still blocks at once, without a new cutoff.
    let held = release_once(&pair, &task, ENVIRONMENT_HOLD, false);
    assert_eq!(pair.owner_status(&task), "blocked");
    let held_claim = pair.owner_claim(&held);
    assert_eq!(held_claim["claim"]["phase"], "failed", "{held_claim}");
    assert_eq!(held_claim["last_event"], "claim_failed", "{held_claim}");
    assert_eq!(
        held_claim["release"]["class"], "environment",
        "{held_claim}"
    );
    assert_ne!(
        held_claim["release"]["budget_exhausted"].as_bool(),
        Some(true),
        "{held_claim}"
    );
    assert_eq!(budget_cutoffs(&pair), vec![claims[2].clone()]);
    assert_eq!(
        history_events(&pair, &task, UPGRADE_READMISSION_EXHAUSTED_EVENT),
        1,
        "the episode was accounted once"
    );
}

crate::scenario_table!(
    upgrade_readmission_scenarios,
    upgrade_releases_spend_the_owners_readmission_episode
);
