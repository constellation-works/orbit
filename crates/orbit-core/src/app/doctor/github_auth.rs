//! The `github-auth` row: how Orbit authenticates to GitHub for this
//! workspace, as whom, which required permission the credential is refused
//! and which the probes cannot show. Its GitHub requests run only when the operator runs `orbit
//! doctor`; the dashboard's report names the mode and remote without them.

use orbit_common::Env;
use orbit_tools::github_auth;
use orbit_tools::github_auth::permission::{PermissionLevel, REQUIRED_PERMISSIONS, probe_endpoint};
use orbit_tools::github_auth::refusal::{GithubRefusal, classify_github_refusal};
use orbit_tools::github_quota::{GithubCaller, run_gh_request};
use std::path::Path;

use super::{WorkspaceDoctorResult, WorkspaceDoctorStatus};

const CHECK: &str = "github-auth";

/// Each doctor `gh` request's own deadline.
const PROBE_TIMEOUT_MS: u64 = 10_000;

/// What one permission probe found.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ProbeAnswer {
    /// GitHub answered a read that shows the whole required level.
    Granted,
    /// GitHub answered a read, which shows read access only; the required
    /// write level is unverified.
    ReadGranted,
    /// GitHub refused the read for want of the permission.
    Refused,
    /// GitHub rejected the credential itself.
    CredentialRefused,
    /// GitHub found nothing to read: the feature is off, or the credential
    /// cannot see the repository.
    NotFound,
    /// The answer says nothing about the permission.
    Unknown(String),
    /// GitHub offers no read that shows the permission.
    NotProbed,
}

impl ProbeAnswer {
    fn describe(&self) -> String {
        match self {
            Self::Granted => "granted".to_string(),
            Self::ReadGranted => "read granted only".to_string(),
            Self::Refused => "refused".to_string(),
            Self::CredentialRefused => "credential refused".to_string(),
            Self::NotFound => "not found (feature off, or no access)".to_string(),
            Self::Unknown(detail) => format!("unknown ({detail})"),
            Self::NotProbed => "not probed: GitHub offers no read that shows it".to_string(),
        }
    }
}

impl ProbeAnswer {
    /// The answer to a read that succeeded for a permission needing `level`.
    fn read_succeeded(level: PermissionLevel) -> Self {
        match level {
            PermissionLevel::Read => Self::Granted,
            PermissionLevel::Write => Self::ReadGranted,
        }
    }

    /// Whether the answer is neither sufficient evidence nor a refusal.
    fn unverified(&self) -> bool {
        matches!(
            self,
            Self::ReadGranted | Self::NotFound | Self::Unknown(_) | Self::NotProbed
        )
    }
}

/// A workspace remote on a GitHub host: the host and, when the URL names
/// one, the `owner/repo`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Remote {
    host: String,
    repository: Option<String>,
}

/// The `github-auth` row for the checkout at `repo_root`. `requests` is true
/// only for the operator's `orbit doctor`; without it no GitHub request runs.
pub(super) fn github_auth_row(
    repo_root: &Path,
    env: &Env,
    requests: bool,
) -> WorkspaceDoctorResult {
    let mode = format!(
        "mode {} ({})",
        github_auth::mode(env).as_str(),
        env.github_source()
    );
    let Some(url) = origin_url(repo_root, env) else {
        return row(
            WorkspaceDoctorStatus::Skipped,
            format!("{mode}; the workspace has no `origin` remote"),
            None,
        );
    };
    let Some(remote) = parse_remote(&url) else {
        return row(
            WorkspaceDoctorStatus::Skipped,
            format!("{mode}; the `origin` remote names no network host"),
            None,
        );
    };
    if !remote.host.eq_ignore_ascii_case("github.com") {
        return row(
            WorkspaceDoctorStatus::Skipped,
            format!("{mode}; remote host {} is not github.com", remote.host),
            None,
        );
    }
    let Some(repository) = remote.repository else {
        return row(
            WorkspaceDoctorStatus::Warning,
            format!("{mode}; the `origin` remote on github.com names no owner/repo"),
            Some("Point `origin` at the repository's github.com URL.".to_string()),
        );
    };
    if !requests {
        return row(
            WorkspaceDoctorStatus::Skipped,
            format!(
                "{mode}; remote github.com/{repository}; identity and permission probes run \
                 only from `orbit doctor`"
            ),
            None,
        );
    }
    if env.github_app().is_some() {
        return probe_app(repo_root, env, &mode, &repository);
    }
    probe_github(repo_root, env, &mode, &repository)
}

fn probe_app(root: &Path, env: &Env, mode: &str, repo: &str) -> WorkspaceDoctorResult {
    let record = match github_auth::app::verify(env) {
        Ok(record) => record,
        Err(error) => {
            return row(
                WorkspaceDoctorStatus::Warning,
                format!("{mode}; {error}"),
                Some("Check the host key file, installation, clock and network access.".into()),
            );
        }
    };
    let mut lines = vec![format!(
        "{mode}; identity {}; server clock offset {} s; repository selection {}",
        record.bot_login, record.clock_offset_seconds, record.repository_selection
    )];
    let reachable = gh(root, env, &["api", &format!("repos/{repo}"), "--silent"]);
    let mut healthy = reachable.is_ok();
    match reachable {
        Ok(_) => lines.push(format!("github.com/{repo} reachable")),
        Err(answer) => lines.push(format!(
            "github.com/{repo} access unverified ({})",
            answer.describe()
        )),
    }
    for entry in REQUIRED_PERMISSIONS {
        let level = record
            .permissions
            .get(entry.permission)
            .map_or("none", String::as_str);
        let granted = level == "write"
            || level == "admin"
            || (level == "read" && entry.level == PermissionLevel::Read);
        if !granted && !entry.optional {
            healthy = false;
        }
        lines.push(format!(
            "{}: {level}{} ({})",
            entry.label(),
            if entry.optional { " optional" } else { "" },
            entry.feature
        ));
    }
    if healthy {
        row(WorkspaceDoctorStatus::Ok, lines.join("\n"), None)
    } else {
        row(
            WorkspaceDoctorStatus::Warning,
            lines.join("\n"),
            Some(
                "Check repository access and required permissions on the GitHub App installation."
                    .into(),
            ),
        )
    }
}

fn probe_github(
    repo_root: &Path,
    env: &Env,
    mode: &str,
    repository: &str,
) -> WorkspaceDoctorResult {
    let identity = match gh(repo_root, env, &["api", "user", "--jq", ".login"]) {
        Ok(login) if !login.trim().is_empty() => login.trim().to_string(),
        Ok(_) => "unknown (GitHub returned no login)".to_string(),
        Err(answer) => format!("unknown ({})", answer.describe()),
    };
    let metadata = gh(
        repo_root,
        env,
        &[
            "api",
            &format!("repos/{repository}"),
            "--jq",
            ".default_branch",
        ],
    );
    let (reachable, reference) = match &metadata {
        Ok(branch) if !branch.trim().is_empty() => {
            ("reachable".to_string(), branch.trim().to_string())
        }
        Ok(_) => ("reachable".to_string(), "HEAD".to_string()),
        Err(answer) => (
            format!("unreachable ({})", answer.describe()),
            "HEAD".to_string(),
        ),
    };
    let mut lines = vec![format!(
        "{mode}; identity {identity}; remote github.com/{repository} {reachable}"
    )];
    let mut refused_required = Vec::new();
    let mut inconclusive_required = Vec::new();
    let mut unconfirmed_write_only = Vec::new();
    for permission in REQUIRED_PERMISSIONS {
        let answer = match (permission.probe, &metadata) {
            (None, _) => ProbeAnswer::NotProbed,
            // The metadata read above is this permission's probe.
            (Some(""), Ok(_)) => ProbeAnswer::read_succeeded(permission.level),
            (Some(""), Err(answer)) => answer.clone(),
            (Some(_), _) => probe_endpoint(permission, repository, &reference).map_or(
                ProbeAnswer::NotProbed,
                |endpoint| {
                    gh(repo_root, env, &["api", &endpoint, "--silent"]).map_or_else(
                        |answer| answer,
                        |_| ProbeAnswer::read_succeeded(permission.level),
                    )
                },
            ),
        };
        if !permission.optional
            && matches!(
                answer,
                ProbeAnswer::Refused | ProbeAnswer::CredentialRefused
            )
        {
            refused_required.push(permission.label());
        }
        let unverified = !permission.optional && answer.unverified();
        if !permission.optional {
            match answer {
                ProbeAnswer::ReadGranted => unconfirmed_write_only.push(permission.label()),
                ProbeAnswer::NotFound | ProbeAnswer::Unknown(_) | ProbeAnswer::NotProbed => {
                    inconclusive_required.push(permission.label());
                }
                _ => {}
            }
        }
        lines.push(format!(
            "{} {}{} (needed for {})",
            permission.label(),
            answer.describe(),
            if permission.optional {
                ", optional"
            } else if unverified {
                ", unverified"
            } else {
                ""
            },
            permission.feature
        ));
    }
    let message = lines.join("\n");
    if refused_required.is_empty() && inconclusive_required.is_empty() && metadata.is_ok() {
        let status = if unconfirmed_write_only.is_empty() {
            WorkspaceDoctorStatus::Ok
        } else {
            WorkspaceDoctorStatus::Info
        };
        return row(status, message, None);
    }
    let mut unverified_required = unconfirmed_write_only;
    unverified_required.extend(inconclusive_required);
    let mut steps = Vec::new();
    if !refused_required.is_empty() {
        steps.push(format!(
            "Grant {} to the credential `gh` uses (a fine-grained token's repository \
             permissions, or the login's scopes), then rerun `orbit doctor`.",
            refused_required.join(", ")
        ));
    }
    if !unverified_required.is_empty() {
        steps.push(format!(
            "The probes cannot verify {}: confirm each in the credential's permissions, or \
             check `gh auth status` and the network route to github.com and rerun `orbit doctor`.",
            unverified_required.join(", ")
        ));
    }
    if steps.is_empty() {
        steps.push(
            "Check `gh auth status` and the network route to github.com, then rerun `orbit \
             doctor`."
                .to_string(),
        );
    }
    row(
        WorkspaceDoctorStatus::Warning,
        message,
        Some(steps.join(" ")),
    )
}

/// Run one `gh` read under the cleared `gh` environment and the host's quota
/// guard: its stdout, or what its failure says about the credential.
fn gh(repo_root: &Path, env: &Env, args: &[&str]) -> Result<String, ProbeAnswer> {
    let request = orbit_tools::github_cli::gh_exec_request(
        args.iter().map(|arg| (*arg).to_string()).collect(),
        Some(repo_root.to_string_lossy().into_owned()),
        PROBE_TIMEOUT_MS,
    );
    let result = run_gh_request(env, GithubCaller::Background, &request).map_err(|error| {
        ProbeAnswer::Unknown(orbit_common::security::redaction::redact_all(
            &error.to_string(),
        ))
    })?;
    if result.success {
        return Ok(result.stdout);
    }
    if result.timed_out {
        return Err(ProbeAnswer::Unknown("timed out".to_string()));
    }
    Err(probe_failure(&result.stderr))
}

/// What a failed probe's diagnostic says about the permission.
fn probe_failure(stderr: &str) -> ProbeAnswer {
    match classify_github_refusal(stderr) {
        Some(GithubRefusal::Permission) => return ProbeAnswer::Refused,
        Some(GithubRefusal::Credential) => return ProbeAnswer::CredentialRefused,
        None => {}
    }
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("http 403") {
        ProbeAnswer::Refused
    } else if lower.contains("http 404") {
        ProbeAnswer::NotFound
    } else {
        let detail = orbit_common::security::redaction::redact_all(stderr.trim());
        ProbeAnswer::Unknown(detail.lines().last().unwrap_or_default().to_string())
    }
}

/// `origin`'s URL after `insteadOf` rewriting. Local: it reads the checkout's
/// configuration and contacts no remote.
fn origin_url(repo_root: &Path, env: &Env) -> Option<String> {
    let baseline = Env::from_vars(github_auth::baseline(env));
    let mut command = orbit_common::fs::git::sanitized_git_command(&baseline, repo_root);
    command
        .args(["ls-remote", "--get-url", "origin"])
        .env("GIT_OPTIONAL_LOCKS", "0");
    let output = orbit_common::process::run_bounded_capped(
        &mut command,
        orbit_common::fs::git::GIT_LOCAL_TIMEOUT,
        orbit_common::fs::git::GIT_OUTPUT_LIMIT,
    )
    .ok()?;
    let url = String::from_utf8_lossy(&output.stdout).trim().to_string();
    // Without an `origin`, Git echoes the name back.
    (output.status.success() && !url.is_empty() && url != "origin").then_some(url)
}

/// The host and `owner/repo` of an HTTPS, `ssh://` or scp-like Git URL.
fn parse_remote(url: &str) -> Option<Remote> {
    let (authority, path) = if let Some((_, rest)) = url.split_once("://") {
        rest.split_once('/')?
    } else {
        let (authority, path) = url.split_once(':')?;
        if authority.contains('/') {
            return None;
        }
        (authority, path)
    };
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = host.split(':').next().unwrap_or(host).to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    let mut segments = path
        .trim_matches('/')
        .trim_end_matches(".git")
        .split('/')
        .filter(|segment| !segment.is_empty());
    let repository = match (segments.next(), segments.next(), segments.next()) {
        (Some(owner), Some(repo), None) => Some(format!("{owner}/{repo}")),
        _ => None,
    };
    Some(Remote { host, repository })
}

fn row(
    status: WorkspaceDoctorStatus,
    message: String,
    remediation: Option<String>,
) -> WorkspaceDoctorResult {
    WorkspaceDoctorResult {
        check_name: CHECK.to_string(),
        status,
        message,
        remediation,
        call: None,
        duration_ms: 0,
    }
}

#[cfg(test)]
pub(super) fn probe_parse_remote(url: &str) -> Option<(String, Option<String>)> {
    parse_remote(url).map(|remote| (remote.host, remote.repository))
}
