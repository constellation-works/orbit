use orbit_common::{OrbitError, tracing};
use orbit_types::policy::{ResolvedFsProfile, WorkspaceWriteScope};
use orbit_types::workflow::Provider;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::credential_paths::{
    CARGO_PACKAGE_CACHE_LOCK_FILES, CARGO_WRITABLE_CACHE_SUBDIRS, USER_KEYCHAINS_SUBPATH,
    cargo_home_dir, credential_read_denies, non_empty_env_path, profile_grants_write,
};

/// Host scratch trees every confined process may write.
const HOST_SCRATCH_WRITE_ROOTS: [&str; 3] = ["/tmp", "/private/tmp", "/private/var/folders"];

/// Env inputs that influence per-provider state-directory allowances in the
/// compiled SBPL profile. The public compiler resolves them from the host
/// snapshot and passes them together to the profile renderer.
#[derive(Default, Clone, Copy)]
struct SandboxCompileEnv<'a> {
    app: Option<&'a orbit_common::env::GithubApp>,
    home: Option<&'a OsStr>,
    codex_home: Option<&'a OsStr>,
    claude_config_dir: Option<&'a OsStr>,
    grok_home: Option<&'a OsStr>,
    copilot_home: Option<&'a OsStr>,
    xdg_cache_home: Option<&'a OsStr>,
    xdg_data_home: Option<&'a OsStr>,
    xdg_config_home: Option<&'a OsStr>,
    cargo_home: Option<&'a OsStr>,
}

/// What the compiled profile decides about `provider` reading the *user* login
/// keychain directory (`$HOME/Library/Keychains`).
///
/// This mirrors the clause order emitted by
/// [`compile_macos_sandbox_profile`], so a caller can explain a failing run
/// without re-deriving SBPL semantics. [ORB-10931]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacosLoginKeychainAccess {
    /// The profile grants the read: the provider owns credentials there and no
    /// activity rule takes it back.
    Allowed,
    /// The provider keeps the default credential deny — it does not store
    /// credentials in the keychain, so it never receives the carve-out.
    DeniedByDefaultPolicy,
    /// `HOME` did not resolve, so the compiler had no path to re-allow and the
    /// default deny stands.
    HomeUnresolved,
    /// The activity's own negated `read` rule denies the keychain directory.
    /// It is emitted after the carve-out, so last-match-wins gives it priority.
    DeniedByActivityRule {
        /// The rule as authored in the resolved profile, `!`-prefix included.
        rule: String,
    },
}

/// What a plugin backend may reach over the network on macOS (design
/// `docs/design/plugins/2_design.md` §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacosNetworkAccess {
    /// Every socket operation is refused.
    None,
    /// Only endpoints on the loopback interface.
    Loopback,
    /// Whatever the compiled profile already allows.
    Any,
}

/// Compile a [`ResolvedFsProfile`] into SBPL text suitable for
/// `sandbox-exec -p`.
///
/// `provider` is the canonical provider name of the CLI this profile will
/// confine (`claude`, `codex`, ...). It selects the provider-gated state
/// directory write grants (Copilot's state and package-extraction directories
/// and Muse's config, data, and Application Support directories) and the
/// login-keychain read carve-out described in
/// [`macos_login_keychain_access`]; the baseline per-provider state
/// directories (`codex`, `claude`, `gemini`/`antigravity`, `grok`) and other
/// clauses are emitted unconditionally. An unknown name receives neither the
/// provider-gated state grants nor any credential carve-out, so a typo fails
/// closed.
///
/// The emitted profile:
/// - denies everything by default;
/// - allows broad reads (`file-read*`) for agent CLI compatibility, then
///   appends default read denies for well-known credential locations so those
///   paths still lose under SBPL's last-match-wins evaluation, then re-allows
///   the confined provider's own credential store if it lives in one of those
///   locations, and only then emits the activity's own negated `read` rules —
///   so a policy-authored `denyRead` outranks the provider carve-out. Each
///   read deny also denies `file-write-unlink` on the same filter, so a
///   read-denied entry cannot be moved out of its deny; it can then be
///   neither deleted nor replaced by a rename (see `emit_read_deny`);
/// - allows the syscall classes agent CLIs rely on (process, signal, mach,
///   ipc, sysctl, iokit) and unrestricted network — agents call out to
///   provider APIs;
/// - allows pseudo-tty allocation (`(allow pseudo-tty)`), needed by
///   `openpty`/`posix_openpt`, with the narrowly scoped `/dev/ptmx` and
///   `/dev/ttys*` read/write/ioctl rules Seatbelt requires for the allocated
///   devices;
/// - allows writes inside the resolved `modify` scope plus a small set of
///   well-known scratch areas (`/tmp`, `/private/tmp`,
///   `/private/var/folders`, `~/Library/Caches`, and the HOME-derived Orbit
///   JSONL log directory) that tools and the filesystem layer expect to write to;
/// - allows writes inside Cargo's shared download caches
///   (`$CARGO_HOME/registry`, `$CARGO_HOME/git`, and the two
///   `.package-cache*` locks) so a build can populate the host registry, for a
///   profile that already grants some write — see
///   `emit_cargo_download_cache_write_allows`;
/// - emits resolved `read` / `modify` rules in order, including explicit
///   `(deny ...)` clauses for negated entries and narrow host-policy or
///   runtime re-allows after their enclosing deny, preserving SBPL's
///   last-match-wins evaluation;
/// - then denies writes to each existing writable ancestor entry of a negated
///   `modify` or `read` entry, and of each path a negated glob matches today,
///   so a denied path cannot be renamed aside with its parent — see
///   `emit_denied_ancestor_pins`.
///
/// Callers must resolve workspace-relative globs to absolute paths before
/// invoking this function — a relative `subpath` is meaningless to the kernel,
/// so a relative read deny or modify rule fails the compile with
/// [`OrbitError::InvalidInput`]. A positive read rule emits no clause, since
/// reads are broadly allowed, so a relative one changes nothing.
/// Each filter resolves the literal prefix of its absolute rule to the path
/// Seatbelt sees; wildcard suffixes stay dynamic for future files.
pub fn compile_macos_sandbox_profile(
    env: &orbit_common::Env,
    rules: &ResolvedFsProfile,
    provider: &str,
) -> Result<String, OrbitError> {
    compile_macos_scoped_sandbox_profile(env, rules, provider, None)
}

/// Compile a Seatbelt profile with workspace policy grants checked separately
/// from host-owned grants.
pub fn compile_macos_scoped_sandbox_profile(
    env: &orbit_common::Env,
    rules: &ResolvedFsProfile,
    provider: &str,
    scope: Option<&WorkspaceWriteScope>,
) -> Result<String, OrbitError> {
    compile_macos_sandbox_profile_with_env(
        rules,
        provider,
        scope,
        &HOST_SCRATCH_WRITE_ROOTS,
        SandboxCompileEnv {
            app: env.protected_github_app(),
            home: env.home(),
            codex_home: env.codex_home(),
            claude_config_dir: env.claude_config_dir(),
            grok_home: env.grok_home(),
            copilot_home: env.copilot_home(),
            xdg_cache_home: env.xdg_cache_home(),
            xdg_data_home: env.xdg_data_home(),
            xdg_config_home: env.xdg_config_home(),
            cargo_home: env.cargo_home(),
        },
    )
}

/// Implicit write locations in a Seatbelt profile for a plugin backend.
pub fn macos_plugin_implicit_write_paths(
    env: &orbit_common::Env,
    candidate: &Path,
    grants_write: bool,
) -> Vec<PathBuf> {
    let home = env.home();
    let mut paths = macos_plugin_implicit_write_dirs(env, grants_write);
    if let Some(home_path) = non_empty_env_path(home)
        && non_empty_env_path(env.claude_config_dir()).is_none()
        && let Ok(relative) = candidate.strip_prefix(&home_path)
        && relative.parent() == Some(Path::new(""))
        && let Some(name) = relative.to_str()
        && (matches!(name, ".claude.json" | ".claude.json.lock")
            || name.starts_with(".claude.json.tmp."))
    {
        paths.push(candidate.to_path_buf());
    }
    if grants_write && let Some(cargo_home) = cargo_home_dir(home, env.cargo_home()) {
        paths.extend(
            CARGO_PACKAGE_CACHE_LOCK_FILES
                .iter()
                .map(|name| cargo_home.join(name)),
        );
    }
    paths
}

fn macos_plugin_implicit_write_dirs(env: &orbit_common::Env, grants_write: bool) -> Vec<PathBuf> {
    let home = env.home();
    let mut paths = HOST_SCRATCH_WRITE_ROOTS.map(PathBuf::from).to_vec();
    paths.push(PathBuf::from("/dev"));
    if let Some(home_path) = non_empty_env_path(home) {
        paths.push(home_path.join("Library/Caches"));
        paths.push(home_path.join(".orbit/state/logs"));
    }
    paths.extend(super::provider_dirs::provider_state_dirs(
        home,
        env.codex_home(),
        env.claude_config_dir(),
        env.grok_home(),
    ));
    if grants_write && let Some(cargo_home) = cargo_home_dir(home, env.cargo_home()) {
        paths.extend(
            CARGO_WRITABLE_CACHE_SUBDIRS
                .iter()
                .map(|name| cargo_home.join(name)),
        );
    }
    paths
}

/// Render a profile with only the supplied scratch root and no host-specific state.
#[cfg(feature = "test-support")]
pub fn render_macos_profile_with_scratch_root(
    rules: &ResolvedFsProfile,
    scratch_root: &str,
) -> Result<String, OrbitError> {
    compile_macos_sandbox_profile_with_env(
        rules,
        "codex",
        None,
        &[scratch_root],
        SandboxCompileEnv::default(),
    )
}

fn compile_macos_sandbox_profile_with_env(
    rules: &ResolvedFsProfile,
    provider: &str,
    scope: Option<&WorkspaceWriteScope>,
    scratch_roots: &[&str],
    env: SandboxCompileEnv<'_>,
) -> Result<String, OrbitError> {
    let SandboxCompileEnv {
        app,
        home,
        codex_home,
        claude_config_dir,
        grok_home,
        copilot_home,
        xdg_cache_home,
        xdg_data_home,
        xdg_config_home,
        cargo_home,
    } = env;
    let mut out = String::new();
    out.push_str("(version 1)\n");
    out.push_str("(deny default)\n");

    out.push_str("(allow file-read*)\n");
    out.push_str("(allow process*)\n");
    // setpriority(2) uses system-sched, outside process*. Only the calling
    // process may change its scheduling; normal unprivileged OS checks still
    // forbid lowering niceness (raising priority).
    out.push_str("(allow system-sched (target self))\n");
    out.push_str("(allow signal)\n");
    out.push_str("(allow ipc-posix*)\n");
    out.push_str("(allow mach*)\n");
    out.push_str("(allow system-fsctl)\n");
    out.push_str("(allow system-socket)\n");
    // Codex's own seatbelt profile allows these provenance-related MAC
    // syscalls. Without them, macOS can fail Codex startup with a bare
    // `Operation not permitted`; revisit this if future macOS versions move
    // or rename the private Sandbox/67 operation.
    out.push_str("(allow system-mac-syscall (mac-policy-name \"vnguard\"))\n");
    out.push_str(
        "(allow system-mac-syscall (require-all (mac-policy-name \"Sandbox\") (mac-syscall-number 67)))\n",
    );
    out.push_str("(allow network*)\n");
    out.push_str("(allow sysctl*)\n");
    out.push_str("(allow iokit*)\n");
    // `openpty`/`posix_openpt` need the `pseudo-tty` operation plus explicit
    // device-node ioctl permissions. The slave read/write rule checks the
    // Seatbelt PTY extension, but the broad file-read* and /dev file-write*
    // grants also allow access without that extension. It is not an ownership
    // boundary. The separate ioctl rule also covers slave ttys that existed
    // before sandbox entry, subject to normal OS access checks.
    out.push_str("(allow pseudo-tty)\n");
    out.push_str("(allow file-read* file-write* file-ioctl (literal \"/dev/ptmx\"))\n");
    out.push_str(
        "(allow file-read* file-write* (require-all (regex #\"^/dev/ttys[0-9]+\") (extension \"com.apple.sandbox.pty\")))\n",
    );
    out.push_str("(allow file-ioctl (regex #\"^/dev/ttys[0-9]+\"))\n");

    for scratch in scratch_roots {
        out.push_str(&format!("(allow file-write* (subpath \"{scratch}\"))\n"));
    }
    out.push_str("(allow file-write* (subpath \"/dev\"))\n");
    if let Some(home) = non_empty_env_path(home) {
        let home = home.display().to_string();
        out.push_str(&format!(
            "(allow file-write* (subpath \"{}/Library/Caches\"))\n",
            super::sbpl_filter::sbpl_escape(&home)
        ));
        // The agent CLI inherits the sandbox into its `orbit mcp serve` child
        // (and any other `orbit ...` calls it makes). Logging initializes
        // before the child can resolve Orbit's runtime roots, so the profile
        // carries the one HOME-derived path that must be writable up front.
        // Runtime-specific store/artifact paths are appended by orbit-core's
        // sandbox resolver instead of granting the whole HOME/.orbit tree.
        out.push_str(&format!(
            "(allow file-write* (subpath \"{}/.orbit/state/logs\"))\n",
            super::sbpl_filter::sbpl_escape(&home)
        ));
    }
    if profile_grants_write(rules)
        && let Some(cargo_home) = cargo_home_dir(home, cargo_home)
    {
        emit_cargo_download_cache_write_allows(&cargo_home, &mut out);
    }
    // Baseline per-provider state directories (`codex`, `claude`,
    // `gemini`/`antigravity`, and `grok`). Each `backend: cli` agent CLI
    // writes setup state (sessions, settings, history, etc.) before it reads
    // Orbit's envelope, so these per-tool configuration directories are
    // emitted unconditionally. Providers with broader extraction or
    // credential-bearing state roots (Copilot, Muse) are gated on the active
    // `provider` below.
    for state_dir in
        super::provider_dirs::provider_state_dirs(home, codex_home, claude_config_dir, grok_home)
    {
        out.push_str(&format!(
            "(allow file-write* (subpath \"{}\"))\n",
            super::sbpl_filter::sbpl_escape(&state_dir.display().to_string())
        ));
    }
    // [ORB-10946] Copilot's directories are granted only when Copilot is the
    // provider actually being confined. Unlike the baseline per-tool
    // configuration directories above, Copilot's second entry is a
    // package-*extraction* directory — the launcher unpacks and executes code
    // from it — so it is not something an unrelated provider should be handed
    // just because both run under the same profile compiler.
    if Provider::parse(provider).ok() == Some(Provider::Copilot) {
        for state_dir in
            super::provider_dirs::copilot_state_dirs(home, copilot_home, xdg_cache_home)
        {
            out.push_str(&format!(
                "(allow file-write* (subpath \"{}\"))\n",
                super::sbpl_filter::sbpl_escape(&state_dir.display().to_string())
            ));
        }
    }
    // Muse Code keeps its settings and `auth.json` login under its XDG config
    // root, tracing/plugins/skills under its XDG data root, and its session
    // name authority under Application Support. Granted only to the active
    // Muse executor; `META_API_KEY` is an explicit environment opt-in and
    // needs no additional path. Its login-keychain read is the carve-out in
    // `provider_reads_macos_login_keychain`. [ORB-16577] [ORB-16612]
    if Provider::parse(provider).ok() == Some(Provider::Muse) {
        for state_dir in super::provider_dirs::muse_state_dirs(home, xdg_config_home, xdg_data_home)
        {
            out.push_str(&format!(
                "(allow file-write* (subpath \"{}\"))\n",
                super::sbpl_filter::sbpl_escape(&state_dir.display().to_string())
            ));
        }
    }
    super::provider_dirs::emit_claude_home_json_allows(home, claude_config_dir, &mut out);
    super::provider_dirs::emit_grok_state_file_allows(home, grok_home, &mut out);

    for rule in &rules.modify {
        if let Some(deny_path) = rule.strip_prefix('!') {
            out.push_str(&format!(
                "(deny file-write* {})\n",
                super::sbpl_filter::sbpl_filter_for_deny_rule(deny_path)?
            ));
            continue;
        }
        out.push_str(&format!(
            "(allow file-write* {})\n",
            super::sbpl_filter::sbpl_filter_for_allow_rule(rule, scope)?
        ));
    }
    emit_denied_ancestor_pins(rules, scratch_roots, &mut out)?;

    // Clause order below is the security contract, not a formatting choice.
    // SBPL is last-match-wins, so the default credential denies come first, the
    // confined provider's own credential carve-out re-allows on top of them,
    // and the activity's negated `read` rules come last — an operator who
    // writes `denyRead` for a credential path gets that denial even when the
    // provider would otherwise be granted it. [ORB-10931]
    emit_default_credential_read_denies(home, cargo_home, xdg_config_home, app, &mut out);
    emit_provider_credential_read_reallow(provider, home, &mut out);
    for rule in &rules.read {
        if let Some(deny_path) = rule.strip_prefix('!') {
            emit_read_deny(
                &super::sbpl_filter::sbpl_filter_for_deny_rule(deny_path)?,
                &mut out,
            );
        }
    }

    Ok(out)
}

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
        if super::sbpl_filter::deny_rule_reaches_path(deny_path, &keychains) {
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
fn emit_provider_credential_read_reallow(provider: &str, home: Option<&OsStr>, out: &mut String) {
    if !provider_reads_macos_login_keychain(provider) {
        return;
    }
    let Some(home) = non_empty_env_path(home) else {
        return;
    };
    let keychains =
        crate::path_identity::physical_with_missing_tail(&home.join(USER_KEYCHAINS_SUBPATH));
    out.push_str(&format!(
        "(allow file-read* (subpath \"{}\"))\n",
        super::sbpl_filter::sbpl_escape(&keychains.display().to_string())
    ));
}

/// Emit the shared credential read denies as SBPL clauses. The list itself
/// lives in [`crate::credential_paths`] so Linux Bubblewrap masks the same
/// locations.
fn emit_default_credential_read_denies(
    home: Option<&OsStr>,
    cargo_home: Option<&OsStr>,
    xdg_config_home: Option<&OsStr>,
    app: Option<&orbit_common::env::GithubApp>,
    out: &mut String,
) {
    for deny in credential_read_denies(home, cargo_home, xdg_config_home, app) {
        let path = crate::path_identity::physical_with_missing_tail(&deny.path)
            .display()
            .to_string();
        if deny.file {
            emit_read_deny_literal(&path, out);
        } else if deny.unix_sockets {
            emit_subpath_mask(&path, out);
        } else {
            emit_read_deny_subpath(&path, out);
        }
    }
}

fn writable_rule_anchors(rules: &ResolvedFsProfile) -> Result<Vec<(PathBuf, bool)>, OrbitError> {
    rules
        .modify
        .iter()
        .filter(|rule| !rule.starts_with('!'))
        .map(|rule| super::sbpl_filter::rule_anchor(rule))
        .collect()
}

fn covers_entry(writable: &[(PathBuf, bool)], entry: &Path) -> bool {
    writable
        .iter()
        .any(|(root, matched)| entry.starts_with(root) && (*matched || entry != root))
}

fn collect_existing_ancestor_pins<'a>(
    ancestors: impl Iterator<Item = &'a Path>,
    is_writable: impl Fn(&Path) -> bool,
    pins: &mut std::collections::BTreeSet<PathBuf>,
) {
    pins.extend(
        ancestors
            .filter(|entry| is_writable(entry) && entry.symlink_metadata().is_ok())
            .map(Path::to_path_buf),
    );
}

/// Deny writes to each existing writable ancestor entry of a `modify` deny.
///
/// Seatbelt matches pathnames, and a rename is checked against the moved
/// entry only, never its descendants. Without these clauses a process could
/// move a writable directory holding a denied path aside (a worktree holding
/// its `.git` pointer, say), rewrite the path at its new name, and move the
/// directory back. A `literal` deny covers the entry itself, so it can be
/// neither renamed nor replaced, while names beneath it keep the answer of
/// their own rules. This mirrors the Linux compiler, which binds the same
/// ancestors as mount points.
///
/// Writable means beneath a positive `modify` rule or strictly beneath a host
/// scratch root.
///
/// A glob deny is anchored at the directory above its first wildcard, but its
/// regex reaches entries at any depth below it, so pinning the anchor's
/// ancestors alone would leave a subdirectory holding a match free to move.
/// Each existing match is therefore expanded at compile time and its writable
/// ancestors up to the anchor are pinned too, so a subdirectory holding a
/// `.env` cannot be moved out of `**/.env`'s reach and back. A name created
/// after compile gets no pins. Negated `read` rules pin the same ancestors, so
/// a read-denied match cannot be carried out of its read deny either. The
/// match itself is not pinned: that would also deny writing it, and a rename
/// out of it or a swap would still get through. The `file-write-unlink` deny
/// beside its read deny holds it instead (see `emit_read_deny`).
fn emit_denied_ancestor_pins(
    rules: &ResolvedFsProfile,
    scratch_roots: &[&str],
    out: &mut String,
) -> Result<(), OrbitError> {
    let writable = writable_rule_anchors(rules)?;
    let scratch_roots: Vec<PathBuf> = scratch_roots
        .iter()
        .map(|root| crate::path_identity::physical_with_missing_tail(Path::new(root)))
        .collect();
    let is_writable = |entry: &Path| {
        covers_entry(&writable, entry)
            || scratch_roots
                .iter()
                .any(|scratch| entry.starts_with(scratch) && entry != scratch)
    };
    let denies = rules
        .modify
        .iter()
        .filter_map(|rule| rule.strip_prefix('!'))
        .map(|rule| (rule, true))
        .chain(
            rules
                .read
                .iter()
                .filter_map(|rule| rule.strip_prefix('!'))
                .map(|rule| (rule, false)),
        );
    let mut pins = std::collections::BTreeSet::new();
    let mut globs = Vec::new();
    // Each search root is walked once, however many globs share it: the
    // default policy carries eight `.env` globs rooted at the workspace.
    let mut globs_by_search_root: std::collections::BTreeMap<PathBuf, Vec<usize>> =
        std::collections::BTreeMap::new();
    for (denied, denies_write) in denies {
        let (root, matched) = super::sbpl_filter::rule_anchor(denied)?;
        collect_existing_ancestor_pins(
            root.ancestors().skip(usize::from(matched)),
            is_writable,
            &mut pins,
        );
        let Some(regex) = super::sbpl_filter::glob_deny_matcher(denied)? else {
            continue;
        };
        // Only matches under a writable directory can be moved, so search the
        // glob's root when it is writable and otherwise only the positive
        // `modify` roots beneath it. Host scratch beneath it is not searched.
        let search_roots: Vec<PathBuf> = if is_writable(&root) {
            vec![root.clone()]
        } else {
            writable
                .iter()
                .map(|(writable_root, _)| writable_root)
                .filter(|writable_root| writable_root.starts_with(&root))
                .cloned()
                .collect()
        };
        for search_root in search_roots {
            globs_by_search_root
                .entry(search_root)
                .or_default()
                .push(globs.len());
        }
        globs.push((root, regex, denies_write));
    }
    for (search_root, indices) in globs_by_search_root {
        let mut entries = Vec::new();
        collect_entries(&search_root, &mut entries)?;
        for path in entries {
            let rendered = path.to_string_lossy();
            for &index in &indices {
                let (root, regex, denies_write) = &globs[index];
                if !regex.is_match(&rendered) {
                    continue;
                }
                for entry in path.ancestors().skip(1) {
                    if entry == root {
                        break;
                    }
                    // A write deny already covers an ancestor its own regex
                    // matches; a read deny does not stop that ancestor's rename.
                    if *denies_write && regex.is_match(&entry.to_string_lossy()) {
                        continue;
                    }
                    if is_writable(entry) {
                        pins.insert(entry.to_path_buf());
                    }
                }
            }
        }
    }
    emit_literal_write_denies(pins, out);
    Ok(())
}

fn emit_literal_write_denies(pins: std::collections::BTreeSet<PathBuf>, out: &mut String) {
    for entry in pins {
        out.push_str(&format!(
            "(deny file-write* (literal \"{}\"))\n",
            super::sbpl_filter::sbpl_escape(&entry.display().to_string())
        ));
    }
}

/// Append every existing entry strictly beneath `dir`. Symlinks are not
/// followed: Seatbelt checks the physical path a write lands on, which is the
/// walked one only for a non-link entry. A permission-denied listing is
/// skipped with a warning; other unexpected listing failures remain errors.
fn collect_entries(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), OrbitError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotADirectory => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            tracing::warn!(
                target: "orbit.sandbox.macos",
                directory = %dir.display(),
                "skipping unreadable directory while compiling macOS sandbox glob denies"
            );
            return Ok(());
        }
        Err(error) => {
            return Err(OrbitError::Execution(format!(
                "list `{}` for macOS sandbox glob denies: {error}",
                dir.display()
            )));
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                tracing::warn!(
                    target: "orbit.sandbox.macos",
                    directory = %dir.display(),
                    "skipping unreadable directory while compiling macOS sandbox glob denies"
                );
                return Ok(());
            }
            Err(error) => {
                return Err(OrbitError::Execution(format!(
                    "list `{}` for macOS sandbox glob denies: {error}",
                    dir.display()
                )));
            }
        };
        let path = entry.path();
        out.push(path.clone());
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            collect_entries(&path, out)?;
        }
    }
    Ok(())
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
fn emit_cargo_download_cache_write_allows(cargo_home: &Path, out: &mut String) {
    let cargo_home = cargo_home.display().to_string();
    for subdir in CARGO_WRITABLE_CACHE_SUBDIRS {
        out.push_str(&format!(
            "(allow file-write* (subpath \"{}\"))\n",
            super::sbpl_filter::sbpl_escape(&format!("{cargo_home}/{subdir}"))
        ));
    }
    for lock in CARGO_PACKAGE_CACHE_LOCK_FILES {
        out.push_str(&format!(
            "(allow file-write* (literal \"{}\"))\n",
            super::sbpl_filter::sbpl_escape(&format!("{cargo_home}/{lock}"))
        ));
    }
}

/// Deny reads of every path `filter` matches, and deny unlinking each of them.
///
/// Seatbelt checks a rename against the moved entry's own name only. Under a
/// read deny alone, a child that may write the surrounding tree can rename a
/// denied entry, move a file or directory out of it, or swap it with a
/// readable sibling by `renameatx_np` (`RENAME_SWAP`), and read it at the new
/// name. `file-write-unlink` is the operation each of those moves needs on
/// its source, so denying it holds every matched entry at its name, while
/// appending to a denied file or creating a name inside a denied directory
/// keeps the answer of the write rules. A `file-write*` deny on the entry
/// would stop only the first move and would also deny writing it.
///
/// The cost: a read-denied entry cannot be deleted, nor replaced by renaming
/// another file onto it, so an editor that saves a read-denied `.env` by
/// rename fails. The clause sits with the read denies, after every write
/// allow, so last-match-wins makes it outrank them.
fn emit_read_deny(filter: &str, out: &mut String) {
    out.push_str(&format!(
        "(deny file-read* {filter})\n(deny file-write-unlink {filter})\n"
    ));
}

fn emit_read_deny_subpath(path: &str, out: &mut String) {
    emit_read_deny(
        &format!("(subpath \"{}\")", super::sbpl_filter::sbpl_escape(path)),
        out,
    );
}

/// Deny reads of exactly one path. Used for a credential *file* that sits
/// beside granted siblings, where `subpath` would be the wrong shape.
fn emit_read_deny_literal(path: &str, out: &mut String) {
    emit_read_deny(
        &format!("(literal \"{}\")", super::sbpl_filter::sbpl_escape(path)),
        out,
    );
}

fn emit_subpath_mask(path: &str, out: &mut String) {
    out.push_str(&format!(
        "(deny file-read* file-write* (subpath \"{0}\"))\n\
         (deny network-outbound (remote unix-socket (subpath \"{0}\")))\n",
        super::sbpl_filter::sbpl_escape(path)
    ));
}

/// Append the plugin network clause to a compiled profile.
///
/// [`compile_macos_sandbox_profile`] allows the network unconditionally, which
/// is right for an agent CLI that must reach its provider. A plugin backend
/// gets what its manifest declared and the operator granted, so the narrower
/// modes are appended *after* the broad allow: SBPL is last-match-wins, so
/// the deny takes effect and the loopback re-allows sit on top of it, followed
/// by any outbound Unix-socket masks already compiled into the profile.
pub fn append_macos_network_access(profile: &mut String, access: MacosNetworkAccess) {
    match access {
        MacosNetworkAccess::Any => {}
        MacosNetworkAccess::None => profile.push_str("(deny network*)\n"),
        MacosNetworkAccess::Loopback => {
            // A quoted path may contain newlines; find the closing quote rather
            // than treating each line as a complete Seatbelt clause.
            let mut socket_denies = Vec::new();
            let marker = "(deny network-outbound (remote unix-socket (subpath \"";
            let text = profile.as_str();
            let mut quoted = false;
            let mut escaped = false;
            let mut start = None;
            for (index, c) in text.char_indices() {
                if !quoted && text[index..].starts_with(marker) {
                    start = Some(index);
                }
                if escaped {
                    escaped = false;
                } else if quoted && c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    quoted = !quoted;
                    if !quoted && let Some(begin) = start.take() {
                        let end = index + 1;
                        if text[end..].starts_with(")))") {
                            socket_denies.push(text[begin..end + 3].to_owned());
                        }
                    }
                }
            }
            profile.push_str("(deny network*)\n");
            profile.push_str("(allow network* (local ip \"localhost:*\"))\n");
            profile.push_str("(allow network* (remote ip \"localhost:*\"))\n");
            profile.push_str("(allow network* (local unix-socket))\n");
            profile.push_str("(allow network* (remote unix-socket))\n");
            for deny in socket_denies {
                profile.push_str(&deny);
                profile.push('\n');
            }
        }
    }
}

/// Deny every read, write and outbound Unix socket connection beneath
/// `subpaths` in a compiled profile.
///
/// Appended after everything else the profile allows, so under SBPL's
/// last-match-wins the denial is final: no earlier `modify` grant, runtime
/// re-allow or provider carve-out reaches back into these trees. Each path is
/// resolved physically first, because Seatbelt matches the kernel's
/// `/private/var` path even when a caller supplied `/var`.
pub fn append_macos_subpath_mask(profile: &mut String, subpaths: &[PathBuf]) {
    for path in subpaths {
        let physical = crate::path_identity::physical_with_missing_tail(path);
        emit_subpath_mask(&physical.display().to_string(), profile);
    }
}

/// Deny every read and write of exactly the files in `files` in a compiled
/// profile.
///
/// The single-file counterpart of [`append_macos_subpath_mask`], appended
/// last for the same reason. A file that does not exist yet is denied all the
/// same, so one created during the run stays hidden. Each path is resolved
/// physically first, as for the subpath mask.
pub fn append_macos_file_mask(profile: &mut String, files: &[PathBuf]) {
    for path in files {
        let physical = crate::path_identity::physical_with_missing_tail(path);
        profile.push_str(&format!(
            "(deny file-read* file-write* (literal \"{}\"))\n",
            super::sbpl_filter::sbpl_escape(&physical.display().to_string())
        ));
    }
}

/// Append a plugin's read carve-outs to a compiled profile.
///
/// [`compile_macos_sandbox_profile`] allows reads broadly, which is right for
/// an agent CLI. A plugin backend must not read the host's callback sessions,
/// its grant witnesses or another plugin's state, so those subpaths are
/// denied here — after the broad allow, where SBPL's last-match-wins makes
/// the denial stick.
///
/// `readable_subpaths` and `readable_files` are re-allowed after the denies:
/// a confined backend keeps its *own* state tree whole, and a read grant on
/// its own callback session record and grant witness — the single files
/// inside a denied directory it is entitled to — and nothing else there.
/// Their ancestors inside a denied tree receive only literal metadata reads,
/// so path resolution can traverse them without listing the tree or reading
/// sibling content.
///
/// Each denied tree also denies `file-write-unlink`, as every compiled read
/// deny does, so an entry in it cannot be renamed, moved out or swapped and
/// then read where a write grant or host scratch covers it. A re-allowed
/// readable tree is left out of that deny: it is readable at any name, and a
/// plugin that may write its own state keeps deleting and replacing files
/// there.
///
/// Pin existing writable ancestors of the denied trees with literal write
/// denies. Use the same environment and rules as the compiled profile so both
/// explicit and implicit directory grants are accounted for.
///
/// Resolve each path physically before emitting it: Seatbelt matches the
/// kernel's `/private/var` path even when a caller supplied `/var`.
///
/// # Errors
///
/// Returns an error if a positive modify rule cannot be resolved.
pub fn append_macos_read_boundary(
    profile: &mut String,
    env: &orbit_common::Env,
    rules: &ResolvedFsProfile,
    denied_subpaths: &[PathBuf],
    readable_subpaths: &[PathBuf],
    readable_files: &[PathBuf],
) -> Result<(), OrbitError> {
    let mut writable = writable_rule_anchors(rules)?;
    writable.extend(
        macos_plugin_implicit_write_dirs(env, profile_grants_write(rules))
            .into_iter()
            .map(|root| {
                let includes_root = !HOST_SCRATCH_WRITE_ROOTS
                    .iter()
                    .any(|scratch| root == Path::new(scratch));
                (
                    crate::path_identity::physical_with_missing_tail(&root),
                    includes_root,
                )
            }),
    );
    let denied: Vec<PathBuf> = denied_subpaths
        .iter()
        .map(|path| crate::path_identity::physical_with_missing_tail(path))
        .collect();
    let readable_trees: Vec<PathBuf> = readable_subpaths
        .iter()
        .map(|path| crate::path_identity::physical_with_missing_tail(path))
        .collect();
    let subpath = |path: &Path| {
        format!(
            "(subpath \"{}\")",
            super::sbpl_filter::sbpl_escape(&path.display().to_string())
        )
    };
    let mut pins = std::collections::BTreeSet::new();
    for path in &denied {
        collect_existing_ancestor_pins(
            path.ancestors().skip(1),
            |entry| covers_entry(&writable, entry),
            &mut pins,
        );
        let kept: Vec<String> = readable_trees
            .iter()
            .filter(|tree| tree.starts_with(path))
            .map(|tree| format!(" (require-not {})", subpath(tree)))
            .collect();
        if kept.is_empty() {
            emit_read_deny(&subpath(path), profile);
        } else {
            profile.push_str(&format!(
                "(deny file-read* {0})\n(deny file-write-unlink (require-all {0}{1}))\n",
                subpath(path),
                kept.concat()
            ));
        }
    }
    emit_literal_write_denies(pins, profile);
    let readable_leaves: Vec<PathBuf> = readable_files
        .iter()
        .map(|path| crate::path_identity::physical_with_missing_tail(path))
        .collect();
    let mut metadata_ancestors = std::collections::BTreeSet::new();
    for path in readable_trees.iter().chain(&readable_leaves) {
        for denied_root in &denied {
            if path.starts_with(denied_root) {
                for ancestor in path.ancestors().skip(1) {
                    if !ancestor.starts_with(denied_root) {
                        break;
                    }
                    metadata_ancestors.insert(ancestor.to_path_buf());
                }
            }
        }
    }
    for path in metadata_ancestors {
        profile.push_str(&format!(
            "(allow file-read-metadata (literal \"{}\"))\n",
            super::sbpl_filter::sbpl_escape(&path.display().to_string())
        ));
    }
    for path in &readable_trees {
        profile.push_str(&format!(
            "(allow file-read* (subpath \"{}\"))\n",
            super::sbpl_filter::sbpl_escape(&path.display().to_string())
        ));
    }
    for path in &readable_leaves {
        profile.push_str(&format!(
            "(allow file-read* (literal \"{}\"))\n",
            super::sbpl_filter::sbpl_escape(&path.display().to_string())
        ));
    }
    Ok(())
}
