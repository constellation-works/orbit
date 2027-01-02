//! Process spawning, sandboxing, and timeout handling for Orbit tool execution.
//!
//! Provides the low-level primitives for launching child processes with
//! controlled environments, optional sandboxing, and configurable timeouts.
//! Results are captured and returned as [`ExecutionResult`] values.
//!
//! Sandbox selection in this crate can add an Orbit-controlled sandbox to a
//! subprocess; it cannot escape containment already applied to the parent
//! process. A child launched from a provider sandbox still inherits macOS
//! Seatbelt restrictions or, on Linux, the Bubblewrap mount namespace.
//!
//! # Role
//! Sits directly above `orbit-types` and is consumed by `orbit-tools`, which
//! builds the builtin `proc.spawn` tool, the plugin backend sandbox, and other
//! shell-invoking tools on top of these primitives.
//!
//! # Key exports
//! - [`run_process`] — primary entry point for spawning a subprocess
//! - [`run_process_supervised`] — the same with structured supervisor stop metadata
//! - [`run_process_kill_at_once`] — the same, but a child stopped at its budget
//!   is killed at once rather than given the termination grace period
//! - [`supervise_child`] — supervise a child spawned through a sandbox wrapper
//! - [`spawn_supervised_cancellable`] — the same, with signals intercepted
//!   before the spawn
//! - [`ExecRequest`] — builder-style description of the process to run
//! - [`git::Command`] — supervised Git operations with text or raw byte output
//! - [`ExecutionResult`] — captured stdout/stderr, exit code, and duration
//! - [`Sandbox`] / [`NoSandbox`] — sandbox strategy trait and strategy that
//!   adds no additional Orbit sandbox
//! - [`spawn_under_linux_landlock_boundary`] — Linux read + write + TCP
//!   confinement to explicit granted roots, used by plugin backends
//! - [`InheritedFd`] — an open descriptor handed to the child at a fixed
//!   number, which is how a plugin backend receives its callback credential
//! - [`EnvironmentMode`], [`StdinMode`] — environment and stdin control
//! - [`run_build_phase`] — one install-time plugin build phase under the
//!   deny-by-default build profile, with [`probe_build_sandbox`] deciding
//!   whether this host can apply it and [`BUILD_FETCH_PHASE_SUPPORTED`]
//!   whether it runs a network `fetch` phase at all
//! - [`run_host_line`] — one operator-approved command line through
//!   `/bin/sh -c`, or a pre-approved line's words with no shell, under no
//!   profile, with the script run's supervision
//! - [`ValidationEnvironment`] — the login-shell-resolved environment
//!   owner-side repository tooling (required validation, `local_shell`) runs in
//! - [`browser_kit`] — the host's headless browser kit: its layout, state
//!   and the variables a worker receives once it is verified
//!
//! # Dependency direction
//! `orbit-types` → `orbit-exec` → orbit-tools

#![deny(clippy::print_stderr, clippy::print_stdout)]
// Legacy process-execution surfaces still need a focused documentation pass.
#![allow(missing_docs)]
// Unit tests use unwrap/expect for fixture setup; production call sites remain linted.
#![cfg_attr(test, allow(clippy::expect_used, clippy::unwrap_used))]
#![cfg_attr(
    not(any(test, feature = "test-support")),
    deny(clippy::disallowed_methods)
)]

pub mod browser_kit;
mod build_sandbox;
mod credential_paths;
pub mod git;
mod linux_landlock;
mod linux_sandbox;
mod macos_sandbox;
mod process;
mod result;
mod runner;
mod sandbox;
mod sandbox_error;
mod supervision;
mod validation_env;

pub use build_sandbox::{
    BUILD_FETCH_PHASE_SUPPORTED, BuildLog, BuildPhaseEnd, BuildPhaseNetwork, BuildPhaseRequest,
    BuildSandboxProbe, BuildSandboxSpec, HostLine, HostLineEnd, HostLineRequest, HostLineRun,
    PLUGIN_BUILD_DIR_CAP_BYTES, PLUGIN_BUILD_FETCH_PORT, PLUGIN_BUILD_LOG_CAP_BYTES,
    SCRIPT_HTTPS_PORT, SCRIPT_LOG_CAP_BYTES, SCRIPT_MACOS_PROFILE_GAPS, SCRIPT_OPEN_FILES_LIMIT,
    SCRIPT_SANDBOX_MOUNT, SCRIPT_SCRATCH_DIRS, SCRIPT_STDOUT_CAP_BYTES, SCRIPT_TERMINATION_GRACE,
    ScriptRootAccess, ScriptRunEnd, ScriptSandboxInput, ScriptSandboxNetwork, ScriptSandboxRequest,
    ScriptSandboxRun, ScriptSandboxSpec, compile_linux_build_argv, compile_linux_script_argv,
    compile_macos_build_profile, compile_macos_script_profile, probe_build_sandbox,
    probe_script_root, probe_script_sandbox, probe_script_sandbox_network, run_build_phase,
    run_host_line, run_script_sandboxed, script_input_conflict, script_scratch_path_in_sandbox,
};
pub use credential_paths::{
    ProviderStateEnv, ProviderStateRoot, default_credential_read_denies, provider_state_roots,
};
pub use linux_landlock::{LandlockBoundary, spawn_under_linux_landlock_boundary};
#[cfg(unix)]
pub use linux_landlock::{
    LandlockPathGrant, NETWORK_LANDLOCK_ABI, WRITE_LANDLOCK_ABI, grants_read,
    linux_landlock_boundary_grants, probe_landlock,
};
#[cfg(target_os = "linux")]
pub use linux_sandbox::probe_bwrap_fresh_for_user;
pub use linux_sandbox::{
    BUNDLED_BWRAP_PATH, BUNDLED_BWRAP_VERSION, BwrapProbeOutcome, BwrapSource, HOST_BWRAP_PATH,
    LINUX_STABLE_BUILD_MOUNT, LINUX_STABLE_WORKSPACE_MOUNT, LinuxBwrapCommand, LinuxBwrapMask,
    LinuxBwrapMountAuthority, LinuxBwrapPlan, LinuxBwrapPostRunGuard, LinuxBwrapScratchRemoval,
    LinuxBwrapSpawnRequest, UnsatisfiedWriteGrant, WriteAnchorKind, bwrap_deferral_notice,
    bwrap_path, bwrap_program_for_audit, compile_linux_bwrap_argv,
    compile_linux_bwrap_argv_with_authority, compile_linux_bwrap_scoped_argv,
    existing_glob_matches, launch_under_linux_bwrap, linux_bwrap_write_grant_diagnostic,
    linux_bwrap_write_grants, prepare_linux_bwrap_write_grants, probe_bwrap, probe_bwrap_fresh,
    report_bwrap_deferral, spawn_under_linux_bwrap,
};
pub use macos_sandbox::{
    MacosLoginKeychainAccess, MacosNetworkAccess, MacosSandboxSpawnRequest, SandboxExecApplyProbe,
    append_macos_file_mask, append_macos_network_access, append_macos_read_boundary,
    append_macos_subpath_mask, claude_state_dir_from_env, compile_macos_sandbox_profile,
    compile_macos_scoped_sandbox_profile, launch_under_macos_sandbox, macos_login_keychain_access,
    macos_plugin_implicit_write_paths, macos_sandbox_test_guard, probe_sandbox_exec_apply,
    sandbox_exec_available, sandbox_exec_path, sandbox_exec_program_for_audit,
    sandbox_exec_unavailable_message, seatbelt_deferral_notice, spawn_under_macos_sandbox,
};
pub use process::{InheritedFd, spawn_with_inherited_fds};
pub use result::ExecutionResult;
pub use runner::{
    EnvironmentMode, ExecRequest, StdinMode, SupervisedBytesOutcome, SupervisedOutcome,
    run_process, run_process_kill_at_once, run_process_streaming_stdout, run_process_supervised,
    run_process_supervised_bytes, spawn_owned_supervised_cancellable, spawn_supervised_cancellable,
    supervise_child, supervise_child_cancellable,
};
pub use sandbox::{NoSandbox, Sandbox};
pub use supervision::{
    INTERRUPTED_SIGNAL_NOTE, OUTPUT_CAPTURE_LIMIT_NOTE, ProcessStopCause, TERMINATION_STATUS_NOTE,
};
pub use validation_env::{
    LOGIN_SHELL_CACHE_TTL, LOGIN_SHELL_TIMEOUT, LOGIN_SHELL_TOOLCHAIN_VARS, LoginShell,
    LoginShellEnv, LoginShellMode, ValidationEnvPolicy, ValidationEnvSource, ValidationEnvironment,
    program_on_path,
};

#[cfg(all(feature = "test-support", target_os = "linux"))]
pub use linux_sandbox::{compile_linux_bwrap_golden_argv, render_test_host_entries};
#[cfg(feature = "test-support")]
pub use linux_sandbox::{
    defer_in_worker_sandbox, defer_in_worker_sandbox_on, is_nested_sandbox_refusal,
};
#[cfg(feature = "test-support")]
pub use macos_sandbox::compile::render_macos_profile_with_scratch_root;
#[cfg(feature = "test-support")]
pub use macos_sandbox::force_seatbelt_refusal_for_test;
