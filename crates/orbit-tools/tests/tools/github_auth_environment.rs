//! Lane L4: the `github.*` tools' `gh` children run under the cleared `gh`
//! environment. They inherited the whole parent environment, provider keys
//! included, before every `gh` request went through one builder.

use orbit_tools::github_quota::FixtureGh;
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
