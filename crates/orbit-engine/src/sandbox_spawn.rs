//! Sandboxed child-process spawn and permanent/transient spawn failure classification; imports `context`, `orbit-common`, `orbit-exec`, and `orbit-types`.

use orbit_common::process::{Launch, OwnedChild};
#[cfg(any(test, feature = "test-support"))]
use orbit_exec::bwrap_program_for_audit;
use orbit_exec::{
    BwrapProbeOutcome, LinuxBwrapCommand, LinuxBwrapMask, LinuxBwrapMountAuthority, LinuxBwrapPlan,
    LinuxBwrapPostRunGuard, LinuxBwrapSpawnRequest, MacosSandboxSpawnRequest,
    UnsatisfiedWriteGrant, append_macos_file_mask, append_macos_subpath_mask,
    compile_linux_bwrap_scoped_argv, compile_macos_scoped_sandbox_profile,
    launch_under_linux_bwrap, launch_under_macos_sandbox, prepare_linux_bwrap_write_grants,
    probe_bwrap, sandbox_exec_available, sandbox_exec_unavailable_message,
};
use orbit_types::workflow::ExecutorSandboxKind;
#[cfg(any(test, feature = "test-support"))]
use std::cell::Cell;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use crate::context::dispatch_contract::ResolvedSandbox;

pub(crate) use orbit_common::env_vars::CODEX_CA_CERTIFICATE as CODEX_CA_CERTIFICATE_ENV;
pub(crate) use orbit_common::env_vars::SSL_CERT_FILE as SSL_CERT_FILE_ENV;

const DEFAULT_MACOS_CA_CERTIFICATE: &str = "/etc/ssl/cert.pem";

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static BWRAP_PROBE_FORCED_UNAVAILABLE: Cell<bool> = const { Cell::new(false) };
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static POST_RUN_GUARD_WITHOUT_USER_NAMESPACE: Cell<bool> = const { Cell::new(false) };
}

/// Typed spawn failure with a retryability classification (ORB-10006).
///
/// `permanent: true` marks failures that retrying cannot fix — the step
/// retry wrapper fails fast on them instead of burning attempts. Only
/// clearly-deterministic failures are classified permanent (executable
/// missing, permission denied, sandbox profile rejected); everything else
/// stays transient so the step-level retry keeps its pre-ORB-10006 reach.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub(crate) struct SpawnError {
    pub(crate) permanent: bool,
    pub(crate) message: String,
}

impl SpawnError {
    pub(crate) fn transient(message: String) -> Self {
        Self {
            permanent: false,
            message,
        }
    }

    pub(crate) fn permanent(message: String) -> Self {
        Self {
            permanent: true,
            message,
        }
    }

    /// Classify an OS spawn error. `NotFound` (ENOENT) and
    /// `PermissionDenied` (EACCES) are deterministic; resource-exhaustion
    /// signals (EAGAIN, ENOMEM, EMFILE, ENFILE, ...) and anything
    /// unrecognized stay transient — conservative in the direction of
    /// preserving retries.
    pub(crate) fn from_spawn_io(program: &str, err: &std::io::Error) -> Self {
        let message = format!("failed to spawn `{program}`: {err}");
        match err.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied => {
                Self::permanent(message)
            }
            _ => Self::transient(message),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SandboxDispatchMetadata {
    pub(crate) backend: Option<String>,
    pub(crate) trusted_wrapper: Option<String>,
    pub(crate) probe_outcome: Option<String>,
    pub(crate) write_enforcement: String,
    pub(crate) read_enforcement: String,
}

/// The child to start: its argv, its complete environment and its directory.
#[derive(Clone, Copy)]
pub(crate) struct ChildStart<'a> {
    pub(crate) program: &'a str,
    pub(crate) args: &'a [String],
    pub(crate) env: &'a [(String, String)],
    pub(crate) cwd: Option<&'a Path>,
    pub(crate) launch: Launch<'a>,
}

pub(crate) struct PreparedSandbox<'a> {
    pub(crate) effective: Option<&'a ResolvedSandbox>,
    pub(crate) metadata: SandboxDispatchMetadata,
}

#[derive(Debug)]
pub(crate) struct SpawnedChild {
    /// Drops before the mount plan, including when unwinding.
    pub(crate) child: OwnedChild,
    /// Linux mount-source descriptors retained until the provider exits.
    ///
    /// Closing a duplicate SQLite database descriptor can release this
    /// process's POSIX locks even while the host lease connection remains
    /// open, so the complete plan shares the sandboxed child's lifetime.
    pub(crate) _linux_mount_plan: Option<LinuxBwrapPlan>,
}

impl SpawnedChild {
    /// The post-run write-policy snapshot the Linux plan took while compiling
    /// its deny mounts — after grant preparation, before the child ran. Only
    /// a managed Bubblewrap launch carries one.
    pub(crate) fn take_linux_post_run_guard(&mut self) -> Option<LinuxBwrapPostRunGuard> {
        self._linux_mount_plan
            .as_mut()
            .and_then(LinuxBwrapPlan::take_post_run_guard)
    }
}

/// Resolve availability before provider argv construction. This ordering is
/// security-sensitive: provider-native flags are neutralized only when the
/// outer wrapper is actually usable, while an explicitly allowed bare
/// fallback keeps those flags intact. Explicit off disables both layers.
pub(crate) fn prepare_sandbox_for_dispatch(
    sandbox: Option<&ResolvedSandbox>,
) -> Result<PreparedSandbox<'_>, SpawnError> {
    prepare_sandbox_for_dispatch_with_macos_availability(sandbox, sandbox_exec_available())
}

/// `prepare_sandbox_for_dispatch` with the macOS wrapper probe supplied by
/// the caller, so the metadata decision is testable on any host OS.
pub(crate) fn prepare_sandbox_for_dispatch_with_macos_availability<'a>(
    sandbox: Option<&'a ResolvedSandbox>,
    macos_sandbox_exec_available: bool,
) -> Result<PreparedSandbox<'a>, SpawnError> {
    match sandbox {
        Some(sandbox) if sandbox.kind == ExecutorSandboxKind::Off => Ok(PreparedSandbox {
            effective: None,
            metadata: SandboxDispatchMetadata {
                backend: Some("off".to_string()),
                trusted_wrapper: None,
                probe_outcome: None,
                write_enforcement: "write_unrestricted".to_string(),
                read_enforcement: "read_unrestricted".to_string(),
            },
        }),
        Some(sandbox) if sandbox.kind == ExecutorSandboxKind::LinuxBwrap => {
            let probe = linux_bwrap_probe_for_dispatch();
            prepare_linux_sandbox_for_dispatch_with_probe(sandbox, probe)
        }
        Some(sandbox)
            if sandbox.kind == ExecutorSandboxKind::MacosSandboxExec
                && !macos_sandbox_exec_available =>
        {
            let unavailable = sandbox_exec_unavailable_message();
            if !sandbox.allow_fallback {
                return Err(SpawnError::permanent(format!(
                    "{unavailable}; declare allow_fallback: true to permit bare exec"
                )));
            }
            tracing::warn!(
                target: "orbit.engine.cli_runner",
                "{unavailable}; falling back to bare exec because executor declares allow_fallback"
            );
            Ok(PreparedSandbox {
                effective: None,
                metadata: SandboxDispatchMetadata {
                    backend: Some("bare-fallback".to_string()),
                    trusted_wrapper: Some(orbit_exec::sandbox_exec_program_for_audit().to_string()),
                    probe_outcome: Some(unavailable),
                    write_enforcement: "write_delegated".to_string(),
                    read_enforcement: "read_delegated".to_string(),
                },
            })
        }
        Some(sandbox) if sandbox.kind == ExecutorSandboxKind::MacosSandboxExec => {
            Ok(PreparedSandbox {
                effective: Some(sandbox),
                metadata: SandboxDispatchMetadata {
                    backend: Some(sandbox.kind.as_str().to_string()),
                    trusted_wrapper: Some(orbit_exec::sandbox_exec_program_for_audit().to_string()),
                    probe_outcome: None,
                    write_enforcement: "write_enforced".to_string(),
                    read_enforcement: "read_delegated".to_string(),
                },
            })
        }
        Some(sandbox) => Ok(PreparedSandbox {
            effective: Some(sandbox),
            metadata: SandboxDispatchMetadata {
                backend: Some(sandbox.kind.as_str().to_string()),
                trusted_wrapper: None,
                probe_outcome: None,
                write_enforcement: "write_enforced".to_string(),
                read_enforcement: "read_delegated".to_string(),
            },
        }),
        None => Ok(PreparedSandbox {
            effective: None,
            metadata: SandboxDispatchMetadata {
                backend: None,
                trusted_wrapper: None,
                probe_outcome: None,
                write_enforcement: "write_delegated".to_string(),
                read_enforcement: "read_delegated".to_string(),
            },
        }),
    }
}

fn linux_bwrap_probe_for_dispatch() -> BwrapProbeOutcome {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(probe) = probe_overriding_user_namespace_refusal() {
        return probe;
    }
    #[cfg(any(test, feature = "test-support"))]
    if let Some(probe) = probe_forced_unavailable() {
        return probe;
    }
    probe_bwrap()
}

/// Run `operation` with the Linux Bubblewrap capability probe reporting
/// unavailable on this thread, as on a host whose kernel refuses the user
/// namespace `bwrap` needs. The real probe is not consulted. The previous
/// setting is restored even on unwind.
#[cfg(any(test, feature = "test-support"))]
pub fn with_bwrap_probe_unavailable<T>(operation: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            BWRAP_PROBE_FORCED_UNAVAILABLE.with(|flag| flag.set(self.0));
        }
    }
    let _restore = Restore(BWRAP_PROBE_FORCED_UNAVAILABLE.with(|flag| flag.replace(true)));
    operation()
}

#[cfg(any(test, feature = "test-support"))]
fn probe_forced_unavailable() -> Option<BwrapProbeOutcome> {
    BWRAP_PROBE_FORCED_UNAVAILABLE
        .with(Cell::get)
        .then(|| BwrapProbeOutcome {
            available: false,
            trusted_path: bwrap_program_for_audit().to_string(),
            detail: "Bubblewrap capability probe failed: forced unavailable by the test seam"
                .to_string(),
            source: None,
            version: None,
        })
}

fn prepare_linux_sandbox_for_dispatch_with_probe<'a>(
    sandbox: &'a ResolvedSandbox,
    probe: BwrapProbeOutcome,
) -> Result<PreparedSandbox<'a>, SpawnError> {
    if probe.available {
        Ok(PreparedSandbox {
            effective: Some(sandbox),
            metadata: SandboxDispatchMetadata {
                backend: Some("linux-bwrap".to_string()),
                trusted_wrapper: Some(probe.trusted_path),
                probe_outcome: Some(probe.detail),
                write_enforcement: "write_enforced".to_string(),
                read_enforcement: "read_delegated".to_string(),
            },
        })
    } else if sandbox.allow_fallback {
        tracing::warn!(
            target: "orbit.engine.cli_runner",
            reason = %probe.detail,
            "linux-bwrap unavailable; falling back to bare exec because executor declares allow_fallback"
        );
        Ok(PreparedSandbox {
            effective: None,
            metadata: SandboxDispatchMetadata {
                backend: Some("bare-fallback".to_string()),
                trusted_wrapper: Some(probe.trusted_path),
                probe_outcome: Some(probe.detail),
                write_enforcement: "write_delegated".to_string(),
                read_enforcement: "read_delegated".to_string(),
            },
        })
    } else {
        Err(SpawnError::permanent(format!(
            "{}; declare allow_fallback: true to permit bare exec",
            probe.detail
        )))
    }
}

pub(crate) fn spawn_child_with_optional_sandbox(
    process_env: &orbit_common::EnvSnapshot,
    start: ChildStart<'_>,
    sandbox: Option<&ResolvedSandbox>,
    provider: &str,
) -> Result<SpawnedChild, SpawnError> {
    match sandbox {
        Some(sb) if sb.kind == ExecutorSandboxKind::MacosSandboxExec => {
            spawn_macos_sandboxed(process_env, start, sb, provider)
        }
        Some(sb) if sb.kind == ExecutorSandboxKind::LinuxBwrap => {
            spawn_linux_bwrap(process_env, start, sb)
        }
        Some(sb) => Err(SpawnError::permanent(format!(
            "unsupported sandbox backend `{}`",
            sb.kind
        ))),
        None => spawn_bare(start),
    }
}

/// Materialize the profile's narrow write grants, then compile argv.
///
/// Preparation happens here, at every spawn, rather than once during worktree
/// setup: this is the only layer that sees the *effective* profile — policy
/// rules absolutized against the subprocess cwd plus the host-appended run
/// roots — so it is the only layer whose grant set cannot drift from what the
/// kernel will enforce. Re-deriving per spawn is also what lets a run whose
/// needs grow mid-run pick up anchors on its next provider launch.
///
/// Anchors are only created inside the managed worktree, which is trusted and
/// disposable. Creating one grants nothing new: the effective profile already
/// decided the path is writable.
fn spawn_linux_bwrap(
    process_env: &orbit_common::EnvSnapshot,
    start: ChildStart<'_>,
    sandbox: &ResolvedSandbox,
) -> Result<SpawnedChild, SpawnError> {
    let ChildStart {
        program,
        args,
        env,
        cwd,
        launch,
    } = start;
    if let Some(worktree) = sandbox.managed_worktree.then_some(cwd).flatten() {
        let prepared = prepare_linux_bwrap_write_grants(&sandbox.fs_profile, worktree)
            .map_err(|error| SpawnError::permanent(error.to_string()))?;
        if !prepared.created.is_empty() {
            tracing::info!(
                target: "orbit.engine.cli_runner",
                anchors = ?prepared.created,
                "materialized policy-granted sandbox write anchors before launch"
            );
        }
        report_unsatisfied_grants(&prepared.unsatisfied);
    }
    let authority = linux_bwrap_mount_authority(sandbox);
    let mask = linux_bwrap_mask(sandbox);
    let command = LinuxBwrapCommand {
        program,
        args,
        cwd,
        managed_worktree: sandbox.managed_worktree,
    };
    let plan = compile_dispatch_linux_plan(
        process_env,
        &sandbox.fs_profile,
        &command,
        authority,
        mask.as_ref(),
        sandbox.workspace_write_scope.as_ref(),
    );
    let plan = plan.map_err(|error| SpawnError::permanent(error.to_string()))?;
    reject_unsatisfiable_managed_grants(sandbox.managed_worktree, &plan.dropped_grants)?;
    report_unsatisfied_grants(&plan.dropped_grants);
    // Test builds can keep this compiled guard and exec the provider bare
    // when the host refuses the user namespace `bwrap` needs. Production
    // always reaches `launch_under_linux_bwrap` below.
    #[cfg(any(test, feature = "test-support"))]
    if post_run_guard_without_user_namespace() {
        let mut spawned = spawn_bare(start)?;
        spawned._linux_mount_plan = Some(plan);
        return Ok(spawned);
    }
    let request = LinuxBwrapSpawnRequest {
        plan: &plan,
        env,
        cwd,
        stdin: Stdio::piped(),
        stdout: Stdio::piped(),
        stderr: Stdio::piped(),
    };
    let child = launch_under_linux_bwrap(request, launch)
        .map_err(|error| SpawnError::transient(error.to_string()))?;
    Ok(SpawnedChild {
        child: OwnedChild::from_spawned(child),
        _linux_mount_plan: Some(plan),
    })
}

pub(crate) fn compile_dispatch_linux_plan(
    env: &orbit_common::EnvSnapshot,
    profile: &orbit_types::policy::ResolvedFsProfile,
    command: &LinuxBwrapCommand<'_>,
    authority: Vec<LinuxBwrapMountAuthority>,
    mask: Option<&LinuxBwrapMask>,
    scope: Option<&orbit_types::policy::WorkspaceWriteScope>,
) -> Result<LinuxBwrapPlan, orbit_common::OrbitError> {
    // The guard-only seam never launches the render-only plan. Both audit
    // and spawn must compile the same policy without inspecting the host root.
    #[cfg(all(target_os = "linux", any(test, feature = "test-support")))]
    if post_run_guard_without_user_namespace() {
        return orbit_exec::compile_linux_bwrap_golden_argv(
            env, profile, command, authority, mask, scope,
        );
    }
    compile_linux_bwrap_scoped_argv(env, profile, command, authority, mask, scope)
}

/// Borrow the runtime owner's exact descriptors for the mount plan. `File`
/// duplication is forbidden here because closing any duplicate for a SQLite
/// database can release unrelated POSIX locks owned by this process.
fn linux_bwrap_mount_authority(sandbox: &ResolvedSandbox) -> Vec<LinuxBwrapMountAuthority> {
    sandbox
        .runtime_write_authority
        .iter()
        .map(|grant| LinuxBwrapMountAuthority {
            destination: grant.path.clone(),
            source: Arc::clone(&grant.handle),
        })
        .collect()
}

/// The host's mask as Bubblewrap mounts it: its sentinel over each target,
/// `/dev/null` over each file.
pub(crate) fn linux_bwrap_mask(sandbox: &ResolvedSandbox) -> Option<LinuxBwrapMask> {
    sandbox.mask.as_ref().map(|mask| LinuxBwrapMask {
        sentinel: mask.sentinel.clone(),
        targets: mask.targets.clone(),
        files: mask.files.clone(),
    })
}

/// Inside a managed worktree, preparation should have satisfied every grant.
/// Anything still unmountable is a defect in the grant set, and failing here —
/// before the provider starts — keeps the denial attributable to a path and a
/// rule instead of surfacing as an EROFS mid-turn.
///
/// Split out of the spawn path so the rejection is provable without launching
/// Bubblewrap: the guarantee this check carries is that an unsatisfiable grant
/// can never reach the provider, and a test that has to spawn a real sandbox to
/// observe it would silently skip on any host without bwrap.
fn reject_unsatisfiable_managed_grants(
    managed_worktree: bool,
    dropped_grants: &[UnsatisfiedWriteGrant],
) -> Result<(), SpawnError> {
    if !managed_worktree || dropped_grants.is_empty() {
        return Ok(());
    }
    Err(SpawnError::permanent(format!(
        "linux-bwrap could not apply {} policy write grant(s): {}",
        dropped_grants.len(),
        describe_grants(dropped_grants)
    )))
}

/// Host-owned anchors outside the managed worktree are the host's to create,
/// so a miss there is reported rather than fatal — but never silently.
fn report_unsatisfied_grants(grants: &[UnsatisfiedWriteGrant]) {
    if grants.is_empty() {
        return;
    }
    tracing::warn!(
        target: "orbit.engine.cli_runner",
        detail = %describe_grants(grants),
        "policy grants a sandbox write path that could not be mounted"
    );
}

fn describe_grants(grants: &[UnsatisfiedWriteGrant]) -> String {
    grants
        .iter()
        .map(UnsatisfiedWriteGrant::describe)
        .collect::<Vec<_>>()
        .join("; ")
}

fn spawn_bare(start: ChildStart<'_>) -> Result<SpawnedChild, SpawnError> {
    let ChildStart {
        program,
        args,
        env,
        cwd,
        launch,
    } = start;
    let child_result = orbit_common::test_process::retry_executable_busy(|| {
        let mut command = Command::new(program);
        command
            .args(args)
            // `env` is the complete child environment, composed from the
            // `[execution.env]` allowlist by the dispatcher. Nothing ambient is
            // added here: seeding a cleared environment from the parent is what
            // let benignly named credentials reach the provider. [ORB-10917]
            .env_clear()
            .envs(env.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(path) = cwd {
            command.current_dir(path);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        launch.spawn(command)
    });
    let child = child_result.map_err(|err| SpawnError::from_spawn_io(program, &err))?;
    Ok(SpawnedChild {
        child: OwnedChild::from_spawned(child),
        _linux_mount_plan: None,
    })
}

fn spawn_macos_sandboxed(
    process_env: &orbit_common::EnvSnapshot,
    start: ChildStart<'_>,
    sandbox: &ResolvedSandbox,
    provider: &str,
) -> Result<SpawnedChild, SpawnError> {
    let ChildStart {
        program,
        args,
        env,
        cwd,
        launch,
    } = start;
    if !sandbox_exec_available() {
        // Fallback is decided during preparation, before inner sandbox flags,
        // audit argv and the plugin broker are selected. A wrapper lost after
        // that decision must never turn this prepared launch into bare exec.
        return Err(SpawnError::permanent(format!(
            "{}; trusted wrapper became unavailable after sandbox preparation",
            sandbox_exec_unavailable_message()
        )));
    }

    // SBPL compilation happens at spawn time so the orbit-exec dependency
    // stays scoped to this crate. The host returns only a descriptor
    // (`fs_profile` + `kind` + `allow_fallback`) so orbit-core has no
    // direct edge to orbit-exec.
    //
    // A profile that fails to compile is deterministic config — permanent.
    // The sandboxed spawn itself goes through orbit-exec, which erases the
    // io::ErrorKind; classify it transient so retries are preserved.
    //
    // `provider` reaches the compiler because the credential denylist has a
    // provider-scoped exception: the confined CLI's own credential store.
    // See `orbit_exec::macos_login_keychain_access`. [ORB-10929] [ORB-12261]
    let mut profile_text = compile_macos_scoped_sandbox_profile(
        process_env,
        &sandbox.fs_profile,
        provider,
        sandbox.workspace_write_scope.as_ref(),
    )
    .map_err(|err| SpawnError::permanent(err.to_string()))?;
    // Last, so the host's mask outranks every allow compiled above.
    if let Some(mask) = &sandbox.mask {
        append_macos_subpath_mask(&mut profile_text, &mask.targets);
        append_macos_file_mask(&mut profile_text, &mask.files);
    }
    let child_env = prepare_macos_codex_ca_environment_with(
        provider,
        env,
        cwd,
        Path::new(DEFAULT_MACOS_CA_CERTIFICATE),
    )?;
    let request = MacosSandboxSpawnRequest {
        profile_text: &profile_text,
        program,
        args,
        env: &child_env,
        cwd,
        stdin: Stdio::piped(),
        stdout: Stdio::piped(),
        stderr: Stdio::piped(),
        inherited_fds: &[],
    };
    let child = launch_under_macos_sandbox(request, launch)
        .map_err(|err| SpawnError::transient(err.to_string()))?;
    Ok(SpawnedChild {
        child: OwnedChild::from_spawned(child),
        _linux_mount_plan: None,
    })
}

/// Select the CA bundle seen by Codex under Orbit's macOS sandbox.
///
/// Denying the system Keychain directories is intentional, but it prevents
/// rustls-native-certs from completing native root discovery. Codex supports
/// file-backed trust through `CODEX_CA_CERTIFICATE`, so Orbit supplies macOS's
/// public bundle when the operator has not selected either documented
/// override. Explicit values keep their normal precedence and are validated,
/// never replaced with the fallback after a typo or permissions failure.
fn prepare_macos_codex_ca_environment_with(
    provider: &str,
    env: &[(String, String)],
    cwd: Option<&Path>,
    default_ca_certificate: &Path,
) -> Result<Vec<(String, String)>, SpawnError> {
    if provider != "codex" {
        return Ok(env.to_vec());
    }

    let selected = [CODEX_CA_CERTIFICATE_ENV, SSL_CERT_FILE_ENV]
        .into_iter()
        .find_map(|name| {
            env.iter()
                .rev()
                .find(|(candidate, _)| candidate == name)
                .map(|(_, value)| value.as_str())
                .filter(|value| !value.is_empty())
                .map(|value| (name, value))
        });
    if let Some((name, value)) = selected {
        validate_ca_certificate_path(
            name,
            value,
            cwd,
            &format!(
                "set {name} to a readable PEM CA bundle or unset it so Orbit can use {DEFAULT_MACOS_CA_CERTIFICATE}"
            ),
        )?;
        return Ok(env.to_vec());
    }

    let value = default_ca_certificate.to_string_lossy().into_owned();
    validate_ca_certificate_path(
        CODEX_CA_CERTIFICATE_ENV,
        &value,
        cwd,
        "make the macOS public CA bundle readable or set CODEX_CA_CERTIFICATE or SSL_CERT_FILE to a readable PEM CA bundle",
    )?;

    let mut child_env = env.to_vec();
    child_env.push((CODEX_CA_CERTIFICATE_ENV.to_string(), value));
    Ok(child_env)
}

fn validate_ca_certificate_path(
    variable: &str,
    value: &str,
    cwd: Option<&Path>,
    recovery: &str,
) -> Result<(), SpawnError> {
    let configured = Path::new(value);
    let resolved = if configured.is_absolute() {
        configured.to_path_buf()
    } else {
        let base = match cwd {
            Some(cwd) => cwd.to_path_buf(),
            None => std::env::current_dir().map_err(|error| {
                SpawnError::permanent(format!(
                    "cannot resolve relative {variable} value `{value}` for sandboxed Codex: {error}"
                ))
            })?,
        };
        base.join(configured)
    };
    let metadata = std::fs::metadata(&resolved).map_err(|error| {
        SpawnError::permanent(format!(
            "{variable} selects CA bundle `{}` for sandboxed Codex, but Orbit cannot read it: {error}; {recovery}",
            resolved.display(),
        ))
    })?;
    if !metadata.is_file() {
        return Err(SpawnError::permanent(format!(
            "{variable} selects `{}` for sandboxed Codex, but it is not a CA bundle file; {recovery}",
            resolved.display()
        )));
    }
    std::fs::File::open(&resolved).map_err(|error| {
        SpawnError::permanent(format!(
            "{variable} selects CA bundle `{}` for sandboxed Codex, but Orbit cannot open it: {error}; {recovery}",
            resolved.display()
        ))
    })?;

    Ok(())
}

#[cfg(any(test, feature = "test-support"))]
fn post_run_guard_without_user_namespace() -> bool {
    POST_RUN_GUARD_WITHOUT_USER_NAMESPACE.with(Cell::get)
}

#[cfg(any(test, feature = "test-support"))]
fn probe_overriding_user_namespace_refusal() -> Option<BwrapProbeOutcome> {
    post_run_guard_without_user_namespace().then(|| BwrapProbeOutcome {
        available: true,
        trusted_path: bwrap_program_for_audit().to_string(),
        detail: "test seam: compile the post-run guard without a user namespace".to_string(),
        // The seam does not execute Bubblewrap, so it has no selected source
        // or version. Dispatch reads availability and the trusted path only.
        source: None,
        version: None,
    })
}

/// Compile a managed Linux post-run guard and let the provider exit without
/// a user namespace.
///
/// Some kernels refuse unprivileged user namespaces, so `/usr/bin/bwrap`
/// never reaches provider exit and the guard cannot be observed. This seam
/// exists only in test builds: dispatch still snapshots the real deny rules,
/// then execs the provider bare. Production probes and spawns Bubblewrap.
#[cfg(any(test, feature = "test-support"))]
#[cfg(target_os = "linux")]
pub fn with_post_run_guard_without_user_namespace<T>(body: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            POST_RUN_GUARD_WITHOUT_USER_NAMESPACE.with(|flag| flag.set(self.0));
        }
    }
    let _restore = Restore(POST_RUN_GUARD_WITHOUT_USER_NAMESPACE.with(|flag| flag.replace(true)));
    body()
}

/// Test probe for the private post-run guard flag. Production builds never
/// compile it; the sibling `tests/sandbox_spawn.rs` reads the flag through it.
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn post_run_guard_without_user_namespace_for_tests() -> bool {
    post_run_guard_without_user_namespace()
}
