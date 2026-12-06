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
    let Some(start) = instruction.find("- **Sandboxed Git metadata writes.**") else {
        panic!("Git metadata rule");
    };
    let Some(offset) = instruction[start..].find("- **Tool feasibility.**") else {
        panic!("next acceptance-criteria rule");
    };
    let end = start + offset;
    let rule = &instruction[start..end];

    assert!(rule.contains("`holds_promotion: true`"));
    assert!(rule.contains("managed `.git` mount is read-only"));
    assert!(rule.contains("deterministic"));
    assert!(rule.contains("`sync_base` step owns rebasing"));
    assert!(rule.contains("`git rebase`"));
    assert!(rule.contains("Description: `Rebase onto current agent-main before editing.`"));
    assert!(rule.contains("emit the holding"));
    assert!(rule.contains("Title: `Test Orbit's git_rebase recovery`"));
    assert!(rule.contains("do not emit a holding finding for those references"));
}
