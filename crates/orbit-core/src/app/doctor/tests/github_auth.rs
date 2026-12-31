//! The `github-auth` row against a substitute `gh`: it names the permission
//! GitHub refuses and the required permissions its reads cannot verify, and
//! runs no GitHub request outside the operator's `orbit doctor`.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use crate::app::doctor::WorkspaceDoctorStatus;
use crate::app::doctor::github_auth::{github_auth_row, probe_parse_remote};

const GH: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> "$(dirname "$0")/calls"
case "$*" in
  "api user --jq .login") echo operator ;;
  "api repos/acme/orbit --jq .default_branch") echo main ;;
  *check-runs*)
    if [ -e "$(dirname "$0")/all-reads-ok" ]; then
      echo '{}'; exit 0
    fi
    if [ -e "$(dirname "$0")/inconclusive" ]; then
      echo 'gh: Bad Gateway (HTTP 502)' >&2; exit 1
    fi
    echo 'gh: Resource not accessible by integration (HTTP 403)' >&2; exit 1 ;;
  *code-scanning*) echo 'gh: no analysis found (HTTP 404)' >&2; exit 1 ;;
  *) echo '{}' ;;
esac
"#;

fn checkout(root: &Path, origin: &str) -> orbit_common::Env {
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("gh"), GH).unwrap();
    std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o700)).unwrap();
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let mut command = std::process::Command::new("git");
        command.args(args).current_dir(&repo);
        let output = orbit_common::process::run_bounded_capped(
            &mut command,
            std::time::Duration::from_secs(30),
            1 << 16,
        )
        .unwrap();
        assert!(output.status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["remote", "add", "origin", origin]);
    orbit_common::Env::from_vars([
        (
            "PATH".to_string(),
            format!("{}:/usr/bin:/bin", bin.display()),
        ),
        ("HOME".to_string(), root.display().to_string()),
    ])
}

fn calls(root: &Path) -> String {
    std::fs::read_to_string(root.join("bin/calls")).unwrap_or_default()
}

/// GitHub requests run only from the operator's `orbit doctor`, never from
/// the dashboard or the workspace catalog, and never for a remote off GitHub;
/// the operator's run names the permission GitHub refuses and the required
/// ones it cannot verify.
#[test]
fn github_probes_run_only_for_the_operator_and_name_the_refused_permission() {
    let root = tempfile::tempdir().unwrap();
    let env = checkout(root.path(), "https://git.example.com/acme/orbit.git");
    let row = github_auth_row(&root.path().join("repo"), &env, true);
    assert_eq!(row.status, WorkspaceDoctorStatus::Skipped);
    assert!(row.message.contains("git.example.com"), "{}", row.message);
    assert_eq!(
        calls(root.path()),
        "",
        "no gh request for a remote off GitHub"
    );

    let root = tempfile::tempdir().unwrap();
    let env = checkout(root.path(), "git@github.com:acme/orbit.git");
    let row = github_auth_row(&root.path().join("repo"), &env, false);
    assert_eq!(row.status, WorkspaceDoctorStatus::Skipped);
    assert!(
        row.message.contains("github.com/acme/orbit"),
        "{}",
        row.message
    );
    assert_eq!(
        calls(root.path()),
        "",
        "no gh request outside the operator's run"
    );

    let row = github_auth_row(&root.path().join("repo"), &env, true);
    assert_eq!(row.check_name, "github-auth");
    assert_eq!(
        row.status,
        WorkspaceDoctorStatus::Warning,
        "{}",
        row.message
    );
    let message = &row.message;
    assert!(message.contains("mode gh (default)"), "{message}");
    assert!(message.contains("identity operator"), "{message}");
    assert!(
        message.contains("remote github.com/acme/orbit reachable"),
        "{message}"
    );
    assert!(message.contains("checks=read refused"), "{message}");
    assert!(
        message.contains("pull_requests=write read granted only, unverified"),
        "{message}"
    );
    assert!(message.contains("workflows=write not probed"), "{message}");
    assert!(
        message.contains("security_events=read not found"),
        "{message}"
    );
    let remediation = row.remediation.unwrap();
    assert!(remediation.contains("Grant checks=read"), "{remediation}");
    assert!(
        calls(root.path()).contains("repos/acme/orbit/commits/main/check-runs"),
        "the checks probe reads the default branch: {}",
        calls(root.path())
    );

    // A read shows read access only, and a probe that cannot answer shows
    // nothing: both leave a required permission unverified and the row unhealthy.
    std::fs::remove_file(root.path().join("bin/calls")).unwrap();
    std::fs::write(root.path().join("bin/inconclusive"), "").unwrap();
    let row = github_auth_row(&root.path().join("repo"), &env, true);
    let message = &row.message;
    assert_eq!(row.status, WorkspaceDoctorStatus::Warning, "{message}");
    assert!(message.contains("metadata=read granted"), "{message}");
    assert!(
        message.contains("pull_requests=write read granted only, unverified"),
        "{message}"
    );
    assert!(message.contains("checks=read unknown"), "{message}");
    assert!(message.contains("HTTP 502)), unverified"), "{message}");
    assert!(!message.contains("checks=read refused"), "{message}");
    let remediation = row.remediation.unwrap();
    assert!(
        remediation.contains("cannot verify")
            && remediation.contains("pull_requests=write")
            && remediation.contains("checks=read"),
        "{remediation}"
    );
    assert!(!remediation.contains("Grant"), "{remediation}");
    for call in calls(root.path()).lines() {
        assert!(
            call.starts_with("api ") && !call.contains("-X") && !call.contains("--method"),
            "doctor sends only read requests: {call}"
        );
    }

    // When every required read succeeds and only write permissions remain
    // unconfirmed by read-only probes, the row is informational with no next step.
    std::fs::remove_file(root.path().join("bin/inconclusive")).unwrap();
    std::fs::write(root.path().join("bin/all-reads-ok"), "").unwrap();
    let row = github_auth_row(&root.path().join("repo"), &env, true);
    assert_eq!(row.status, WorkspaceDoctorStatus::Info, "{}", row.message);
    assert!(
        row.message
            .contains("pull_requests=write read granted only, unverified"),
        "{}",
        row.message
    );
    assert_eq!(row.remediation, None);
}

#[test]
fn parses_github_remote_forms() {
    for url in [
        "https://github.com/acme/orbit.git",
        "https://token@github.com/acme/orbit",
        "git@github.com:acme/orbit.git",
        "ssh://git@github.com:22/acme/orbit.git",
    ] {
        assert_eq!(
            probe_parse_remote(url),
            Some(("github.com".to_string(), Some("acme/orbit".to_string()))),
            "{url}"
        );
    }
    assert_eq!(probe_parse_remote("/srv/git/orbit.git"), None);
}
