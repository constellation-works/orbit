//! Security-alert collection for an explicitly named repository.
//!
//! The substitute `gh` rejects `repo view --repo` the way upstream `gh` does
//! (`unknown flag: --repo`) and accepts only a positional
//! `repo view <owner/name>`; it answers the alert queries (`api`, `pr`) with
//! `[]` unconditionally, so the exact repo-view call line is what catches a
//! `--repo` regression. `PATH` is process-global, so the body re-runs in an
//! isolated copy of this binary.

#![cfg(unix)]
#![allow(missing_docs)]

use orbit_common::OrbitError;
use orbit_common::process::run_bounded_capped;
use orbit_common::test_env;
use orbit_engine::execute_deterministic_action;
use orbit_engine::test_support::impl_test_host;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::time::Duration;

const CHILD_ENV: &str = "ORBIT_DEPENDABOT_COLLECT_CHILD";

const LOG_ENV: &str = "ORBIT_FAKE_GH_LOG";

const CHILD_DEADLINE: Duration = orbit_common::test_env::CHILD_TEST_DEADLINE;

const FAKE_GH: &str = r#"#!/bin/sh
set -eu
# gh runs under a cleared environment: only HOME reaches it, so state is files under it.
log=$HOME/calls
child=$(cat "$HOME/child")
printf '%s\n' "$*" >> "$log"
case "$1" in
  auth)
    if [ "${2:-}" != status ]; then
      echo "fake gh: unsupported call: $*" >&2
      exit 2
    fi
    exit 0
    ;;
  repo)
    if [ "${2:-}" != view ]; then
      echo "fake gh: unsupported call: $*" >&2
      exit 2
    fi
    if [ "$child" = "repo_view_failure_degrades_without_losing_alert_families" ]; then
      echo "transient repo view failure" >&2
      exit 1
    fi
    if [ "$child" = "repo_view_credential_shaped_stderr_is_redacted" ]; then
      echo "gh: authentication failed with token $(cat "$HOME/marker")" >&2
      exit 1
    fi
    for arg in "$@"; do
      if [ "$arg" = "--repo" ]; then
        echo "unknown flag: --repo" >&2
        exit 1
      fi
    done
    shift 2
    if [ "${1:-}" != "acme/orbit" ]; then
      echo "fake gh: repo view expected positional acme/orbit, got: $*" >&2
      exit 1
    fi
    printf '%s\n' '{"name":"orbit","nameWithOwner":"acme/orbit","defaultBranchRef":{"name":"agent-main"}}'
    ;;
  api)
    printf '%s\n' '[]'
    ;;
  pr)
    printf '%s\n' '[]'
    ;;
  *)
    echo "fake gh: unsupported call: $*" >&2
    exit 2
    ;;
esac
"#;

struct RootHost {
    root: String,
    /// The host's environment snapshot; the captured process one when `None`.
    env: Option<orbit_common::EnvSnapshot>,
}

impl_test_host! {
    impl HostEnvironment for RootHost {
    }
}

impl_test_host! {
    impl RuntimeHostRunSettings for RootHost {
        fn run_settings(&self) -> std::sync::Arc<orbit_engine::RunSettings> {
            std::sync::Arc::new(orbit_engine::RunSettings {
                execution: orbit_engine::ExecutionSettings::resolve(
                    &self.env.clone().unwrap_or_else(orbit_common::EnvSnapshot::capture),
                ),
                repo_root: Some(self.root.clone()),
                ..orbit_engine::RunSettings::default()
            })
        }
    }
}

impl_test_host! { impl RunLifecycle for RootHost {} }

impl_test_host! { impl ReviewGate for RootHost {} }

impl_test_host! { impl Dispatch for RootHost {} }

impl_test_host! { impl Recovery for RootHost {} }

/// A credential-shaped marker the fake `gh` prints to stderr. Built at
/// runtime so no secret-shaped literal sits in source; the name is
/// deliberately free of `SECRET`/`TOKEN`/etc. so env-value scrubbing cannot
/// hide a pattern-redaction gap.
fn credential_shaped_marker() -> String {
    format!("ghp_{}", "E".repeat(36))
}

#[test]
fn explicit_repository_reaches_alert_queries() {
    const TEST: &str = "explicit_repository_reaches_alert_queries";
    if std::env::var(CHILD_ENV).as_deref() != Ok(TEST) {
        spawn_isolated(TEST);
        return;
    }

    let root = tempfile::tempdir().expect("repo root");
    let host = RootHost {
        root: root.path().to_string_lossy().into_owned(),
        env: None,
    };
    let outcome = collect_alerts(&host, &json!({"repo": "acme/orbit"}))
        .expect("explicit repo collection reaches the alert queries");

    let snapshot = &outcome["dependabot_snapshot"];
    assert_eq!(outcome["phase"], "collect_dependabot_alerts");
    assert_eq!(snapshot["repository"]["full_name"], "acme/orbit");
    assert_eq!(snapshot["repository"]["name"], "orbit");
    assert_eq!(snapshot["repository"]["default_branch"], "agent-main");
    assert_eq!(snapshot["collection_status"], "fully_collected");
    assert_eq!(snapshot["collected"], true);
    assert_eq!(
        snapshot["code_scanning"]["collection_status"],
        "fully_collected"
    );
    assert_eq!(
        snapshot["secret_scanning"]["collection_status"],
        "fully_collected"
    );

    let calls =
        fs::read_to_string(std::env::var(LOG_ENV).expect("fake gh log")).expect("read gh calls");
    let lines: Vec<&str> = calls.lines().collect();
    assert!(
        lines.iter().any(|line| {
            *line == "repo view acme/orbit --json name,nameWithOwner,defaultBranchRef"
        }),
        "repo view must take the repository positionally: {lines:?}"
    );
    for endpoint in [
        "repos/acme/orbit/dependabot/alerts",
        "repos/acme/orbit/code-scanning/alerts",
        "repos/acme/orbit/secret-scanning/alerts",
    ] {
        assert!(
            lines.iter().any(|line| line.contains(endpoint)),
            "collection must query {endpoint} after repo view: {lines:?}"
        );
    }
}

#[test]
fn zero_alert_limit_clamps_to_one_and_empty_responses_are_fully_collected() {
    const TEST: &str = "zero_alert_limit_clamps_to_one_and_empty_responses_are_fully_collected";
    if std::env::var(CHILD_ENV).as_deref() != Ok(TEST) {
        spawn_isolated(TEST);
        return;
    }

    let root = tempfile::tempdir().expect("repo root");
    let host = RootHost {
        root: root.path().to_string_lossy().into_owned(),
        env: None,
    };
    let outcome = collect_alerts(&host, &json!({"repo": "acme/orbit", "max_alerts": 0}))
        .expect("zero alert limit should be clamped before building the query");

    let snapshot = &outcome["dependabot_snapshot"];
    assert_eq!(snapshot["collection_status"], "fully_collected");
    assert_eq!(snapshot["collected"], true);
    assert_eq!(snapshot["truncation"]["alerts_limit"], 1);
    assert_eq!(snapshot["truncation"]["alerts_at_cap"], false);
    assert_eq!(snapshot["open_alerts"], json!([]));
    assert_eq!(
        snapshot["code_scanning"]["collection_status"],
        "fully_collected"
    );
    assert_eq!(
        snapshot["secret_scanning"]["collection_status"],
        "fully_collected"
    );

    let calls =
        fs::read_to_string(std::env::var(LOG_ENV).expect("fake gh log")).expect("read gh calls");
    assert!(
        calls.lines().any(|line| {
            line.contains("repos/acme/orbit/dependabot/alerts") && line.contains("per_page=1")
        }),
        "the Dependabot request must use the minimum page size of one: {calls}"
    );
}

#[test]
fn repo_view_failure_degrades_without_losing_alert_families() {
    const TEST: &str = "repo_view_failure_degrades_without_losing_alert_families";
    if std::env::var(CHILD_ENV).as_deref() != Ok(TEST) {
        spawn_isolated(TEST);
        return;
    }

    let root = tempfile::tempdir().expect("repo root");
    let host = RootHost {
        root: root.path().to_string_lossy().into_owned(),
        env: None,
    };
    let outcome = collect_alerts(&host, &json!({"repo": "acme/orbit"}))
        .expect("repo view failure should not abort alert collection");

    let snapshot = &outcome["dependabot_snapshot"];
    assert_eq!(snapshot["repository"], json!({}));
    assert_eq!(snapshot["collected"], true);
    assert_eq!(snapshot["collection_status"], "partially_collected");
    for family in ["code_scanning", "secret_scanning"] {
        assert_eq!(snapshot[family]["collected"], true, "{family} family");
        assert_eq!(
            snapshot[family]["collection_status"], "fully_collected",
            "{family} family"
        );
    }
    assert!(snapshot["query_errors"].as_array().is_some_and(|errors| {
        errors.iter().any(|error| {
            error["query"] == "repo_view"
                && error["retryable"] == true
                && error["error"]
                    .as_str()
                    .is_some_and(|message| message.contains("transient repo view failure"))
        })
    }));

    let calls =
        fs::read_to_string(std::env::var(LOG_ENV).expect("fake gh log")).expect("read gh calls");
    let lines: Vec<&str> = calls.lines().collect();
    for endpoint in [
        "repos/acme/orbit/dependabot/alerts",
        "repos/acme/orbit/code-scanning/alerts",
        "repos/acme/orbit/secret-scanning/alerts",
    ] {
        assert!(
            lines.iter().any(|line| line.contains(endpoint)),
            "collection must query {endpoint} after repo view failure: {lines:?}"
        );
    }
    assert!(
        lines.iter().any(|line| line.starts_with("pr list")),
        "collection must query Dependabot pull requests after repo view failure: {lines:?}"
    );
}

#[test]
fn repo_view_credential_shaped_stderr_is_redacted() {
    const TEST: &str = "repo_view_credential_shaped_stderr_is_redacted";
    if std::env::var(CHILD_ENV).as_deref() != Ok(TEST) {
        spawn_isolated(TEST);
        return;
    }

    let marker = credential_shaped_marker();
    let root = tempfile::tempdir().expect("repo root");
    let host = RootHost {
        root: root.path().to_string_lossy().into_owned(),
        env: None,
    };
    let outcome = collect_alerts(&host, &json!({"repo": "acme/orbit"}))
        .expect("repo view failure should not abort alert collection");

    let snapshot = &outcome["dependabot_snapshot"];
    assert_eq!(snapshot["repository"], json!({}));
    assert_eq!(snapshot["collected"], true);
    assert_eq!(snapshot["collection_status"], "partially_collected");
    for family in ["code_scanning", "secret_scanning"] {
        assert_eq!(snapshot[family]["collected"], true, "{family} family");
        assert_eq!(
            snapshot[family]["collection_status"], "fully_collected",
            "{family} family"
        );
    }
    let errors = snapshot["query_errors"]
        .as_array()
        .expect("repo view failure must be reported");
    let message = errors
        .iter()
        .find(|error| error["query"] == "repo_view")
        .and_then(|error| error["error"].as_str())
        .expect("repo_view query error");
    assert!(
        !message.contains(&marker),
        "credential-shaped gh stderr must not survive the sweep boundary: {message}"
    );
    assert!(
        message.contains("[REDACTED_SECRET]"),
        "the marker must be visibly scrubbed rather than silently absent: {message}"
    );
    assert!(
        message.contains("gh repo view"),
        "the failed operation must stay named after redaction: {message}"
    );

    let encoded = serde_json::to_string(&outcome).expect("encode outcome");
    assert!(
        !encoded.contains(&marker),
        "the marker must not appear anywhere in the outcome"
    );
}

/// An App-mode host whose `gh` is the fixture and whose key file is absent.
fn app_host(scratch: &std::path::Path) -> (RootHost, orbit_common::env::GithubApp) {
    let app = orbit_common::env::GithubApp {
        client_id: "Iv1.test".to_string(),
        installation_id: 99,
        private_key: scratch.join("missing.pem"),
        global_dir: scratch.join("global"),
    };
    fs::create_dir_all(&app.global_dir).expect("global dir");
    let env = orbit_common::EnvSnapshot::from_vars([
        ("PATH", format!("{}:/usr/bin:/bin", scratch.display())),
        ("HOME", scratch.display().to_string()),
    ])
    .with_github(Some(app.clone()), Some("test"));
    let host = RootHost {
        root: scratch.to_string_lossy().into_owned(),
        env: Some(env),
    };
    (host, app)
}

fn write_fixture_gh(scratch: &std::path::Path) -> std::path::PathBuf {
    let calls = scratch.join("gh-calls");
    let gh = scratch.join("gh");
    fs::write(
        &gh,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
            calls.display()
        ),
    )
    .expect("write fixture gh");
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).expect("chmod fixture gh");
    calls
}

fn capability(outcome: &Value) -> &Value {
    assert_eq!(
        outcome["dependabot_snapshot"]["collected"], false,
        "{outcome}"
    );
    &outcome["dependabot_snapshot"]["capability"]
}

#[test]
fn missing_app_key_is_not_an_absent_gh() {
    let scratch = tempfile::tempdir().expect("scratch");
    let calls = write_fixture_gh(scratch.path());
    let (host, _app) = app_host(scratch.path());
    let outcome = collect_alerts(&host, &json!({"repo": "acme/orbit"})).expect("outcome");
    let capability = capability(&outcome);
    assert_eq!(capability["available"], true, "{outcome}");
    assert_eq!(capability["authenticated"], false, "{outcome}");
    assert!(
        capability["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("GitHub App credential was refused")),
        "{outcome}"
    );
    // No personal-login fallback: gh never ran.
    assert!(!calls.exists(), "gh must not run: {outcome}");
}

#[test]
fn gh_that_cannot_start_is_absent() {
    let scratch = tempfile::tempdir().expect("scratch");
    let host = RootHost {
        root: scratch.path().to_string_lossy().into_owned(),
        env: Some(orbit_common::EnvSnapshot::from_vars([(
            "PATH",
            scratch.path().display().to_string(),
        )])),
    };
    let outcome = collect_alerts(&host, &json!({"repo": "acme/orbit"})).expect("outcome");
    let capability = capability(&outcome);
    assert_eq!(capability["available"], false, "{outcome}");
    assert_eq!(capability["authenticated"], false, "{outcome}");
    assert!(
        capability["detail"]
            .as_str()
            .is_some_and(|detail| detail.starts_with("GitHub CLI is unavailable on this host: ")),
        "{outcome}"
    );
}

#[test]
fn local_quota_hold_keeps_its_reason_and_runs_nothing() {
    use orbit_tools::github_quota::{
        self, GithubQuotaPolicy, GithubQuotaStore, ObservedQuota, RateLimitAnswer,
    };
    let scratch = tempfile::tempdir().expect("scratch");
    let records = tempfile::tempdir().expect("records");
    let calls = write_fixture_gh(scratch.path());
    let (host, app) = app_host(scratch.path());
    orbit_tools::github_auth::app::seed_installation_cache(&app, "installation-token")
        .expect("seed cache");
    let store = GithubQuotaStore::new(records.path().to_path_buf());
    let policy = GithubQuotaPolicy::default();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    store.refresh_if_due(
        &policy,
        &format!("github.com-installation-{}", app.installation_id),
        now,
        &|| {
            RateLimitAnswer::Known(std::collections::BTreeMap::from([(
                github_quota::RESOURCE_CORE.to_string(),
                ObservedQuota {
                    limit: 5000,
                    remaining: 0,
                    reset_epoch_seconds: now + 1200,
                },
            )]))
        },
    );
    let outcome = github_quota::with_scoped_guard(store, policy, || {
        collect_alerts(&host, &json!({"repo": "acme/orbit"})).expect("outcome")
    });
    let capability = capability(&outcome);
    assert_eq!(capability["available"], true, "{outcome}");
    assert_eq!(capability["authenticated"], false, "{outcome}");
    let detail = capability["detail"].as_str().expect("detail");
    assert!(detail.contains("quota guard held"), "{outcome}");
    assert!(detail.contains("exhausted"), "{outcome}");
    assert!(!calls.exists(), "the held read must not run: {outcome}");
}

/// Collects alerts through the production deterministic dispatcher under the
/// literal action name, so a missing or misrouted handler fails these scenarios.
fn collect_alerts(host: &RootHost, input: &Value) -> Result<Value, OrbitError> {
    execute_deterministic_action(
        host,
        "collect_dependabot_alerts",
        &json!({}),
        input,
        false,
        &HashMap::new(),
        None,
    )
}

fn spawn_isolated(test: &str) {
    let sandbox = tempfile::tempdir_in(test_env::canonical_temp_dir()).expect("sandbox");
    let bin = sandbox.path().join("bin");
    fs::create_dir_all(&bin).expect("bin dir");
    let gh = bin.join("gh");
    fs::write(&gh, FAKE_GH).expect("write fake gh");
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).expect("chmod fake gh");
    let log = sandbox.path().join("calls");
    fs::write(sandbox.path().join("child"), test).expect("write child name");
    fs::write(sandbox.path().join("marker"), credential_shaped_marker()).expect("write marker");
    let mut path = vec![bin];
    path.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));

    let qualified = format!(
        "{}::{test}",
        module_path!().split_once("::").expect("test module").1
    );
    let mut command = Command::new(std::env::current_exe().expect("test executable"));
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy();
        if name.starts_with("ORBIT_") || name.starts_with("GIT_") || name.starts_with("GH_") {
            command.env_remove(name.as_ref());
        }
    }
    command
        .args(["--exact", &qualified, "--nocapture", "--test-threads=1"])
        .current_dir(sandbox.path())
        .env_remove("GITHUB_TOKEN")
        .env_remove("GITHUB_ENTERPRISE_TOKEN")
        .env(CHILD_ENV, test)
        .env(LOG_ENV, &log)
        .env("PATH", std::env::join_paths(path).expect("PATH"))
        .env("HOME", sandbox.path())
        .env("TMPDIR", sandbox.path());
    let output = run_bounded_capped(&mut command, CHILD_DEADLINE, 1024 * 1024)
        .unwrap_or_else(|error| panic!("{test} did not finish in its isolated child: {error}"));
    test_env::assert_child_test_passed(&qualified, output.status, output.stdout, output.stderr);
}
