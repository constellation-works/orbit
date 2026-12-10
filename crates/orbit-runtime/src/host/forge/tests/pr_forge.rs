//! The task PR forge's `gh` reads under the host's GitHub quota [ORB-25868]:
//! once a rate-limit answer holds `graphql`, a forge read is refused with the
//! typed throttle and runs nothing.

use orbit_exec::{EnvironmentMode, ExecRequest, StdinMode};
use orbit_tools::github_quota::{self, FixtureGh, GithubQuotaPolicy, GithubQuotaStore};
use tempfile::TempDir;

use crate::host::forge::task_forge_gh_request;
use crate::host::forge::{GhTaskPrForge, ReviewDelivery, TaskPrForge};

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
