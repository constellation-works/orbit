use orbit_types::workflow::Provider;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use super::sbpl_filter::{push_regex_escaped, push_regex_escaped_str, sbpl_escape};
use crate::credential_paths::{
    ProviderStateEnv, baseline_provider_state_roots, env_or_home_default,
    gated_provider_state_roots, non_empty_env_path,
};

pub(super) fn provider_state_dirs(
    home: Option<&OsStr>,
    codex_home: Option<&OsStr>,
    claude_config_dir: Option<&OsStr>,
    grok_home: Option<&OsStr>,
) -> Vec<PathBuf> {
    baseline_provider_state_roots(
        ProviderStateEnv {
            home,
            codex_home,
            claude_config_dir,
            grok_home,
            ..ProviderStateEnv::default()
        },
        None,
    )
    .into_iter()
    .map(|root| root.path)
    .collect()
}

/// Process-env wrapper returning the writable state directory Claude Code uses
/// at runtime — `$CLAUDE_CONFIG_DIR` if set and non-empty, otherwise
/// `$HOME/.claude`. Returns `None` only when both env vars are unset or empty.
/// Callers in `backend: cli` use this to land auxiliary CLI outputs (e.g.
/// `--debug-file`) at a sandbox-allowed path instead of the workspace, where
/// `denyModify: .orbit/**` would block startup-time writes.
pub fn claude_state_dir_from_env(env: &orbit_common::Env) -> Option<PathBuf> {
    env_or_home_default(
        env.home(),
        "CLAUDE_CONFIG_DIR",
        env.claude_config_dir(),
        &[".claude"],
    )
    .map(|(_, path)| path)
}

/// Grok Build documents `GROK_HOME` as the override for its config/state
/// directory; otherwise it writes under `$HOME/.grok`.
fn grok_state_dir(home: Option<&OsStr>, grok_home: Option<&OsStr>) -> Option<PathBuf> {
    env_or_home_default(home, "GROK_HOME", grok_home, &[".grok"]).map(|(_, path)| path)
}

/// Writable directories an **active** Copilot executor needs, in the order
/// they are granted. [ORB-10946]
///
/// Unlike [`provider_state_dirs`], this is gated on the active provider by its
/// caller. Copilot's cache entry is a package-extraction directory, not
/// per-tool configuration, so granting it to every provider would hand each
/// one a writable path it has no reason to touch.
pub(crate) fn copilot_state_dirs(
    home: Option<&OsStr>,
    copilot_home: Option<&OsStr>,
    xdg_cache_home: Option<&OsStr>,
) -> Vec<PathBuf> {
    gated_provider_state_roots(
        ProviderStateEnv {
            home,
            copilot_home,
            xdg_cache_home,
            ..ProviderStateEnv::default()
        },
        Some(Provider::Copilot),
    )
    .into_iter()
    .map(|root| root.path)
    .collect()
}

/// Writable directories an **active** Muse Code executor needs. [ORB-16577]
///
/// Adds the macOS-only `$HOME/Library/Application Support/Muse` session-name
/// authority on top of the shared XDG config and data roots.
///
/// `muse login` writes `auth.json` here, but `muse exec` also reads the login
/// keychain, so Muse is a keychain provider as well; that read-only carve-out
/// lives in `compile/credential.rs`. Like the other per-lane entries, this is
/// gated on the active provider by its caller so an unrelated lane is not
/// handed Muse's credential store.
pub(crate) fn muse_state_dirs(
    home: Option<&OsStr>,
    xdg_config_home: Option<&OsStr>,
    xdg_data_home: Option<&OsStr>,
) -> Vec<PathBuf> {
    gated_provider_state_roots(
        ProviderStateEnv {
            home,
            xdg_config_home,
            xdg_data_home,
            ..ProviderStateEnv::default()
        },
        Some(Provider::Muse),
    )
    .into_iter()
    .map(|root| root.path)
    .chain(non_empty_env_path(home).map(|home| home.join("Library/Application Support/Muse")))
    .collect()
}

/// Claude Code persists its main settings to `$HOME/.claude.json`, a sibling
/// *file* (with `.lock` and atomic-write `.tmp.<pid>.<ms_ts>` siblings) of
/// the `$HOME/.claude/` directory. SBPL `subpath` does not match these
/// siblings, so the per-provider state-dir clause emitted by
/// `provider_state_dirs` is not enough — Claude under sandbox would hang
/// waiting on its own lockfile.
///
/// Skip when `CLAUDE_CONFIG_DIR` is set: with the override, Claude writes
/// `<override>/.claude.json` (and the lock/tmp siblings) inside the override
/// directory, already covered by the existing subpath clause.
pub(super) fn emit_claude_home_json_allows(
    home: Option<&OsStr>,
    claude_config_dir: Option<&OsStr>,
    out: &mut String,
) {
    if non_empty_env_path(claude_config_dir).is_some() {
        return;
    }
    let Some(home) = non_empty_env_path(home) else {
        return;
    };
    let home_str = home.display().to_string();
    out.push_str(&format!(
        "(allow file-write* (literal \"{}/.claude.json\"))\n",
        sbpl_escape(&home_str)
    ));
    out.push_str(&format!(
        "(allow file-write* (literal \"{}/.claude.json.lock\"))\n",
        sbpl_escape(&home_str)
    ));
    let mut tmp_regex = String::from("^");
    for c in home_str.chars() {
        push_regex_escaped(&mut tmp_regex, c);
    }
    tmp_regex.push_str("/\\.claude\\.json\\.tmp\\.[0-9]+\\.[0-9]+$");
    out.push_str(&format!(
        "(allow file-write* (regex \"{}\"))\n",
        sbpl_escape(&tmp_regex)
    ));
}

/// Grok keeps its JSON state and companion lock/tmp files under `GROK_HOME`
/// (default `$HOME/.grok`). The state-dir `subpath` allow already covers
/// these, but emitting explicit rules mirrors Claude's lockfile treatment and
/// keeps the startup-critical files visible in compiled profiles.
pub(super) fn emit_grok_state_file_allows(
    home: Option<&OsStr>,
    grok_home: Option<&OsStr>,
    out: &mut String,
) {
    let Some(state_dir) = grok_state_dir(home, grok_home) else {
        return;
    };

    for file_name in ["auth.json", "mcp_credentials.json", "models_cache.json"] {
        emit_grok_json_file_allow(&state_dir, file_name, out);
    }

    let state_dir_str = state_dir.display().to_string();
    let mut lock_regex = String::from("^");
    push_regex_escaped_str(&mut lock_regex, &state_dir_str);
    lock_regex.push_str("/mcp_auth_[^/]+\\.lock$");
    out.push_str(&format!(
        "(allow file-write* (regex \"{}\"))\n",
        sbpl_escape(&lock_regex)
    ));
}

fn emit_grok_json_file_allow(state_dir: &Path, file_name: &str, out: &mut String) {
    let path = state_dir.join(file_name);
    let path_str = path.display().to_string();
    out.push_str(&format!(
        "(allow file-write* (literal \"{}\"))\n",
        sbpl_escape(&path_str)
    ));
    out.push_str(&format!(
        "(allow file-write* (literal \"{}.lock\"))\n",
        sbpl_escape(&path_str)
    ));

    let mut tmp_regex = String::from("^");
    push_regex_escaped_str(&mut tmp_regex, &path_str);
    tmp_regex.push_str("\\.tmp(?:\\.[0-9]+)*$");
    out.push_str(&format!(
        "(allow file-write* (regex \"{}\"))\n",
        sbpl_escape(&tmp_regex)
    ));
}
