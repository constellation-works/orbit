//! `orbit.drain.claims` lists every claim by default and selects by `task_id`
//! and `state`, each claim in its unchanged raw rendering. A bad selection is
//! refused rather than widened, and the read's authority is unchanged: it needs
//! the operator capability and an owner checkout, with or without selection.

use orbit_core::app::review::{ObservedClaim, current_claim, recover_claim_as_operator};
use orbit_core::app::task;
use orbit_types::task::TaskStatus;

use super::*;

fn claims_with(
    runtime: &Run,
    capability: McpCapability,
    input: Value,
) -> Result<Value, OrbitError> {
    let session = ToolSessionContext {
        process_machine_id: Some(OWNER.to_string()),
        transport: Some(McpTransport::Local),
        effective_capabilities: BTreeSet::from([capability]),
        ..ToolSessionContext::default()
    };
    orbit_core::test_support::EngineHost::new(runtime).run_tool_with_context(
        "orbit.drain.claims",
        input,
        ToolContext {
            session_context: session,
            ..ToolContext::default()
        },
    )
}

fn operator_claims(pair: &Pair, input: Value) -> Result<Value, OrbitError> {
    claims_with(&pair.wire.owner, McpCapability::Operator, input)
}

fn claim_ids(listed: &Value) -> Vec<String> {
    listed
        .as_array()
        .unwrap_or_else(|| panic!("a claim array: {listed}"))
        .iter()
        .map(|entry| entry["claim"]["claim_id"].as_str().unwrap().to_string())
        .collect()
}

/// Two tasks, one claim each: the first left running, the second revoked by
/// recovery. Returns the running claim's id and task, then the settled
/// claim's.
fn one_active_one_settled(pair: &Pair) -> ((String, String), (String, String)) {
    let drain = pair.run_drain();
    let first = pair.running_leaf(&drain, 2);
    let second = pair.running_leaf(&drain, 2);
    let owner = &pair.wire.owner;
    let ids = |leaf: &str| {
        let claim = pair.owner_claim_for_leaf(leaf);
        (
            claim["claim"]["claim_id"].as_str().unwrap().to_string(),
            claim["claim"]["task_id"].as_str().unwrap().to_string(),
        )
    };
    let (active, settled) = (ids(&first), ids(&second));
    assert_ne!(active.1, settled.1, "the claims sit on two tasks");

    let inspected = current_claim(
        task::resolve_execution_claims(owner.stored()).unwrap(),
        &settled.0,
    )
    .unwrap();
    recover_claim_as_operator(
        owner,
        &settled.0,
        ObservedClaim::inspected("running", &inspected),
        TaskStatus::Blocked,
        "operator",
        "claim selection fixture",
        ("claim-selection", "settle"),
    )
    .expect("the second claim settles");
    (active, settled)
}

#[test]
fn the_listing_selects_by_state_and_task_and_renders_each_claim_unchanged() {
    let pair = Pair::new(2);
    let (active, settled) = one_active_one_settled(&pair);

    let all = operator_claims(&pair, json!({})).unwrap();
    let mut both = vec![active.0.clone(), settled.0.clone()];
    both.sort();
    assert_eq!(claim_ids(&all), both, "no input lists every claim");
    assert_eq!(
        claim_ids(&operator_claims(&pair, json!({"state": "all"})).unwrap()),
        both
    );

    let only_active = operator_claims(&pair, json!({"state": "active"})).unwrap();
    assert_eq!(claim_ids(&only_active), std::slice::from_ref(&active.0));
    let only_settled = operator_claims(&pair, json!({"state": "settled"})).unwrap();
    assert_eq!(claim_ids(&only_settled), std::slice::from_ref(&settled.0));

    let by_task = operator_claims(&pair, json!({"task_id": settled.1})).unwrap();
    assert_eq!(claim_ids(&by_task), std::slice::from_ref(&settled.0));
    let by_active_task = operator_claims(&pair, json!({"task_id": active.1})).unwrap();
    assert_eq!(claim_ids(&by_active_task), std::slice::from_ref(&active.0));

    // The inputs combine: a task whose only claim is settled has no active one.
    let none = operator_claims(&pair, json!({"task_id": settled.1, "state": "active"})).unwrap();
    assert_eq!(claim_ids(&none), Vec::<String>::new());
    let one = operator_claims(&pair, json!({"task_id": settled.1, "state": "settled"})).unwrap();
    assert_eq!(claim_ids(&one), std::slice::from_ref(&settled.0));

    // Selection only narrows: the rendering is the full listing's entry.
    let in_full = all
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["claim"]["claim_id"] == active.0.as_str())
        .unwrap();
    assert_eq!(&only_active.as_array().unwrap()[0], in_full);
}

#[test]
fn an_invalid_selection_is_refused_instead_of_listing_every_claim() {
    let pair = Pair::new(2);
    one_active_one_settled(&pair);

    for input in [
        json!({"state": "bogus"}),
        json!({"state": "ACTIVE"}),
        json!({"state": ""}),
        json!({"state": 1}),
    ] {
        let error = operator_claims(&pair, input.clone())
            .expect_err(&format!("{input} is refused"))
            .to_string();
        assert!(error.contains("invalid"), "{input}: {error}");
        if input["state"]
            .as_str()
            .is_some_and(|state| !state.is_empty())
        {
            assert!(
                error.contains("`active`, `settled` or `all`"),
                "the allowed values are named: {error}"
            );
        }
    }
    for task_id in ["not a task", "ORB-", "orb-1", "ORB-1/../x", "../ORB-1", "1"] {
        let error = operator_claims(&pair, json!({"task_id": task_id}))
            .expect_err(&format!("task_id `{task_id}` is refused"))
            .to_string();
        assert!(error.contains("task_id"), "{task_id}: {error}");
    }
}

#[test]
fn the_listing_keeps_its_capability_and_owner_refusals_with_and_without_selection() {
    let pair = Pair::new(2);
    one_active_one_settled(&pair);

    for input in [
        json!({}),
        json!({"state": "active"}),
        json!({"task_id": "ORB-1"}),
    ] {
        let error = claims_with(&pair.wire.owner, McpCapability::Agent, input.clone())
            .expect_err(&format!("an agent-only caller is refused for {input}"))
            .to_string();
        assert!(error.contains("operator"), "{input}: {error}");

        let error = claims_with(&pair.follower, McpCapability::Operator, input.clone())
            .expect_err(&format!("a replica checkout is refused for {input}"))
            .to_string();
        assert!(
            error.contains("owner"),
            "the owner-workspace refusal for {input}: {error}"
        );
    }
}
