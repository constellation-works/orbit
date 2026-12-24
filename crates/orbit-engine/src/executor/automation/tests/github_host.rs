//! The sweeps' `gh` reads under the host's GitHub quota [ORB-25868]: a
//! background read at the background reserve is refused with the typed
//! throttle the sweep already waits out, and runs nothing.

use orbit_exec::{EnvironmentMode, ExecRequest, StdinMode};
use orbit_tools::github_quota::{
    self, FixtureGh, GithubQuotaPolicy, GithubQuotaStore, ObservedQuota, RateLimitAnswer,
};
use std::collections::BTreeMap;
use tempfile::TempDir;

use crate::executor::automation::github_host::run_gh;
use crate::executor::automation::vcs::git::gh_environment;

#[test]
fn background_read_at_the_background_reserve_runs_nothing() {
    let scratch = TempDir::new().unwrap();
    let records = TempDir::new().unwrap();
    let gh = FixtureGh::create(scratch.path(), false).unwrap();
    let request = ExecRequest {
        program: gh.program(),
        args: vec!["run".into(), "list".into()],
        current_dir: None,
        timeout_ms: Some(10_000),
        stdin_mode: StdinMode::Null,
        environment_mode: EnvironmentMode::ClearAndSet(
            gh_environment(&orbit_common::EnvSnapshot::capture()).unwrap(),
        ),
        debug: false,
    };
    let account =
        github_quota::request_account_key(&orbit_common::EnvSnapshot::capture(), &request);
    let store = GithubQuotaStore::new(records.path().to_path_buf());
    let policy = GithubQuotaPolicy::default();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let reset = now + 1200;
    // 500 of 5,000 left is exactly the 10% background reserve.
    store.refresh_if_due(&policy, &account, now, &|| {
        RateLimitAnswer::Known(BTreeMap::from([(
            github_quota::RESOURCE_CORE.to_string(),
            ObservedQuota {
                limit: 5000,
                remaining: 500,
                reset_epoch_seconds: reset,
            },
        )]))
    });

    let error = github_quota::with_scoped_guard(store, policy, || {
        run_gh(
            &orbit_common::EnvSnapshot::capture(),
            scratch.path(),
            request,
            "gh run list",
        )
    })
    .expect_err("the background reserve refuses the sweep's read");
    let throttle = error
        .private_vcs_failure()
        .and_then(|failure| failure.read_throttle.clone())
        .expect("typed throttle");
    assert_eq!(throttle.resource.as_deref(), Some("core"));
    assert_eq!(throttle.reset_epoch_seconds, Some(reset));
    assert!(gh.calls().is_empty(), "nothing may run: {:?}", gh.calls());
}

/// The host environment a lane test gives `gh`: the operator's token beside
/// provider keys and the `ORBIT_*` envelope that must never reach it.
fn host_env_with_provider_keys(home: &std::path::Path) -> orbit_common::EnvSnapshot {
    orbit_common::EnvSnapshot::from_vars([
        ("PATH".to_string(), "/usr/bin:/bin".to_string()),
        ("HOME".to_string(), home.display().to_string()),
        ("GH_TOKEN".to_string(), "operator-token".to_string()),
        ("ANTHROPIC_API_KEY".to_string(), "provider-key".to_string()),
        ("OPENAI_API_KEY".to_string(), "provider-key".to_string()),
        ("ORBIT_TASK_ID".to_string(), "ORB-1".to_string()),
    ])
}

/// Lane L2: a sweep's `gh` child gets only the cleared `gh` environment.
#[cfg(unix)]
#[test]
fn sweep_gh_children_get_only_the_gh_environment() {
    let scratch = TempDir::new().unwrap();
    let gh = FixtureGh::create(scratch.path(), false).unwrap();
    let mut request =
        orbit_tools::github_cli::gh_exec_request(vec!["run".into(), "list".into()], None, 10_000);
    request.program = gh.program();
    let env = host_env_with_provider_keys(scratch.path());
    run_gh(&env, scratch.path(), request, "gh run list").unwrap();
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
