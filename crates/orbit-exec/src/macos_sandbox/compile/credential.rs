use orbit_types::policy::ResolvedFsProfile;
use orbit_types::workflow::Provider;
use std::ffi::OsStr;
use std::path::Path;

use super::MacosLoginKeychainAccess;
use super::fs_rule::{
    emit_mask_pins, emit_read_deny_literal, emit_read_deny_subpath, emit_subpath_mask,
};
use crate::credential_paths::{
    CARGO_PACKAGE_CACHE_LOCK_FILES, CARGO_WRITABLE_CACHE_SUBDIRS, SYSTEM_CREDENTIAL_SUBPATHS,
    USER_KEYCHAINS_SUBPATH, credential_read_denies, non_empty_env_path,
};
use crate::macos_sandbox::sbpl_filter;

/// Whether `provider`'s CLI reads its own credentials from the macOS login
/// Keychain, and therefore cannot run under the default Keychain read deny.
///
/// Claude Code and Copilot CLI do: each keeps its login
/// session in a login-keychain item (`Claude Code-credentials`,
/// `github-copilot-app`). The
/// Antigravity CLI (`agy`) also stores its OAuth token in the login keychain
/// and does not persist a readable token under its state directory by default.
/// Muse Code's `muse exec` needs the login keychain too, although `muse login`
/// also writes `auth.json` under its config root: with the keychain hidden it
/// reports `missing meta credentials` for a valid login. [ORB-16612]
/// Codex, Gemini, and Grok keep credentials in plain files under their own
/// state directories, which are already granted, so they keep the deny. Names
/// that do not resolve to a canonical [`Provider`] keep the deny too — the
/// carve-out fails closed. [ORB-10929] [ORB-12261]
///
/// Internal: callers outside this crate want [`macos_login_keychain_access`],
/// which answers the question the compiled profile actually settles.
fn provider_reads_macos_login_keychain(provider: &str) -> bool {
    matches!(
        Provider::parse(provider).ok(),
        Some(Provider::Claude | Provider::Copilot | Provider::Antigravity | Provider::Muse)
    )
}

/// Resolve [`MacosLoginKeychainAccess`] for a profile that would be compiled
/// with the same `provider`, `home`, and `rules`.
///
/// Activity-rule coverage is judged from the longest non-glob prefix of each
/// negated `read` rule, which bounds what the emitted `(subpath ...)` or
/// `(regex ...)` deny clause can match. That is exact for the literal and
/// trailing-`**` rules operators actually write, and conservative for interior
/// globs: it may report a denial the kernel would only partially apply, but it
/// never reports a keychain as reachable once a rule has denied it.
pub fn macos_login_keychain_access(
    provider: &str,
    home: Option<&OsStr>,
    rules: &ResolvedFsProfile,
) -> MacosLoginKeychainAccess {
    if !provider_reads_macos_login_keychain(provider) {
        return MacosLoginKeychainAccess::DeniedByDefaultPolicy;
    }
    let Some(home) = non_empty_env_path(home) else {
        return MacosLoginKeychainAccess::HomeUnresolved;
    };
    let keychains = home.join(USER_KEYCHAINS_SUBPATH);
    for rule in &rules.read {
        let Some(deny_path) = rule.strip_prefix('!') else {
            continue;
        };
        if sbpl_filter::deny_rule_reaches_path(deny_path, &keychains) {
            return MacosLoginKeychainAccess::DeniedByActivityRule { rule: rule.clone() };
        }
    }
    MacosLoginKeychainAccess::Allowed
}

/// Re-allow the confined provider's own credential store after
/// [`emit_default_credential_read_denies`], so last-match-wins grants it.
///
/// Without this, a sandboxed Claude, Copilot, Antigravity, or Muse CLI cannot
/// see its Keychain item and reports a fake login failure (Claude: OAuth
/// expiry; Copilot: no authentication information; Antigravity:
/// authentication required; Muse: missing meta credentials) —
/// an authentication failure no re-login can clear, because the credential is
/// present and simply unreadable. The carve-out is deliberately narrow:
/// - it applies only to those providers, so a Codex, Gemini, or Grok agent
///   still cannot read any keychain;
/// - it covers only the *user* keychain directory; `/Library/Keychains` and
///   `/System/Library/Keychains` stay denied for every provider;
/// - it grants reads only. Nothing here makes the login keychain writable, so a
///   sandboxed run can use a refreshed token in memory but cannot persist it
///   back to the keychain; re-authentication stays an unsandboxed operation.
///
/// Reading the keychain file is not the same as reading its secrets: item
/// contents stay encrypted and gated by their own per-item ACLs, which is why
/// the grant is scoped to the provider that owns the item it needs.
///
/// Precedence: this clause sits between the default credential denies and the
/// activity's own negated `read` rules. Nothing an activity declares can
/// *widen* the grant — it depends only on the confined provider — and an
/// activity that denies the keychain directory (or any ancestor of it) narrows
/// it back, because its deny is emitted afterwards and last-match-wins.
/// [`macos_login_keychain_access`] reports which of those cases a given profile
/// lands in. [ORB-10931]
pub(super) fn emit_provider_credential_read_reallow(
    provider: &str,
    home: Option<&OsStr>,
    out: &mut String,
) {
    if !provider_reads_macos_login_keychain(provider) {
        return;
    }
    let Some(home) = non_empty_env_path(home) else {
        return;
    };
    let keychains =
        orbit_common::fs::physical::physical_with_missing_tail(&home.join(USER_KEYCHAINS_SUBPATH));
    out.push_str(&format!(
        "(allow file-read* (subpath \"{}\"))\n",
        sbpl_filter::sbpl_escape(&keychains.display().to_string())
    ));
}

/// Emit the shared credential read denies as SBPL clauses. The list itself
/// lives in [`crate::credential_paths`] so Linux Bubblewrap masks the same
/// locations.
///
/// The existing directories above every entry are pinned first, as they are
/// above a mask (see [`emit_mask_pins`]): no clause after this point grants a
/// write. The system keychains get no pins, since the system owns the
/// directories above them and no profile grants those.
pub(super) fn emit_default_credential_read_denies(
    home: Option<&OsStr>,
    cargo_home: Option<&OsStr>,
    xdg_config_home: Option<&OsStr>,
    app: Option<&orbit_common::env::GithubApp>,
    out: &mut String,
) {
    let denies: Vec<_> = credential_read_denies(home, cargo_home, xdg_config_home, app)
        .into_iter()
        .map(|deny| {
            let physical = orbit_common::fs::physical::physical_with_missing_tail(&deny.path);
            (deny, physical)
        })
        .collect();
    let pinned = denies
        .iter()
        .filter(|(deny, _)| {
            !SYSTEM_CREDENTIAL_SUBPATHS
                .iter()
                .any(|system| deny.path == Path::new(system))
        })
        .map(|(_, physical)| physical.as_path());
    emit_mask_pins(pinned, out);
    for (deny, physical) in &denies {
        let path = physical.display().to_string();
        if deny.file {
            emit_read_deny_literal(&path, out);
        } else if deny.unix_sockets {
            emit_subpath_mask(&path, out);
        } else {
            emit_read_deny_subpath(&path, out);
        }
    }
}

/// Allow writes inside Cargo's shared download caches.
///
/// This is the one host-owned tree a sandboxed build must *write* outside its
/// own worktree. `cargo fetch` stores the downloaded `.crate` under
/// `$CARGO_HOME/registry/cache`, unpacks it under `registry/src`, refreshes the
/// index sidecar under `registry/index/<registry>/.cache`, and clones a git
/// dependency under `$CARGO_HOME/git`. With those denied, a worker whose
/// lockfile names a single crate the host has not cached yet dies with
/// `failed to open .../registry/cache/<crate>.crate: Operation not permitted`
/// — and stays silent until then, because a fully warm cache needs no write at
/// all. [ORB-12469]
///
/// The two `.package-cache*` locks are granted as `literal` clauses: they are
/// files at the `$CARGO_HOME` root, and cargo treats a lock it cannot open as
/// a read-only registry and proceeds *unlocked*, so withholding them while the
/// registry is writable would let concurrent workers mutate one shared
/// registry with no serialization.
///
/// Deliberately not granted: `$CARGO_HOME` itself, `$CARGO_HOME/bin` (the
/// host's installed binaries, which stay readable and executable but not
/// replaceable), and the credential files, which
/// [`emit_default_credential_read_denies`] additionally makes unreadable. The
/// caller emits these clauses only for a profile that already grants some
/// write, so a reviewer or other read-only profile keeps an immutable host —
/// the same rule Linux Bubblewrap follows for the identical paths.
/// `$CARGO_HOME/.global-cache` — cargo's cache-GC bookkeeping database — also
/// stays read-only; cargo skips that bookkeeping rather than failing the build.
pub(super) fn emit_cargo_download_cache_write_allows(cargo_home: &Path, out: &mut String) {
    let cargo_home = cargo_home.display().to_string();
    for subdir in CARGO_WRITABLE_CACHE_SUBDIRS {
        out.push_str(&format!(
            "(allow file-write* (subpath \"{}\"))\n",
            sbpl_filter::sbpl_escape(&format!("{cargo_home}/{subdir}"))
        ));
    }
    for lock in CARGO_PACKAGE_CACHE_LOCK_FILES {
        out.push_str(&format!(
            "(allow file-write* (literal \"{}\"))\n",
            sbpl_filter::sbpl_escape(&format!("{cargo_home}/{lock}"))
        ));
    }
}
