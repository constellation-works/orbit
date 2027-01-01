//! Shared host-side GitHub CLI queries for the CI and security-alert sweeps.
//!
//! These engine-private reads use the host's existing credentials and
//! `NoSandbox`; only bounded, redacted evidence leaves the sweep boundary.
//! Request construction remains owned by `orbit_tools::github_cli`.

use orbit_common::OrbitError;
use orbit_common::security::redaction::{redact_all, redact_all_error};
use orbit_exec::{EnvironmentMode, ExecRequest};
use orbit_tools::{github_cli, github_quota};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

use super::input::{canonicalize_existing_dir, input_string_field};
use crate::context::{HostEnvironment, VcsEnvironment};

/// A GitHub client was absent or unauthenticated on this host, so no
/// evidence was gathered. Never a clean bill of health.
pub(super) const OUTCOME_CAPABILITY_UNAVAILABLE: &str = "capability_unavailable";

/// Whether a GitHub CLI exists on this host and holds usable credentials.
///
/// Neither answer is an error: a host that cannot reach GitHub has to be able
/// to report *that*, and an error return would be indistinguishable from the
/// query itself being broken.
#[derive(Debug, Clone)]
pub(in crate::executor::automation) struct AuthStatus {
    pub(in crate::executor::automation) available: bool,
    pub(in crate::executor::automation) authenticated: bool,
    pub(in crate::executor::automation) detail: String,
}

impl AuthStatus {
    pub(in crate::executor::automation) fn usable(&self) -> bool {
        self.available && self.authenticated
    }

    pub(in crate::executor::automation) fn to_json(&self) -> Value {
        json!({
            "available": self.available,
            "authenticated": self.authenticated,
            "detail": self.detail,
        })
    }
}

/// Query from the explicit checkout when supplied, otherwise the workspace
/// repository root. Both resolve to the same remote.
pub(super) fn query_root<H: HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
) -> Result<PathBuf, OrbitError> {
    match input_string_field(input, "workspace_path") {
        Some(path) => canonicalize_existing_dir(&path, "workspace_path"),
        None => Ok(PathBuf::from(host.run_settings().repo_root()?)),
    }
}

/// Run `gh` from `repo_root` under the cleared VCS environment, so it never
/// inherits the drain's provider credentials or ORBIT_* envelope. The sweeps
/// are background spenders of the host's GitHub quota: a read the guard
/// refuses returns its typed throttle and runs nothing.
pub(super) fn run_gh_process(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    mut request: ExecRequest,
) -> Result<orbit_exec::ExecutionResult, OrbitError> {
    request.current_dir = Some(repo_root.to_string_lossy().into_owned());
    request.environment_mode = EnvironmentMode::ClearAndSet(Vec::new());
    github_quota::run_gh_request(
        process_env.command_inputs(),
        github_quota::GithubCaller::Background,
        &request,
    )
}

/// Guard for `orbit_tools::github_cli::read_run_log_guarded`: put one `gh`
/// subprocess request under the cleared VCS environment, admitted as
/// `caller`'s read of the host's GitHub quota. The returned request carries
/// only the timeout budget left after admission; an exhausted budget is the
/// typed timeout and the read never starts.
pub(super) fn clear_gh_environment(
    process_env: &dyn VcsEnvironment,
    request: &ExecRequest,
    caller: github_quota::GithubCaller,
) -> Result<ExecRequest, OrbitError> {
    let mut request = request.clone();
    request.environment_mode = EnvironmentMode::ClearAndSet(Vec::new());
    github_quota::admit_gh_request_within_budget(process_env.command_inputs(), caller, &request)
}

pub(super) fn run_gh(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    request: ExecRequest,
    label: &str,
) -> Result<String, OrbitError> {
    let result = run_gh_process(process_env, repo_root, request).map_err(redact_all_error)?;
    // A rate limit stays typed, so the sweep can wait for its reset.
    github_cli::check_gh_read_result(&result, label).map_err(redact_all_error)?;
    Ok(result.stdout)
}

/// Probe host authentication, preserving each sweep's unavailable-detail prefix.
pub(super) fn auth_status(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    unavailable_prefix: &str,
) -> AuthStatus {
    let request = match github_cli::auth_status_request(&Value::Null) {
        Ok(request) => request,
        Err(error) => {
            return AuthStatus {
                available: false,
                authenticated: false,
                detail: format!("{unavailable_prefix}{}", redact_all(&error.to_string())),
            };
        }
    };
    // A missing `gh`, or a host that refuses to execute it, surfaces as a
    // spawn error. That is a capability answer, not a fault.
    match run_gh_process(process_env, repo_root, request) {
        Ok(result) if result.success => AuthStatus {
            available: true,
            authenticated: true,
            detail: "GitHub CLI is authenticated on this host".to_string(),
        },
        Ok(result) => AuthStatus {
            available: true,
            authenticated: false,
            detail: format!(
                "GitHub CLI is present but holds no usable credentials on this host: {}",
                redact_all(result.stderr.trim())
            ),
        },
        // Only a spawn failure says the CLI is absent. A refused App
        // credential or a local quota hold leaves an installed CLI, and the
        // reason stays in the detail; neither retries as a personal login.
        Err(error) => {
            let fault = github_cli::classify_probe_error(&error);
            let message = redact_all(&error.to_string());
            let detail = match fault {
                github_cli::AuthProbeFault::CliAbsent => format!("{unavailable_prefix}{message}"),
                github_cli::AuthProbeFault::CredentialRefused => {
                    format!(
                        "GitHub CLI is present but its GitHub App credential was refused: {message}"
                    )
                }
                github_cli::AuthProbeFault::QuotaHold => format!(
                    "GitHub CLI is present but the local quota guard held the credential check: {message}"
                ),
                github_cli::AuthProbeFault::NoCredentials
                | github_cli::AuthProbeFault::Unusable => {
                    format!(
                        "GitHub CLI is present but could not be checked on this host: {message}"
                    )
                }
            };
            AuthStatus {
                available: fault.available(),
                authenticated: false,
                detail,
            }
        }
    }
}
