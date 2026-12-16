//! Lane L4: the `github.*` tools' `gh` children run under the cleared `gh`
//! environment. They inherited the whole parent environment, provider keys
//! included, before every `gh` request went through one builder.

use orbit_common::env::GithubApp;
use orbit_tools::github_quota::{
    self, FixtureGh, GithubQuotaPolicy, GithubQuotaStore, ObservedQuota, RateLimitAnswer,
};
use orbit_tools::{ToolContext, ToolRegistry};
use serde_json::json;
use tempfile::TempDir;

fn host_env(fixture: &TempDir) -> orbit_common::Env {
    orbit_common::Env::from_vars([
        (
            "PATH".to_string(),
            format!("{}:/usr/bin:/bin", fixture.path().display()),
        ),
        ("HOME".to_string(), fixture.path().display().to_string()),
        ("GH_TOKEN".to_string(), "operator-token".to_string()),
        ("ANTHROPIC_API_KEY".to_string(), "provider-key".to_string()),
        ("OPENAI_API_KEY".to_string(), "provider-key".to_string()),
        ("ORBIT_TASK_ID".to_string(), "ORB-1".to_string()),
        (
            "HTTPS_PROXY".to_string(),
            "http://proxy.invalid".to_string(),
        ),
    ])
}

#[test]
fn github_tools_run_gh_without_the_parent_environment() {
    let fixture = TempDir::new().unwrap();
    let gh = FixtureGh::create(fixture.path(), false).unwrap();
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let context = ToolContext {
        env: host_env(&fixture),
        ..ToolContext::default()
    };
    for (tool, input) in [
        ("github.auth.status", json!({})),
        ("github.pr.list", json!({"repo": "acme/orbit"})),
        (
            "github.pr.state",
            json!({"repo": "acme/orbit", "number": 7}),
        ),
        (
            "github.pr.delivery",
            json!({"repo": "acme/orbit", "number": 7}),
        ),
        (
            "github.tag.list",
            json!({"repo": "acme/orbit", "name": "v1.0.0"}),
        ),
        (
            "github.ref.checks",
            json!({"repo": "acme/orbit", "branch": "main"}),
        ),
    ] {
        let _answer = registry.execute(tool, &context, input);
        let names = gh.last_environment_names();
        assert!(
            names.iter().any(|name| name == "GH_TOKEN"),
            "{tool}: the allowlisted credential reaches gh: {names:?}"
        );
        assert_eq!(
            gh.last_environment_outside_gh_allowlist(),
            Vec::<String>::new(),
            "{tool}: only the baseline and the gh allowlist reach gh"
        );
    }
    // `github.ref.checks` reads the rollup and the rulesets: two calls.
    // `github.pr.delivery` reads a head push only for an open pull request.
    assert_eq!(
        gh.calls().len(),
        7,
        "each tool ran gh once, the required-check read twice: {:?}",
        gh.calls()
    );
}

#[cfg(unix)]
#[test]
fn review_delivery_shares_deadline_between_provider_reads() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
    let fixture = TempDir::new().unwrap();
    let gh = fixture.path().join("gh");
    let calls = fixture.path().join("calls");
    std::fs::write(
        &gh,
        format!(
            concat!(
                "#!/bin/sh\nprintf '%s\\n' \"$2\" >> '{}'\n",
                "if [ \"$2\" = graphql ]; then\n  sleep 2\n",
                "  printf '%s' '{{\"data\":{{\"repository\":{{\"pullRequest\":",
                "{{\"state\":\"OPEN\",\"headRefName\":\"branch\",",
                "\"headRepository\":{{\"nameWithOwner\":\"acme/orbit\"}}}}}}}}}}'\n",
                "else\n  exec sleep 30\nfi\n"
            ),
            calls.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let context = ToolContext {
        env: host_env(&fixture),
        ..ToolContext::default()
    };
    let deadline = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        + 3000;
    let started = Instant::now();
    let answer = registry
        .execute(
            "github.pr.delivery",
            &context,
            json!({"repo": "acme/orbit", "number": 7, "deadline_ms": deadline as u64}),
        )
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(answer["head_push"].is_null(), "{answer}");
    let log = std::fs::read_to_string(calls).unwrap();
    assert!(log.contains("graphql") && log.contains("activity"), "{log}");
}

/// An App-mode lane whose key file is `key` (absent unless the test writes it).
fn app_env(fixture: &TempDir, key: &str) -> (orbit_common::Env, GithubApp) {
    let app = GithubApp {
        client_id: "Iv1.test".to_string(),
        installation_id: 99,
        private_key: fixture.path().join(key),
        global_dir: fixture.path().join("global"),
    };
    std::fs::create_dir_all(&app.global_dir).unwrap();
    (
        host_env(fixture).with_github(Some(app.clone()), Some("test")),
        app,
    )
}

fn auth_status(env: orbit_common::Env) -> serde_json::Value {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let context = ToolContext {
        env,
        ..ToolContext::default()
    };
    registry
        .execute("github.auth.status", &context, json!({}))
        .unwrap()
}

#[test]
fn a_missing_app_key_is_not_an_absent_gh() {
    let fixture = TempDir::new().unwrap();
    let gh = FixtureGh::create(fixture.path(), false).unwrap();
    let (env, _app) = app_env(&fixture, "missing.pem");
    let answer = auth_status(env);
    assert_eq!(answer["available"], true, "{answer}");
    assert_eq!(answer["authenticated"], false, "{answer}");
    assert_eq!(answer["reason"], "credential_refused", "{answer}");
    assert!(
        answer["detail"]
            .as_str()
            .unwrap()
            .contains("GitHub App credential was refused"),
        "{answer}"
    );
    // The refused key neither runs gh nor falls back to a personal login.
    assert!(gh.calls().is_empty(), "{:?}", gh.calls());
}

#[test]
fn a_gh_that_cannot_start_is_absent() {
    let empty = TempDir::new().unwrap();
    let env =
        orbit_common::Env::from_vars([("PATH".to_string(), empty.path().display().to_string())]);
    let answer = auth_status(env);
    assert_eq!(answer["available"], false, "{answer}");
    assert_eq!(answer["authenticated"], false, "{answer}");
    assert_eq!(answer["reason"], "cli_absent", "{answer}");
}

#[test]
fn a_local_quota_hold_keeps_its_reason_and_runs_nothing() {
    let fixture = TempDir::new().unwrap();
    let records = TempDir::new().unwrap();
    let gh = FixtureGh::create(fixture.path(), false).unwrap();
    let (env, app) = app_env(&fixture, "missing.pem");
    orbit_tools::github_auth::app::seed_installation_cache(&app, "installation-token").unwrap();
    let store = GithubQuotaStore::new(records.path().to_path_buf());
    let policy = GithubQuotaPolicy::default();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let account = format!("github.com-installation-{}", app.installation_id);
    store.refresh_if_due(&policy, &account, now, &|| {
        RateLimitAnswer::Known(std::collections::BTreeMap::from([(
            github_quota::RESOURCE_CORE.to_string(),
            ObservedQuota {
                limit: 5000,
                remaining: 0,
                reset_epoch_seconds: now + 1200,
            },
        )]))
    });
    let answer = github_quota::with_scoped_guard(store, policy, || auth_status(env));
    assert_eq!(answer["available"], true, "{answer}");
    assert_eq!(answer["authenticated"], false, "{answer}");
    assert_eq!(answer["reason"], "quota_hold", "{answer}");
    assert!(
        answer["detail"].as_str().unwrap().contains("exhausted"),
        "the hold's own reason survives: {answer}"
    );
    assert!(
        gh.calls().is_empty(),
        "the held read must not run: {:?}",
        gh.calls()
    );
}
