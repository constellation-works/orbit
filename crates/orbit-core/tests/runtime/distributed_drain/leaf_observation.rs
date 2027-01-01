//! A follower's report of a live claimed leaf, read back through the owner's
//! own attention: a leaf stalled on its memory limit, and one that outlived
//! its claim's reservation.

use chrono::{DateTime, TimeDelta};
use orbit_core::test_support::report_live_claimed_leaves;

use super::*;
use crate::attention_observation::expire_claim;

const OBSERVE: &str = "orbit.drain.claim.observe";

/// The owner's operator attention items of `kind`.
fn owner_attention(pair: &Pair, kind: &str) -> Vec<Value> {
    attention(&pair.wire.owner, kind)
}

fn attention(rt: &Run, kind: &str) -> Vec<Value> {
    let operator = ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    };
    let answer = orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
        rt,
        "orbit.attention",
        json!({"kind": [kind]}),
        None,
        None,
        orbit_core::adapter::command::ToolEntryPoint::Mcp,
        operator,
    )
    .expect("attention")
    .value;
    assert_eq!(answer["degraded"], json!([]), "{answer:#}");
    answer["items"].as_array().unwrap().clone()
}

/// Record on the follower what the leaf's worker observes of its scope.
fn observe_on_follower(pair: &Pair, leaf: &str, since: Option<DateTime<Utc>>) {
    let workspace = pair.follower.base().workspace_id().unwrap();
    pair.follower
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            tx.run_memory_pressure()
                .observe(&workspace, leaf, since, Utc::now())
        })
        .unwrap();
}

fn claim_id(pair: &Pair, leaf: &str) -> String {
    pair.admission(leaf)
        .receipt
        .and_then(|receipt| receipt.claim)
        .unwrap()
        .claim_id
}

fn the_owner_reports_a_claimed_leaf_stalled_on_another_host_until_it_clears() {
    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let now = Utc::now();

    // Nothing is wrong, so nothing is sent.
    report_live_claimed_leaves(&pair.follower, now);
    assert!(pair.wire.calls(OBSERVE).is_empty());

    observe_on_follower(&pair, &leaf, Some(now - TimeDelta::minutes(25)));
    report_live_claimed_leaves(&pair.follower, now);
    let items = owner_attention(&pair, "run_stuck");
    assert_eq!(items.len(), 1, "{items:#?}");
    let item = &items[0];
    assert_eq!(item["detail"]["cause"], "memory_pressure", "{item:#}");
    assert_eq!(item["refs"]["run_id"], leaf, "{item:#}");
    assert_eq!(
        item["refs"]["task_id"],
        pair.claimed_task(&leaf),
        "{item:#}"
    );
    assert_eq!(item["host"]["machine_id"], FOLLOWER, "{item:#}");
    let reason = item["reason"].as_str().unwrap();
    assert!(
        reason.contains(&leaf) && reason.contains("memory limit for 25 minutes"),
        "{reason}"
    );
    let next = &item["next"];
    assert_eq!(next["tool"], "orbit.run", "{item:#}");
    assert!(
        next["input"]["workspace"]
            .as_str()
            .unwrap()
            .starts_with(&format!("{FOLLOWER}/")),
        "the run is inspected where it runs: {item:#}"
    );

    // The follower's own item has the same identity, so a read of both hosts
    // lists it once. A replica shares its owner's workspace id; the fixture
    // derives one per checkout path, so the owner's is supplied here.
    let own = attention(&pair.follower, "run_stuck");
    assert_eq!(own.len(), 1, "{own:#?}");
    assert_eq!(
        orbit_common::governance::attention::cursor::attention_item_id(
            orbit_types::tool::AttentionKind::RunStuck,
            own[0]["host"]["machine_id"].as_str().unwrap(),
            item["workspace"]["id"].as_str().unwrap(),
            &own[0]["refs"],
        ),
        item["id"].as_str().unwrap(),
        "{own:#?}"
    );

    // Repeated on its interval, not on every tick.
    report_live_claimed_leaves(&pair.follower, now + TimeDelta::minutes(1));
    assert_eq!(pair.wire.calls(OBSERVE).len(), 1);

    // Pressure ended: one report clears it, and then the follower is quiet.
    observe_on_follower(&pair, &leaf, None);
    report_live_claimed_leaves(&pair.follower, now + TimeDelta::minutes(5));
    assert!(owner_attention(&pair, "run_stuck").is_empty());
    report_live_claimed_leaves(&pair.follower, now + TimeDelta::minutes(10));
    assert_eq!(pair.wire.calls(OBSERVE).len(), 2);
}

fn a_settled_claim_no_longer_reports_its_leafs_stall() {
    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    observe_on_follower(&pair, &leaf, Some(Utc::now() - TimeDelta::minutes(25)));
    report_live_claimed_leaves(&pair.follower, Utc::now());
    assert_eq!(owner_attention(&pair, "run_stuck").len(), 1);

    pair.leaf_hands_off(&leaf);
    orbit_core::test_support::deliver_recorded_pull_settlements(&pair.follower);
    assert!(owner_attention(&pair, "run_stuck").is_empty());
}

fn an_expired_claim_whose_remote_leaf_is_alive_suggests_inspecting_it_first() {
    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let claim = claim_id(&pair, &leaf);
    expire_claim(&pair.wire.owner, &claim);

    // Without a word from the follower the owner cannot know.
    let items = owner_attention(&pair, "claim_stale");
    assert_eq!(items[0]["next"]["tool"], "orbit.task.recover", "{items:#?}");

    // The follower's sweep speaks up once the reservation it holds runs out.
    report_live_claimed_leaves(&pair.follower, Utc::now() + TimeDelta::days(30));
    assert_eq!(pair.wire.calls(OBSERVE).len(), 1);
    let items = owner_attention(&pair, "claim_stale");
    assert_eq!(items.len(), 1, "{items:#?}");
    assert_eq!(items[0]["next"]["tool"], "orbit.run", "{items:#?}");
    assert_eq!(items[0]["next"]["input"]["id"], leaf, "{items:#?}");
    assert_eq!(items[0]["detail"]["run_alive"], true, "{items:#?}");
    assert!(
        owner_attention(&pair, "run_stuck").is_empty(),
        "alive is not stalled"
    );
}

fn only_the_machine_running_the_leaf_may_report_on_it() {
    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let claim = claim_id(&pair, &leaf);
    let report = json!({
        "claim_id": claim,
        "run_id": leaf,
        "memory_stalled_since": Utc::now() - TimeDelta::minutes(25),
    });

    let other = pair.another_host("hm_other");
    let refused = other.wire.call("", OBSERVE, report.clone()).unwrap_err();
    assert!(
        refused.to_string().contains("not_executing_host"),
        "{refused}"
    );
    let mut wrong_run = report;
    wrong_run["run_id"] = json!("jrun-other");
    pair.wire.call("", OBSERVE, wrong_run).unwrap_err();
    assert!(owner_attention(&pair, "run_stuck").is_empty());
}

fn an_unreachable_owner_costs_the_leaf_nothing_and_is_retried() {
    let pair = Pair::new(1);
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let now = Utc::now();
    observe_on_follower(&pair, &leaf, Some(now - TimeDelta::minutes(25)));
    let before = pair.admission(&leaf);

    *pair.wire.unreachable.lock().unwrap() = true;
    report_live_claimed_leaves(&pair.follower, now);
    assert_eq!(pair.admission(&leaf), before);
    assert!(owner_attention(&pair, "run_stuck").is_empty());

    *pair.wire.unreachable.lock().unwrap() = false;
    report_live_claimed_leaves(&pair.follower, now + TimeDelta::minutes(5));
    assert_eq!(owner_attention(&pair, "run_stuck").len(), 1);
}

fn missing_or_blank_inputs_are_refused_with_sweep_clock_hint() {
    let pair = Pair::new(0);
    let hint = orbit_common::governance::drain::CLAIM_OBSERVE_SWEEP_CLOCK_HINT;
    for (input, missing) in [
        (json!({}), "claim_id"),
        (json!({"claim_id": "clm-1"}), "run_id"),
        (json!({"claim_id": "   ", "run_id": "jrun-1"}), "claim_id"),
        (json!({"claim_id": "clm-1", "run_id": ""}), "run_id"),
    ] {
        let error = pair.wire.call("", OBSERVE, input.clone()).unwrap_err();
        let message = match &error {
            OrbitError::InvalidInput(message) => message,
            other => panic!("expected invalid input for {input}, got {other:?}"),
        };
        assert!(
            message.contains(&format!("missing `{missing}`")) && message.contains(hint),
            "unexpected refusal for {input}: {message}"
        );
    }
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    leaf_observation_scenarios,
    the_owner_reports_a_claimed_leaf_stalled_on_another_host_until_it_clears,
    a_settled_claim_no_longer_reports_its_leafs_stall,
    an_expired_claim_whose_remote_leaf_is_alive_suggests_inspecting_it_first,
    only_the_machine_running_the_leaf_may_report_on_it,
    an_unreachable_owner_costs_the_leaf_nothing_and_is_retried,
    missing_or_blank_inputs_are_refused_with_sweep_clock_hint,
);
