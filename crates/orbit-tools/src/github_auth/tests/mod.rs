//! Security invariants of the one `gh` request builder, and the refusal
//! classification table every lane shares.

use orbit_common::Env;
use orbit_exec::{EnvironmentMode, ExecRequest};

use crate::github_auth::refusal::{GithubRefusal, classify_github_refusal};
use crate::github_auth::{
    GhCliCredential, GithubAuthMode, GithubCredentialProvider, bind_gh_environment,
    credential_provider, gh_environment,
};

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
        names(&gh_environment(&host_env())),
        [
            "GH_CONFIG_DIR",
            "GH_HOST",
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "HOME",
            "PATH"
        ]
    );
    assert!(GhCliCredential.gh_credential(&host_env()).is_empty());
    let (provider, _) = credential_provider();
    assert_eq!(provider.mode(), GithubAuthMode::Gh);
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
    let expected = gh_environment(&host_env());
    for unbound in [
        request.clone(),
        ExecRequest {
            environment_mode: EnvironmentMode::Inherit,
            ..request.clone()
        },
    ] {
        assert!(matches!(
            bind_gh_environment(&host_env(), &unbound).environment_mode,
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
            bind_gh_environment(&host_env(), &composed).environment_mode,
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
