//! The one place a GitHub credential enters a `gh` child.
//!
//! Every `gh` request Orbit starts for a workspace runs under
//! [`gh_environment`]: a cleared environment holding the baseline, the `gh`
//! allowlist ([`GH_ALLOWLIST`]) and what the active
//! [`GithubCredentialProvider`] adds. Nothing else of the parent process, a
//! provider key or the `ORBIT_*` envelope included, reaches `gh`.
//!
//! [`permission`] holds the GitHub permissions Orbit needs, read by `orbit
//! doctor` and the failure report; [`refusal`] types GitHub's credential and
//! permission refusals.

pub mod permission;
pub mod refusal;

use orbit_common::env_vars;
use orbit_common::security::child_env::AGENT_SUBPROCESS_BASELINE_VARS;
use orbit_exec::{EnvironmentMode, ExecRequest};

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
}

impl GithubAuthMode {
    /// The mode's configuration spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gh => "gh",
        }
    }
}

/// Where the active [`GithubAuthMode`] was decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GithubAuthModeSource {
    /// No configuration chose a mode; `gh` is the default.
    Default,
}

impl GithubAuthModeSource {
    /// How a report names the source.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
        }
    }
}

/// The source of the GitHub credential a `gh` child gets. Lanes never pick a
/// credential themselves: they take [`gh_environment`], which asks the active
/// provider.
pub trait GithubCredentialProvider: Sync {
    /// The mode this provider implements.
    fn mode(&self) -> GithubAuthMode;

    /// Variables this provider sets on a `gh` child over the allowlisted
    /// environment. A name it returns replaces the allowlisted value.
    fn gh_credential(&self, process_env: &orbit_common::Env) -> Vec<(String, String)>;
}

/// `gh` mode: the operator's login or token, passed through the allowlist.
/// It adds nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct GhCliCredential;

impl GithubCredentialProvider for GhCliCredential {
    fn mode(&self) -> GithubAuthMode {
        GithubAuthMode::Gh
    }

    fn gh_credential(&self, _process_env: &orbit_common::Env) -> Vec<(String, String)> {
        Vec::new()
    }
}

/// The active credential provider and where its mode was decided.
#[must_use]
pub fn credential_provider() -> (&'static dyn GithubCredentialProvider, GithubAuthModeSource) {
    static GH: GhCliCredential = GhCliCredential;
    (&GH, GithubAuthModeSource::Default)
}

/// The one environment every `gh` child runs under: the baseline and the
/// `gh` allowlist read from `process_env`, then the active provider's
/// variables.
#[must_use]
pub fn gh_environment(process_env: &orbit_common::Env) -> Vec<(String, String)> {
    let mut environment: Vec<(String, String)> = AGENT_SUBPROCESS_BASELINE_VARS
        .iter()
        .chain(GH_ALLOWLIST)
        .filter_map(|name| {
            process_env
                .var(name)
                .and_then(std::ffi::OsStr::to_str)
                .map(|value| ((*name).to_owned(), value.to_owned()))
        })
        .collect();
    let (provider, _) = credential_provider();
    for (name, value) in provider.gh_credential(process_env) {
        environment.retain(|(existing, _)| *existing != name);
        environment.push((name, value));
    }
    environment
}

/// `request` with its environment bound to [`gh_environment`] when it has none
/// of its own: a request [`crate::github_cli::gh_exec_request`] built (an
/// empty cleared environment) or one that would inherit the parent. A
/// request whose caller already composed a cleared environment keeps it.
#[must_use]
pub fn bind_gh_environment(process_env: &orbit_common::Env, request: &ExecRequest) -> ExecRequest {
    let mut bound = request.clone();
    if needs_gh_environment(request) {
        bound.environment_mode = EnvironmentMode::ClearAndSet(gh_environment(process_env));
    }
    bound
}

fn needs_gh_environment(request: &ExecRequest) -> bool {
    match &request.environment_mode {
        EnvironmentMode::Inherit => true,
        EnvironmentMode::ClearAndSet(pairs) => pairs.is_empty(),
    }
}

#[cfg(test)]
mod tests;
