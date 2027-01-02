//! The task PR forge's `gh` reads under the host's GitHub quota [ORB-25868]:
//! once a rate-limit answer holds `graphql`, a forge read is refused with the
//! typed throttle and runs nothing.

#[cfg(unix)]
use orbit_common::OrbitError;
use orbit_exec::{EnvironmentMode, ExecRequest, StdinMode};
use orbit_tools::github_quota::{self, FixtureGh, GithubQuotaPolicy, GithubQuotaStore};
use tempfile::TempDir;

#[cfg(unix)]
use crate::host::forge;
use crate::host::forge::review_delivery::delivery_from_answer;
use crate::host::forge::task_forge_gh_request;
#[cfg(unix)]
use crate::host::forge::{BaseCommitChecks, BaseMergeInspection};
use crate::host::forge::{GhTaskPrForge, PullRequestMergeOutcome, ReviewDelivery, TaskPrForge};

#[test]
fn held_forge_read_is_refused_typed_and_runs_nothing() {
    let scratch = TempDir::new().unwrap();
    let records = TempDir::new().unwrap();
    let gh = FixtureGh::create(scratch.path(), false).unwrap();
    let request = ExecRequest {
        program: gh.program(),
        args: vec!["pr".into(), "list".into(), "--json".into(), "number".into()],
        current_dir: None,
        timeout_ms: Some(10_000),
        stdin_mode: StdinMode::Null,
        environment_mode: EnvironmentMode::Inherit,
        debug: false,
    };
    let account = github_quota::request_account_key(&orbit_common::Env::capture(), &request);
    let store = GithubQuotaStore::new(records.path().to_path_buf());
    let policy = GithubQuotaPolicy::default();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let reset = now + 600;
    store.record_throttle(
        &policy,
        &account,
        github_quota::RESOURCE_GRAPHQL,
        &orbit_common::ProviderReadThrottle {
            reset_epoch_seconds: Some(reset),
            principal: Some("user ID 42".into()),
            ..Default::default()
        },
        now,
    );

    let error = github_quota::with_scoped_guard(store, policy, || {
        task_forge_gh_request(
            &orbit_common::Env::capture(),
            request,
            scratch.path(),
            "gh pr list",
        )
    })
    .expect_err("a held forge read must be refused");
    let throttle = error
        .private_vcs_failure()
        .and_then(|failure| failure.read_throttle.clone())
        .expect("typed throttle");
    assert_eq!(throttle.resource.as_deref(), Some("graphql"));
    assert_eq!(throttle.reset_epoch_seconds, Some(reset));
    // Only the free rate-limit endpoint may be read; the refused read never runs.
    assert_eq!(gh.calls(), vec!["api rate_limit".to_string()]);
}

#[cfg(unix)]
#[test]
fn live_read_preserves_another_stale_observation() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    let scratch = TempDir::new().unwrap();
    let gh = scratch.path().join("gh");
    std::fs::write(
        &gh,
        concat!(
            "#!/bin/sh\nprintf '%s\\n' ",
            "'{\"data\":{\"repository\":{\"pullRequest\":{\"state\":\"CLOSED\"}}}}'\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let env = orbit_common::Env::from_vars([("PATH", scratch.path().as_os_str())]);
    let forge = GhTaskPrForge::new(&env);
    forge.review_deliveries.seed_stale(scratch.path(), 1);
    forge
        .review_delivery(scratch.path(), 2, Instant::now() + Duration::from_secs(10))
        .unwrap();
    assert!(matches!(
        forge.cached_review_delivery(scratch.path(), 1),
        Some(ReviewDelivery::Closed)
    ));
}

#[test]
fn delivery_from_answer_keeps_unconfirmed_merge_readiness_unconfirmed() {
    use serde_json::json;

    const HEAD: &str = "c6165c18daee7bd3b401965daa2a49f445283e37";
    let read = |is_draft: Option<bool>,
                mergeable: Option<&str>,
                required: &[&str],
                nodes: serde_json::Value| {
        let contexts = json!({"pageInfo": {"hasNextPage": false}, "nodes": nodes});
        let protection = required
            .iter()
            .map(|name| json!({"context": name}))
            .collect::<Vec<_>>();
        let mut pull = json!({
            "state": "OPEN",
            "headRefOid": HEAD,
            "headRefName": "orbit/task",
            "baseRef": {
                "branchProtectionRule": {"requiredStatusChecks": protection},
                "rules": {"pageInfo": {"hasNextPage": false}, "nodes": []},
                "target": {"statusCheckRollup": null}
            },
            "commits": {"nodes": [{"commit": {
                "oid": HEAD,
                "statusCheckRollup": {"contexts": contexts}
            }}]}
        });
        if let Some(flag) = is_draft {
            pull["isDraft"] = json!(flag);
        }
        if let Some(state) = mergeable {
            pull["mergeable"] = json!(state);
        }
        let answer = json!({"pull_request": pull, "head_push": null});
        match delivery_from_answer(42, &answer).unwrap() {
            ReviewDelivery::Open(head) => head,
            ReviewDelivery::Closed => panic!("expected open PR"),
        }
    };
    let check = |status: &str, conclusion: Option<&str>| {
        json!([{"__typename": "CheckRun", "name": "Test", "status": status,
            "conclusion": conclusion, "isRequired": true}])
    };
    let passed = || check("COMPLETED", Some("SUCCESS"));

    for (reported, expected) in [(Some(true), Some(true)), (Some(false), Some(false))] {
        assert_eq!(read(reported, None, &[], json!([])).is_draft, expected);
    }
    assert_eq!(read(None, None, &[], json!([])).is_draft, None);
    for (reported, expected) in [
        (Some("MERGEABLE"), Some(true)),
        (Some("CONFLICTING"), Some(false)),
        (Some("UNKNOWN"), None),
        (None, None),
    ] {
        assert_eq!(
            read(Some(false), reported, &[], json!([])).mergeable,
            expected,
            "{reported:?}"
        );
    }
    let pending = |required: &[&str], nodes| {
        read(Some(false), Some("MERGEABLE"), required, nodes).pending_required_checks
    };
    assert_eq!(pending(&["Test"], passed()), Some(false));
    assert_eq!(pending(&["Test"], check("IN_PROGRESS", None)), Some(true));
    assert_eq!(pending(&["Test", "Unreported"], passed()), Some(true));
    for (conclusion, expected) in [("SUCCESS", false), ("SKIPPED", true), ("NEUTRAL", true)] {
        let nodes = check("COMPLETED", Some(conclusion));
        let head = read(Some(false), Some("MERGEABLE"), &["Test"], nodes);
        assert_eq!(head.inconclusive_required_checks, expected, "{conclusion}");
        assert_eq!(head.pending_required_checks, Some(false), "{conclusion}");
    }

    // On a base without classic protection, a check only a ruleset requires has
    // no context on the head until it reports: the rules are its only witness.
    use serde_json::Value;

    // A `github.pr.delivery` answer as GitHub shapes it: `Build` is required
    // by a ruleset and has passed; whatever else the ruleset names has not run.
    const ANSWER: &str = r#"{
        "number": 42,
        "repository": "acme/orbit",
        "pull_request": {
            "state": "OPEN",
            "isDraft": false,
            "headRefOid": "c6165c18daee7bd3b401965daa2a49f445283e37",
            "headRefName": "orbit/task",
            "headRepository": {"nameWithOwner": "acme/orbit"},
            "mergeable": "MERGEABLE",
            "baseRef": {
                "branchProtectionRule": null,
                "rules": {"pageInfo": {"hasNextPage": false}, "nodes": [
                    {"type": "DELETION", "parameters": null},
                    {"type": "REQUIRED_STATUS_CHECKS", "parameters": {
                        "requiredStatusChecks": [{"context": "Build"}, {"context": "Test"}]
                    }}
                ]},
                "target": {"statusCheckRollup": null}
            },
            "commits": {"nodes": [{"commit": {
                "oid": "c6165c18daee7bd3b401965daa2a49f445283e37",
                "statusCheckRollup": {"contexts": {
                    "pageInfo": {"hasNextPage": false},
                    "nodes": [{"__typename": "CheckRun", "name": "Build", "status": "COMPLETED",
                        "conclusion": "SUCCESS", "completedAt": "2026-12-30T10:00:00Z",
                        "isRequired": true}]
                }}
            }}]}
        },
        "head_push": null
    }"#;
    let pending = |edit: &dyn Fn(&mut Value)| {
        let mut answer: Value = serde_json::from_str(ANSWER).unwrap();
        edit(&mut answer["pull_request"]);
        match delivery_from_answer(42, &answer).unwrap() {
            ReviewDelivery::Open(head) => head.pending_required_checks,
            ReviewDelivery::Closed => panic!("expected open PR"),
        }
    };
    let required = "/baseRef/rules/nodes/1/parameters/requiredStatusChecks";

    assert_eq!(pending(&|_| {}), Some(true), "`Test` has not reported");
    assert_eq!(
        pending(&|pull| {
            *pull.pointer_mut(required).unwrap() = json!([{"context": "Build"}]);
        }),
        Some(false),
        "every required check passed"
    );
    assert_eq!(
        pending(&|pull| pull["baseRef"]["rules"]["nodes"] = json!([])),
        Some(false),
        "nothing is required"
    );

    // Each answer leaves a required check possibly unnamed.
    type Edit<'a> = &'a dyn Fn(&mut Value);
    let unsaid: [(&str, Edit); 5] = [
        ("omitted", &|pull| {
            pull["baseRef"].as_object_mut().unwrap().remove("rules");
        }),
        ("null", &|pull| pull["baseRef"]["rules"] = Value::Null),
        ("truncated", &|pull| {
            pull["baseRef"]["rules"]["pageInfo"]["hasNextPage"] = json!(true);
        }),
        ("unreadable parameters", &|pull| {
            pull["baseRef"]["rules"]["nodes"][1]["parameters"] = Value::Null;
        }),
        ("required workflow", &|pull| {
            pull["baseRef"]["rules"]["nodes"] = json!([{"type": "WORKFLOWS", "parameters": {}}]);
        }),
    ];
    for (case, edit) in unsaid {
        assert_eq!(pending(edit), None, "{case}");
    }

    // Match required checks by their pinned app, both for rulesets and for
    // classic branch protection.
    let request = orbit_tools::github_cli::review_delivery_request(42, "{owner}", "{repo}");
    let query = request
        .args
        .iter()
        .find_map(|arg| arg.strip_prefix("query="))
        .expect("review_delivery GraphQL query");
    assert!(
        query.contains("branchProtectionRule{requiredStatusChecks{context app{databaseId}}}"),
        "{query}"
    );
    assert!(
        query.contains(
            "RequiredStatusChecksParameters{requiredStatusChecks{context integrationId}}"
        ),
        "{query}"
    );
    assert!(
        query.contains("isRequired(pullRequestNumber:$pr) checkSuite{app{databaseId}}"),
        "{query}"
    );

    let check_run = |name: &str, required: bool, app_id: Option<u64>| {
        let mut node = json!({
            "__typename": "CheckRun",
            "name": name,
            "status": "COMPLETED",
            "conclusion": "SUCCESS",
            "completedAt": "2026-12-30T10:00:00Z",
            "isRequired": required,
        });
        if let Some(id) = app_id {
            node["checkSuite"] = json!({"app": {"databaseId": id}});
        }
        node
    };
    let status_context = |name: &str| {
        json!({
            "__typename": "StatusContext",
            "context": name,
            "state": "SUCCESS",
            "createdAt": "2026-12-30T10:00:00Z",
            "isRequired": false,
        })
    };
    let pending_for = |classic: Value, rules: Value, nodes: Vec<Value>| {
        let answer = json!({
            "number": 42,
            "repository": "acme/orbit",
            "pull_request": {
                "state": "OPEN",
                "isDraft": false,
                "headRefOid": HEAD,
                "headRefName": "orbit/task",
                "headRepository": {"nameWithOwner": "acme/orbit"},
                "mergeable": "MERGEABLE",
                "baseRef": {
                    "branchProtectionRule": classic,
                    "rules": {"pageInfo": {"hasNextPage": false}, "nodes": rules},
                    "target": {"statusCheckRollup": null}
                },
                "commits": {"nodes": [{"commit": {
                    "oid": HEAD,
                    "statusCheckRollup": {"contexts": {
                        "pageInfo": {"hasNextPage": false},
                        "nodes": nodes
                    }}
                }}]}
            },
            "head_push": null
        });
        match delivery_from_answer(42, &answer).unwrap() {
            ReviewDelivery::Open(head) => head.pending_required_checks,
            ReviewDelivery::Closed => panic!("expected open PR"),
        }
    };
    let ruleset = |test_integration_id: Value| {
        json!([{
            "type": "REQUIRED_STATUS_CHECKS",
            "parameters": {
                "requiredStatusChecks": [
                    {"context": "Build", "integrationId": 15368},
                    {"context": "Test", "integrationId": test_integration_id}
                ]
            }
        }])
    };

    // Ruleset-pinned check: only the pinned app counts as reported.
    assert_eq!(
        pending_for(
            Value::Null,
            ruleset(json!(15368)),
            vec![
                check_run("Build", true, Some(15368)),
                check_run("Test", false, Some(99999)),
            ],
        ),
        Some(true),
        "same-name check run from another app must not satisfy a pinned ruleset gate"
    );
    assert_eq!(
        pending_for(
            Value::Null,
            ruleset(json!(15368)),
            vec![
                check_run("Build", true, Some(15368)),
                status_context("Test"),
            ],
        ),
        Some(true),
        "legacy status context must not satisfy a pinned ruleset gate"
    );
    assert_eq!(
        pending_for(
            Value::Null,
            ruleset(json!(15368)),
            vec![
                check_run("Build", true, Some(15368)),
                check_run("Test", false, None),
            ],
        ),
        Some(true),
        "check run without checkSuite app must not satisfy a pinned ruleset gate"
    );
    assert_eq!(
        pending_for(
            Value::Null,
            ruleset(json!(15368)),
            vec![
                check_run("Build", true, Some(15368)),
                check_run("Test", false, Some(99999)),
                check_run("Test", true, Some(15368)),
            ],
        ),
        Some(false),
        "pinned app check run satisfies the ruleset gate alongside an optional duplicate"
    );

    // Unpinned ruleset check accepts any source.
    for unpinned in [Value::Null, json!(-1)] {
        assert_eq!(
            pending_for(
                Value::Null,
                ruleset(unpinned.clone()),
                vec![
                    check_run("Build", true, Some(15368)),
                    check_run("Test", false, Some(99999)),
                ],
            ),
            Some(false),
            "unpinned ruleset gate ({unpinned}) accepts another app"
        );
    }
    assert_eq!(
        pending_for(
            Value::Null,
            ruleset(Value::Null),
            vec![
                check_run("Build", true, Some(15368)),
                status_context("Test"),
            ],
        ),
        Some(false),
        "unpinned ruleset gate accepts a legacy status context"
    );

    // Unreadable ruleset integrationId leaves requirements unknown (fail closed).
    for unreadable in [json!(0), json!(-2), json!("15368")] {
        assert_eq!(
            pending_for(
                Value::Null,
                ruleset(unreadable.clone()),
                vec![
                    check_run("Build", true, Some(15368)),
                    check_run("Test", true, Some(15368)),
                ],
            ),
            None,
            "unreadable integrationId ({unreadable}) must stay unknown"
        );
    }

    // Classic branch protection pinned app follows the same rule.
    assert_eq!(
        pending_for(
            json!({"requiredStatusChecks": [{"context": "Test", "app": {"databaseId": 15368}}]}),
            json!([]),
            vec![check_run("Test", false, Some(99999))],
        ),
        Some(true),
        "same-name check run from another app must not satisfy a pinned classic gate"
    );
    assert_eq!(
        pending_for(
            json!({"requiredStatusChecks": [{"context": "Test", "app": {"databaseId": 15368}}]}),
            json!([]),
            vec![check_run("Test", true, Some(15368))],
        ),
        Some(false),
        "pinned app check run satisfies the classic gate"
    );
    assert_eq!(
        pending_for(
            json!({"requiredStatusChecks": [{"context": "Test", "app": null}]}),
            json!([]),
            vec![check_run("Test", false, Some(99999))],
        ),
        Some(false),
        "unpinned classic gate accepts another app"
    );
    assert_eq!(
        pending_for(
            json!({"requiredStatusChecks": [{"context": "Test", "app": {}}]}),
            json!([]),
            vec![check_run("Test", true, Some(15368))],
        ),
        Some(true),
        "unreadable classic app fails closed"
    );
}

/// Lane L3: a forge `gh` child runs under the cleared `gh` environment, not
/// the host process's: provider keys and the `ORBIT_*` envelope never reach
/// it, the operator's `GH_TOKEN` does.
#[cfg(unix)]
#[test]
fn forge_gh_children_get_only_the_gh_environment() {
    let scratch = TempDir::new().unwrap();
    let gh = FixtureGh::create(scratch.path(), false).unwrap();
    let env = orbit_common::Env::from_vars([
        (
            "PATH".to_string(),
            format!("{}:/usr/bin:/bin", scratch.path().display()),
        ),
        ("HOME".to_string(), scratch.path().display().to_string()),
        ("GH_TOKEN".to_string(), "operator-token".to_string()),
        ("ANTHROPIC_API_KEY".to_string(), "provider-key".to_string()),
        ("ORBIT_TASK_ID".to_string(), "ORB-1".to_string()),
    ]);
    let _login = task_forge_gh_request(
        &env,
        orbit_tools::github_cli::authenticated_login_request(),
        scratch.path(),
        "gh api user",
    );
    assert_eq!(gh.calls(), ["api user --jq .login"]);
    assert!(
        gh.last_environment_names()
            .iter()
            .any(|name| name == "GH_TOKEN")
    );
    assert_eq!(
        gh.last_environment_outside_gh_allowlist(),
        Vec::<String>::new()
    );
}

/// Drive `merge_pull_request` against a fake `gh` whose merge call fails
/// with `stderr` (the pattern in orbit-core's resident-cycle landing test).
/// Private fixture, public forge behavior.
#[cfg(unix)]
fn merge_with_fake_gh(
    scratch: &std::path::Path,
    stderr: &str,
) -> Result<PullRequestMergeOutcome, orbit_common::OrbitError> {
    use std::os::unix::fs::PermissionsExt;

    let answer = scratch.join("answer");
    std::fs::write(&answer, format!("printf '%s\\n' '{stderr}' >&2; exit 1")).unwrap();
    let gh = scratch.join("gh");
    let mut script = String::from("#!/bin/sh\ncase \"$1 $2\" in\n");
    script.push_str(" 'repo view') echo '{\"squashMergeAllowed\":true,");
    script.push_str("\"rebaseMergeAllowed\":false,\"mergeCommitAllowed\":false}';;\n");
    script.push_str(&format!(" 'api '*) . '{}';;\n", answer.display()));
    script.push_str(" *) exit 99;;\nesac\n");
    std::fs::write(&gh, script).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let env = orbit_common::Env::from_vars([
        (
            "PATH".to_string(),
            format!("{}:/usr/bin:/bin", scratch.display()),
        ),
        ("HOME".to_string(), scratch.display().to_string()),
        ("GH_TOKEN".to_string(), "test-token".to_string()),
    ]);
    let forge = GhTaskPrForge::new(&env);
    forge.merge_pull_request(
        scratch,
        7,
        &"a".repeat(40),
        &orbit_types::workflow::MergeMessage {
            title: "fix: land the reviewed head (#7)".to_string(),
            body: "Orbit-Task: ORB-1".to_string(),
        },
    )
}

/// GitHub reports primary and secondary rate limits as HTTP 403 (and plain
/// throttles as 429): a transient throttle leaves the merge outcome unknown,
/// so it must propagate as an error the caller retries — never as the
/// permanent `Refused` that stops auto-landing.
#[test]
fn merge_rate_limits_are_unknown_outcomes_not_refusals() {
    let scratch = TempDir::new().unwrap();
    for stderr in [
        "gh: API rate limit exceeded for user ID 270255973. (HTTP 403)",
        "gh: You have exceeded a secondary rate limit. (HTTP 403)",
        "gh: API rate limit exceeded for user ID 270255973. (HTTP 429)",
    ] {
        let outcome = merge_with_fake_gh(scratch.path(), stderr);
        match &outcome {
            Err(orbit_common::OrbitError::Execution(message)) => {
                assert!(message.contains("gh api merge"), "{stderr}: {message}");
            }
            other => panic!("{stderr}: {other:?}"),
        }
    }
}

/// A genuine HTTP 403 permission refusal is permanent and stays `Refused`.
#[test]
fn merge_permission_refusal_stays_refused() {
    let scratch = TempDir::new().unwrap();
    let outcome = merge_with_fake_gh(
        scratch.path(),
        "gh: Resource not accessible by integration (HTTP 403)",
    )
    .expect("a permission refusal is an outcome, not an error");
    match &outcome {
        PullRequestMergeOutcome::Refused { reason } => {
            assert!(
                reason.contains("Resource not accessible by integration"),
                "{reason}"
            );
        }
        other => panic!("{other:?}"),
    }
    let base_mod = merge_with_fake_gh(
        scratch.path(),
        "gh: Base branch was modified. Review and try the merge again. (HTTP 405)",
    )
    .expect("base-modified is a typed outcome");
    assert!(
        matches!(base_mod, PullRequestMergeOutcome::BaseModified { .. }),
        "{base_mod:?}"
    );
    let other_405 = merge_with_fake_gh(
        scratch.path(),
        "gh: Required status check is expected. (HTTP 405)",
    )
    .expect("other 405 stays refused");
    assert!(
        matches!(other_405, PullRequestMergeOutcome::Refused { .. }),
        "{other_405:?}"
    );
}

/// Run `read` on a forge whose fake `gh` answers the base ref's GraphQL query
/// with the commit `target`. The branch requires `required` through classic
/// protection, and has no rulesets.
#[cfg(unix)]
fn with_base_ref<T>(
    scratch: &std::path::Path,
    target: &serde_json::Value,
    required: &[&str],
    read: impl FnOnce(&GhTaskPrForge, std::time::Instant) -> Result<Option<T>, OrbitError>,
) -> Option<T> {
    use std::os::unix::fs::PermissionsExt;

    let protection = if required.is_empty() {
        serde_json::Value::Null
    } else {
        let checks: Vec<_> = required
            .iter()
            .map(|name| serde_json::json!({"context": name}))
            .collect();
        serde_json::json!({"requiredStatusChecks": checks})
    };
    let graphql = serde_json::json!({"data": {"repository": {"ref": {
        "branchProtectionRule": protection, "target": target}}}});
    std::fs::write(scratch.join("graphql.json"), graphql.to_string()).unwrap();
    let gh = scratch.join("gh");
    let reset = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 600;
    let rate_limit = serde_json::json!({"resources": {
        "core": {"limit": 1000, "remaining": 1000, "reset": reset},
        "graphql": {"limit": 1000, "remaining": 1, "reset": reset}
    }});
    let script = format!(
        "#!/bin/sh\ncase \"$1 $2\" in\n \
         'api graphql') cat '{dir}/graphql.json';;\n \
         'api rate_limit') echo '{rate_limit}';;\n \
         'api repos/'*) echo '[]';;\n *) exit 99;;\nesac\n",
        dir = scratch.display(),
    );
    std::fs::write(&gh, script).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let env = orbit_common::Env::from_vars([
        (
            "PATH".to_string(),
            format!("{}:/usr/bin:/bin", scratch.display()),
        ),
        ("HOME".to_string(), scratch.display().to_string()),
        ("GH_TOKEN".to_string(), "test-token".to_string()),
    ]);
    let store = GithubQuotaStore::new(scratch.join("quota"));
    let policy = GithubQuotaPolicy {
        agent_reserve_percent: 20,
        ..GithubQuotaPolicy::default()
    };
    github_quota::with_scoped_guard(store, policy, || {
        read(
            &GhTaskPrForge::new(&env),
            std::time::Instant::now() + std::time::Duration::from_secs(30),
        )
    })
    .expect("the base check can spend the GraphQL reserve unavailable to agents")
}

/// A commit's rollup of `(name, status, conclusion)` check runs.
#[cfg(unix)]
fn rollup(checks: &[(&str, &str, Option<&str>)]) -> serde_json::Value {
    let nodes: Vec<_> = checks
        .iter()
        .map(|(name, status, conclusion)| {
            serde_json::json!({"__typename": "CheckRun", "name": name, "status": status,
                "conclusion": conclusion})
        })
        .collect();
    serde_json::json!({"contexts": {"pageInfo": {"hasNextPage": false}, "nodes": nodes}})
}

/// A base branch that requires no checks is green only when it reports
/// checks and every one passed — never vacuously [ORB-39377].
#[cfg(unix)]
#[test]
fn base_without_required_checks_is_green_only_when_reported_checks_pass() {
    let pass = ("build", "COMPLETED", Some("SUCCESS"));
    let fail = ("test", "COMPLETED", Some("FAILURE"));
    for (rollup, green) in [
        (rollup(&[pass, fail]), false),
        (rollup(&[]), false),
        (serde_json::Value::Null, false),
        (rollup(&[pass]), true),
    ] {
        let scratch = TempDir::new().unwrap();
        let tip = "b".repeat(40);
        let target = serde_json::json!({"oid": tip, "statusCheckRollup": rollup});
        let answer = with_base_ref(scratch.path(), &target, &[], |forge, deadline| {
            forge.base_branch_checks(scratch.path(), "agent-main", deadline)
        })
        .expect("a readable base");
        assert_eq!(answer.tip_sha, tip, "{rollup}");
        assert_eq!(answer.green, green, "{rollup}");
    }

    use orbit_engine::CheckState::{Failed, Passed, Pending};

    for conclusion in ["SKIPPED", "NEUTRAL"] {
        for (ancestor_conclusion, ancestor_state) in [("FAILURE", Failed), ("SUCCESS", Passed)] {
            for required in [&[][..], &["test"][..]] {
                let scratch = TempDir::new().unwrap();
                let tip = "a".repeat(40);
                let ancestor = "b".repeat(40);
                let tip_rollup = rollup(&[("test", "COMPLETED", Some(conclusion))]);
                let ancestor_rollup = rollup(&[("test", "COMPLETED", Some(ancestor_conclusion))]);
                let target = serde_json::json!({"oid": tip, "statusCheckRollup": tip_rollup,
                "history": {"nodes": [
                    {"oid": tip, "statusCheckRollup": tip_rollup,
                        "parents": {"nodes": [{"oid": ancestor}]}},
                    {"oid": ancestor, "statusCheckRollup": ancestor_rollup,
                        "parents": {"nodes": []}}
                ]}});
                let checks = with_base_ref(scratch.path(), &target, required, |forge, deadline| {
                    forge.base_branch_checks(scratch.path(), "agent-main", deadline)
                })
                .unwrap();
                assert!(
                    !checks.green,
                    "{conclusion}, {ancestor_conclusion}, {required:?}"
                );
                let history =
                    with_base_ref(scratch.path(), &target, required, |forge, deadline| {
                        forge.base_branch_history(scratch.path(), "agent-main", deadline)
                    })
                    .unwrap();
                assert_eq!(history[0].state, Some(Pending));
                assert_eq!(history[1].state, Some(ancestor_state));
            }
        }
    }
}

/// The base history follows first parents from the tip. Only an explicit
/// success of every required check is green: a run cancelled because a newer
/// push replaced it, a skipped, missing or running check says nothing, a
/// failed one is red at once, and a truncated listing cannot be read.
#[cfg(unix)]
#[test]
fn base_history_reads_each_first_parent_commit_by_its_required_checks() {
    use orbit_engine::CheckState::{Failed, Passed, Pending};

    let passed = |name| (name, "COMPLETED", Some("SUCCESS"));
    let ended = |name, conclusion| (name, "COMPLETED", Some(conclusion));
    let mut truncated = rollup(&[passed("test"), passed("lint")]);
    truncated["contexts"]["pageInfo"]["hasNextPage"] = serde_json::json!(true);
    let commits = [
        (
            rollup(&[passed("lint"), ("test", "IN_PROGRESS", None)]),
            Some(Pending),
        ),
        (serde_json::Value::Null, Some(Pending)),
        (
            rollup(&[passed("lint"), ended("test", "CANCELLED")]),
            Some(Pending),
        ),
        (
            rollup(&[passed("lint"), ended("test", "SKIPPED")]),
            Some(Pending),
        ),
        (rollup(&[passed("lint")]), Some(Pending)),
        (
            rollup(&[ended("test", "FAILURE"), ("lint", "QUEUED", None)]),
            Some(Failed),
        ),
        (truncated, None),
        (
            rollup(&[passed("lint"), passed("test"), ended("optional", "FAILURE")]),
            Some(Passed),
        ),
    ];
    let sha = |index: usize| format!("{index:040x}");
    let mut nodes: Vec<_> = commits
        .iter()
        .enumerate()
        .map(|(index, (rollup, _))| {
            serde_json::json!({"oid": sha(index), "statusCheckRollup": rollup,
                "parents": {"nodes": [{"oid": sha(index + 1)}]}})
        })
        .collect();
    // A commit merged from another branch is listed, but is no first parent.
    nodes.insert(
        1,
        serde_json::json!({"oid": sha(99), "parents": {"nodes": []},
            "statusCheckRollup": rollup(&[passed("lint"), passed("test")])}),
    );
    let target = serde_json::json!({"oid": sha(0), "history": {"nodes": nodes}});
    let scratch = TempDir::new().unwrap();
    let history = with_base_ref(
        scratch.path(),
        &target,
        &["lint", "test"],
        |forge, deadline| forge.base_branch_history(scratch.path(), "agent-main", deadline),
    )
    .expect("a readable base");
    assert_eq!(
        history,
        commits
            .iter()
            .enumerate()
            .map(|(index, (_, state))| BaseCommitChecks {
                sha: sha(index),
                state: *state,
            })
            .collect::<Vec<_>>()
    );
}

/// Regression test [ORB-39378]: `forge::refresh` git children (both local
/// `inspect_base_merge` and network `update_pull_request_branch`) never
/// inherit ambient host secrets or `GIT_*` overrides (whether live in the
/// process environment or inside the captured `Env` snapshot), and always
/// receive `GIT_TERMINAL_PROMPT=0` and `LC_ALL=C`.
#[cfg(unix)]
#[test]
fn refresh_git_children_receive_sanitized_env_without_secrets_or_git_overrides() {
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;

    const CHILD_DIR_VAR: &str = "ORBIT_TEST_REFRESH_GIT_ENV_DIR";
    const TEST_NAME: &str =
        "refresh_git_children_receive_sanitized_env_without_secrets_or_git_overrides";

    if let Some(dir) = std::env::var_os(CHILD_DIR_VAR) {
        let scratch = std::path::Path::new(&dir);
        let head = "a".repeat(40);
        let base = "b".repeat(40);
        let captured = orbit_common::Env::capture();
        let mut vars: Vec<(std::ffi::OsString, std::ffi::OsString)> = captured
            .vars()
            .filter(|(k, _)| *k != "PATH" && *k != "GIT_CONFIG_NOSYSTEM")
            .map(|(k, v)| (k.to_os_string(), v.to_os_string()))
            .collect();
        vars.push((
            std::ffi::OsString::from("PATH"),
            std::ffi::OsString::from(format!("{}:/usr/bin:/bin", scratch.display())),
        ));
        vars.push((
            std::ffi::OsString::from("GIT_CONFIG_NOSYSTEM"),
            std::ffi::OsString::from("1"),
        ));
        let env = orbit_common::Env::from_vars(vars);

        let inspected = forge::inspect_base_merge(&env, scratch, &head, &base).unwrap();
        assert_eq!(
            inspected,
            BaseMergeInspection::Clean {
                merged_tree: "c".repeat(40),
            }
        );

        let outcome = GhTaskPrForge::new(&env)
            .update_pull_request_branch(scratch, 7, "feat", "agent-main", &head)
            .unwrap();
        assert!(matches!(
            outcome,
            forge::PullRequestRefreshOutcome::Refused { .. }
        ));

        let direct = orbit_common::fs::git::run_git_within(
            &env,
            scratch,
            &["rev-parse", "--verify", "HEAD"],
            std::time::Duration::from_secs(5),
        )
        .unwrap();
        assert!(direct.success, "direct rev-parse failed: {}", direct.stderr);

        let calls = std::fs::read_to_string(scratch.join("calls.log")).unwrap();
        let call_lines: Vec<&str> = calls.lines().collect();
        assert_eq!(
            call_lines.len(),
            5,
            "expected merge inspection, ls-remote, rev-parse: {call_lines:?}"
        );
        assert!(call_lines[0].starts_with("merge-base --is-ancestor"));
        assert!(call_lines[1].starts_with("merge-base --end-of-options"));
        assert!(call_lines[2].starts_with("merge-tree --write-tree"));
        assert_eq!(call_lines[3], "ls-remote --heads -- origin refs/heads/feat");
        assert_eq!(call_lines[4], "rev-parse --verify HEAD");

        let git_overrides = [
            "GIT_DIR",
            "GIT_COMMON_DIR",
            "GIT_WORK_TREE",
            "GIT_CONFIG",
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_SYSTEM",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_PARAMETERS",
            "LANGUAGE",
        ];
        let secret_vars = [
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "ORBIT_OPERATOR",
            "ORBIT_WORKSPACE_CLAIM_TOKEN",
            "ORBIT_TASK_ID",
            CHILD_DIR_VAR,
        ];
        for (idx, line) in call_lines.iter().enumerate() {
            let env_text =
                std::fs::read_to_string(scratch.join(format!("call-{}.env", idx + 1))).unwrap();
            let child_env: BTreeMap<&str, &str> = env_text
                .lines()
                .filter_map(|entry| entry.split_once('='))
                .collect();
            for key in git_overrides {
                assert!(
                    !child_env.contains_key(key),
                    "call {idx} ({line}) leaked {key}"
                );
            }
            if idx < 4 {
                for key in secret_vars {
                    assert!(
                        !child_env.contains_key(key),
                        "call {idx} ({line}) leaked {key}"
                    );
                }
            }
            assert_eq!(
                child_env.get("GIT_TERMINAL_PROMPT").copied(),
                Some("0"),
                "call {idx} ({line})"
            );
            assert_eq!(
                child_env.get("LC_ALL").copied(),
                Some("C"),
                "call {idx} ({line})"
            );
            assert_eq!(
                child_env.get("GIT_CONFIG_NOSYSTEM").copied(),
                Some("1"),
                "call {idx} ({line})"
            );
            if idx < 3 {
                assert!(
                    !child_env.contains_key("GH_TOKEN"),
                    "local call {idx} ({line}) leaked GH_TOKEN"
                );
                assert!(
                    !child_env.contains_key("SSH_AUTH_SOCK"),
                    "local call {idx} ({line}) leaked SSH_AUTH_SOCK"
                );
            } else if idx == 3 {
                assert_eq!(
                    child_env.get("GH_TOKEN").copied(),
                    Some("operator-token"),
                    "network call {idx} ({line}) missing GH_TOKEN"
                );
                assert_eq!(
                    child_env.get("SSH_AUTH_SOCK").copied(),
                    Some("/fixture/ssh.sock"),
                    "network call {idx} ({line}) missing SSH_AUTH_SOCK"
                );
            }
        }
        return;
    }

    let scratch = TempDir::new().unwrap();
    let fake_git = scratch.path().join("git");
    let script = format!(
        "#!/bin/sh\n\
         count_file='{dir}/count'\n\
         n=0\n\
         if [ -f \"$count_file\" ]; then n=$(cat \"$count_file\"); fi\n\
         n=$((n + 1))\n\
         printf '%s' \"$n\" > \"$count_file\"\n\
         printf '%s\\n' \"$*\" >> '{dir}/calls.log'\n\
         env > '{dir}/call-'\"$n\"'.env'\n\
         case \"$1 $2\" in\n\
           'merge-base --is-ancestor') exit 1 ;;\n\
           'merge-base --end-of-options') printf '%s\\n' '{base}' ;;\n\
           'merge-tree --write-tree') printf '%s\\0' '{tree}' ;;\n\
           'ls-remote --heads') printf '%s\\trefs/heads/other\\n' '{head}' ;;\n\
           'rev-parse --verify') printf '%s\\n' '{base}' ;;\n\
           *) exit 99 ;;\n\
         esac\n",
        dir = scratch.path().display(),
        base = "b".repeat(40),
        tree = "c".repeat(40),
        head = "a".repeat(40),
    );
    std::fs::write(&fake_git, script).unwrap();
    std::fs::set_permissions(&fake_git, std::fs::Permissions::from_mode(0o755)).unwrap();

    let output_dir = TempDir::new().unwrap();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            &format!("host::forge::tests::pr_forge::{TEST_NAME}"),
            "--nocapture",
        ])
        .env(CHILD_DIR_VAR, scratch.path())
        .env("ANTHROPIC_API_KEY", "ambient-anthropic-secret")
        .env("OPENAI_API_KEY", "ambient-openai-secret")
        .env("ORBIT_OPERATOR", "ambient-operator")
        .env("ORBIT_WORKSPACE_CLAIM_TOKEN", "ambient-claim-token")
        .env("ORBIT_TASK_ID", "ORB-999")
        .env("GH_TOKEN", "operator-token")
        .env("SSH_AUTH_SOCK", "/fixture/ssh.sock")
        .env("GIT_DIR", "/ambient/git-dir")
        .env("GIT_COMMON_DIR", "/ambient/git-common-dir")
        .env("GIT_WORK_TREE", "/ambient/git-work-tree")
        .env("GIT_CONFIG", "/ambient/git-config")
        .env("GIT_CONFIG_GLOBAL", "/ambient/git-config-global")
        .env("GIT_CONFIG_SYSTEM", "/ambient/git-config-system")
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_PARAMETERS", "'core.fsmonitor=true'")
        .env("GIT_CONFIG_NOSYSTEM", "0")
        .env("LANGUAGE", "fr")
        .env("LC_ALL", "fr_FR.UTF-8")
        .env("GIT_TERMINAL_PROMPT", "1");
    let output = orbit_common::test_env::run_child_test(&mut command, TEST_NAME, output_dir.path());
    orbit_common::test_env::assert_child_test_passed(
        TEST_NAME,
        output.status,
        &output.stdout,
        &output.stderr,
    );
}

#[cfg(unix)]
#[test]
fn branch_refresh_refuses_closed_pr_and_propagates_poll_throttle() {
    use std::os::unix::fs::PermissionsExt;

    use crate::host::forge::PullRequestRefreshOutcome;

    let scratch = TempDir::new().unwrap();
    let git_dir = scratch.path().join(".git");
    std::fs::create_dir(&git_dir).unwrap();
    let head = "a".repeat(40);
    let base = "b".repeat(40);
    let create_command = |name: &str, body: &str| {
        let path = scratch.path().join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    };
    create_command(
        "git",
        &format!(
            "case \"$*\" in\n         'ls-remote --heads -- origin refs/heads/feature') printf '%s\\trefs/heads/feature\\n' '{head}';;\n         'rev-parse --path-format=absolute --git-common-dir') printf '%s\\n' '{}';;\n         'fetch --no-tags --quiet -- origin +refs/heads/main:refs/remotes/origin/main') exit 0;;\n         'rev-parse --verify --end-of-options refs/remotes/origin/main^{{commit}}') echo '{base}';;\n         'rev-parse --verify --end-of-options {head}^{{commit}}') echo '{head}';;\n         'merge-base --is-ancestor '*) exit 1;;\n         'merge-base --end-of-options '*) echo '{base}';;\n         'merge-tree --write-tree '*) echo '{base}';;\n         *) exit 99;;\n         esac",
            git_dir.display()
        ),
    );
    let env = orbit_common::Env::from_vars([("PATH", scratch.path().as_os_str())]);
    let forge = GhTaskPrForge::new(&env);
    let refresh = || forge.update_pull_request_branch(scratch.path(), 42, "feature", "main", &head);
    for (reply, closed) in [
        (
            format!(r#"echo '{{"state":"MERGED","headRefOid":"{base}"}}'"#),
            true,
        ),
        (
            "echo 'gh: API rate limit exceeded for user ID 42. (HTTP 403)' >&2; exit 1".into(),
            false,
        ),
    ] {
        create_command(
            "gh",
            &format!(
                "case \"$1 $2\" in\n             'api rate_limit') echo '{{}}';;\n             'api '* ) exit 0;;\n             'pr view') {reply};;\n             *) exit 99;;\n             esac"
            ),
        );
        let result = refresh();
        if closed {
            // The forge had accepted the update, so this is no refusal.
            assert!(matches!(
                result.unwrap(),
                PullRequestRefreshOutcome::ClosedAfterRequest { .. }
            ));
        } else {
            let error = result.unwrap_err();
            assert!(
                error
                    .private_vcs_failure()
                    .is_some_and(|failure| failure.read_throttle.is_some()),
                "{error}"
            );
        }
    }
}
