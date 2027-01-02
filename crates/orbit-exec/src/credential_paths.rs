//! The well-known credential locations no confined worker child may read.
//!
//! One list serves every OS-level confinement so the platforms cannot drift:
//! the macOS SBPL compiler emits each entry as a read deny, the Linux
//! Bubblewrap plan hides each existing entry behind a mask mount, and a
//! brokered plugin backend carries the same paths as read exclusions
//! ([`default_credential_read_denies`]). Entries that only exist on one
//! platform (`~/Library/Keychains`, `~/.mozilla/firefox`) are harmless on the
//! other: a path that is absent is denied by SBPL and skipped by Bubblewrap.
//! The same module resolves per-provider writable state roots
//! ([`provider_state_roots`]) so Linux and macOS share one env-override table.
//!
//! Keep default browser locations even when the launcher sets an absolute
//! XDG_CONFIG_HOME. Custom profile directories outside these roots remain
//! readable unless separately denied.
//!
//! Delivery (commit, push, PR) and owner-task transport run in the unsandboxed
//! coordinator, never inside a confined worker, so denying these paths breaks
//! no legitimate worker flow. A worker reaches the owner without `~/.ssh` by
//! handing its result back through step output.

use orbit_types::policy::ResolvedFsProfile;
use orbit_types::workflow::Provider;
use std::ffi::OsStr;
use std::path::PathBuf;

/// Subdirectories of `$CARGO_HOME` writable to a sandboxed build on every OS.
pub(crate) const CARGO_WRITABLE_CACHE_SUBDIRS: &[&str] = &["registry", "git"];

/// `$CARGO_HOME` lock files that serialize concurrent Cargo cache writers.
pub(crate) const CARGO_PACKAGE_CACHE_LOCK_FILES: &[&str] =
    &[".package-cache", ".package-cache-mutate"];

/// HOME-relative private browser credential and forward-socket tree, including
/// staged writes. It holds the dashboard's press key, its spent-ticket ledger,
/// the launch files that carry a ticket to a browser, and the private forward
/// sockets. A host that ran the browser sessions removed in [ORB-22808] may
/// still hold `web-session.secret` there.
pub(crate) const WEB_SESSION_DIRECTORY: &str = ".orbit/run";

/// HOME-relative keychain tree shared by the deny and provider re-allow.
pub(crate) const USER_KEYCHAINS_SUBPATH: &str = "Library/Keychains";

/// HOME-relative credential trees, each denied as a whole subtree.
const HOME_CREDENTIAL_SUBPATHS: &[&str] = &[
    // Mask the directory too: atomic replacements and browser launch files
    // carry credentials beside the press key.
    WEB_SESSION_DIRECTORY,
    ".ssh",
    ".aws",
    ".config/gh",
    USER_KEYCHAINS_SUBPATH,
    "Library/Application Support/Google/Chrome",
    "Library/Application Support/Chromium",
    "Library/Application Support/BraveSoftware/Brave-Browser",
    "Library/Application Support/Firefox",
    "Library/Application Support/Google/Chrome Beta",
    "Library/Application Support/Google/Chrome Dev",
    "Library/Application Support/Google/Chrome Canary",
    "Library/Application Support/Google/Chrome for Testing",
    "Library/Application Support/BraveSoftware/Brave-Browser-Beta",
    "Library/Application Support/BraveSoftware/Brave-Browser-Nightly",
    "Library/Application Support/Microsoft Edge",
    "Library/Application Support/Microsoft Edge Beta",
    "Library/Application Support/Microsoft Edge Dev",
    "Library/Application Support/Microsoft Edge Canary",
    "Library/Application Support/Vivaldi",
    "Library/Application Support/com.operasoftware.Opera",
    "Library/Application Support/Arc",
    "Library/Application Support/Zen",
    "Library/Safari",
    "Library/Containers/com.apple.Safari",
    ".mozilla/firefox",
    ".zen",
    ".librewolf",
    // Mask the app's root so common and revision-specific profiles are covered.
    "snap/firefox",
    "snap/chromium",
    "snap/google-chrome",
    "snap/brave",
    "snap/opera",
    "snap/vivaldi",
    ".var/app/org.mozilla.firefox",
    ".var/app/org.mozilla.firefoxbeta",
    ".var/app/org.chromium.Chromium",
    ".var/app/com.google.Chrome",
    ".var/app/com.google.ChromeDev",
    ".var/app/com.brave.Browser",
    ".var/app/com.microsoft.Edge",
    ".var/app/com.vivaldi.Vivaldi",
    ".var/app/com.opera.Opera",
    ".var/app/io.gitlab.librewolf-community",
    ".var/app/app.zen_browser.zen",
];

const CONFIG_PROFILES: &[&str] = &[
    "google-chrome",
    "google-chrome-beta",
    "google-chrome-unstable",
    "google-chrome-canary",
    "google-chrome-for-testing",
    "chromium",
    "BraveSoftware/Brave-Browser",
    "BraveSoftware/Brave-Browser-Beta",
    "BraveSoftware/Brave-Browser-Nightly",
    "microsoft-edge",
    "microsoft-edge-beta",
    "microsoft-edge-dev",
    "vivaldi",
    "vivaldi-snapshot",
    "opera",
    "opera-beta",
    "opera-developer",
];

/// System-wide keychain trees (macOS).
pub(crate) const SYSTEM_CREDENTIAL_SUBPATHS: &[&str] =
    &["/Library/Keychains", "/System/Library/Keychains"];

/// Cargo credential file names, both spellings, denied for read.
const CARGO_CREDENTIAL_FILE_NAMES: &[&str] = &["credentials", "credentials.toml"];

/// One well-known credential location every confined child is denied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CredentialReadDeny {
    pub(crate) path: PathBuf,
    /// A single file beside granted siblings rather than a whole tree.
    pub(crate) file: bool,
    /// Also holds private Unix-domain listeners: Seatbelt must deny writes and
    /// outbound Unix-socket connections as well as reads.
    pub(crate) unix_sockets: bool,
}

/// One resolved provider state directory together with the environment setting
/// that named it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderStateRoot {
    /// Environment variable name that supplied [`Self::path`] (`"HOME"` when
    /// falling back to a default under `$HOME`).
    pub setting: &'static str,
    /// Resolved state directory path.
    pub path: PathBuf,
    /// Whether the active provider stores its state at [`Self::path`].
    pub owned_by_provider: bool,
}

/// Environment variables consulted when resolving provider state directories.
///
/// Mirrors the accessors on [`orbit_common::Env`] while letting render-only
/// profile callers supply an explicit snapshot without mutating process state.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProviderStateEnv<'a> {
    pub home: Option<&'a OsStr>,
    pub codex_home: Option<&'a OsStr>,
    pub claude_config_dir: Option<&'a OsStr>,
    pub grok_home: Option<&'a OsStr>,
    pub copilot_home: Option<&'a OsStr>,
    pub xdg_cache_home: Option<&'a OsStr>,
    pub xdg_config_home: Option<&'a OsStr>,
    pub xdg_data_home: Option<&'a OsStr>,
}

impl<'a> ProviderStateEnv<'a> {
    /// Capture provider state-root variables from `env`.
    pub fn from_env(env: &'a orbit_common::Env) -> Self {
        Self {
            home: env.home(),
            codex_home: env.codex_home(),
            claude_config_dir: env.claude_config_dir(),
            grok_home: env.grok_home(),
            copilot_home: env.copilot_home(),
            xdg_cache_home: env.xdg_cache_home(),
            xdg_config_home: env.xdg_config_home(),
            xdg_data_home: env.xdg_data_home(),
        }
    }
}

/// Whether a profile grants any write at all, including on sandbox hosts that
/// add convenience write grants. Negated-only rules keep the host read-only.
pub(crate) fn profile_grants_write(profile: &ResolvedFsProfile) -> bool {
    profile.modify.iter().any(|rule| !rule.starts_with('!'))
}

/// The default credential read denies, resolved from the host snapshot,
/// in the order the SBPL compiler emits them. One list serves the agent
/// profile on both platforms and a brokered plugin backend
/// ([`default_credential_read_denies`]), so they cannot drift.
pub(crate) fn credential_read_denies(
    home: Option<&OsStr>,
    cargo_home: Option<&OsStr>,
    xdg_config_home: Option<&OsStr>,
    app: Option<&orbit_common::env::GithubApp>,
) -> Vec<CredentialReadDeny> {
    let mut denies = Vec::new();
    if let Some(home) = non_empty_env_path(home) {
        for suffix in HOME_CREDENTIAL_SUBPATHS {
            denies.push(CredentialReadDeny {
                path: home.join(suffix),
                file: false,
                unix_sockets: *suffix == WEB_SESSION_DIRECTORY,
            });
        }
    }

    let default_config = non_empty_env_path(home).map(|path| path.join(".config"));
    let relocated = non_empty_env_path(xdg_config_home)
        .filter(|path| path.is_absolute() && Some(path) != default_config.as_ref());
    for config in default_config.into_iter().chain(relocated) {
        denies.extend(CONFIG_PROFILES.iter().map(|name| CredentialReadDeny {
            path: config.join(name),
            file: false,
            unix_sockets: false,
        }));
    }

    // Cargo's crates.io publish token. It is a file at the `$CARGO_HOME` root
    // rather than inside a granted subdirectory, so it needs its own entry:
    // `registry`/`git` are writable while the token beside them is
    // unreadable. Both spellings are denied — cargo reads the legacy
    // extensionless `credentials` as well as `credentials.toml`. [ORB-12469]
    if let Some(cargo_home) = cargo_home_dir(home, cargo_home) {
        for name in CARGO_CREDENTIAL_FILE_NAMES {
            denies.push(CredentialReadDeny {
                path: PathBuf::from(format!("{}/{name}", cargo_home.display())),
                file: true,
                unix_sockets: false,
            });
        }
    }

    if let Some(app) = app {
        for (path, file) in [
            (app.private_key.clone(), true),
            (app.global_dir.join("state/github-app"), false),
        ] {
            let resolved = path.canonicalize().ok();
            denies.push(CredentialReadDeny {
                path: path.clone(),
                file,
                unix_sockets: false,
            });
            if let Some(target) = resolved.filter(|real| *real != path) {
                denies.push(CredentialReadDeny {
                    path: target,
                    file,
                    unix_sockets: false,
                });
            }
        }
    }
    for path in SYSTEM_CREDENTIAL_SUBPATHS {
        denies.push(CredentialReadDeny {
            path: PathBuf::from(path),
            file: false,
            unix_sockets: false,
        });
    }
    denies
}

/// The well-known credential locations denied to every confined child,
/// resolved from the launching host’s captured environment.
///
/// Exposed for a confinement that is not compiled from an agent profile — a
/// plugin backend the host spawns on an agent's behalf — so it carries the
/// same credential denies on either platform.
pub fn default_credential_read_denies(env: &orbit_common::Env) -> Vec<PathBuf> {
    let home = env.home();
    credential_read_denies(
        home,
        env.cargo_home(),
        env.xdg_config_home(),
        env.protected_github_app(),
    )
    .into_iter()
    .map(|deny| deny.path)
    .collect()
}

/// Resolve Cargo's home directory the way cargo itself does: `$CARGO_HOME`
/// when the operator admitted it into the child environment, otherwise the
/// documented `$HOME/.cargo` default. `None` when neither resolves, in which
/// case no cargo entry is produced at all.
pub(crate) fn cargo_home_dir(home: Option<&OsStr>, cargo_home: Option<&OsStr>) -> Option<PathBuf> {
    non_empty_env_path(cargo_home)
        .or_else(|| non_empty_env_path(home).map(|path| path.join(".cargo")))
}

pub(crate) fn non_empty_env_path(value: Option<&OsStr>) -> Option<PathBuf> {
    let value = value?;
    if value.to_string_lossy().is_empty() {
        return None;
    }
    Some(PathBuf::from(value))
}

/// Resolve `override_value` when non-empty, otherwise `$HOME/<home_relative_default>`.
/// Empty values are treated as unset, matching macOS sandbox resolution and the
/// XDG base-directory specification.
pub(crate) fn env_or_home_default(
    home: Option<&OsStr>,
    setting: &'static str,
    override_value: Option<&OsStr>,
    home_relative_default: &[&str],
) -> Option<(&'static str, PathBuf)> {
    if let Some(path) = non_empty_env_path(override_value) {
        return Some((setting, path));
    }
    let home = non_empty_env_path(home)?;
    let path = home_relative_default
        .iter()
        .fold(home, |acc, segment| acc.join(segment));
    Some(("HOME", path))
}

/// Resolve `<xdg base>/<app>`: the explicit XDG variable when non-empty,
/// otherwise its default relative to `$HOME`.
fn xdg_scoped_root(
    home: Option<&OsStr>,
    setting: &'static str,
    xdg_base: Option<&OsStr>,
    home_relative_default: &[&str],
    app: &str,
) -> Option<(&'static str, PathBuf)> {
    let (setting, base) = env_or_home_default(home, setting, xdg_base, home_relative_default)?;
    Some((setting, base.join(app)))
}

/// Baseline state directories for Codex, Claude, Gemini/Antigravity, and Grok.
///
/// Every entry honors its documented environment override (treating empty
/// values as unset) before falling back to its `$HOME` default.
pub(crate) fn baseline_provider_state_roots(
    env: ProviderStateEnv<'_>,
    provider: Option<Provider>,
) -> Vec<ProviderStateRoot> {
    let is = |owner| provider == Some(owner);
    let mut roots = Vec::with_capacity(4);
    if let Some((setting, path)) =
        env_or_home_default(env.home, "CODEX_HOME", env.codex_home, &[".codex"])
    {
        roots.push(ProviderStateRoot {
            setting,
            path,
            owned_by_provider: is(Provider::Codex),
        });
    }
    if let Some((setting, path)) = env_or_home_default(
        env.home,
        "CLAUDE_CONFIG_DIR",
        env.claude_config_dir,
        &[".claude"],
    ) {
        roots.push(ProviderStateRoot {
            setting,
            path,
            owned_by_provider: is(Provider::Claude),
        });
    }
    // Antigravity keeps its state beside Gemini's; neither documents a stable env override.
    if let Some(home) = non_empty_env_path(env.home) {
        roots.push(ProviderStateRoot {
            setting: "HOME",
            path: home.join(".gemini"),
            owned_by_provider: is(Provider::Gemini) || is(Provider::Antigravity),
        });
    }
    if let Some((setting, path)) =
        env_or_home_default(env.home, "GROK_HOME", env.grok_home, &[".grok"])
    {
        roots.push(ProviderStateRoot {
            setting,
            path,
            owned_by_provider: is(Provider::Grok),
        });
    }
    roots
}

/// Active-provider state directories for Copilot (`COPILOT_HOME` / `~/.copilot`
/// and `XDG_CACHE_HOME/copilot` / `~/.cache/copilot`) and Muse
/// (`XDG_CONFIG_HOME/muse` / `~/.config/muse` and `XDG_DATA_HOME/muse` /
/// `~/.local/share/muse`). Empty for every other provider.
pub(crate) fn gated_provider_state_roots(
    env: ProviderStateEnv<'_>,
    provider: Option<Provider>,
) -> Vec<ProviderStateRoot> {
    let mut roots = Vec::with_capacity(2);
    match provider {
        Some(Provider::Copilot) => {
            if let Some((setting, path)) =
                env_or_home_default(env.home, "COPILOT_HOME", env.copilot_home, &[".copilot"])
            {
                roots.push(ProviderStateRoot {
                    setting,
                    path,
                    owned_by_provider: true,
                });
            }
            if let Some((setting, path)) = xdg_scoped_root(
                env.home,
                "XDG_CACHE_HOME",
                env.xdg_cache_home,
                &[".cache"],
                "copilot",
            ) {
                roots.push(ProviderStateRoot {
                    setting,
                    path,
                    owned_by_provider: true,
                });
            }
        }
        Some(Provider::Muse) => {
            if let Some((setting, path)) = xdg_scoped_root(
                env.home,
                "XDG_CONFIG_HOME",
                env.xdg_config_home,
                &[".config"],
                "muse",
            ) {
                roots.push(ProviderStateRoot {
                    setting,
                    path,
                    owned_by_provider: true,
                });
            }
            if let Some((setting, path)) = xdg_scoped_root(
                env.home,
                "XDG_DATA_HOME",
                env.xdg_data_home,
                &[".local", "share"],
                "muse",
            ) {
                roots.push(ProviderStateRoot {
                    setting,
                    path,
                    owned_by_provider: true,
                });
            }
        }
        _ => {}
    }
    roots
}

/// Platform-neutral provider state roots for `provider`: the baseline Codex,
/// Claude, Gemini/Antigravity, and Grok directories followed by any
/// active-provider Copilot or Muse roots.
pub fn provider_state_roots(env: ProviderStateEnv<'_>, provider: &str) -> Vec<ProviderStateRoot> {
    let started = Provider::parse(provider).ok();
    let mut roots = baseline_provider_state_roots(env, started);
    roots.extend(gated_provider_state_roots(env, started));
    roots
}
