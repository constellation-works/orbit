//! The shipped task-pilot prompt distinguishes forbidden writes to the
//! managed checkout's Git metadata from tasks that implement or test Orbit's
//! own `git_rebase` behavior, and holds description-level constraints that
//! contradict pinned behavior without fabricating a criterion index.

use serde_yaml::Value;

const TASK_PILOT: &str = include_str!("../assets/activities/task_pilot.yaml");

#[test]
fn task_checkout_git_writes_hold_but_git_rebase_implementation_tests_do_not() {
    let activity: Value = match serde_yaml::from_str(TASK_PILOT) {
        Ok(activity) => activity,
        Err(error) => panic!("valid task-pilot YAML: {error}"),
    };
    let Some(instruction) = activity["spec"]["instruction"].as_str() else {
        panic!("task-pilot instruction");
    };
    let Some((_, rules)) = instruction.split_once("<!-- pilot-feasibility-rules:begin -->") else {
        panic!("start of fingerprinted feasibility rules");
    };
    let Some((rule, _)) = rules.split_once("<!-- pilot-feasibility-rules:end -->") else {
        panic!("end of fingerprinted feasibility rules");
    };

    assert!(rule.contains("**Sandboxed Git metadata writes.**"));
    assert!(rule.contains("`hold: sandboxed_git_metadata`"));
    assert!(rule.contains("`holds_promotion: true`"));
    assert!(rule.contains("managed `.git` mount is read-only"));
    assert!(rule.contains("deterministic"));
    assert!(rule.contains("`sync_base` step owns rebasing"));
    assert!(rule.contains("`git rebase`"));
    assert!(rule.contains("Description: `Rebase onto current agent-main before editing.`"));
    assert!(rule.contains("emit the holding"));
    assert!(rule.contains("Title: `Test Orbit's git_rebase recovery`"));
    assert!(rule.contains("do not emit a holding finding for those references"));
    assert!(!rule.contains("**Tool feasibility.**"));
}

#[test]
fn unmeetable_before_handoff_criteria_warn_with_a_rewrite() {
    let activity: Value = match serde_yaml::from_str(TASK_PILOT) {
        Ok(activity) => activity,
        Err(error) => panic!("valid task-pilot YAML: {error}"),
    };
    let Some(instruction) = activity["spec"]["instruction"].as_str() else {
        panic!("task-pilot instruction");
    };
    let Some(start) = instruction.find("- **Unmeetable before handoff.**") else {
        panic!("unmeetable-before-handoff rule");
    };
    let Some(offset) = instruction[start..].find("- **Contract existence.**") else {
        panic!("next acceptance-criteria rule");
    };
    let rule = instruction[start..start + offset]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");

    assert!(rule.contains("integration branch CI is green after it lands"));
    assert!(rule.contains("required PR checks pass on the repair PR"));
    assert!(rule.contains("operator act"));
    assert!(rule.contains("manual QA under repository UI rules"));
    assert!(rule.contains("`utility_warnings`"));
    assert!(rule.contains("pre-handoff proxy"));
    assert!(rule.contains("the guide's pre-handoff guard or checks"));
    assert!(!rule.contains("agent-main"));
    assert!(!rule.contains("`make ci-guards`"));
}

#[test]
fn stable_tier_hold_defers_to_the_workspace_guide() {
    let activity: Value = match serde_yaml::from_str(TASK_PILOT) {
        Ok(activity) => activity,
        Err(error) => panic!("valid task-pilot YAML: {error}"),
    };
    let Some(instruction) = activity["spec"]["instruction"].as_str() else {
        panic!("task-pilot instruction");
    };
    let Some(start) = instruction.find("Also hold promotion for a breaking change") else {
        panic!("stable-tier hold rule");
    };
    let Some(offset) = instruction[start..].find("- **Unmeetable before handoff.**") else {
        panic!("next acceptance-criteria rule");
    };
    let rule = instruction[start..start + offset]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");

    // The hold applies only where the target workspace's guide defines the
    // rule; Orbit's ARCHITECTURE.md is never named unconditionally.
    assert!(rule.contains("only where the workspace guide defines a stable-tier sign-off rule"));
    assert!(rule.contains(
        "`stable-tier-breaking` tag is held deterministically at admission, not by the pilot"
    ));
    assert!(rule.contains("untagged tasks only"));
    assert!(rule.contains("additive as an exclusion"));
    assert!(rule.contains("naming the guide's stable-tier sign-off rule"));
    assert!(rule.contains("`holds_promotion: true`"));
    assert!(!rule.contains("ARCHITECTURE.md"));
}

#[test]
fn description_level_constraints_hold_without_a_criterion_index() {
    let activity: Value = match serde_yaml::from_str(TASK_PILOT) {
        Ok(activity) => activity,
        Err(error) => panic!("valid task-pilot YAML: {error}"),
    };
    let Some(instruction) = activity["spec"]["instruction"].as_str() else {
        panic!("task-pilot instruction");
    };
    let Some(start) = instruction.find("- **Contract contradiction.**") else {
        panic!("contract-contradiction rule");
    };
    let Some(offset) = instruction[start..].find("- **Rejected named step.**") else {
        panic!("next acceptance-criteria rule");
    };
    let rule = &instruction[start..start + offset];

    // The description-level check: an explicit description constraint against
    // the referenced pinned command and its preservation requirement.
    assert!(rule.contains("description-level constraints"));
    assert!(rule.contains("names a pinned command"));
    assert!(rule.contains("requires preservation"));
    assert!(rule.contains("keeps behavior unchanged"));
    assert!(rule.contains("reads persisted state"));
    assert!(rule.contains("`path:line`"));
    // The holding finding for a constraint with no criterion number.
    assert!(rule.contains("`utility_warnings`"));
    assert!(rule.contains("`holds_promotion: true`"));
    // No fabricated criterion index; the typed per-criterion shape is kept.
    assert!(rule.contains("has no criterion number"));
    assert!(rule.contains("never invent a criterion index"));
    assert!(rule.contains("`contract_conflicts` stays per-criterion"));
    // The ORB-28455 pattern and its expressly-permitted counterpart.
    assert!(rule.contains("`effective config show`"));
    assert!(rule.contains("review-switch state"));
    assert!(rule.contains("may open stored state on demand"));
    // An intended behavior change is not a contradiction; vague constraints
    // never hold without evidence.
    assert!(rule.contains("not an intended"));
    assert!(rule.contains("is the work"));
    assert!(rule.contains("vague or implicit"));

    // The admission representation: per-criterion conflicts stay typed, and a
    // description-level hold travels as a holding utility warning.
    let Some(conflicts) = activity["spec"]["output_schema_json"]["properties"]["tasks"]
        ["items"]["properties"]["contract_conflicts"]
        .as_mapping()
    else {
        panic!("contract_conflicts schema");
    };
    let description = conflicts
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("contract_conflicts description"));
    assert!(description.contains("per-criterion"));
    assert!(description.contains("`utility_warnings`"));
    let Some(items) = conflicts.get("items") else {
        panic!("contract_conflicts items");
    };
    let required = items["required"]
        .as_sequence()
        .unwrap_or_else(|| panic!("contract_conflicts required"));
    assert!(
        required
            .iter()
            .any(|entry| entry.as_str() == Some("criterion"))
    );
    assert!(
        required
            .iter()
            .any(|entry| entry.as_str() == Some("evidence"))
    );
    assert_eq!(
        items["properties"]["criterion"]["minimum"].as_u64(),
        Some(1)
    );
    assert!(items["properties"].get("holds_promotion").is_none());
}
