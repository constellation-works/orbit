#![allow(missing_docs)]
// Tests use unwrap/expect to keep fixture setup readable.
#![allow(clippy::expect_used, clippy::unwrap_used)]

//! `github.auth.status` on an execution lane that holds no GitHub credentials.
//!
//! This is the lane GitHub-backed CI discovery has to survive: a sandbox that
//! denies reading the GitHub CLI's configuration and an execution environment
//! that forwards no GitHub token. The preflight must come back as an ordinary
//! result naming the missing capability — not as a tool error, and never as
//! something a caller could mistake for a clean CI pipeline. Inside an agent
//! sandbox with no broker, the reads are refused up front instead.

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use serde_json::Value;
use std::path::{Path, PathBuf};
use tempfile::{TempDir, tempdir};

struct Lane {
    _temp: TempDir,
    home: PathBuf,
    work: PathBuf,
    path: PathBuf,
}

impl Lane {
    /// A workspace whose `PATH` holds only what the fixture puts there, so a
    /// GitHub CLI is present exactly when a test installs one.
    fn new() -> Self {
        let temp = tempdir().expect("tempdir");
        let home = temp.path().join("home");
        let work = temp.path().join("work");
        let path = temp.path().join("bin");
        for dir in [&home, &work, &path] {
            std::fs::create_dir_all(dir).expect("create fixture dir");
        }
        // The lane's cwd is `work`. Lookup walks past a Git root to the
        // nearest `.orbit`, which a managed TMPDIR finds in the enclosing
        // checkout. Seal that walk on this lane.
        crate::git_repo::seal_lookup_boundary(&work);
        Self {
            _temp: temp,
            home,
            work,
            path,
        }
    }

    /// Install a stand-in `gh` that behaves like an unauthenticated one: it
    /// runs, and it reports that it has no usable credentials.
    fn install_unauthenticated_gh(&self) {
        let script = "#!/bin/sh\necho 'gh: To get started with GitHub CLI, please run: gh auth login' >&2\nexit 1\n";
        let gh = self.path.join("gh");
        std::fs::write(&gh, script).expect("write gh stub");
        set_executable(&gh);
        test_env::prime_executable(&mut std::process::Command::new(&gh));
    }

    fn preflight(&self) -> Value {
        let mut command = cargo_bin_cmd!("orbit");
        // ORB-11300: `tool run` resolves its runtime from ambient routing
        // before it ever reaches the stub `gh` on PATH.
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        let output = command
            .current_dir(&self.work)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("PATH", &self.path)
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .args(["tool", "run", "github.auth.status"])
            .output()
            .expect("run github.auth.status");

        assert!(
            output.status.success(),
            "a lane without credentials must still complete the preflight: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("preflight returns JSON")
    }
}

#[cfg(unix)]
fn set_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = std::fs::metadata(path)
        .expect("stub metadata")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(path, permissions).expect("mark stub executable");
}

#[cfg(not(unix))]
fn set_executable(_path: &Path) {}

#[test]
fn a_lane_without_a_github_cli_reports_the_surface_unavailable() {
    let lane = Lane::new();

    let preflight = lane.preflight();

    assert_eq!(preflight["available"], false);
    assert_eq!(preflight["authenticated"], false);
    assert!(
        preflight["detail"].as_str().is_some_and(|d| !d.is_empty()),
        "the outcome must carry a reason a summary can quote: {preflight}"
    );
}

#[cfg(unix)]
#[test]
fn a_lane_with_no_credentials_reports_unauthenticated_rather_than_failing() {
    let lane = Lane::new();
    lane.install_unauthenticated_gh();

    let preflight = lane.preflight();

    assert_eq!(
        preflight["available"], true,
        "the client is present; only the credential is missing: {preflight}"
    );
    assert_eq!(preflight["authenticated"], false);
    assert!(
        preflight["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("no usable credentials")),
        "the outcome must name the missing credential: {preflight}"
    );
}

/// Inside an agent sandbox (the plugin-tree mask's sentinel is the signal)
/// with no broker to reach, a GitHub read is refused with a capability error
/// naming the masked credentials and the missing broker, before `gh` runs and
/// prints its login prompt.
#[cfg(unix)]
#[test]
fn a_masked_sandbox_without_a_broker_names_the_cause() {
    let lane = Lane::new();
    lane.install_unauthenticated_gh();
    let plugins = lane.home.join(".orbit/state/plugins");
    std::fs::create_dir_all(&plugins).expect("plugin state tree");
    std::fs::write(plugins.join(".orbit-brokered"), "masked").expect("lay the mask sentinel");

    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    let output = command
        .current_dir(&lane.work)
        .env("HOME", &lane.home)
        .env("USERPROFILE", &lane.home)
        .env("PATH", &lane.path)
        .args(["tool", "run", "github.run.list"])
        .output()
        .expect("run github.run.list");

    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!output.status.success(), "{printed}");
    assert!(
        printed.contains("capability_denied")
            && printed.contains("~/.config/gh")
            && printed.contains("ORBIT_PLUGIN_BROKER")
            && !printed.contains("To get started"),
        "{printed}"
    );
}

#[cfg(unix)]
#[test]
fn configured_app_mode_selects_installation_credentials_for_registered_request() {
    use orbit_common::env::GithubApp;
    use std::collections::HashMap;

    let lane = Lane::new();
    let global_orbit = lane.home.join(".orbit");
    std::fs::create_dir_all(&global_orbit).expect("create global .orbit dir");
    std::fs::write(
        global_orbit.join("config.toml"),
        "[github]\nauth = \"app\"\n\n[machine.github.app]\nclient_id = \"Iv1.fixture\"\ninstallation_id = 4242\nprivate_key = \"~/.orbit/secrets/github-app.pem\"\n",
    )
    .expect("write global App config");
    let app = GithubApp {
        client_id: "Iv1.fixture".to_string(),
        installation_id: 4242,
        private_key: global_orbit.join("secrets/github-app.pem"),
        global_dir: global_orbit,
    };
    orbit_tools::github_auth::app::seed_installation_cache(&app, "fixture-installation-token")
        .expect("seed installation cache");

    let calls_path = lane.path.join("calls");
    let env_path = lane.path.join("environment");
    let gh_path = lane.path.join("gh");
    std::fs::write(
        &gh_path,
        format!(
            "#!/bin/sh\n[ \"$1\" = --warm-up ] && exit 0\nprintf '%s\\n' \"$*\" >> '{}'\n/usr/bin/env > '{}'\necho '{{}}'\n",
            calls_path.display(),
            env_path.display(),
        ),
    )
    .expect("write recording gh stub");
    set_executable(&gh_path);
    let mut warm_up = std::process::Command::new(&gh_path);
    warm_up.arg("--warm-up");
    test_env::prime_executable(&mut warm_up);

    let personal_gh_dir = lane.home.join("personal-gh-config");
    let run_registered = |tool: &str, input: Option<&str>| -> Value {
        let mut command = cargo_bin_cmd!("orbit");
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(&lane.work)
            .env("HOME", &lane.home)
            .env("USERPROFILE", &lane.home)
            .env("PATH", &lane.path)
            .env("GH_TOKEN", "operator-personal-token")
            .env("GITHUB_TOKEN", "operator-github-token")
            .env("GH_ENTERPRISE_TOKEN", "enterprise-token")
            .env("GITHUB_ENTERPRISE_TOKEN", "github-enterprise-token")
            .env("GH_HOST", "ghe.example.invalid")
            .env("GH_CONFIG_DIR", &personal_gh_dir)
            .env("ANTHROPIC_API_KEY", "provider-secret")
            .args(["tool", "run", tool]);
        if let Some(json_input) = input {
            command.args(["--input", json_input]);
        }
        let output = command.output().expect("run registered GitHub tool");
        assert!(
            output.status.success(),
            "{tool} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("tool output is JSON")
    };

    let read_env = || -> HashMap<String, String> {
        std::fs::read_to_string(&env_path)
            .expect("captured gh environment")
            .lines()
            .filter_map(|line| {
                line.split_once('=')
                    .map(|(k, v)| (k.to_string(), v.to_string()))
            })
            .collect()
    };

    // Global config selects App mode for github.auth.status.
    let status = run_registered("github.auth.status", None);
    assert_eq!(status["available"], true, "{status}");
    assert_eq!(status["authenticated"], true, "{status}");
    let calls = std::fs::read_to_string(&calls_path).expect("recorded gh calls");
    assert!(
        calls
            .lines()
            .any(|line| line == "api installation/repositories --silent"),
        "{calls}"
    );
    assert!(
        !calls
            .lines()
            .any(|line| line == "auth token" || line == "auth status"),
        "App mode must not probe personal gh login or auth token: {calls}"
    );
    let vars = read_env();
    assert_eq!(
        vars.get("GH_TOKEN").map(String::as_str),
        Some("fixture-installation-token"),
        "{vars:?}"
    );
    assert_eq!(
        vars.get("GH_HOST").map(String::as_str),
        Some("github.com"),
        "{vars:?}"
    );
    for forbidden in [
        "GITHUB_TOKEN",
        "GH_ENTERPRISE_TOKEN",
        "GITHUB_ENTERPRISE_TOKEN",
        "GH_CONFIG_DIR",
        "ANTHROPIC_API_KEY",
    ] {
        assert!(!vars.contains_key(forbidden), "unexpected {forbidden}");
    }

    // Workspace override back to default gh mode restores personal GH auth
    // while keeping provider secrets out of gh.
    let workspace_orbit = lane.work.join(".orbit");
    std::fs::create_dir_all(&workspace_orbit).expect("create workspace .orbit dir");
    std::fs::write(
        workspace_orbit.join("config.toml"),
        "[github]\nauth = \"gh\"\n",
    )
    .expect("write workspace gh override");
    std::fs::remove_file(&calls_path).expect("clear calls log");
    std::fs::remove_file(&env_path).expect("clear env log");

    let gh_status = run_registered("github.auth.status", None);
    assert_eq!(gh_status["available"], true, "{gh_status}");
    assert_eq!(gh_status["authenticated"], true, "{gh_status}");
    let gh_calls = std::fs::read_to_string(&calls_path).expect("recorded gh-mode calls");
    assert!(
        gh_calls.lines().any(|line| line == "auth status"),
        "{gh_calls}"
    );
    let gh_vars = read_env();
    assert_eq!(
        gh_vars.get("GH_TOKEN").map(String::as_str),
        Some("operator-personal-token"),
        "{gh_vars:?}"
    );
    assert_eq!(
        gh_vars.get("GITHUB_TOKEN").map(String::as_str),
        Some("operator-github-token"),
        "{gh_vars:?}"
    );
    assert_eq!(
        gh_vars.get("GH_HOST").map(String::as_str),
        Some("ghe.example.invalid"),
        "{gh_vars:?}"
    );
    assert_eq!(
        gh_vars.get("GH_CONFIG_DIR").map(String::as_str),
        Some(personal_gh_dir.to_string_lossy().as_ref()),
        "{gh_vars:?}"
    );
    assert!(!gh_vars.contains_key("ANTHROPIC_API_KEY"), "{gh_vars:?}");
}
