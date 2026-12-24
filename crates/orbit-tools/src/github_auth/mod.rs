//! The one place a GitHub credential enters a `gh` child.
//!
//! Every `gh` request Orbit starts for a workspace runs under
//! [`gh_environment`]: a cleared environment holding the baseline, the `gh`
//! allowlist ([`GH_ALLOWLIST`]) and what the active
//! [`mode`] adds. Nothing else of the parent process, a
//! provider key or the `ORBIT_*` envelope included, reaches `gh`.
//!
//! [`permission`] holds the GitHub permissions Orbit needs, read by `orbit
//! doctor` and the failure report; [`refusal`] types GitHub's credential and
//! permission refusals.

pub mod app;
pub mod permission;
pub mod refusal;

use orbit_common::security::child_env::{AGENT_SUBPROCESS_BASELINE_VARS, env_pair};
use orbit_common::{EnvSnapshot, OrbitError, env_vars};
use orbit_exec::{EnvironmentMode, ExecRequest};
use std::time::Instant;

/// The names `gh` reads to find the host's GitHub credential: a token, the
/// host, the config location holding a stored login, and the session bus and
/// runtime directory a Linux login keyring answers on. A guarded read that
/// omitted the keyring pair saw no login for the same configured account.
/// None names a secret that is not already `gh`'s own credential route.
pub const GH_ALLOWLIST: &[&str] = &[
    env_vars::GH_TOKEN,
    env_vars::GITHUB_TOKEN,
    env_vars::GH_ENTERPRISE_TOKEN,
    env_vars::GITHUB_ENTERPRISE_TOKEN,
    env_vars::GH_HOST,
    env_vars::GH_CONFIG_DIR,
    env_vars::XDG_CONFIG_HOME,
    env_vars::XDG_RUNTIME_DIR,
    env_vars::DBUS_SESSION_BUS_ADDRESS,
];

/// How Orbit authenticates to GitHub.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GithubAuthMode {
    /// The operator's own `gh` login or `GH_TOKEN`.
    Gh,
    /// A host installation selected by the workspace.
    App,
}

impl GithubAuthMode {
    /// The mode's configuration spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gh => "gh",
            Self::App => "app",
        }
    }
}

/// Report selection without touching a private key or contacting GitHub.
pub fn mode(env: &EnvSnapshot) -> GithubAuthMode {
    if env.github_app().is_some() {
        GithubAuthMode::App
    } else {
        GithubAuthMode::Gh
    }
}

/// Public baseline for local host probes. Never includes an installation credential.
pub fn baseline(env: &EnvSnapshot) -> Vec<(String, String)> {
    AGENT_SUBPROCESS_BASELINE_VARS
        .iter()
        .filter_map(|name| env.var(name)?.to_str().map(|v| ((*name).into(), v.into())))
        .collect()
}

/// Build the environment of a GitHub CLI child. Installation credentials are
/// selected only from the runtime's admitted settings.
pub fn gh_environment(env: &EnvSnapshot) -> Result<Vec<(String, String)>, OrbitError> {
    gh_environment_by_deadline(env, None)
}

/// [`gh_environment`] bounded by a caller's remaining monotonic `deadline`.
/// Lock acquisition and both GitHub App token mint requests stay within
/// `deadline`, returning [`OrbitError::ProcessTimeout`] once it expires.
pub fn gh_environment_by_deadline(
    env: &EnvSnapshot,
    deadline: Option<Instant>,
) -> Result<Vec<(String, String)>, OrbitError> {
    let mut pairs = baseline(env);
    if env.github_app().is_some() {
        let record = app::installation(env, None, deadline)?;
        pairs.retain(|(name, _)| !GH_ALLOWLIST.contains(&name.as_str()));
        pairs.push((env_vars::GH_HOST.into(), "github.com".into()));
        pairs.push((env_vars::GH_TOKEN.into(), record.token));
    } else {
        pairs.extend(
            GH_ALLOWLIST
                .iter()
                .filter_map(|name| env.var(name)?.to_str().map(|v| ((*name).into(), v.into()))),
        );
    }
    Ok(pairs)
}

/// A cleared, already composed login request may carry caller-specific settings.
/// App mode replaces even a precomposed environment so a stale login cannot win.
/// Finite `request.timeout_ms` budgets bound App token acquisition and minting.
pub fn bind_gh_environment(
    env: &EnvSnapshot,
    request: &ExecRequest,
) -> Result<ExecRequest, OrbitError> {
    let deadline =
        crate::gh_budget::gh_request_deadline(request, crate::gh_budget::monotonic_now());
    bind_gh_environment_by_deadline(env, request, deadline)
}

/// [`bind_gh_environment`] bounded by an explicit caller `deadline`.
pub fn bind_gh_environment_by_deadline(
    env: &EnvSnapshot,
    request: &ExecRequest,
    deadline: Option<Instant>,
) -> Result<ExecRequest, OrbitError> {
    if env.github_app().is_some()
        && request.args.iter().enumerate().any(|(i, arg)| {
            let host = if arg == "--hostname" {
                request.args.get(i + 1).map(String::as_str)
            } else {
                arg.strip_prefix("--hostname=")
            };
            host.is_some_and(|host| !host.eq_ignore_ascii_case("github.com"))
        })
    {
        return Err(OrbitError::InvalidInput(
            "GitHub App authentication only supports github.com".into(),
        ));
    }
    let mut bound = request.clone();
    if env.github_app().is_some() && request.args == ["auth", "status"] {
        bound.args = ["api", "installation/repositories", "--silent"]
            .map(String::from)
            .to_vec();
    }
    if env.github_app().is_some() || needs_gh_environment(request) {
        let pairs = gh_environment_by_deadline(env, deadline)
            .map_err(|error| with_request_timeout(error, request))?;
        bound.environment_mode = EnvironmentMode::ClearAndSet(pairs);
    }
    Ok(bound)
}

/// A confirmed HTTP 401 did not perform the operation. Never retry a permission
/// refusal, timeout or ambiguous transport failure.
pub fn retry_rejected(
    env: &EnvSnapshot,
    request: &ExecRequest,
    result: &orbit_exec::ExecutionResult,
) -> Result<Option<ExecRequest>, OrbitError> {
    retry_rejected_by_deadline(env, request, result, None)
}

/// [`retry_rejected`] bounded by the caller's remaining monotonic `deadline`.
pub fn retry_rejected_by_deadline(
    env: &EnvSnapshot,
    request: &ExecRequest,
    result: &orbit_exec::ExecutionResult,
    deadline: Option<Instant>,
) -> Result<Option<ExecRequest>, OrbitError> {
    if result.success || result.timed_out {
        return Ok(None);
    }
    retry_diagnostic_by_deadline(env, request, &result.stderr, deadline)
}

/// Prepare a replacement for a supervised child with a confirmed authentication refusal.
pub fn retry_diagnostic(
    env: &EnvSnapshot,
    request: &ExecRequest,
    diagnostic: &str,
) -> Result<Option<ExecRequest>, OrbitError> {
    retry_diagnostic_by_deadline(env, request, diagnostic, None)
}

/// [`retry_diagnostic`] bounded by the caller's remaining monotonic `deadline`.
pub fn retry_diagnostic_by_deadline(
    env: &EnvSnapshot,
    request: &ExecRequest,
    diagnostic: &str,
    deadline: Option<Instant>,
) -> Result<Option<ExecRequest>, OrbitError> {
    if env.github_app().is_none() || !confirmed_401(diagnostic) {
        return Ok(None);
    }
    let mut retry = request.clone();
    if let EnvironmentMode::ClearAndSet(pairs) = &mut retry.environment_mode
        && let Some((_, value)) = pairs
            .iter_mut()
            .find(|(name, _)| name == env_vars::GH_TOKEN)
    {
        *value = app::installation(env, Some(value), deadline)
            .map_err(|error| with_request_timeout(error, request))?
            .token;
        return Ok(Some(retry));
    }
    Ok(None)
}

fn confirmed_401(diagnostic: &str) -> bool {
    diagnostic.lines().any(|line| {
        let line = line.trim().to_ascii_lowercase();
        line.starts_with("gh: ") && line.ends_with("(http 401)") || line.starts_with("http 401:")
    })
}

/// Invalidate the credential used by a final confirmed authentication refusal.
pub fn invalidate_diagnostic(
    env: &EnvSnapshot,
    request: &ExecRequest,
    diagnostic: &str,
) -> Result<(), OrbitError> {
    invalidate_diagnostic_by_deadline(env, request, diagnostic, None)
}

/// [`invalidate_diagnostic`] bounded by the caller's remaining monotonic `deadline`.
pub fn invalidate_diagnostic_by_deadline(
    env: &EnvSnapshot,
    request: &ExecRequest,
    diagnostic: &str,
    deadline: Option<Instant>,
) -> Result<(), OrbitError> {
    if confirmed_401(diagnostic)
        && let EnvironmentMode::ClearAndSet(pairs) = &request.environment_mode
        && let Some(token) = env_pair(pairs, env_vars::GH_TOKEN)
    {
        app::invalidate(env, token, deadline)?;
    }
    Ok(())
}

/// Invalidate a failed replacement without retrying it.
pub fn invalidate_rejected(
    env: &EnvSnapshot,
    request: &ExecRequest,
    result: &orbit_exec::ExecutionResult,
) -> Result<(), OrbitError> {
    invalidate_rejected_by_deadline(env, request, result, None)
}

/// [`invalidate_rejected`] bounded by the caller's remaining monotonic `deadline`.
pub fn invalidate_rejected_by_deadline(
    env: &EnvSnapshot,
    request: &ExecRequest,
    result: &orbit_exec::ExecutionResult,
    deadline: Option<Instant>,
) -> Result<(), OrbitError> {
    if !result.success && !result.timed_out {
        invalidate_diagnostic_by_deadline(env, request, &result.stderr, deadline)?;
    }
    Ok(())
}

fn with_request_timeout(error: OrbitError, request: &ExecRequest) -> OrbitError {
    match error {
        OrbitError::ProcessTimeout { detail, .. } => OrbitError::ProcessTimeout {
            timeout_ms: request.timeout_ms.unwrap_or_default(),
            detail,
        },
        other => other,
    }
}

fn needs_gh_environment(request: &ExecRequest) -> bool {
    match &request.environment_mode {
        EnvironmentMode::Inherit => true,
        EnvironmentMode::ClearAndSet(pairs) => pairs.is_empty(),
    }
}

#[cfg(test)]
mod tests;
