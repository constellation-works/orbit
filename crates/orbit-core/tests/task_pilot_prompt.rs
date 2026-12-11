//! The shipped task-pilot prompt distinguishes forbidden writes to the
//! managed checkout's Git metadata from tasks that implement or test Orbit's
//! own `git_rebase` behavior.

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

    assert!(rule.contains("agent-main CI is green after it lands"));
    assert!(rule.contains("required PR checks pass on the repair PR"));
    assert!(rule.contains("operator act"));
    assert!(rule.contains("manual QA under repository UI rules"));
    assert!(rule.contains("`utility_warnings`"));
    assert!(rule.contains("`make ci-guards`"));
}
