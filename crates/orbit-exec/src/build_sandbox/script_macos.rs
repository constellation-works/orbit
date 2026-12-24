//! `macos-sandbox-script-v1`: the macOS profile a granted script step runs
//! under (`docs/design/script-steps/2_design.md` §3).
//!
//! It starts from the build profile's deny-default SBPL preamble and allows
//! the same paths the Linux profile mounts: the host runtime table and the
//! grant's recorded interpreters and read roots, read-only; the cwd tree (a
//! run worktree read-write, or the workspace root read-only) with its Git
//! metadata read-only; the grant's write roots read-write; and the step's
//! scratch directory, whose `snapshot/` and `in/` are read-only. Seatbelt filters
//! paths but cannot remount them, so the script sees the scratch directory
//! at its host path ([`super::script_scratch_path_in_sandbox`]), and each
//! declared input is copied into `in/<as>` before spawn instead of bound.
//!
//! Between two matching rules, a rule that names a single operation
//! (`file-read-data`) wins over one with the general form (`file-read*`) on
//! macOS 27, whatever their order; between rules of the same form the last
//! one wins. So no path is denied and then allowed again: the deny of a
//! masked tree (the workspace's `.orbit/`, the global root) leaves out what
//! the step keeps there, its scratch directory and a file the grant names.
//! After the masks come the read-only carve-outs, and the credential denies
//! last. The network is always denied: a network grant is refused before
//! anything runs ([`NETWORK_REFUSED`]).
//!
//! The gaps against Linux are stated in the design: no memory or task
//! limits (only `RLIMIT_CPU` and `RLIMIT_NOFILE`), a timed-out descendant
//! that calls `setsid` escapes the process-group kill (it stays under this
//! profile), file metadata stays visible as in the build profile, and
//! privacy permissions (TCC) apply on top of the profile.

use orbit_common::OrbitError;
use std::path::PathBuf;

use super::macos::{
    DEV_WRITE_ALLOW, deny_default_preamble, physical, push_credential_denies, runtime_read_filters,
    subpath,
};
use super::script::{ScriptSandboxNetwork, ScriptSandboxSpec, admitted_profile_roots};
use crate::macos_sandbox::sbpl_filter::sbpl_escape;

/// Why a macOS script step gets no network grant.
pub(super) const NETWORK_REFUSED: &str = "a script step gets no network on macOS: without a PID \
     namespace, a descendant that calls setsid escapes the timeout kill and would keep its \
     network after the step ends";

/// The gaps of [`orbit_types::workflow::activity_job::SCRIPT_PROFILE_MACOS`]
/// against the Linux profile, as `orbit doctor` reports them.
pub const SCRIPT_MACOS_PROFILE_GAPS: &str = "no memory or task limits (only RLIMIT_CPU and \
     RLIMIT_NOFILE), a timed-out descendant that calls setsid can outlive the step under the \
     profile, no network grants, file metadata outside the granted paths stays visible, and \
     macOS privacy permissions (TCC) apply on top of the profile";

/// The SBPL profile for one script. Reads the host filesystem to resolve
/// the grant's roots and the cwd tree's Git directories, and refuses what
/// the Linux profile refuses (a root or input overlapping protected state)
/// plus any network.
pub fn compile_macos_script_profile(
    env: &orbit_common::EnvSnapshot,
    spec: &ScriptSandboxSpec<'_>,
) -> Result<String, OrbitError> {
    if spec.network != ScriptSandboxNetwork::None {
        return Err(OrbitError::PolicyDenied(format!(
            "{NETWORK_REFUSED}; nothing was run"
        )));
    }
    let writable_roots = admitted_profile_roots(env, spec)?;
    let scratch = |name: &str| subpath(&spec.scratch.join(name));
    let git_dirs = super::script::script_git_dirs(spec.cwd, &writable_roots);

    let mut profile = deny_default_preamble();
    let mut readable = runtime_read_filters();
    readable.extend(spec.readable.iter().map(|path| subpath(path)));
    // Like Linux's --bind mounts, write roots allow reads and execution.
    // The later mask and credential rules still protect their children.
    readable.extend(writable_roots.iter().map(|path| subpath(path)));
    readable.push(subpath(spec.cwd));
    readable.extend(git_dirs.iter().map(|path| subpath(path)));
    readable.push(subpath(spec.scratch));
    let readable = readable.join(" ");
    profile.push_str(&format!("(allow file-read* {readable})\n"));
    profile.push_str(&format!("(allow process-exec {readable})\n"));

    let mut writable: Vec<String> = Vec::new();
    if spec.cwd_writable {
        writable.push(subpath(spec.cwd));
    }
    writable.extend(writable_roots.iter().map(|path| subpath(path)));
    let scratch_writable = ["home", "tmp", "out"].map(scratch).join(" ");
    writable.push(scratch_writable.clone());
    profile.push_str(&format!("(allow file-write* {})\n", writable.join(" ")));
    profile.push_str(DEV_WRITE_ALLOW);

    // The masked trees: a mask that encloses the cwd is not allowed in the
    // first place (and a root that would expose it was refused above), so
    // only a mask inside an allowed tree is denied. Its deny leaves out what
    // the allows above opened there on purpose: the scratch directory, which
    // lives under the workspace state, and a readable file the grant names
    // (the `orbit` binary under `~/.orbit/bin`). Directories and everything
    // else under a mask stay denied.
    let scratch_root = subpath(spec.scratch);
    let mut denied: Vec<PathBuf> = Vec::new();
    for masked in spec.masked {
        let Ok(masked) = masked.canonicalize() else {
            continue;
        };
        if spec.cwd.starts_with(&masked) || !masked.is_dir() || denied.contains(&masked) {
            continue;
        }
        denied.push(masked.clone());
        let filter = subpath(&masked);
        let mut kept = vec![scratch_root.clone()];
        for root in spec.readable {
            if let Ok(root) = root.canonicalize()
                && root.starts_with(&masked)
                && root.is_file()
            {
                kept.push(format!("(literal \"{}\")", sbpl_escape(&physical(&root))));
            }
        }
        let kept = kept.join(" ");
        profile.push_str(&format!(
            "(deny file-read-data file-read-xattr process-exec \
             (require-all {filter} (require-not (require-any {kept}))))\n\
             (deny file-write* \
             (require-all {filter} (require-not (require-any {scratch_writable}))))\n"
        ));
    }
    // Read-only carve-outs inside writable trees: the snapshot the grant was
    // checked against, the copied inputs, and the cwd tree's Git metadata.
    let mut read_only = vec![scratch("snapshot"), scratch("in")];
    if spec.cwd_writable {
        read_only.push(subpath(&spec.cwd.join(".git")));
    }
    for git_dir in git_dirs.iter().map(|path| subpath(path)) {
        if !read_only.contains(&git_dir) {
            read_only.push(git_dir);
        }
    }
    profile.push_str(&format!("(deny file-write* {})\n", read_only.join(" ")));

    push_credential_denies(env, &mut profile, spec.home);
    profile.push_str("(deny network*)\n");
    Ok(profile)
}

/// Whether this host can apply the macOS script profile now. A process that
/// already runs under Seatbelt cannot apply another profile (`sandbox-exec`
/// exits 71, `sandbox_apply: Operation not permitted`), so a start nested in
/// a worker sandbox is refused here instead of running under the outer one.
#[cfg(target_os = "macos")]
pub(super) fn probe() -> Result<&'static str, String> {
    use crate::SandboxExecApplyProbe;
    use orbit_types::workflow::activity_job::SCRIPT_PROFILE_MACOS;

    match crate::probe_sandbox_exec_apply() {
        SandboxExecApplyProbe::Applied => Ok(SCRIPT_PROFILE_MACOS),
        SandboxExecApplyProbe::ApplyRefused(reason) => Err(format!(
            "this process already runs inside a Seatbelt sandbox, which cannot apply the \
             {SCRIPT_PROFILE_MACOS} profile ({reason}); a script step does not start nested \
             inside another sandbox"
        )),
        SandboxExecApplyProbe::BinaryAbsent(reason) => {
            Err(format!("the {SCRIPT_PROFILE_MACOS} profile needs {reason}"))
        }
        SandboxExecApplyProbe::Failed(reason) => Err(format!(
            "the {SCRIPT_PROFILE_MACOS} profile could not be applied: {reason}"
        )),
        SandboxExecApplyProbe::NotMacos => Err("this host is not macOS".to_string()),
    }
}

/// The `sandbox-exec` command for one script: its inputs copied into
/// `in/<as>`, then the profile passed inline (a profile file in a shared
/// temp root could be rewritten by another confined process before
/// `sandbox-exec` reads it).
#[cfg(target_os = "macos")]
pub(super) fn script_sandbox_command(
    env: &orbit_common::EnvSnapshot,
    request: &super::script::ScriptSandboxRequest<'_>,
) -> Result<std::process::Command, OrbitError> {
    let spec = &request.sandbox;
    let profile = compile_macos_script_profile(env, spec)?;
    super::script_macos_inputs::copy_script_inputs(request)?;
    let sandbox_exec = crate::sandbox_exec_path()
        .ok_or_else(|| OrbitError::PolicyDenied(crate::sandbox_exec_unavailable_message()))?;
    let mut command = std::process::Command::new(sandbox_exec);
    command
        .arg("-p")
        .arg(profile)
        .arg("--")
        .args(request.argv)
        .current_dir(spec.cwd);
    Ok(command)
}
