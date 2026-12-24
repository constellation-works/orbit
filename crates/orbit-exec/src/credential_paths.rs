//! The well-known credential locations no confined worker child may read.
//!
//! One list serves every OS-level confinement so the platforms cannot drift:
//! the macOS SBPL compiler emits each entry as a read deny, the Linux
//! Bubblewrap plan hides each existing entry behind a mask mount, and a
//! brokered plugin backend carries the same paths as read exclusions
//! ([`default_credential_read_denies`]). Entries that only exist on one
//! platform (`~/Library/Keychains`, `~/.mozilla/firefox`) are harmless on the
//! other: a path that is absent is denied by SBPL and skipped by Bubblewrap.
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
pub fn default_credential_read_denies(env: &orbit_common::EnvSnapshot) -> Vec<PathBuf> {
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
