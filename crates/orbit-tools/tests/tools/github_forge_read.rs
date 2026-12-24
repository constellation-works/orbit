//! ORB-34696: a resident cycle could not see a tag, a pull request's draft
//! flag or a branch's required checks without `gh` authentication in its own
//! shell. `github.tag.list`, `github.pr.state` and `github.ref.checks` read
//! them with the host's credential; these pin what each answers.

use orbit_tools::{ToolContext, ToolRegistry};
use serde_json::{Value, json};
use tempfile::TempDir;

/// A `gh` that answers each read these tools make with a canned GitHub reply.
const FAKE_GH: &str = r#"#!/bin/sh
case "$*" in
  "pr view 1044 --repo acme/scribe --json "*)
    echo '{"number":1044,"title":"Draft change","state":"OPEN","isDraft":true,"headRefName":"feat","headRefOid":"abc123","baseRefName":"agent-main","url":"https://github.com/acme/scribe/pull/1044","updatedAt":"2026-12-09T08:00:00Z","mergedAt":null,"mergeStateStatus":"CLEAN","reviewDecision":null}' ;;
  "api repos/acme/scribe/git/matching-refs/tags/v0.4.0")
    echo '[{"ref":"refs/tags/v0.4.0","object":{"sha":"tag111","type":"tag"}},{"ref":"refs/tags/v0.4.0-rc1","object":{"sha":"tag000","type":"commit"}}]' ;;
  "api repos/acme/scribe/git/matching-refs/tags/v0.5.0")
    echo '[]' ;;
  "api repos/acme/scribe/tags?per_page=2")
    echo '[{"name":"v0.4.0","commit":{"sha":"c4"}},{"name":"v0.3.0","commit":{"sha":"c3"}}]' ;;
  "api graphql "*)
    echo '{"data":{"repository":{"ref":{"branchProtectionRule":{"requiredStatusChecks":[{"context":"Check"}]},"target":{"oid":"head9","statusCheckRollup":{"contexts":{"pageInfo":{"hasNextPage":false},"nodes":[{"__typename":"CheckRun","name":"Check","status":"COMPLETED","conclusion":"SUCCESS"},{"__typename":"CheckRun","name":"Test","status":"IN_PROGRESS","conclusion":null},{"__typename":"StatusContext","context":"lint","state":"FAILURE"}]}}}}}}}' ;;
  "api repos/acme/scribe/rules/branches/agent-main?per_page=100")
    echo '[{"type":"required_status_checks","parameters":{"required_status_checks":[{"context":"Test"}]}}]' ;;
  *) echo "fake gh: unsupported: $*" >&2; exit 2 ;;
esac
"#;

fn run(tool: &str, input: Value) -> Result<Value, orbit_common::OrbitError> {
    let fixture = TempDir::new().unwrap();
    let program = fixture.path().join("gh");
    std::fs::write(&program, FAKE_GH).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let context = ToolContext {
        env: orbit_common::EnvSnapshot::from_vars([
            (
                "PATH".to_string(),
                format!("{}:/usr/bin:/bin", fixture.path().display()),
            ),
            ("HOME".to_string(), fixture.path().display().to_string()),
            ("GH_TOKEN".to_string(), "operator-token".to_string()),
        ]),
        ..ToolContext::default()
    };
    // The script is fresh: retry a fork-race ETXTBSY like the shared fixture.
    let mut attempts = 0;
    loop {
        let answer = registry.execute(tool, &context, input.clone());
        match &answer {
            Err(error) if error.to_string().contains("Text file busy") && attempts < 200 => {
                attempts += 1;
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            _ => return answer,
        }
    }
}

#[test]
fn pr_state_reports_the_state_and_draft_flag() {
    let answer = run(
        "github.pr.state",
        json!({"repo": "acme/scribe", "number": 1044}),
    )
    .unwrap();
    assert_eq!(answer["number"], 1044, "{answer}");
    assert_eq!(answer["state"], "OPEN");
    assert_eq!(answer["draft"], true);
    assert_eq!(answer["reported_head_sha"], "abc123");
    assert_eq!(answer["base_branch"], "agent-main");
    assert_eq!(answer["merge_state"], "CLEAN");
}

#[test]
fn tag_list_finds_only_the_exact_named_tag() {
    let found = run(
        "github.tag.list",
        json!({"repo": "acme/scribe", "name": "v0.4.0"}),
    )
    .unwrap();
    assert_eq!(found["found"], true, "{found}");
    assert_eq!(found["count"], 1, "a prefix match is not the tag: {found}");
    assert_eq!(found["tags"][0]["sha"], "tag111");

    let missing = run(
        "github.tag.list",
        json!({"repo": "acme/scribe", "name": "v0.5.0"}),
    )
    .unwrap();
    assert_eq!(missing["found"], false, "{missing}");

    let listed = run(
        "github.tag.list",
        json!({"repo": "acme/scribe", "limit": 2}),
    )
    .unwrap();
    assert_eq!(listed["count"], 2, "{listed}");
    assert_eq!(listed["tags"][0], json!({"name": "v0.4.0", "sha": "c4"}));
}

#[test]
fn tag_list_refuses_a_name_that_would_leave_the_tag_endpoint() {
    for name in ["../../pulls", "v1/../x", "-v1", "v1?x=1"] {
        let error = run(
            "github.tag.list",
            json!({"repo": "acme/scribe", "name": name}),
        )
        .expect_err(name);
        assert!(
            error.to_string().contains("invalid `name`"),
            "{name}: {error}"
        );
    }
}

#[test]
fn ref_checks_joins_classic_and_ruleset_requirements() {
    let answer = run(
        "github.ref.checks",
        json!({"repo": "acme/scribe", "branch": "agent-main"}),
    )
    .unwrap();
    assert_eq!(answer["found"], true, "{answer}");
    assert_eq!(answer["head_sha"], "head9");
    assert_eq!(answer["required_complete"], true);
    assert_eq!(
        answer["required_checks"],
        json!([
            {"name": "Check", "outcome": "passed"},
            {"name": "Test", "outcome": "pending"},
        ])
    );
    // A failing check no rule requires does not fail the verdict.
    assert_eq!(
        answer["other_checks"],
        json!([{"name": "lint", "outcome": "failed"}])
    );
    assert_eq!(answer["outcome"], "pending");
}

#[test]
fn ref_checks_refuses_a_flag_shaped_branch() {
    let error = run(
        "github.ref.checks",
        json!({"repo": "acme/scribe", "branch": "--jq=."}),
    )
    .expect_err("flag-shaped branch");
    assert!(error.to_string().contains("invalid `branch`"), "{error}");
}
