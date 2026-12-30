//! The forge's live PR blocker read needs the commit's check history when the
//! PR rollup still shows a skipped job.

#![cfg(unix)]

use orbit_common::Env;
use orbit_runtime::host::forge::{GhTaskPrForge, PullRequestBlockers, TaskPrForge};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;

const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

const OTHER_HEAD: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

const CHECK: &str = "CI (macOS)";

const WORKFLOW: &str = ".github/workflows/ci.yml";

const APP: u64 = 15368;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn rollup_run(name: &str, conclusion: &str, required: bool) -> Value {
    json!({
        "__typename": "CheckRun", "databaseId": 101, "name": name, "status": "COMPLETED",
        "conclusion": conclusion, "isRequired": required,
        "checkSuite": {"app": {"databaseId": APP}},
    })
}

fn rest_run(id: u64, status: &str, conclusion: Option<&str>) -> Value {
    json!({
        "id": id, "name": CHECK, "status": status, "conclusion": conclusion, "head_sha": HEAD,
        "started_at": format!("2026-12-30T03:{id:02}:00Z", id = id - 100),
        "app": {"id": APP}, "check_suite": {"id": id + 100},
    })
}

fn workflow(id: u64, path: &str) -> Value {
    json!({
        "id": id + 200, "workflow_id": 901, "check_suite_id": id + 100, "head_sha": HEAD,
        "path": path,
    })
}

fn skipped() -> Value {
    rest_run(101, "completed", Some("skipped"))
}

fn success() -> Value {
    rest_run(102, "completed", Some("success"))
}

fn read_blockers(
    contexts: Vec<Value>,
    checks: Vec<Value>,
    workflows: Vec<Value>,
) -> TestResult<(PullRequestBlockers, String)> {
    let scratch = tempfile::tempdir()?;
    let dir = scratch.path();
    let pull = json!({
        "data": {"repository": {"pullRequest": {
            "state":"OPEN", "author":{"login":"orbit-bot"},
            "headRefName":"trial", "headRefOid":HEAD,
            "baseRefName":"agent-main", "isDraft":false, "mergeable":"MERGEABLE",
            "baseRef": {
                "target":{"oid":OTHER_HEAD}, "branchProtectionRule":{"requiredStatusChecks":[
                    {"context":CHECK,"app":{"databaseId":APP}},
                ]},
            },
            "commits":{"nodes":[{"commit":{"oid":HEAD,"statusCheckRollup":{"contexts":{
                "pageInfo":{"hasNextPage":false},"nodes":contexts
            }}}}]},
        }}},
    });
    let classic = json!({"required_status_checks":{"strict":false,"contexts":[],"checks":[]}});
    for (file, value) in [
        ("rollup.json", pull),
        ("classic.json", classic),
        (
            "checks.json",
            json!({"total_count":checks.len(),"check_runs":checks}),
        ),
        (
            "runs.json",
            json!({"total_count":workflows.len(),"workflow_runs":workflows}),
        ),
    ] {
        fs::write(dir.join(file), value.to_string())?;
    }
    let gh = dir.join("gh");
    fs::write(
        &gh,
        format!(
            r#"#!/bin/sh
printf '%s\n' "$2" >> calls
case "$2" in
  graphql) cat rollup.json ;;
  */branches/agent-main/protection) cat classic.json ;;
  */rules/branches/agent-main\?per_page=100) printf '[]\n' ;;
  */commits/{HEAD}/check-runs\?filter=all\&per_page=100) cat checks.json ;;
  */actions/runs\?head_sha={HEAD}\&per_page=100) cat runs.json ;;
  *) exit 1 ;;
esac
"#,
        ),
    )?;
    fs::set_permissions(gh, fs::Permissions::from_mode(0o755))?;
    let path = format!("{}:/bin:/usr/bin", dir.display());
    let env = Env::from_vars([("PATH", path.as_str())]);
    let blockers = GhTaskPrForge::new(&env)
        .pull_request_blockers(dir, 42)?
        .ok_or("fixture pull request blockers are missing")?;
    let calls = fs::read_to_string(dir.join("calls"))?;
    Ok((blockers, calls))
}

fn read_skipped(
    checks: Vec<Value>,
    workflows: Vec<Value>,
) -> TestResult<(PullRequestBlockers, String)> {
    read_blockers(vec![rollup_run(CHECK, "SKIPPED", true)], checks, workflows)
}

#[test]
fn later_same_workflow_success_supersedes_the_required_skip() -> TestResult {
    let (blockers, calls) = read_skipped(
        vec![skipped(), success()],
        vec![workflow(101, WORKFLOW), workflow(102, WORKFLOW)],
    )?;
    assert_eq!(blockers.passed_required_checks, [CHECK]);
    assert!(blockers.inconclusive_required_checks.is_empty());
    assert!(blockers.pending_required_checks.is_empty());
    assert_eq!(calls.matches("/check-runs?").count(), 1);
    assert_eq!(calls.matches("/actions/runs?").count(), 1);

    let (explicit_pass, _) =
        read_blockers(vec![rollup_run(CHECK, "SUCCESS", true)], vec![], vec![])?;
    assert_eq!(blockers, explicit_pass);
    Ok(())
}

#[test]
fn only_or_newest_inconclusive_check_stays_inconclusive() -> TestResult {
    for conclusion in ["skipped", "neutral"] {
        let (only, calls) = read_blockers(
            vec![rollup_run(CHECK, &conclusion.to_ascii_uppercase(), true)],
            vec![rest_run(101, "completed", Some(conclusion))],
            vec![workflow(101, WORKFLOW)],
        )?;
        assert_eq!(only.inconclusive_required_checks, [CHECK]);
        assert_eq!(calls.matches("/check-runs?").count(), 1);
        assert!(!calls.contains("/actions/runs?"));
        let newest = rest_run(103, "completed", Some(conclusion));
        let (blockers, _) = read_skipped(
            vec![newest, success(), skipped()],
            vec![
                workflow(101, WORKFLOW),
                workflow(102, WORKFLOW),
                workflow(103, WORKFLOW),
            ],
        )?;
        assert_eq!(blockers.inconclusive_required_checks, [CHECK]);
    }
    Ok(())
}

#[test]
fn failed_or_unfinished_same_check_preserves_the_blocker() -> TestResult {
    for (status, conclusion) in [
        ("completed", Some("failure")),
        ("completed", Some("cancelled")),
        ("completed", Some("timed_out")),
        ("queued", None),
        ("in_progress", None),
    ] {
        for id in [100, 103] {
            let mut blocking = rest_run(id, status, conclusion);
            if conclusion.is_none() {
                blocking["started_at"] = Value::Null;
            }
            let (blockers, _) = read_skipped(
                vec![success(), skipped(), blocking],
                vec![
                    workflow(101, WORKFLOW),
                    workflow(102, WORKFLOW),
                    workflow(id, WORKFLOW),
                ],
            )?;
            assert_eq!(blockers.inconclusive_required_checks, [CHECK]);
        }
    }
    Ok(())
}

#[test]
fn a_success_on_another_head_or_from_another_app_keeps_the_skip() -> TestResult {
    for (field, replacement) in [
        ("head_sha", json!(OTHER_HEAD)),
        ("app", json!({"id":APP + 1})),
    ] {
        let mut other = success();
        other[field] = replacement;
        let (blockers, _) = read_skipped(
            vec![other, skipped()],
            vec![workflow(101, WORKFLOW), workflow(102, WORKFLOW)],
        )?;
        assert_eq!(blockers.inconclusive_required_checks, [CHECK]);
    }
    Ok(())
}

#[test]
fn a_same_name_success_needs_readable_proof_of_the_same_workflow_file() -> TestResult {
    for workflows in [
        vec![
            workflow(101, WORKFLOW),
            workflow(102, ".github/workflows/other.yml"),
        ],
        vec![workflow(101, WORKFLOW)],
        vec![],
    ] {
        let (blockers, _) = read_skipped(vec![success(), skipped()], workflows)?;
        assert_eq!(blockers.inconclusive_required_checks, [CHECK]);
    }
    Ok(())
}

#[test]
fn explicit_success_and_optional_skips_make_no_history_reads() -> TestResult {
    let (blockers, calls) = read_blockers(
        vec![
            rollup_run(CHECK, "SUCCESS", true),
            rollup_run("optional", "SKIPPED", false),
        ],
        vec![],
        vec![],
    )?;
    assert_eq!(blockers.passed_required_checks, [CHECK]);
    assert!(blockers.inconclusive_required_checks.is_empty());
    assert!(!calls.contains("/check-runs?"));
    assert!(!calls.contains("/actions/runs?"));
    Ok(())
}
