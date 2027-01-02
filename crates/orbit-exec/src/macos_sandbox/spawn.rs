use orbit_common::OrbitError;
use orbit_common::fs::path::is_executable_file;
use orbit_common::process::Launch;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;
use std::process::{Child, Stdio};

const TRUSTED_SANDBOX_EXEC_PATHS: &[&str] = &["/usr/bin/sandbox-exec"];

pub struct MacosSandboxSpawnRequest<'a> {
    pub profile_text: &'a str,
    pub program: &'a str,
    pub args: &'a [String],
    pub env: &'a [(String, String)],
    pub cwd: Option<&'a Path>,
    pub stdin: Stdio,
    pub stdout: Stdio,
    pub stderr: Stdio,
    /// Descriptors the child must see at fixed numbers. `sandbox-exec` execs
    /// the confined program in its own process, so an inherited descriptor
    /// survives the wrapper — this is how a plugin backend receives its
    /// callback credential on macOS.
    pub inherited_fds: &'a [crate::process::InheritedFd<'a>],
}

/// Spawn with the compiled profile inline, so confined processes cannot rewrite
/// a profile file before this launch or a later retry. No profile is stored on disk.
pub fn spawn_under_macos_sandbox(
    request: MacosSandboxSpawnRequest<'_>,
) -> Result<Child, OrbitError> {
    launch_under_macos_sandbox(request, Launch::plain())
}

/// As [`spawn_under_macos_sandbox`], started through `launch`.
#[cfg(unix)]
pub fn launch_under_macos_sandbox(
    request: MacosSandboxSpawnRequest<'_>,
    launch: Launch<'_>,
) -> Result<Child, OrbitError> {
    let MacosSandboxSpawnRequest {
        profile_text,
        program,
        args,
        env,
        cwd,
        stdin,
        stdout,
        stderr,
        inherited_fds,
    } = request;

    let sandbox_exec_path = sandbox_exec_path_or_error()?;
    let mut command = Command::new(&sandbox_exec_path);
    command
        .arg("-p")
        .arg(profile_text)
        // `--` ends `sandbox-exec`'s own options, so a program named like
        // `-Dkey=value` runs as the program rather than setting a parameter.
        .arg("--")
        .arg(program)
        .args(args)
        // `env` is the complete child environment the caller composed from the
        // `[execution.env]` allowlist; `sandbox-exec` hands its own environment
        // to the confined program, so nothing ambient may be seeded here.
        // [ORB-10917]
        .env_clear()
        .envs(env.iter().map(|(key, value)| (key, value)))
        .stdin(stdin)
        .stdout(stdout)
        .stderr(stderr);
    if let Some(path) = cwd {
        command.current_dir(path);
    }

    command.process_group(0);
    crate::process::attach_inherited_fds(&mut command, inherited_fds)?;

    let child = launch.spawn(command).map_err(|err| {
        OrbitError::Execution(format!(
            "failed to spawn trusted sandbox-exec `{}` around `{program}`: {err}",
            sandbox_exec_path.display()
        ))
    })?;
    Ok(child)
}

/// Refuse the launch: this platform has no Seatbelt, and the program never
/// starts without it.
#[cfg(not(unix))]
pub fn launch_under_macos_sandbox(
    _request: MacosSandboxSpawnRequest<'_>,
    _launch: Launch<'_>,
) -> Result<Child, OrbitError> {
    Err(crate::sandbox_error::unsupported_platform("macOS Seatbelt"))
}

/// Returns the stable program path used in audit logs for sandboxed CLI
/// invocations. The real spawn path is resolved again at execution time so
/// missing binaries still fail closed.
pub fn sandbox_exec_program_for_audit() -> &'static str {
    TRUSTED_SANDBOX_EXEC_PATHS[0]
}

/// Returns `true` if a trusted absolute `sandbox-exec` binary is available.
pub fn sandbox_exec_available() -> bool {
    sandbox_exec_path().is_some()
}

/// Human-facing reason used when fail-closed sandboxing cannot find the
/// trusted wrapper.
pub fn sandbox_exec_unavailable_message() -> String {
    format!(
        "trusted sandbox-exec not available at {}",
        TRUSTED_SANDBOX_EXEC_PATHS.join(", ")
    )
}

/// Resolve `sandbox-exec` from trusted absolute locations only.
pub fn sandbox_exec_path() -> Option<PathBuf> {
    sandbox_exec_path_from(TRUSTED_SANDBOX_EXEC_PATHS.iter().map(Path::new))
}

#[cfg(unix)]
fn sandbox_exec_path_or_error() -> Result<PathBuf, OrbitError> {
    sandbox_exec_path().ok_or_else(|| OrbitError::Execution(sandbox_exec_unavailable_message()))
}

fn sandbox_exec_path_from<I, P>(candidates: I) -> Option<PathBuf>
where
    I: IntoIterator<Item = P>,
    P: AsRef<Path>,
{
    candidates
        .into_iter()
        .map(|candidate| candidate.as_ref().to_path_buf())
        .find(|candidate| candidate.is_absolute() && is_executable_file(candidate))
}
