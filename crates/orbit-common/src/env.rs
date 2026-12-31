//! The one capture of the process environment.
//!
//! Each binary's `main` calls [`Env::capture`] once, before logging starts,
//! and passes the value to composition. [`env_vars`](crate::env_vars)
//! declares every fixed name and gives each a typed accessor on [`Env`];
//! [`Env::var`] and [`Env::vars`] serve a name known only at run time and a
//! child process's environment.
//!
//! It also counts the live scoped test environments, so readers of the
//! environment can tell when it changes between calls.

#![expect(
    clippy::disallowed_methods,
    reason = "This module owns the process snapshot and scoped test environment mutations"
)]

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Prefix of the test hooks. [`Env::var`] suppresses these names outside
/// tests and `test-support` builds, while `#[debug_hook]` typed accessors
/// also read them in debug builds.
const TEST_HOOK_PREFIX: &str = "ORBIT_TEST_";

/// Scoped test environments alive in this process.
static ACTIVE_SCOPED_ENVS: AtomicUsize = AtomicUsize::new(0);

/// Host-owned GitHub App settings. Never serialized into a child environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GithubApp {
    /// App client identifier and installation, validated at configuration admission.
    pub client_id: String,
    /// Positive installation id.
    pub installation_id: u64,
    /// Absolute private key path, never its contents.
    pub private_key: std::path::PathBuf,
    /// Global state root, independent of the selected checkout.
    pub global_dir: std::path::PathBuf,
}

// Two names on purpose. rustdoc names a type's page after the type, and the
// sandbox denies a worker writes to `*.env.*`, which `struct.Env.html` matches.
// Hidden, this name gets no page. Code goes on writing `Env`; do not rename its
// uses. Kept while workspaces still carry their own copy of `default.yaml`,
// which intentionally turns off the stock rustdoc exception.
#[doc(hidden)]
pub type Env = EnvSnapshot;

/// An immutable snapshot of the process environment.
///
/// Cloning shares the snapshot. Nothing changes it after construction, so a
/// variable set after capture is not seen.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct EnvSnapshot {
    app: Option<Arc<GithubApp>>,
    app_selected: bool,
    github_source: Option<&'static str>,
    vars: Arc<BTreeMap<OsString, OsString>>,
}

impl EnvSnapshot {
    /// Capture the process environment. Call this once, in `main`.
    #[must_use]
    pub fn capture() -> Self {
        Self::from_vars(std::env::vars_os())
    }

    /// Build an environment from a given variable list without reading the
    /// process environment. A repeated name keeps its last value.
    #[must_use]
    pub fn from_vars<I, K, V>(vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<OsString>,
        V: Into<OsString>,
    {
        Self {
            app: None,
            app_selected: false,
            github_source: None,
            vars: Arc::new(
                vars.into_iter()
                    .map(|(name, value)| (name.into(), value.into()))
                    .collect(),
            ),
        }
    }

    /// Bind the host's resolved choice to this runtime, never to the process.
    #[must_use]
    pub fn with_github(mut self, app: Option<GithubApp>, source: Option<&'static str>) -> Self {
        self.app_selected = app.is_some();
        self.app = app.map(Arc::new);
        self.github_source = source;
        self
    }

    /// The host installation whose key and token cache require sandbox denies.
    pub fn protected_github_app(&self) -> Option<&GithubApp> {
        self.app.as_deref()
    }

    /// The active installation, when explicitly selected.
    pub fn github_app(&self) -> Option<&GithubApp> {
        self.app.as_deref().filter(|_| self.app_selected)
    }

    /// The layer that selected the mode.
    pub fn github_source(&self) -> &'static str {
        self.github_source.unwrap_or("default")
    }

    /// The value of a variable whose name is known only at run time, such as
    /// the secret a plugin manifest names. Fixed names use their accessor.
    /// A test hook is unset here outside tests and `test-support` builds.
    pub fn var(&self, name: &str) -> Option<&OsStr> {
        if !cfg!(any(test, feature = "test-support"))
            && name.get(..TEST_HOOK_PREFIX.len()).is_some_and(|prefix| {
                prefix == TEST_HOOK_PREFIX
                    || cfg!(windows) && prefix.eq_ignore_ascii_case(TEST_HOOK_PREFIX)
            })
        {
            return None;
        }
        self.get(name)
    }

    /// Every captured variable, ordered by name, for building a child
    /// process's environment.
    pub fn vars(&self) -> impl Iterator<Item = (&OsStr, &OsStr)> {
        self.vars
            .iter()
            .map(|(name, value)| (name.as_os_str(), value.as_os_str()))
    }

    /// The captured environment in the UTF-8 representation used by subprocess
    /// policies and configuration. Non-Unicode entries cannot be represented.
    pub fn utf8_vars(&self) -> impl Iterator<Item = (&str, &str)> {
        self.vars()
            .filter_map(|(name, value)| Some((name.to_str()?, value.to_str()?)))
    }

    pub(crate) fn get(&self, name: &str) -> Option<&OsStr> {
        let value = self.vars.get(OsStr::new(name));
        // Windows looks up environment names without regard to case. Keep
        // captured spelling for child inheritance, including the usual Path.
        #[cfg(windows)]
        let value = value.or_else(|| {
            self.vars.iter().find_map(|(key, value)| {
                key.to_str()
                    .is_some_and(|key| key.eq_ignore_ascii_case(name))
                    .then_some(value)
            })
        });
        value.map(OsString::as_os_str)
    }

    /// Retain the host binding when projecting an allowlisted environment.
    #[must_use]
    pub fn inherit_github(mut self, source: &Self) -> Self {
        self.app.clone_from(&source.app);
        self.app_selected = source.app_selected;
        self.github_source = source.github_source;
        self
    }

    /// Keep machine credential paths protected in workspaces using a personal login.
    #[must_use]
    pub fn use_personal_github(mut self) -> Self {
        self.app_selected = false;
        self
    }
}

/// Lists names only: captured values can hold credentials.
impl fmt::Debug for EnvSnapshot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Env")
            .field("names", &self.vars.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Set a process environment variable for the scoped test environment helpers.
///
/// # Safety
/// The caller must prevent concurrent access to the process environment.
pub(crate) unsafe fn set_process_var(name: &str, value: &str) {
    // SAFETY: the caller upholds the process-environment synchronization contract.
    unsafe { std::env::set_var(name, value) }
}

/// Remove a process environment variable for the test-process startup scrub.
///
/// # Safety
/// The caller must prevent concurrent access to the process environment.
pub(crate) unsafe fn remove_process_var(name: &str) {
    // SAFETY: the caller upholds the process-environment synchronization contract.
    unsafe { std::env::remove_var(name) }
}

/// Record that a scoped test environment has applied its variables.
pub(crate) fn enter_scoped_env() {
    ACTIVE_SCOPED_ENVS.fetch_add(1, Ordering::SeqCst);
}

/// Record that a scoped test environment has restored its variables.
pub(crate) fn leave_scoped_env() {
    ACTIVE_SCOPED_ENVS.fetch_sub(1, Ordering::SeqCst);
}

/// Whether a scoped test environment is changing variables between calls.
pub(crate) fn scoped_env_active() -> bool {
    ACTIVE_SCOPED_ENVS.load(Ordering::SeqCst) != 0
}
