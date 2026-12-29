//! An inherited descriptor reaches the child at its number as the same open
//! file, under every launch path a plugin backend can take.

use orbit_common::OrbitError;
use orbit_exec::{EnvironmentMode, ExecRequest, InheritedFd, StdinMode, spawn_with_inherited_fds};
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::os::fd::AsFd;
use std::path::Path;
use std::process::Child;

/// The numbers a plugin reads its credential and its host route from.
const TARGETS: [i32; 2] = [3, 4];

fn request(cwd: &Path) -> ExecRequest {
    ExecRequest {
        program: "/bin/sh".to_string(),
        args: vec!["-c".to_string(), "cat <&3; cat <&4".to_string()],
        current_dir: Some(cwd.display().to_string()),
        timeout_ms: Some(10_000),
        stdin_mode: StdinMode::Null,
        environment_mode: EnvironmentMode::ClearAndSet(vec![(
            "PATH".to_string(),
            "/usr/bin:/bin".to_string(),
        )]),
        debug: false,
    }
}

/// Spawn with two open files and check that the child read each at its own
/// number. A shared read position proves one open file rather than one path:
/// the child starts where the parent stopped, and the parent sees it move.
fn assert_descriptors_arrive(
    spawn: impl FnOnce(&ExecRequest, &[InheritedFd<'_>]) -> Result<Child, OrbitError>,
) {
    let scratch = tempfile::tempdir().expect("scratch");
    let cwd = scratch.path().canonicalize().expect("resolve scratch");
    let open = |name: &str| {
        let mut file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(cwd.join(name))
            .expect("create a source");
        write!(file, "skipped {name}\n").expect("fill a source");
        file.seek(SeekFrom::Start("skipped ".len() as u64))
            .expect("move the read position");
        file
    };
    let mut files = [open("credential"), open("route")];
    let inherited: Vec<InheritedFd<'_>> = files
        .iter()
        .zip(TARGETS)
        .map(|(file, target)| InheritedFd {
            source: file.as_fd(),
            target,
        })
        .collect();
    let child = spawn(&request(&cwd), &inherited).expect("spawn the child");
    let output = child.wait_with_output().expect("wait for the child");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "credential\nroute\n",
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for file in &mut files {
        let length = file.metadata().expect("read the length").len();
        assert_eq!(file.stream_position().expect("read the position"), length);
    }
}

#[test]
fn descriptors_arrive_without_a_sandbox() {
    assert_descriptors_arrive(spawn_with_inherited_fds);
}

#[cfg(target_os = "linux")]
#[test]
fn descriptors_arrive_under_landlock() {
    let probe = orbit_exec::probe_landlock();
    assert!(probe.available, "Landlock is required: {}", probe.detail);
    assert_descriptors_arrive(|request, inherited| {
        let boundary = orbit_exec::LandlockBoundary {
            read: request.current_dir.iter().map(Into::into).collect(),
            ..Default::default()
        };
        orbit_exec::spawn_under_linux_landlock_boundary(
            &orbit_common::Env::capture(),
            request,
            &boundary,
            inherited,
        )
    });
}

#[cfg(target_os = "macos")]
#[test]
fn descriptors_arrive_under_sandbox_exec() {
    use std::process::Stdio;

    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "descriptors_arrive_under_sandbox_exec",
    ) {
        return;
    }
    assert_descriptors_arrive(|request, inherited| {
        let EnvironmentMode::ClearAndSet(env) = &request.environment_mode else {
            unreachable!("the request sets its environment")
        };
        orbit_exec::spawn_under_macos_sandbox(orbit_exec::MacosSandboxSpawnRequest {
            profile_text: "(version 1)\n(allow default)\n",
            program: &request.program,
            args: &request.args,
            env,
            cwd: request.current_dir.as_deref().map(Path::new),
            stdin: Stdio::null(),
            stdout: Stdio::piped(),
            stderr: Stdio::piped(),
            inherited_fds: inherited,
        })
    });
}
