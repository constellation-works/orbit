//! A required check's conclusion decides which blocker bucket reports it, and
//! whether it counts as an explicit success [ORB-34907].

use serde_json::{Value, json};

use crate::host::forge::pull_request_blockers_from_json;

fn pull(contexts: Vec<Value>) -> Value {
    json!({
        "headRefOid": "abc",
        "headRefName": "orbit/ORB-1-abc",
        "author": {"login": "orbit-bot"},
        "mergeable": "MERGEABLE",
        "commits": {"nodes": [{"commit": {
            "oid": "abc",
            "statusCheckRollup": {"contexts": {
                "pageInfo": {"hasNextPage": false},
                "nodes": contexts,
            }},
        }}]},
    })
}

fn run(name: &str, status: &str, conclusion: &str) -> Value {
    json!({"name": name, "status": status, "conclusion": conclusion, "isRequired": true})
}

#[test]
fn skipped_and_neutral_required_checks_pass_branch_protection_without_an_explicit_success() {
    let blockers = pull_request_blockers_from_json(
        7,
        &pull(vec![
            run("linux", "COMPLETED", "SUCCESS"),
            run("macos", "COMPLETED", "SKIPPED"),
            run("windows", "COMPLETED", "NEUTRAL"),
            json!({"context": "status", "state": "SUCCESS", "isRequired": true}),
            run("queued", "QUEUED", ""),
            run("broken", "COMPLETED", "FAILURE"),
        ]),
    )
    .unwrap();
    assert_eq!(
        blockers.passed_required_checks,
        ["linux", "macos", "windows", "status"]
    );
    assert_eq!(blockers.inconclusive_required_checks, ["macos", "windows"]);
    assert_eq!(blockers.pending_required_checks, ["queued"]);
    assert_eq!(blockers.failed_required_checks, ["broken"]);
}
