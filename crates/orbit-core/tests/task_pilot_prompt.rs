//! Structural guards on the shipped task-pilot activity. Instruction wording is
//! not pinned here: holding behavior is exercised through the pilot's apply
//! path under `runtime/task_pilot/`.

use serde_yaml::Value;

const TASK_PILOT: &str = include_str!("../assets/activities/task_pilot.yaml");

const FEASIBILITY_BEGIN: &str = "<!-- pilot-feasibility-rules:begin -->";

const FEASIBILITY_END: &str = "<!-- pilot-feasibility-rules:end -->";

fn task_pilot() -> Value {
    serde_yaml::from_str(TASK_PILOT)
        .unwrap_or_else(|error| panic!("valid task-pilot YAML: {error}"))
}

#[test]
fn feasibility_rules_keep_the_markers_the_digest_reads() {
    let activity = task_pilot();
    let Some(instruction) = activity["spec"]["instruction"].as_str() else {
        panic!("task-pilot instruction");
    };
    let Some((_, after_begin)) = instruction.split_once(FEASIBILITY_BEGIN) else {
        panic!(
            "the feasibility-rules digest (app/task/pilot/feasibility.rs) hashes the text between the begin and end markers; without the begin marker the digest is empty and no stored assessment counts as current"
        );
    };
    assert!(
        after_begin.contains(FEASIBILITY_END),
        "the feasibility-rules digest (app/task/pilot/feasibility.rs) hashes the text between the begin and end markers; without the end marker the digest is empty and no stored assessment counts as current"
    );
}

/// `contract_conflicts` stays per criterion: each entry names a 1-based
/// criterion and its evidence. A description-level hold names no criterion,
/// so it cannot be filed as a conflict with a `holds_promotion` field.
#[test]
fn contract_conflicts_schema_is_per_criterion_with_no_holds_promotion_field() {
    let activity = task_pilot();
    let Some(conflicts) = activity["spec"]["output_schema_json"]["properties"]["tasks"]["items"]
        ["properties"]["contract_conflicts"]
        .as_mapping()
    else {
        panic!("contract_conflicts schema");
    };
    let Some(items) = conflicts.get("items") else {
        panic!("contract_conflicts items");
    };
    let required = items["required"]
        .as_sequence()
        .unwrap_or_else(|| panic!("contract_conflicts required"));
    for field in ["criterion", "evidence"] {
        assert!(
            required.iter().any(|entry| entry.as_str() == Some(field)),
            "a contract conflict must require `{field}`: conflicts are per criterion"
        );
    }
    assert_eq!(
        items["properties"]["criterion"]["minimum"].as_u64(),
        Some(1),
        "criterion numbers are 1-based, so a conflict cannot name a nonexistent criterion"
    );
    assert!(
        items["properties"].get("holds_promotion").is_none(),
        "a description-level hold has no criterion and must not be a holds_promotion field on a contract conflict"
    );
}
