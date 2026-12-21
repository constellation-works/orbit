use orbit_common::OrbitError;
use orbit_types::policy::{ResolvedFsProfile, WorkspaceWriteScope};
use orbit_types::workflow::Provider;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use super::credential::{
    emit_cargo_download_cache_write_allows, emit_default_credential_read_denies,
    emit_provider_credential_read_reallow,
};
use super::fs_rule::{emit_denied_ancestor_pins, emit_read_deny};
use crate::credential_paths::{
    CARGO_PACKAGE_CACHE_LOCK_FILES, CARGO_WRITABLE_CACHE_SUBDIRS, cargo_home_dir,
    non_empty_env_path, profile_grants_write,
};
use crate::macos_sandbox::provider_dirs;
use crate::macos_sandbox::sbpl_filter;

/// Host scratch trees every confined process may write.
pub(super) const HOST_SCRATCH_WRITE_ROOTS: [&str; 3] =
    ["/tmp", "/private/tmp", "/private/var/folders"];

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

/// Compile a [`ResolvedFsProfile`] into SBPL text suitable for
/// `sandbox-exec -p`.
///
/// `provider` is the canonical provider name of the CLI this profile will
/// confine (`claude`, `codex`, ...). It selects the provider-gated state
/// directory write grants (Copilot's state and package-extraction directories
/// and Muse's config, data, and Application Support directories) and the
/// login-keychain read carve-out described in
/// [`macos_login_keychain_access`](super::macos_login_keychain_access); the baseline per-provider
/// state directories (`codex`, `claude`, `gemini`/`antigravity`, `grok`) and other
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

pub(super) fn macos_plugin_implicit_write_dirs(
    env: &orbit_common::Env,
    grants_write: bool,
) -> Vec<PathBuf> {
    let home = env.home();
    let mut paths = HOST_SCRATCH_WRITE_ROOTS.map(PathBuf::from).to_vec();
    paths.push(PathBuf::from("/dev"));
    if let Some(home_path) = non_empty_env_path(home) {
        paths.push(home_path.join("Library/Caches"));
        paths.push(home_path.join(".orbit/state/logs"));
    }
    paths.extend(provider_dirs::provider_state_dirs(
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
            sbpl_filter::sbpl_escape(&home)
        ));
        // The agent CLI inherits the sandbox into its `orbit mcp serve` child
        // (and any other `orbit ...` calls it makes). Logging initializes
        // before the child can resolve Orbit's runtime roots, so the profile
        // carries the one HOME-derived path that must be writable up front.
        // Runtime-specific store/artifact paths are appended by orbit-core's
        // sandbox resolver instead of granting the whole HOME/.orbit tree.
        out.push_str(&format!(
            "(allow file-write* (subpath \"{}/.orbit/state/logs\"))\n",
            sbpl_filter::sbpl_escape(&home)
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
        provider_dirs::provider_state_dirs(home, codex_home, claude_config_dir, grok_home)
    {
        out.push_str(&format!(
            "(allow file-write* (subpath \"{}\"))\n",
            sbpl_filter::sbpl_escape(&state_dir.display().to_string())
        ));
    }
    // [ORB-10946] Copilot's directories are granted only when Copilot is the
    // provider actually being confined. Unlike the baseline per-tool
    // configuration directories above, Copilot's second entry is a
    // package-*extraction* directory — the launcher unpacks and executes code
    // from it — so it is not something an unrelated provider should be handed
    // just because both run under the same profile compiler.
    if Provider::parse(provider).ok() == Some(Provider::Copilot) {
        for state_dir in provider_dirs::copilot_state_dirs(home, copilot_home, xdg_cache_home) {
            out.push_str(&format!(
                "(allow file-write* (subpath \"{}\"))\n",
                sbpl_filter::sbpl_escape(&state_dir.display().to_string())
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
        for state_dir in provider_dirs::muse_state_dirs(home, xdg_config_home, xdg_data_home) {
            out.push_str(&format!(
                "(allow file-write* (subpath \"{}\"))\n",
                sbpl_filter::sbpl_escape(&state_dir.display().to_string())
            ));
        }
    }
    provider_dirs::emit_claude_home_json_allows(home, claude_config_dir, &mut out);
    provider_dirs::emit_grok_state_file_allows(home, grok_home, &mut out);

    for rule in &rules.modify {
        if let Some(deny_path) = rule.strip_prefix('!') {
            out.push_str(&format!(
                "(deny file-write* {})\n",
                sbpl_filter::sbpl_filter_for_deny_rule(deny_path)?
            ));
            continue;
        }
        out.push_str(&format!(
            "(allow file-write* {})\n",
            sbpl_filter::sbpl_filter_for_allow_rule(rule, scope)?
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
                &sbpl_filter::sbpl_filter_for_deny_rule(deny_path)?,
                &mut out,
            );
        }
    }

    Ok(out)
}
