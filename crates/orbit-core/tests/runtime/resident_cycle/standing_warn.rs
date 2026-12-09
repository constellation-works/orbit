//! ORB-34181: a warn or blocked reason a resident restated for three
//! consecutive checkpoints with no change was repeated all night while nobody
//! acted. The brief now names it for escalation once, records the escalation
//! so it is not repeated, and leaves a warn about a pull request that already
//! has an open landing-stop request to that request.

use orbit_core::app::task::{self, AgentDecisionRaise, LANDING_STOP_DECISION_TAG, TaskAddParams};
use orbit_types::task::AgentDecisionOptionInput;

use super::*;

const ASK: &str = "Merge #13627";

/// A mandate with an empty watch list.
fn mandate(fx: &Fixture) -> String {
    let id = fx.add_task(TaskAddParams {
        title: "[orchestration]: keep the workspace healthy - sol".into(),
        tags: vec!["resident".into()],
        ..Default::default()
    });
    fx.update_task(
        &id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                json!({
                    "schema": "resident.mandate/v1",
                    "goal": "Keep the workspace's delivery moving",
                    "exit_criteria": ["The operator ends the mandate"],
                    "workspaces": [fx.runtime.workspace_id().unwrap()],
                    "crew": "sol",
                    "cadence": {"floor_minutes": 5, "heartbeat_minutes": 20}
                })
                .to_string(),
            )],
            ..Default::default()
        },
    );
    id
}

/// One cycle number `index`: `act` runs as the cycle's agent, then the
/// checkpoint carries `entries` as `(kind, subject, ref)` actions. Returns the
/// brief's `standing_warns`.
fn cycle_with(
    fx: &Fixture,
    mandate: &str,
    index: i64,
    entries: &[(&str, &str, &str)],
    act: impl FnOnce(),
) -> Value {
    // A heartbeat alone is skipped by core; an operator comment is a wake.
    fx.update_task(
        mandate,
        TaskUpdateParams {
            comment: Some(format!("Operator note {index}.")),
            ..Default::default()
        },
    );
    let run = fx.cycle_run(mandate, &format!("standing-warn-{index}"));
    let brief = fx.begin_cycle(&run, Utc::now() + Duration::hours(3 * index));
    fx.as_cycle_agent(&run, act);
    assert_eq!(brief["cycle_count"], 1, "{brief}");
    let prefix = brief["action_key_prefix"].as_str().unwrap().to_string();
    let actions: Vec<Value> = entries
        .iter()
        .enumerate()
        .map(|(position, (kind, subject, reference))| {
            json!({"key": format!("{prefix}{}", position + 1), "kind": kind,
                   "subject": subject, "result": "ok", "ref": reference})
        })
        .collect();
    fx.write_checkpoint(
        &brief,
        &run,
        json!({"actions": actions, "outcome": "progress"}),
    );
    fx.finish_cycle(&run);
    brief["standing_warns"].clone()
}

fn cycle(fx: &Fixture, mandate: &str, index: i64, entries: &[(&str, &str, &str)]) -> Value {
    cycle_with(fx, mandate, index, entries, || {})
}

fn only(standing: &Value) -> &Value {
    let list = standing.as_array().unwrap();
    assert_eq!(list.len(), 1, "{standing}");
    &list[0]
}

fn warn_key(mandate: &str) -> String {
    format!(
        "{}warn:pr-13627",
        orbit_types::record::resident_notice_key_prefix(mandate)
    )
}

#[test]
fn a_warn_restated_for_three_checkpoints_escalates_once() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::standing_warn::a_warn_restated_for_three_checkpoints_escalates_once",
    ) {
        return;
    }
    let fx = fixture();
    let mandate = mandate(&fx);
    let key = warn_key(&mandate);
    let warn = ("warn", key.as_str(), ASK);

    assert_eq!(cycle(&fx, &mandate, 1, &[warn]), json!([]));
    let second = cycle(&fx, &mandate, 2, &[warn]);
    assert_eq!(only(&second)["state"], "restated");
    assert_eq!(only(&second)["restated_checkpoints"], 1);
    let third = cycle(&fx, &mandate, 3, &[warn]);
    assert_eq!(only(&third)["state"], "restated");
    assert_eq!(only(&third)["restated_checkpoints"], 2);

    // Three checkpoints in a row carry it: this cycle escalates, and records it.
    let fourth = cycle(
        &fx,
        &mandate,
        4,
        &[warn, ("warn-escalation", key.as_str(), "DR-example")],
    );
    assert_eq!(only(&fourth)["state"], "escalate", "{fourth}");
    assert_eq!(only(&fourth)["restated_checkpoints"], 3);

    // The escalation is recorded: later cycles are told not to repeat it.
    for index in 5..=6 {
        let later = cycle(&fx, &mandate, index, &[warn]);
        assert_eq!(only(&later)["state"], "escalated", "{later}");
    }

    // A reworded ask is a new ask and counts from one again.
    let reworded = ("warn", key.as_str(), "Merge #13627 after the rerun");
    cycle(&fx, &mandate, 7, &[reworded]);
    let after = cycle(&fx, &mandate, 8, &[reworded]);
    assert_eq!(only(&after)["state"], "restated", "{after}");
    assert_eq!(only(&after)["restated_checkpoints"], 1);
}

#[test]
fn a_blocked_reason_counts_and_a_gap_resets_the_count() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::standing_warn::a_blocked_reason_counts_and_a_gap_resets_the_count",
    ) {
        return;
    }
    let fx = fixture();
    let mandate = mandate(&fx);
    let blocked = ("blocked", "ORB-33994", "still blocked on umbrella regen");

    cycle(&fx, &mandate, 1, &[blocked]);
    cycle(&fx, &mandate, 2, &[blocked]);
    cycle(&fx, &mandate, 3, &[blocked]);
    let fourth = cycle(&fx, &mandate, 4, &[]);
    assert_eq!(only(&fourth)["kind"], "blocked", "{fourth}");
    assert_eq!(only(&fourth)["state"], "escalate", "{fourth}");

    // The cycle that carried nothing ended the run: it is not standing now.
    assert_eq!(cycle(&fx, &mandate, 5, &[blocked]), json!([]));
    let again = cycle(&fx, &mandate, 6, &[blocked]);
    assert_eq!(only(&again)["restated_checkpoints"], 1, "{again}");
}

#[test]
fn a_warn_about_a_pull_request_with_a_landing_stop_request_is_covered_by_it() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::standing_warn::a_warn_about_a_pull_request_with_a_landing_stop_request_is_covered_by_it",
    ) {
        return;
    }
    let fx = fixture();
    let mandate = mandate(&fx);
    let key = warn_key(&mandate);
    let warn = ("warn", key.as_str(), ASK);

    // Core's landing stop holder for pull request #13627, with its request.
    let holder = fx.add_task(TaskAddParams {
        title: "Landing stop: pull request #13627".into(),
        description: "Required checks failed.\n\nStop identity: ORB-34000 #13627 c9f97721".into(),
        tags: vec![LANDING_STOP_DECISION_TAG.into()],
        crew: Some("dk".into()),
        ..Default::default()
    });
    let request = task::raise_agent_decision_request(
        &fx.runtime,
        AgentDecisionRaise {
            task_id: holder.clone(),
            question: "Pull request #13627 failed its checks. What now?".into(),
            options: vec![
                AgentDecisionOptionInput {
                    label: "Discard".into(),
                    consequence: "Run the task again.".into(),
                    risk_tier: None,
                    recommended: true,
                },
                AgentDecisionOptionInput {
                    label: "Leave it".into(),
                    consequence: "Nothing changes.".into(),
                    risk_tier: None,
                    recommended: false,
                },
            ],
            topic: None,
            filer: "owner-landing".into(),
        },
    )
    .unwrap()
    .request
    .id;

    let post = || {
        fx.agent_call(
            "orbit.notice.post",
            json!({
                "kind": "warn",
                "title": ASK,
                "dedupe_key": key,
                "evidence": [{"type": "pull_request", "value": "#13627"}],
            }),
        )
        .unwrap();
    };
    cycle_with(&fx, &mandate, 1, &[warn], post);
    cycle(&fx, &mandate, 2, &[warn]);
    cycle(&fx, &mandate, 3, &[warn]);

    // Restated enough to escalate, but the request already asks: cite it.
    let fourth = cycle(&fx, &mandate, 4, &[warn]);
    let entry = only(&fourth);
    assert_eq!(entry["state"], "covered", "{fourth}");
    assert_eq!(entry["detail"]["landing_stop_request"], request.as_str());
    assert_eq!(entry["detail"]["holder"], holder.as_str());
}
