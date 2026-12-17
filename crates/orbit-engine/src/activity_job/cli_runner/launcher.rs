//! Provider launcher lookup and the agent tool environment pinned to the
//! dispatching Orbit build.

use orbit_common::env_vars;
use orbit_common::env_vars::ORBIT_BIN as ORBIT_BIN_ENV;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use super::spawn::SpawnError;

/// Conventional `$HOME` bin directories searched when a provider launcher
/// is not on the inherited `PATH`, and backfilled into a spawned agent's
/// `PATH` when those entries are absent. Keep this list shared so lookup
/// and child-env construction cannot drift. [ORB-10909]
const CONVENTIONAL_HOME_BIN_DIRS: &[&str] = &[".local/bin", ".orbit/bin", ".cargo/bin", "bin"];

/// Portable supported-launcher prefixes searched after `PATH` and `$HOME`
/// bins, and backfilled into the spawned agent `PATH`. These are OS package
/// prefixes, not user directories: Apple Silicon Homebrew, then the Intel
/// Homebrew / `/usr/local` prefix. launchd's default `PATH` omits both, which
/// is why a scheduled Mac drain cannot find `/opt/homebrew/bin/codex` while
/// an interactive shell can. [ORB-11808]
pub(crate) const SUPPORTED_SYSTEM_BIN_DIRS: &[&str] = &["/opt/homebrew/bin", "/usr/local/bin"];

const MISSING_LAUNCHER_PREFIX: &str = "provider launcher `";

const MISSING_LAUNCHER_PROVIDER: &str = "` for provider `";

const MISSING_LAUNCHER_SUFFIX: &str = "` was not found";

/// A provider launcher that dispatch could not find, as named by the
/// permanent spawn error `resolve_provider_launcher` returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingLauncher {
    pub program: String,
    pub provider: String,
}

/// Resolve a provider launcher without relying solely on the parent process's
/// ambient `PATH`.
///
/// Every CLI-backed provider enters through this resolver so service, routine,
/// dashboard, and interactive dispatches use the same lookup policy.
pub(crate) fn resolve_provider_launcher(
    settings: &crate::context::LauncherSettings,
    provider: &str,
    program: &str,
    cwd: Option<&Path>,
) -> Result<String, SpawnError> {
    resolve_provider_launcher_with(
        provider,
        program,
        settings.search_path.as_deref(),
        settings.home.as_deref(),
        cwd,
        settings.executable_extensions.as_deref(),
    )
}

/// Where dispatch would launch `program` from, or `None` when it would fail
/// to find a launchable file. Read-only view of `resolve_provider_launcher`
/// for `orbit doctor providers`, so the diagnostic and dispatch share one
/// lookup policy. A final lookup path containing parent-directory traversal,
/// including traversal supplied by `cwd`, is refused before probing it.
pub fn locate_provider_launcher(
    env: &orbit_common::Env,
    program: &str,
    cwd: Option<&Path>,
) -> Option<PathBuf> {
    let settings = crate::context::LauncherSettings::resolve(env);
    let resolved = PathBuf::from(resolve_provider_launcher(&settings, program, program, cwd).ok()?);
    let resolved = match cwd {
        Some(cwd) if resolved.is_relative() => cwd.join(resolved),
        _ => resolved,
    };
    let resolved = validated_launcher_lookup_path(resolved)?;
    is_launchable_file(&resolved).then_some(resolved)
}

/// Pin tools invoked by an agent to the Orbit build that dispatched it.
///
/// Long-lived services may retain a `PATH` whose first `orbit` is an older
/// Cargo install even after the operator deploys `~/.orbit/bin/orbit`. Export
/// the selected binary for hook scripts and put its directory first for bare
/// `orbit tool ...` invocations inside the provider (including Bubblewrap).
/// The rest of the pinned `PATH` is `child_env`'s, so the host's agent
/// environment (`workflow.validation_env.path` first) survives; the
/// process `PATH` stands in only when `child_env` has none. [ORB-15204]
pub(crate) fn orbit_tool_env(
    settings: &crate::context::LauncherSettings,
    child_env: &[(String, String)],
) -> Result<Vec<(String, String)>, SpawnError> {
    let current_exe = std::env::current_exe().map_err(|error| {
        SpawnError::permanent(format!(
            "resolve dispatching Orbit executable for agent tool environment: {error}"
        ))
    })?;
    let configured = settings.orbit_binary.as_deref();
    let inherited_path = child_env
        .iter()
        .rev()
        .find(|(name, _)| name == env_vars::PATH)
        .map(|(_, value)| OsStr::new(value))
        .or(settings.search_path.as_deref());
    orbit_tool_env_with(
        configured,
        &current_exe,
        inherited_path,
        settings.home.as_deref(),
    )
}

// pub(crate) widened for sibling tests under the repository's enforced test layout.
fn orbit_tool_env_with(
    configured: Option<&OsStr>,
    current_exe: &Path,
    inherited_path: Option<&OsStr>,
    home: Option<&Path>,
) -> Result<Vec<(String, String)>, SpawnError> {
    let selected = configured
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| current_exe.to_path_buf());
    let selected_text = selected.to_string_lossy().into_owned();

    let Some(bin_dir) = selected
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    else {
        return Ok(vec![(ORBIT_BIN_ENV.to_string(), selected_text)]);
    };

    let mut path_entries = vec![bin_dir.to_path_buf()];
    let mut seen = HashSet::new();
    seen.insert(bin_dir.to_path_buf());
    if let Some(inherited_path) = inherited_path {
        for entry in std::env::split_paths(inherited_path) {
            if seen.insert(entry.clone()) {
                path_entries.push(entry);
            }
        }
    }
    // Service/routine dispatch often inherits a PATH that omits cargo and
    // other login-shell bins. Backfill the same conventional home dirs and
    // supported system prefixes `resolve_provider_launcher_with` already
    // searches so `cargo test` and Homebrew-installed tools inside the
    // spawned agent are not "command not found". [ORB-10909] [ORB-11808]
    if let Some(home) = home {
        for dir in conventional_home_bin_dirs(home) {
            if seen.insert(dir.clone()) {
                path_entries.push(dir);
            }
        }
    }
    for dir in supported_system_bin_dirs() {
        if seen.insert(dir.clone()) {
            path_entries.push(dir);
        }
    }
    let pinned_path = std::env::join_paths(path_entries)
        .map_err(|error| {
            SpawnError::permanent(format!(
                "construct agent PATH pinned to `{}`: {error}",
                selected.display()
            ))
        })?
        .into_string()
        .map_err(|_| {
            SpawnError::permanent(format!(
                "agent PATH pinned to `{}` is not valid Unicode",
                selected.display()
            ))
        })?;

    Ok(vec![
        (ORBIT_BIN_ENV.to_string(), selected_text),
        (env_vars::PATH.to_string(), pinned_path),
    ])
}

fn conventional_home_bin_dirs(home: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    CONVENTIONAL_HOME_BIN_DIRS
        .iter()
        .map(|relative| home.join(relative))
}

fn supported_system_bin_dirs() -> impl Iterator<Item = PathBuf> {
    SUPPORTED_SYSTEM_BIN_DIRS.iter().map(PathBuf::from)
}

/// Whether `program` names a launcher without parent-directory traversal:
/// a bare name searched in the launcher directories, or an explicit path that
/// stays where it is spelled. Neither may step out through `..`.
fn launcher_program_is_plain(program: &str) -> bool {
    Path::new(program)
        .components()
        .all(|component| !matches!(component, Component::ParentDir))
}

/// Admit the complete lookup path after resolving a relative launcher against
/// its working directory. Refusing parent components here also covers `cwd`,
/// which the configured program's earlier traversal guard cannot inspect.
fn validated_launcher_lookup_path(path: PathBuf) -> Option<PathBuf> {
    path.components()
        .all(|component| !matches!(component, Component::ParentDir))
        .then_some(path)
}

fn is_launchable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

// pub(crate) widened for sibling tests under the repository's enforced test layout.
fn resolve_provider_launcher_with(
    provider: &str,
    program: &str,
    path: Option<&OsStr>,
    home: Option<&Path>,
    cwd: Option<&Path>,
    pathext: Option<&OsStr>,
) -> Result<String, SpawnError> {
    resolve_provider_launcher_with_extra_dirs(
        provider,
        program,
        path,
        home,
        cwd,
        supported_system_bin_dirs(),
        pathext,
    )
}

/// Test-injectable resolver: production calls
/// [`resolve_provider_launcher_with`], which supplies the supported system
/// prefixes. Tests pass a temporary Homebrew-style prefix rather than
/// writing into `/opt/homebrew/bin`.
fn resolve_provider_launcher_with_extra_dirs(
    provider: &str,
    program: &str,
    path: Option<&OsStr>,
    home: Option<&Path>,
    cwd: Option<&Path>,
    extra_bin_dirs: impl IntoIterator<Item = PathBuf>,
    _pathext: Option<&OsStr>,
) -> Result<String, SpawnError> {
    if !launcher_program_is_plain(program) {
        return Err(SpawnError::permanent(format!(
            "provider launcher `{program}` for provider `{provider}` must not contain parent-directory traversal"
        )));
    }
    let configured = Path::new(program);
    if configured.components().count() > 1 {
        return Ok(program.to_string());
    }

    let mut search_dirs = Vec::new();
    let mut seen = HashSet::new();
    if let Some(path) = path {
        for dir in std::env::split_paths(path) {
            let dir = if dir.is_relative() {
                cwd.map_or(dir.clone(), |cwd| cwd.join(&dir))
            } else {
                dir
            };
            if seen.insert(dir.clone()) {
                search_dirs.push(dir);
            }
        }
    }
    if let Some(home) = home {
        for dir in conventional_home_bin_dirs(home) {
            if seen.insert(dir.clone()) {
                search_dirs.push(dir);
            }
        }
    }
    for dir in extra_bin_dirs {
        if seen.insert(dir.clone()) {
            search_dirs.push(dir);
        }
    }

    let mut searched = Vec::with_capacity(search_dirs.len());
    for dir in search_dirs {
        let candidate = dir.join(program);
        searched.push(candidate.clone());
        if is_launchable_file(&candidate) {
            return Ok(candidate.to_string_lossy().into_owned());
        }
        #[cfg(windows)]
        if configured.extension().is_none() {
            for extension in windows_executable_extensions(_pathext) {
                let candidate = dir.join(format!("{program}{extension}"));
                searched.push(candidate.clone());
                if is_launchable_file(&candidate) {
                    return Ok(candidate.to_string_lossy().into_owned());
                }
            }
        }
    }

    let searched = if searched.is_empty() {
        "<no PATH or HOME search locations available>".to_string()
    } else {
        searched
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    };
    Err(SpawnError::permanent(format!(
        "{}; searched: {searched}",
        missing_launcher_message(program, provider)
    )))
}

fn missing_launcher_message(program: &str, provider: &str) -> String {
    format!(
        "{MISSING_LAUNCHER_PREFIX}{program}{MISSING_LAUNCHER_PROVIDER}{provider}{MISSING_LAUNCHER_SUFFIX}"
    )
}

/// The launcher a "provider launcher not found" failure names, wherever that
/// error appears in `text` — a run step's error message or the task-history
/// note that quotes it. The failure is permanent for its run but not for its
/// task: installing the launcher fixes it, so callers that re-check blocked
/// tasks need the program back out of the recorded text. Parsed here, beside
/// `missing_launcher_message`, so the format and its reader cannot drift.
pub fn missing_launcher_in(text: &str) -> Option<MissingLauncher> {
    let (_, rest) = text.split_once(MISSING_LAUNCHER_PREFIX)?;
    let (program, rest) = rest.split_once(MISSING_LAUNCHER_PROVIDER)?;
    let (provider, _) = rest.split_once(MISSING_LAUNCHER_SUFFIX)?;
    if program.is_empty() || program.contains('`') || provider.contains('`') {
        return None;
    }
    Some(MissingLauncher {
        program: program.to_string(),
        provider: provider.to_string(),
    })
}

#[cfg(windows)]
fn windows_executable_extensions(pathext: Option<&OsStr>) -> Vec<String> {
    pathext
        .and_then(OsStr::to_str)
        .unwrap_or(".COM;.EXE;.BAT;.CMD")
        .split(';')
        .filter(|extension| !extension.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}
