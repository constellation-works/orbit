//! Security invariants of the one `gh` request builder, and the refusal
//! classification table every lane shares.

use orbit_common::Env;
use orbit_exec::{EnvironmentMode, ExecRequest};

use crate::github_auth::refusal::{GithubRefusal, classify_github_refusal};
use crate::github_auth::{GithubAuthMode, bind_gh_environment, gh_environment, mode};
#[cfg(unix)]
use crate::github_quota::GithubCaller;

fn host_env() -> Env {
    Env::from_vars([
        ("PATH", "/usr/bin:/bin"),
        ("HOME", "/home/operator"),
        ("GH_TOKEN", "gh-token"),
        ("GITHUB_TOKEN", "github-token"),
        ("GH_HOST", "github.com"),
        ("GH_CONFIG_DIR", "/home/operator/.config/gh"),
        ("ANTHROPIC_API_KEY", "provider-key"),
        ("OPENAI_API_KEY", "provider-key"),
        ("CLAUDE_CODE_OAUTH_TOKEN", "provider-key"),
        ("ORBIT_TASK_ID", "task"),
        ("HTTPS_PROXY", "http://proxy.invalid"),
    ])
}

fn names(environment: &[(String, String)]) -> Vec<&str> {
    let mut names = environment
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();
    names.sort_unstable();
    names
}

#[test]
fn gh_environment_is_the_baseline_and_allowlist_without_provider_keys() {
    assert_eq!(
        names(&gh_environment(&host_env()).unwrap()),
        [
            "GH_CONFIG_DIR",
            "GH_HOST",
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "HOME",
            "PATH"
        ]
    );
    assert_eq!(mode(&host_env()), GithubAuthMode::Gh);
}

#[test]
fn the_request_builder_never_inherits_and_its_spawn_binds_the_gh_environment() {
    let request = crate::github_cli::gh_exec_request(vec!["pr".into()], None, 1_000);
    let cleared = matches!(
        &request.environment_mode,
        EnvironmentMode::ClearAndSet(pairs) if pairs.is_empty()
    );
    assert!(
        cleared,
        "the builder's request starts cleared: {:?}",
        request.environment_mode
    );
    let expected = gh_environment(&host_env()).unwrap();
    for unbound in [
        request.clone(),
        ExecRequest {
            environment_mode: EnvironmentMode::Inherit,
            ..request.clone()
        },
    ] {
        assert!(matches!(
            bind_gh_environment(&host_env(), &unbound).unwrap().environment_mode,
            EnvironmentMode::ClearAndSet(ref pairs) if pairs == &expected
        ));
    }
    let fixture = vec![("PATH".to_string(), "/fixture".to_string())];
    let composed = ExecRequest {
        environment_mode: EnvironmentMode::ClearAndSet(fixture.clone()),
        ..request
    };
    assert!(
        matches!(
            bind_gh_environment(&host_env(), &composed).unwrap().environment_mode,
            EnvironmentMode::ClearAndSet(ref pairs) if pairs == &fixture
        ),
        "a caller-composed environment is kept"
    );
}

#[test]
fn github_refusals_classify_as_credential_or_permission() {
    let permission = Some(GithubRefusal::Permission);
    let credential = Some(GithubRefusal::Credential);
    let cases = [
        (
            "gh: Resource not accessible by integration (HTTP 403)",
            permission,
        ),
        (
            "GraphQL: Resource not accessible by integration (repository.pullRequest)",
            permission,
        ),
        (
            "gh: Resource not accessible by personal access token (HTTP 403)",
            permission,
        ),
        (
            "To get started with GitHub CLI, please run:  gh auth login",
            credential,
        ),
        (
            "Alternatively, populate the GH_TOKEN environment variable.",
            credential,
        ),
        ("gh: Bad credentials (HTTP 401)", credential),
        ("gh: Requires authentication (HTTP 401)", credential),
        ("You are not logged in to any GitHub hosts.", credential),
        ("gh: Not Found (HTTP 404)", None),
        (
            "gh: API rate limit exceeded for user ID 42. (HTTP 403)",
            None,
        ),
        ("gh: Must have admin rights to Repository. (HTTP 403)", None),
        ("HTTP 502: Bad Gateway", None),
    ];
    for (diagnostic, expected) in cases {
        assert_eq!(
            classify_github_refusal(diagnostic),
            expected,
            "{diagnostic}"
        );
    }
}

#[cfg(unix)]
#[test]
fn rejected_replacement_is_evicted_without_removing_another_credential() {
    use orbit_common::env::GithubApp;
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("state/github-app");
    let path = dir.join("installation-123.json");
    let write_token = |token: &str| {
        let record = serde_json::json!({
            "schema": "github.app_token/v1", "client_id": "client", "installation_id": 123,
            "token": token, "expires_at": "2099-01-01T00:00:00Z",
            "minted_at": "2025-01-01T00:00:00Z", "clock_offset_seconds": 0,
            "permissions": {}, "repository_selection": "all", "bot_login": "bot"
        });
        std::fs::write(&path, record.to_string()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    };
    let env = host_env().with_github(
        Some(GithubApp {
            client_id: "client".into(),
            installation_id: 123,
            private_key: home.path().join("key"),
            global_dir: home.path().to_owned(),
        }),
        None,
    );
    // Without owner-only files there is no token request and nothing on disk.
    let refused = super::app::acquire(
        &env,
        env.github_app().unwrap(),
        false,
        None,
        false,
        None,
        |_| panic!("a token was requested"),
    );
    let message = refused.err().expect("unprotected token").to_string();
    assert!(
        message.contains("GitHub App sign-in is not available on Windows yet"),
        "{message}"
    );
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);

    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut first = crate::github_cli::gh_exec_request(vec!["api".into()], None, 1000);
    first.environment_mode =
        EnvironmentMode::ClearAndSet(vec![("GH_TOKEN".into(), "token-a".into())]);
    write_token("token-b"); // Another refresh installed B after A was bound.
    let second =
        super::retry_diagnostic_by_deadline(&env, &first, "gh: Bad credentials (HTTP 401)", None)
            .unwrap()
            .unwrap();
    let EnvironmentMode::ClearAndSet(pairs) = &second.environment_mode else {
        panic!("replacement must have a bound environment");
    };
    assert!(
        pairs
            .iter()
            .any(|(key, value)| key == "GH_TOKEN" && value == "token-b")
    );
    for diagnostic in [
        "gh: Resource not accessible by integration (HTTP 403)",
        "HTTP 502: Bad Gateway",
    ] {
        super::invalidate_diagnostic_by_deadline(&env, &second, diagnostic, None).unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains("token-b"));
    }
    write_token("token-c");
    super::invalidate_diagnostic_by_deadline(&env, &second, "gh: Bad credentials (HTTP 401)", None)
        .unwrap();
    assert!(std::fs::read_to_string(&path).unwrap().contains("token-c"));
    write_token("token-b");
    super::invalidate_diagnostic_by_deadline(&env, &second, "gh: Bad credentials (HTTP 401)", None)
        .unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}");

    // An offline gh child installs B while A is in flight and rejects both.
    write_token("token-b");
    let replacement = home.path().join("replacement");
    std::fs::copy(&path, &replacement).unwrap();
    write_token("token-a");
    let attempts = home.path().join("attempts");
    let gh = home.path().join("gh");
    let script = format!(
        "#!/bin/sh\necho \"$GH_TOKEN\" >> '{}'\ncp '{}' '{}'\necho 'gh: Bad credentials (HTTP 401)' >&2\nexit 1\n",
        attempts.display(),
        replacement.display(),
        path.display()
    );
    std::fs::write(&gh, script).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();
    let env = Env::from_vars([("PATH", format!("{}:/usr/bin:/bin", home.path().display()))])
        .with_github(env.github_app().cloned(), None);
    let request = crate::github_cli::gh_exec_request(vec!["api".into()], None, 10_000);
    let result = crate::github_quota::run_gh_request(&env, GithubCaller::Agent, &request).unwrap();
    assert!(!result.success);
    assert!(result.stderr.contains("HTTP 401"));
    assert_eq!(
        std::fs::read_to_string(attempts).unwrap(),
        "token-a\ntoken-b\n"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}");
}
