//! The task PR forge's `gh` reads under the host's GitHub quota [ORB-25868]:
//! once a rate-limit answer holds `graphql`, a forge read is refused with the
//! typed throttle and runs nothing.

use orbit_exec::{EnvironmentMode, ExecRequest, StdinMode};
use orbit_tools::github_quota::{self, FixtureGh, GithubQuotaPolicy, GithubQuotaStore};
use tempfile::TempDir;

use crate::host::forge::task_forge_gh_request;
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
    let paths = std::env::join_paths(std::iter::once(scratch.path().to_path_buf()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .unwrap();
    let _env = orbit_common::test_env::scoped([("PATH", Some(paths.to_str().unwrap()))]);
    let forge = GhTaskPrForge::new(&orbit_common::Env::capture());
    forge.review_deliveries.seed_stale(scratch.path(), 1);
    forge
        .review_delivery(scratch.path(), 2, Instant::now() + Duration::from_secs(10))
        .unwrap();
    assert!(matches!(
        forge.cached_review_delivery(scratch.path(), 1),
        Some(ReviewDelivery::Closed)
    ));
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
}

/// Drive `base_branch_checks` against a fake `gh` for a base branch with no
/// classic protection and no rulesets, so it requires no checks. `nodes` is
/// the tip commit's rollup contexts, or `null` for no rollup.
#[cfg(unix)]
fn base_checks_with_fake_gh(
    scratch: &std::path::Path,
    nodes: &str,
) -> Option<crate::host::forge::BaseBranchChecks> {
    use std::os::unix::fs::PermissionsExt;

    let tip = "b".repeat(40);
    let rollup = if nodes == "null" {
        "null".to_string()
    } else {
        format!("{{\"contexts\":{{\"pageInfo\":{{\"hasNextPage\":false}},\"nodes\":{nodes}}}}}")
    };
    let graphql = format!(
        "{{\"data\":{{\"repository\":{{\"ref\":{{\"branchProtectionRule\":null,\
         \"target\":{{\"oid\":\"{tip}\",\"statusCheckRollup\":{rollup}}}}}}}}}}}"
    );
    std::fs::write(scratch.join("graphql.json"), graphql).unwrap();
    let gh = scratch.join("gh");
    let script = format!(
        "#!/bin/sh\ncase \"$1 $2\" in\n 'api graphql') cat '{dir}/graphql.json';;\n \
         'api repos/'*) echo '[]';;\n *) exit 99;;\nesac\n",
        dir = scratch.display()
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
    GhTaskPrForge::new(&env)
        .base_branch_checks(
            scratch,
            "agent-main",
            std::time::Instant::now() + std::time::Duration::from_secs(30),
        )
        .unwrap()
}

/// A base branch that requires no checks is green only when it reports
/// checks and every one passed — never vacuously [ORB-39377].
#[cfg(unix)]
#[test]
fn base_without_required_checks_is_green_only_when_reported_checks_pass() {
    let pass =
        r#"{"__typename":"CheckRun","name":"build","status":"COMPLETED","conclusion":"SUCCESS"}"#;
    let fail =
        r#"{"__typename":"CheckRun","name":"test","status":"COMPLETED","conclusion":"FAILURE"}"#;
    for (nodes, green) in [
        (format!("[{pass},{fail}]"), false),
        ("[]".to_string(), false),
        ("null".to_string(), false),
        (format!("[{pass}]"), true),
    ] {
        let scratch = TempDir::new().unwrap();
        let answer = base_checks_with_fake_gh(scratch.path(), &nodes).expect("a readable base");
        assert_eq!(answer.tip_sha, "b".repeat(40), "{nodes}");
        assert_eq!(answer.green, green, "{nodes}");
    }
}
