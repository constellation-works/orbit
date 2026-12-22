//! The open pull request's blockers judge a required check pinned to an app
//! by that app's check run, the source every core merge sender relies on: a
//! check of the same name from another app, or a legacy status, never
//! proves it [ORB-38950]. A newer pass of the same check, by name, app,
//! workflow and event, replaces its earlier failure.

use orbit_core::runtime::task_pr_forge::{GhTaskPrForge, PullRequestBlockers, TaskPrForge};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use tempfile::TempDir;

crate::scenario_table!(
    pinned_source,
    a_pinned_check_is_proved_only_by_its_own_app,
    an_unnamed_check_leaves_an_empty_policy_unknown
);

const HEAD: &str = "0dbd8e2000000000000000000000000000000000";

/// The blockers `GhTaskPrForge` reads for an open pull request whose head
/// reports `contexts`, on a base whose classic protection answers
/// `protection` and whose rules are empty.
fn blockers(contexts: Vec<Value>, protection: Option<Value>) -> PullRequestBlockers {
    let scratch = TempDir::new().unwrap();
    let answer = scratch.path().join("pull.json");
    std::fs::write(
        &answer,
        json!({"data":{"repository":{"pullRequest":{
            "state":"OPEN","body":"Delivers ORB-1.","author":{"login":"orbit-bot"},
            "headRefName":"orbit/ORB-1","headRefOid":HEAD,"mergeable":"MERGEABLE",
            "baseRefName":"main",
            "baseRef":{"branchProtectionRule":null,"target":{"oid":"base-tip"}},
            "commits":{"nodes":[{"commit":{"oid":HEAD,"statusCheckRollup":{"contexts":{
                "pageInfo":{"hasNextPage":false},"nodes":contexts
            }}}}]}
        }}}})
        .to_string(),
    )
    .unwrap();
    let protected = scratch.path().join("protection.json");
    let protection_answer = match protection {
        Some(body) => {
            std::fs::write(&protected, body.to_string()).unwrap();
            format!("cat '{}'", protected.display())
        }
        None => "echo 'gh: Branch not protected (HTTP 404)' >&2; exit 1".to_string(),
    };
    let gh = scratch.path().join("gh");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\ncase \"$*\" in\n\
             *graphql*) cat '{}' ;;\n\
             *'/protection'*) {protection_answer} ;;\n\
             *'/rules/branches/'*) echo '[]' ;;\n\
             *) exit 99 ;;\nesac\n",
            answer.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let env = orbit_common::Env::from_vars([
        (
            "PATH".to_string(),
            format!("{}:/usr/bin:/bin", scratch.path().display()),
        ),
        ("HOME".to_string(), scratch.path().display().to_string()),
    ]);
    GhTaskPrForge::new(&env)
        .pull_request_blockers(scratch.path(), 42)
        .unwrap()
        .expect("an open pull request")
}

fn check_run(app: u64, conclusion: &str) -> Value {
    json!({"__typename":"CheckRun","name":"ci","status":"COMPLETED",
        "conclusion":conclusion,"isRequired":false,
        "checkSuite":{"app":{"databaseId":app}}})
}

/// `ci` from app 1 as `workflow` reported it in its own check suite.
fn workflow_run(workflow: u64, suite: u64, started_at: &str, conclusion: &str) -> Value {
    let mut run = check_run(1, conclusion);
    run["startedAt"] = json!(started_at);
    run["checkSuite"]["databaseId"] = json!(suite);
    run["checkSuite"]["workflowRun"] =
        json!({"event":"pull_request","workflow":{"databaseId":workflow}});
    run
}

fn a_pinned_check_is_proved_only_by_its_own_app() {
    // Formation's shape: classic protection pins `ci` to app 1, admins are
    // not enforced, so GitHub flags nothing required to an admin token.
    let pinned = json!({"required_status_checks":{"strict":false,
        "checks":[{"context":"ci","app_id":1}],"contexts":["ci"]},
        "enforce_admins":{"enabled":false}});
    let failed = || workflow_run(7, 1, "2026-12-19T05:13:00Z", "FAILURE");
    let newer = |workflow, conclusion| {
        let newest = workflow_run(workflow, 2, "2026-12-19T05:19:00Z", conclusion);
        vec![failed(), newest]
    };
    let mut other_event = newer(7, "SUCCESS");
    other_event[1]["checkSuite"]["workflowRun"]["event"] = json!("push");
    let rows = [
        ("another app", vec![check_run(2, "SUCCESS")], false),
        (
            "a legacy status",
            vec![json!({"__typename":"StatusContext","context":"ci",
                "state":"SUCCESS","isRequired":false})],
            false,
        ),
        (
            "another app beside a failing own run",
            vec![check_run(2, "SUCCESS"), check_run(1, "FAILURE")],
            false,
        ),
        ("its own app", vec![check_run(1, "SUCCESS")], true),
        ("a newer pass of its failure", newer(7, "SUCCESS"), true),
        ("a newer skip of its failure", newer(7, "SKIPPED"), false),
        ("another workflow's newer pass", newer(8, "SUCCESS"), false),
        ("another event's newer pass", other_event, false),
    ];
    for (case, contexts, proved) in rows {
        let blockers = blockers(contexts, Some(pinned.clone()));
        assert_eq!(blockers.requires_status_checks, Some(true), "{case}");
        assert_eq!(
            blockers
                .passed_required_checks
                .iter()
                .any(|name| name == "ci"),
            proved,
            "{case}: {blockers:?}"
        );
        if !proved {
            assert!(
                blockers
                    .unreported_required_checks
                    .iter()
                    .any(|name| name == "ci")
                    || blockers
                        .failed_required_checks
                        .iter()
                        .any(|name| name == "ci"),
                "{case}: the pinned check still blocks: {blockers:?}"
            );
        }
    }
}

fn an_unnamed_check_leaves_an_empty_policy_unknown() {
    // No policy anywhere: every reported check is held, and one without a
    // name cannot be, so the requirement is unknown rather than dropped.
    let blockers = blockers(
        vec![
            check_run(1, "SUCCESS"),
            json!({"__typename":"StatusContext","state":"FAILURE","isRequired":false}),
        ],
        None,
    );
    assert_eq!(blockers.requires_status_checks, None, "{blockers:?}");
}
