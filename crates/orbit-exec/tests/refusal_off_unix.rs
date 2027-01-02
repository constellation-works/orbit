#![allow(missing_docs)]
#![cfg(windows)]
// Integration fixtures exercise public behavior and unwrap setup invariants.
#![allow(clippy::expect_used, clippy::unwrap_used)]

//! Windows has none of Orbit's sandboxes, so every entry point that would
//! confine a program refuses with a typed error and starts nothing.

use orbit_common::OrbitError;
use orbit_common::process::Launch;
use orbit_exec::{
    BuildLog, BuildPhaseNetwork, BuildPhaseRequest, BuildSandboxSpec, EnvironmentMode, ExecRequest,
    InheritedFd, LandlockBoundary, LinuxBwrapSpawnRequest, MacosSandboxSpawnRequest,
    SCRIPT_SCRATCH_DIRS, ScriptSandboxNetwork, ScriptSandboxRequest, ScriptSandboxSpec, StdinMode,
    compile_linux_bwrap_argv, probe_build_sandbox, probe_script_sandbox, run_build_phase,
    run_script_sandboxed, spawn_under_linux_bwrap, spawn_under_linux_landlock_boundary,
    spawn_under_macos_sandbox, spawn_with_inherited_fds,
};
use orbit_types::policy::ResolvedFsProfile;
use std::fmt::Debug;
use std::os::windows::io::AsHandle;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

/// A program that leaves `marker` behind if it ever runs.
struct Marked {
    dir: tempfile::TempDir,
    marker: PathBuf,
    program: String,
    args: Vec<String>,
}

impl Marked {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = dir.path().join("started");
        let system_root = std::env::var("SystemRoot").expect("SystemRoot");
        Self {
            program: format!("{system_root}\\System32\\cmd.exe"),
            args: vec![
                "/C".to_string(),
                "mkdir".to_string(),
                marker.display().to_string(),
            ],
            marker,
            dir,
        }
    }

    fn argv(&self) -> Vec<String> {
        std::iter::once(self.program.clone())
            .chain(self.args.iter().cloned())
            .collect()
    }

    fn request(&self) -> ExecRequest {
        ExecRequest {
            program: self.program.clone(),
            args: self.args.clone(),
            current_dir: None,
            timeout_ms: None,
            stdin_mode: StdinMode::Null,
            environment_mode: EnvironmentMode::Inherit,
            debug: false,
        }
    }

    /// A started child would outlive the call, so give it time to show itself.
    fn assert_refused<T: Debug>(&self, entry: &str, outcome: Result<T, OrbitError>) {
        assert!(
            matches!(outcome, Err(OrbitError::PolicyDenied(_))),
            "{entry}: {outcome:?}"
        );
        std::thread::sleep(Duration::from_millis(500));
        assert!(!self.marker.exists(), "{entry} started the program");
    }
}

/// Without this, a program that can never leave the marker would pass.
#[test]
fn the_marked_program_runs_when_nothing_confines_it() {
    let marked = Marked::new();
    let mut child = spawn_with_inherited_fds(&marked.request(), &[]).expect("plain spawn");
    assert!(child.wait().expect("wait").success());
    assert!(marked.marker.exists());
}

#[test]
fn a_landlock_boundary_is_refused() {
    let marked = Marked::new();
    marked.assert_refused(
        "landlock",
        spawn_under_linux_landlock_boundary(
            &orbit_common::Env::capture(),
            &marked.request(),
            &LandlockBoundary::default(),
            &[],
        ),
    );
}

/// The plan names `/usr/bin/bwrap`, which is a file on the current drive here.
#[test]
fn a_bubblewrap_launch_is_refused() {
    let marked = Marked::new();
    let profile = ResolvedFsProfile {
        name: "refusal".to_string(),
        read: Vec::new(),
        modify: Vec::new(),
        skip_rustdoc_env_pages: false,
    };
    let plan = compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &profile,
        &marked.program,
        &marked.args,
        None,
        false,
    )
    .expect("plan");
    marked.assert_refused(
        "bubblewrap",
        spawn_under_linux_bwrap(LinuxBwrapSpawnRequest {
            plan: &plan,
            env: &[],
            cwd: None,
            stdin: Stdio::null(),
            stdout: Stdio::null(),
            stderr: Stdio::null(),
        }),
    );
}

#[test]
fn a_seatbelt_launch_is_refused() {
    let marked = Marked::new();
    marked.assert_refused(
        "seatbelt",
        spawn_under_macos_sandbox(MacosSandboxSpawnRequest {
            profile_text: "(version 1)(deny default)",
            program: &marked.program,
            args: &marked.args,
            env: &[],
            cwd: None,
            stdin: Stdio::null(),
            stdout: Stdio::null(),
            stderr: Stdio::null(),
            inherited_fds: &[],
        }),
    );
}

#[test]
fn a_descriptor_the_child_cannot_inherit_is_refused() {
    let marked = Marked::new();
    let source = std::fs::File::create(marked.dir.path().join("credential")).expect("file");
    marked.assert_refused(
        "inherited descriptor",
        spawn_with_inherited_fds(
            &marked.request(),
            &[InheritedFd {
                source: source.as_handle(),
                target: 3,
            }],
        ),
    );
}

#[test]
fn a_plugin_build_is_refused() {
    let marked = Marked::new();
    assert!(probe_build_sandbox(false).is_err());
    marked.assert_refused(
        "plugin build",
        run_build_phase(
            &orbit_common::Env::capture(),
            &BuildPhaseRequest {
                sandbox: BuildSandboxSpec {
                    build_dir: marked.dir.path(),
                    readable: &[],
                    home: None,
                    network: BuildPhaseNetwork::None,
                },
                argv: &marked.argv(),
                env: &[],
                cwd: marked.dir.path(),
                timeout: Duration::from_secs(5),
                build_dir_cap_bytes: 1024,
            },
            &mut BuildLog::default(),
        ),
    );
}

#[test]
fn a_script_step_is_refused() {
    let marked = Marked::new();
    let scratch = marked.dir.path().join("scratch");
    for directory in SCRIPT_SCRATCH_DIRS {
        std::fs::create_dir_all(scratch.join(directory)).expect("scratch");
    }
    assert!(probe_script_sandbox().is_err());
    marked.assert_refused(
        "script step",
        run_script_sandboxed(
            &orbit_common::Env::capture(),
            script_request(marked.dir.path(), &scratch, &marked.argv()),
        ),
    );
}

fn script_request<'a>(
    cwd: &'a Path,
    scratch: &'a Path,
    argv: &'a [String],
) -> ScriptSandboxRequest<'a> {
    ScriptSandboxRequest {
        sandbox: ScriptSandboxSpec {
            cwd,
            cwd_writable: false,
            scratch,
            readable: &[],
            writable: &[],
            masked: &[],
            home: None,
            inputs: &[],
            network: ScriptSandboxNetwork::None,
        },
        argv,
        env: &[],
        launcher: &[],
        launcher_env: &[],
        stdin: Vec::new(),
        timeout: Duration::from_secs(5),
        scratch_cap_bytes: 1024,
        launch: Launch::plain(),
    }
}
