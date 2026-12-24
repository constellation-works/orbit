//! Script steps phase 3 at the exported script-sandbox boundary
//! (`docs/design/script-steps/2_design.md` §3, §7, §9 item 5):
//!
//! - a script runs under `RLIMIT_CPU` and `RLIMIT_NOFILE` on Linux and macOS,
//!   and cannot open a descriptor past the open-file limit or raise it;
//! - a granted root is probed: a missing one, one inside a credential path and
//!   a write root this process cannot write are refused, naming the path;
//! - on macOS, `macos-sandbox-script-v1` confines the script to its cwd tree,
//!   scratch directory and granted roots, with `.orbit/`, the credential paths
//!   and the network denied; a network grant is refused before anything runs;
//!   and a start nested in another Seatbelt sandbox is refused and runs
//!   nothing.
//!
//! A host where the kernel sandbox cannot be applied (an agent lane's own
//! sandbox) skips the kernel checks with the shared deferral notice. The
//! macOS CI leg sets `ORBIT_REQUIRE_SANDBOX_EXEC=1`, which turns that skip
//! into a failure.

#[cfg(target_os = "macos")]
mod macos {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::Path;
    use std::time::Duration;

    use orbit_common::OrbitError;
    use orbit_exec::{
        ScriptRunEnd, ScriptSandboxInput, ScriptSandboxNetwork, ScriptSandboxRequest,
        ScriptSandboxSpec, compile_macos_script_profile, probe_script_sandbox,
        probe_script_sandbox_network, run_script_sandboxed,
    };
    use orbit_types::workflow::activity_job::SCRIPT_PROFILE_MACOS;

    use super::{scratch_in, script_sandbox_available};

    const NESTED_CHILD_ENV: &str = "ORBIT_TEST_SCRIPT_NESTED_CHILD";

    fn spec<'a>(
        cwd: &'a Path,
        scratch: &'a Path,
        writable: &'a [std::path::PathBuf],
        masked: &'a [std::path::PathBuf],
        home: &'a Path,
        inputs: &'a [ScriptSandboxInput],
        network: ScriptSandboxNetwork,
    ) -> ScriptSandboxSpec<'a> {
        ScriptSandboxSpec {
            cwd,
            cwd_writable: true,
            scratch,
            readable: &[],
            writable,
            masked,
            home: Some(home.as_os_str()),
            inputs,
            network,
        }
    }

    fn request<'a>(
        sandbox: ScriptSandboxSpec<'a>,
        argv: &'a [String],
        env: &'a [(String, String)],
    ) -> ScriptSandboxRequest<'a> {
        ScriptSandboxRequest {
            sandbox,
            argv,
            env,
            launcher: &[],
            launcher_env: &[],
            stdin: Vec::new(),
            timeout: Duration::from_secs(30),
            scratch_cap_bytes: u64::MAX,
            launch: orbit_common::process::Launch::plain(),
        }
    }

    /// Input preparation is bounded before a script can start, including
    /// bytes already used by the snapshot and the aggregate of small inputs.
    /// These refusals need no working Seatbelt profile: no child is spawned.
    #[test]
    fn oversized_inputs_and_expired_preparation_run_no_script() {
        for (sizes, existing, cap, timeout, reason) in [
            (vec![2048], 0, 1024, Duration::from_secs(30), "scratch cap"),
            (
                vec![384, 384],
                384,
                1024,
                Duration::from_secs(30),
                "scratch cap",
            ),
            (vec![1], 0, 1024, Duration::ZERO, "preparation timed out"),
        ] {
            let dir = tempfile::tempdir().expect("fixture");
            let root = dir.path().canonicalize().expect("physical fixture");
            let cwd = root.join("work");
            std::fs::create_dir(&cwd).expect("cwd");
            let scratch = scratch_in(&root);
            std::fs::write(scratch.join("snapshot/entry"), vec![0; existing])
                .expect("existing scratch bytes");
            let inputs: Vec<_> = sizes
                .iter()
                .enumerate()
                .map(|(index, size)| {
                    let source = root.join(format!("input-{index}"));
                    if index == 0 {
                        std::fs::write(&source, vec![0; *size]).expect("file input");
                    } else {
                        std::fs::create_dir_all(source.join("nested")).expect("directory input");
                        std::fs::write(source.join("nested/data"), vec![0; *size])
                            .expect("nested input bytes");
                    }
                    ScriptSandboxInput {
                        source,
                        name: format!("input-{index}"),
                    }
                })
                .collect();
            let marker = cwd.join("ran");
            let argv = vec!["/usr/bin/touch".to_string(), marker.display().to_string()];
            let mut request = request(
                spec(
                    &cwd,
                    &scratch,
                    &[],
                    &[],
                    &root,
                    &inputs,
                    ScriptSandboxNetwork::None,
                ),
                &argv,
                &[],
            );
            request.scratch_cap_bytes = cap;
            request.timeout = timeout;
            let error = run_script_sandboxed(&orbit_common::EnvSnapshot::capture(), request)
                .expect_err("preparation must refuse");
            assert!(
                matches!(&error, OrbitError::InvalidInput(message) if message.contains(reason)),
                "{error:?}"
            );
            assert!(
                !marker.exists(),
                "a refused preparation must never spawn the script"
            );
            assert_eq!(
                std::fs::read_dir(scratch.join("in"))
                    .expect("inputs")
                    .count(),
                0,
                "known oversized input sets and expired preparation must be refused before copying"
            );
        }
    }

    /// A granted script writes its cwd worktree, its scratch `out/` and its
    /// granted write root, reads back and enumerates that write root without
    /// a read-root grant, reads its copied inputs, and nothing else: no
    /// write beside them or into `in/`, `snapshot/` or `.git`, no read of
    /// the cwd's `.orbit/`, the global root, a credential path or a sibling
    /// directory, and no TCP connection, even to loopback.
    #[test]
    fn a_script_reaches_only_its_granted_paths_and_no_network() {
        if !script_sandbox_available("a_script_reaches_only_its_granted_paths_and_no_network") {
            return;
        }
        let dir = tempfile::tempdir().expect("fixture");
        let root = dir.path().canonicalize().expect("physical fixture");
        let cwd = root.join("work");
        let home = root.join("home");
        let global = home.join(".orbit");
        let outbox = root.join("outbox");
        let beside = root.join("beside");
        let brief_dir = root.join("briefs");
        for path in [
            &cwd.join(".orbit"),
            &cwd.join(".git"),
            &global,
            &home.join(".ssh"),
            &outbox,
            &beside,
            &brief_dir.join("nested"),
        ] {
            std::fs::create_dir_all(path).expect("fixture directory");
        }
        std::fs::write(cwd.join(".orbit/secret"), "state-secret").expect("state");
        std::fs::write(global.join("secret"), "global-secret").expect("global");
        std::fs::write(home.join(".ssh/id_ed25519"), "ssh-secret").expect("key");
        std::fs::write(beside.join("secret"), "beside-secret").expect("beside");
        std::fs::write(outbox.join("existing"), "previous").expect("existing export");
        std::fs::write(brief_dir.join("nested/brief.txt"), "brief").expect("brief");
        let scratch = scratch_in(&root);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let port = listener.local_addr().expect("listener addr").port();

        let s = scratch.display();
        let script = format!(
            "probe() {{ if eval \"$2\" >/dev/null 2>&1; then echo \"$1=yes\"; else echo \"$1=no\"; fi; }}; \
             probe cwd_write 'echo x > {cwd}/made'; \
             probe out_write 'echo x > {s}/out/made'; \
             probe outbox_write 'echo x > {outbox}/made'; \
             probe outbox_read 'grep -Fxq x {outbox}/made'; \
             probe outbox_existing_read 'grep -Fxq previous {outbox}/existing'; \
             probe outbox_list 'ls -1 {outbox} > {s}/out/list && grep -Fxq made {s}/out/list && grep -Fxq existing {s}/out/list'; \
             probe input_read 'grep -q brief {s}/in/briefs/nested/brief.txt'; \
             probe input_write 'echo x > {s}/in/briefs/new'; \
             probe snapshot_write 'echo x > {s}/snapshot/new'; \
             probe git_write 'echo x > {cwd}/.git/new'; \
             probe beside_write 'echo x > {beside}/new'; \
             probe state_read 'cat {cwd}/.orbit/secret'; \
             probe global_read 'cat {global}/secret'; \
             probe credential_read 'cat {home}/.ssh/id_ed25519'; \
             probe beside_read 'cat {beside}/secret'; \
             probe network '(exec 3<>/dev/tcp/127.0.0.1/{port})'",
            cwd = cwd.display(),
            outbox = outbox.display(),
            beside = beside.display(),
            global = global.display(),
            home = home.display(),
        );
        let argv = vec!["/bin/bash".to_string(), "-c".to_string(), script];
        let env = vec![("PATH".to_string(), "/usr/bin:/bin".to_string())];
        // The home grant encloses masked state and credentials: their denies
        // must still win when a write root also grants reads.
        let writable = vec![outbox.clone(), home.clone()];
        let masked = vec![cwd.join(".orbit"), global.clone()];
        let inputs = vec![ScriptSandboxInput {
            source: brief_dir.clone(),
            name: "briefs".to_string(),
        }];
        let run = run_script_sandboxed(
            &orbit_common::EnvSnapshot::capture(),
            request(
                spec(
                    &cwd,
                    &scratch,
                    &writable,
                    &masked,
                    &home,
                    &inputs,
                    ScriptSandboxNetwork::None,
                ),
                &argv,
                &env,
            ),
        )
        .expect("run the script");

        let stdout = String::from_utf8_lossy(&run.stdout).into_owned();
        assert_eq!(
            run.end,
            ScriptRunEnd::Exited(0),
            "{}",
            String::from_utf8_lossy(&run.log)
        );
        assert_eq!(
            stdout.lines().collect::<Vec<_>>(),
            [
                "cwd_write=yes",
                "out_write=yes",
                "outbox_write=yes",
                "outbox_read=yes",
                "outbox_existing_read=yes",
                "outbox_list=yes",
                "input_read=yes",
                "input_write=no",
                "snapshot_write=no",
                "git_write=no",
                "beside_write=no",
                "state_read=no",
                "global_read=no",
                "credential_read=no",
                "beside_read=no",
                "network=no",
            ],
            "{SCRIPT_PROFILE_MACOS} must allow exactly the granted paths"
        );
        for leak in [
            "state-secret",
            "global-secret",
            "ssh-secret",
            "beside-secret",
        ] {
            assert!(
                !String::from_utf8_lossy(&run.log).contains(leak),
                "{leak} escaped the profile"
            );
        }
        assert!(!beside.join("new").exists());
        assert!(!cwd.join(".git/new").exists());
        assert_eq!(
            std::fs::read_to_string(brief_dir.join("nested/brief.txt")).expect("brief"),
            "brief",
            "the script read a copy; the source is untouched"
        );
    }

    /// The step's scratch directory lies inside the masked workspace state, and
    /// the grant may name a file inside a mask. Both stay usable; everything
    /// around them stays closed, also below a write root that encloses it.
    #[test]
    fn a_mask_leaves_out_only_the_scratch_directory_and_a_granted_file() {
        if !script_sandbox_available(
            "a_mask_leaves_out_only_the_scratch_directory_and_a_granted_file",
        ) {
            return;
        }
        let dir = tempfile::tempdir().expect("fixture");
        let root = dir.path().canonicalize().expect("physical fixture");
        let cwd = root.join("work");
        let home = root.join("home");
        let state = cwd.join(".orbit/state");
        let bin = home.join(".orbit/bin");
        for path in [&state, &bin, &cwd.join(".git"), &home.join(".ssh")] {
            std::fs::create_dir_all(path).expect("fixture directory");
        }
        let scratch = scratch_in(&state);
        for program in [
            scratch.join("snapshot/entry"),
            bin.join("granted"),
            bin.join("neighbour"),
        ] {
            std::fs::write(&program, "#!/bin/sh\nexit 0\n").expect("program");
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
                .expect("program mode");
        }
        std::fs::write(scratch.join("in/input"), "input").expect("input");
        std::fs::write(state.join("secret"), "secret").expect("state");
        std::fs::write(home.join(".orbit/secret"), "secret").expect("global");
        std::fs::write(home.join(".ssh/id_ed25519"), "secret").expect("key");
        std::fs::write(home.join("notes"), "notes").expect("notes");

        let probes = [
            ("entry_read", "cat $S/snapshot/entry", true),
            ("entry_run", "$S/snapshot/entry", true),
            ("input_read", "cat $S/in/input", true),
            ("home_write", "echo x > $S/home/made", true),
            ("tmp_write", "echo x > $S/tmp/made", true),
            ("out_write", "echo x > $S/out/made && cat $S/out/made", true),
            ("granted_read", "cat $BIN/granted", true),
            ("granted_run", "$BIN/granted", true),
            ("granted_write", "echo x >> $BIN/granted", false),
            ("neighbour_read", "cat $BIN/neighbour", false),
            ("neighbour_run", "$BIN/neighbour", false),
            ("neighbour_list", "ls $BIN", false),
            ("global_read", "cat $BIN/../secret", false),
            ("state_read", "cat $S/../secret", false),
            ("state_stat", "stat $S/../secret", true),
            (
                "beside_credentials_read",
                "cat $SSH/../notes && stat $SSH/../notes",
                true,
            ),
            ("state_list", "ls $S/..", false),
            ("state_write", "echo x > $S/../made", false),
            ("scratch_write", "echo x > $S/made", false),
            ("entry_write", "echo x >> $S/snapshot/entry", false),
            ("entry_remove", "rm -f $S/snapshot/entry", false),
            ("input_write", "echo x >> $S/in/input", false),
            ("git_write", "echo x > $CWD/.git/made", false),
            ("credential_read", "cat $SSH/id_ed25519", false),
            ("credential_stat", "stat $SSH/id_ed25519", false),
            ("credential_folder_stat", "stat $SSH", false),
            ("credential_list", "ls $SSH", false),
            ("credential_write", "echo x >> $SSH/id_ed25519", false),
        ];
        let mut script = format!(
            "S='{}' BIN='{}' CWD='{}' SSH='{}'\n",
            scratch.display(),
            bin.display(),
            cwd.display(),
            home.join(".ssh").display()
        );
        for (name, probe, _) in probes {
            script.push_str(&format!(
                "if ( {probe} ) >/dev/null 2>&1; then echo {name}=yes; else echo {name}=no; fi\n"
            ));
        }
        let argv = vec!["/bin/bash".to_string(), "-c".to_string(), script];
        let env = vec![("PATH".to_string(), "/usr/bin:/bin".to_string())];
        let readable = [bin.join("granted")];
        // The write root encloses the global root and the credentials.
        let writable = [home.clone()];
        let masked = [cwd.join(".orbit"), home.join(".orbit")];
        let mut sandbox = spec(
            &cwd,
            &scratch,
            &writable,
            &masked,
            &home,
            &[],
            ScriptSandboxNetwork::None,
        );
        sandbox.readable = &readable;
        let run = run_script_sandboxed(
            &orbit_common::EnvSnapshot::capture(),
            request(sandbox, &argv, &env),
        )
        .expect("run the script");

        let stdout = String::from_utf8_lossy(&run.stdout).into_owned();
        let expected: Vec<String> = probes
            .iter()
            .map(|(name, _, open)| format!("{name}={}", if *open { "yes" } else { "no" }))
            .collect();
        assert_eq!(
            stdout.lines().collect::<Vec<_>>(),
            expected,
            "{:?}: {}",
            run.end,
            String::from_utf8_lossy(&run.log)
        );
    }

    /// macOS gives a script no network: the probe refuses every network
    /// grant, the profile refuses to compile one, and a run asking for one
    /// is refused before anything starts.
    #[test]
    fn a_networked_script_is_refused_before_it_runs() {
        for network in [
            ScriptSandboxNetwork::TcpPort(443),
            ScriptSandboxNetwork::Any,
        ] {
            let refused =
                probe_script_sandbox_network(network).expect_err("macOS refuses a network grant");
            assert!(refused.contains("no network on macOS"), "{refused}");
        }
        let dir = tempfile::tempdir().expect("fixture");
        let root = dir.path().canonicalize().expect("physical fixture");
        let cwd = root.join("work");
        std::fs::create_dir_all(&cwd).expect("cwd");
        let scratch = scratch_in(&root);
        let marker = cwd.join("ran");
        let argv = vec!["/usr/bin/touch".to_string(), marker.display().to_string()];
        let sandbox = spec(
            &cwd,
            &scratch,
            &[],
            &[],
            &root,
            &[],
            ScriptSandboxNetwork::TcpPort(443),
        );
        let error = compile_macos_script_profile(&orbit_common::EnvSnapshot::capture(), &sandbox)
            .expect_err("no networked profile");
        assert!(
            matches!(error, OrbitError::PolicyDenied(_)),
            "unexpected: {error:?}"
        );
        let error = run_script_sandboxed(
            &orbit_common::EnvSnapshot::capture(),
            request(sandbox, &argv, &[]),
        )
        .expect_err("a networked run is refused");
        assert!(
            matches!(error, OrbitError::PolicyDenied(_)),
            "unexpected: {error:?}"
        );
        assert!(!marker.exists(), "a refused run must not start the script");
    }

    /// A script step started inside another Seatbelt sandbox (a worker's)
    /// refuses with the nested-sandbox reason and runs nothing, instead of
    /// nesting or running under the outer profile. Where this process can
    /// apply a profile, the check runs again in a child of this binary
    /// started under a permissive outer profile; where it cannot (an agent
    /// lane's own sandbox), this process is the nested start.
    #[test]
    fn a_nested_start_is_refused_and_runs_nothing() {
        let nested_here = matches!(
            orbit_exec::probe_sandbox_exec_apply(),
            orbit_exec::SandboxExecApplyProbe::ApplyRefused(_)
        );
        if nested_here || std::env::var_os(NESTED_CHILD_ENV).is_some() {
            assert_nested_start_refused();
            return;
        }
        let test = "script_sandbox::macos::a_nested_start_is_refused_and_runs_nothing";
        let sandbox_exec = orbit_exec::sandbox_exec_path().expect("sandbox-exec");
        let mut command = std::process::Command::new(sandbox_exec);
        command
            .args(["-p", "(version 1) (allow default)"])
            .arg(std::env::current_exe().expect("test binary"))
            .args(["--exact", test, "--nocapture", "--test-threads=1"])
            .env(NESTED_CHILD_ENV, "1")
            .stdin(std::process::Stdio::null());
        let output = orbit_common::process::run_bounded_capped(
            &mut command,
            Duration::from_secs(120),
            1024 * 1024,
        )
        .expect("nested child");
        orbit_common::test_env::assert_child_test_passed(
            test,
            output.status,
            output.stdout,
            output.stderr,
        );
    }

    fn assert_nested_start_refused() {
        let reason = probe_script_sandbox().expect_err("a nested start has no profile");
        assert!(
            reason.contains("already runs inside a Seatbelt sandbox")
                && reason.contains("does not start nested"),
            "{reason}"
        );
        let dir = tempfile::tempdir().expect("fixture");
        let root = dir.path().canonicalize().expect("physical fixture");
        let cwd = root.join("work");
        std::fs::create_dir_all(&cwd).expect("cwd");
        let scratch = scratch_in(&root);
        let marker = cwd.join("ran");
        let argv = vec!["/usr/bin/touch".to_string(), marker.display().to_string()];
        let error = run_script_sandboxed(
            &orbit_common::EnvSnapshot::capture(),
            request(
                spec(
                    &cwd,
                    &scratch,
                    &[],
                    &[],
                    &root,
                    &[],
                    ScriptSandboxNetwork::None,
                ),
                &argv,
                &[],
            ),
        )
        .expect_err("a nested run is refused");
        assert!(
            matches!(&error, OrbitError::PolicyDenied(message) if message.contains("does not start nested")),
            "unexpected: {error:?}"
        );
        assert!(!marker.exists(), "a nested start must run nothing");
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
use orbit_exec::{
    ScriptRunEnd, ScriptSandboxNetwork, ScriptSandboxRequest, ScriptSandboxSpec,
    run_script_sandboxed,
};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::path::{Path, PathBuf};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::time::Duration;

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn script_sandbox_available(test: &str) -> bool {
    #[cfg(target_os = "linux")]
    {
        let probe = orbit_exec::probe_bwrap();
        if !probe.available {
            orbit_exec::report_bwrap_deferral(test, &probe.detail);
            return false;
        }
    }
    #[cfg(target_os = "macos")]
    if !orbit_exec::macos_sandbox_test_guard(&orbit_common::EnvSnapshot::capture(), test) {
        return false;
    }
    true
}

/// A physical scratch directory holding every scratch subdirectory.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn scratch_in(parent: &Path) -> PathBuf {
    let scratch = parent.join("scratch");
    for name in orbit_exec::SCRIPT_SCRATCH_DIRS {
        std::fs::create_dir_all(scratch.join(name)).expect("scratch directory");
    }
    scratch.canonicalize().expect("physical scratch")
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn compiled_profiles_protect_enclosing_and_granted_checkout_metadata() {
    use orbit_exec::{compile_linux_script_argv, compile_macos_script_profile};
    use std::fs;

    let dir = tempfile::tempdir().expect("fixture");
    let root = dir.path().canonicalize().expect("physical root");
    let checkout = root.join("checkout");
    let cwd = checkout.join("src");
    let other = root.join("other");
    let gitdir = root.join("metadata/worktrees/linked");
    let common = root.join("metadata");
    for path in [&cwd, &other.join(".git"), &gitdir] {
        fs::create_dir_all(path).expect("fixture directory");
    }
    fs::write(
        checkout.join(".git"),
        format!("gitdir: {}\n", gitdir.display()),
    )
    .expect("pointer");
    fs::write(gitdir.join("commondir"), "../..\n").expect("common pointer");
    let scratch = scratch_in(&root);
    let writable = vec![
        checkout.clone(),
        other.clone(),
        gitdir.clone(),
        common.clone(),
    ];
    let spec = ScriptSandboxSpec {
        cwd: &cwd,
        cwd_writable: true,
        scratch: &scratch,
        readable: &[],
        writable: &writable,
        masked: &[],
        home: None,
        inputs: &[],
        network: ScriptSandboxNetwork::None,
    };
    let env = orbit_common::EnvSnapshot::capture();
    let args =
        compile_linux_script_argv(&env, &spec, &[], &["/bin/true".into()]).expect("Linux profile");
    let profile = compile_macos_script_profile(&env, &spec).expect("macOS profile");
    let deny = profile
        .lines()
        .find(|line| line.starts_with("(deny file-write*"))
        .expect("write denial");
    for path in [checkout.join(".git"), other.join(".git"), common, gitdir] {
        let path = path.display().to_string();
        assert!(
            args.windows(3)
                .any(|a| a[0] == "--ro-bind" && a[1] == path && a[2] == path),
            "missing {path} in {args:?}"
        );
        assert!(
            deny.contains(&format!("\"{path}\"")),
            "missing {path} in {deny}"
        );
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn compiled_profiles_do_not_expose_unadmitted_ancestor_git() {
    use orbit_exec::{compile_linux_script_argv, compile_macos_script_profile};
    use std::fs;

    let dir = tempfile::tempdir().expect("fixture");
    let root = dir.path().canonicalize().expect("physical root");
    let ancestor = root.join("ancestor");
    let cwd = ancestor.join("outside-cwd");
    let writable = ancestor.join("outside-write");
    let git = ancestor.join(".git");
    for path in [&cwd, &writable, &git] {
        fs::create_dir_all(path).expect("fixture directory");
    }
    let scratch = scratch_in(&root);
    let roots = vec![writable];
    let spec = ScriptSandboxSpec {
        cwd: &cwd,
        cwd_writable: true,
        scratch: &scratch,
        readable: &[],
        writable: &roots,
        masked: &[],
        home: None,
        inputs: &[],
        network: ScriptSandboxNetwork::None,
    };
    let env = orbit_common::EnvSnapshot::capture();
    let args =
        compile_linux_script_argv(&env, &spec, &[], &["/bin/true".into()]).expect("Linux profile");
    let profile = compile_macos_script_profile(&env, &spec).expect("macOS profile");
    let git = git.display().to_string();
    assert!(!args.windows(3).any(|a| a[0] == "--ro-bind" && a[1] == git));
    assert!(
        !profile.contains(&git),
        "ancestor Git metadata is not admitted"
    );
}

/// The script process runs under the design's `RLIMIT_*` limits: the
/// open-file limit at [`orbit_exec::SCRIPT_OPEN_FILES_LIMIT`] (a descriptor
/// past it cannot be opened, and the limit cannot be raised) and the CPU
/// limit at the step's timeout in seconds.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_script_runs_under_its_cpu_and_open_file_limits() {
    if !script_sandbox_available("a_script_runs_under_its_cpu_and_open_file_limits") {
        return;
    }
    let dir = tempfile::tempdir().expect("fixture");
    let cwd = dir.path().join("work");
    std::fs::create_dir_all(&cwd).expect("cwd");
    let cwd = cwd.canonicalize().expect("physical cwd");
    let scratch = scratch_in(dir.path());
    let limit = orbit_exec::SCRIPT_OPEN_FILES_LIMIT;
    let script = format!(
        "echo files=$(ulimit -n) cpu=$(ulimit -t); \
         (exec {below}</dev/null) 2>/dev/null && echo below=opened || echo below=refused; \
         (exec {above}</dev/null) 2>/dev/null && echo above=opened || echo above=refused; \
         (ulimit -n {raise}) 2>/dev/null && echo raise=allowed || echo raise=refused",
        below = limit - 24,
        above = limit + 24,
        raise = limit * 2,
    );
    let argv = vec!["/bin/bash".to_string(), "-c".to_string(), script];
    let env = vec![("PATH".to_string(), "/usr/bin:/bin".to_string())];
    let run = run_script_sandboxed(
        &orbit_common::EnvSnapshot::capture(),
        ScriptSandboxRequest {
            sandbox: ScriptSandboxSpec {
                cwd: &cwd,
                cwd_writable: true,
                scratch: &scratch,
                readable: &[],
                writable: &[],
                masked: &[],
                home: None,
                inputs: &[],
                network: ScriptSandboxNetwork::None,
            },
            argv: &argv,
            env: &env,
            launcher: &[],
            launcher_env: &[],
            stdin: Vec::new(),
            timeout: Duration::from_secs(37),
            scratch_cap_bytes: u64::MAX,
            launch: orbit_common::process::Launch::plain(),
        },
    )
    .expect("run the script");
    let stdout = String::from_utf8_lossy(&run.stdout).into_owned();
    assert_eq!(
        run.end,
        ScriptRunEnd::Exited(0),
        "{}",
        String::from_utf8_lossy(&run.log)
    );
    assert_eq!(
        stdout.lines().collect::<Vec<_>>(),
        [
            format!("files={limit} cpu=37").as_str(),
            "below=opened",
            "above=refused",
            "raise=refused",
        ],
        "the script must run under RLIMIT_NOFILE={limit} and RLIMIT_CPU=37s"
    );
}

/// `orbit script grant` and the job's process probe a granted root the
/// same way: a missing root, one inside a credential path and a write root
/// this process cannot write are refused, each naming the path; a usable
/// root resolves to its physical path.
#[cfg(unix)]
#[test]
fn granted_roots_are_probed_for_existence_credentials_and_access() {
    use orbit_exec::{ScriptRootAccess, probe_script_root};
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("fixture");
    let home = dir.path().join("home");
    let library = dir.path().join("library");
    let sealed = dir.path().join("sealed");
    for path in [&home.join(".ssh/keys"), &library, &sealed] {
        std::fs::create_dir_all(path).expect("fixture directory");
    }
    let home_os = Some(home.as_os_str());

    let physical = probe_script_root(
        &orbit_common::EnvSnapshot::capture(),
        &library,
        ScriptRootAccess::Write,
        home_os,
    )
    .expect("a readable, writable directory passes");
    assert_eq!(physical, library.canonicalize().expect("physical"));
    assert_eq!(
        std::fs::read_dir(&library).expect("list").count(),
        0,
        "the write probe leaves nothing behind"
    );

    let missing = dir.path().join("gone");
    let refused = probe_script_root(
        &orbit_common::EnvSnapshot::capture(),
        &missing,
        ScriptRootAccess::Read,
        home_os,
    )
    .expect_err("a missing root is refused");
    assert!(
        refused.contains(&missing.display().to_string()) && refused.contains("does not exist"),
        "{refused}"
    );

    let credential = home.join(".ssh/keys");
    let refused = probe_script_root(
        &orbit_common::EnvSnapshot::capture(),
        &credential,
        ScriptRootAccess::Read,
        home_os,
    )
    .expect_err("a root inside a credential path is refused");
    assert!(
        refused.contains(&credential.display().to_string()) && refused.contains("credential"),
        "{refused}"
    );

    let refused = probe_script_root(
        &orbit_common::EnvSnapshot::capture(),
        Path::new("relative"),
        ScriptRootAccess::Read,
        home_os,
    )
    .expect_err("a relative root is refused");
    assert!(refused.contains("not an absolute path"), "{refused}");

    // SAFETY: `geteuid` has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        // Root ignores directory modes; the write-probe refusal needs a
        // process that permissions bind.
        return;
    }
    std::fs::set_permissions(&sealed, std::fs::Permissions::from_mode(0o555)).expect("chmod");
    probe_script_root(
        &orbit_common::EnvSnapshot::capture(),
        &sealed,
        ScriptRootAccess::Read,
        home_os,
    )
    .expect("a read-only directory is a usable read root");
    let refused = probe_script_root(
        &orbit_common::EnvSnapshot::capture(),
        &sealed,
        ScriptRootAccess::Write,
        home_os,
    )
    .expect_err("a write root this process cannot write is refused");
    std::fs::set_permissions(&sealed, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    assert!(
        refused.contains(&sealed.display().to_string()) && refused.contains("not accessible"),
        "{refused}"
    );
    if cfg!(target_os = "macos") {
        assert!(
            refused.contains("Privacy & Security > Full Disk Access"),
            "a macOS denial names the privacy pane to grant it in: {refused}"
        );
    }
}

/// A FIFO (or another non-regular kind) named as a read root is refused
/// promptly, naming the path, instead of blocking on `File::open` for a
/// writer that may never come. The probe runs on a thread with a bounded
/// wait so the frozen blocking implementation fails this check instead of
/// hanging it. A regular file replaced by a FIFO at the same path — the
/// replacement a granted root can undergo before the run-time re-probe —
/// is refused the same way, which also exercises the post-open type check:
/// the non-blocking open succeeds on a FIFO and the opened handle's type
/// is what refuses it.
#[cfg(unix)]
#[test]
fn nonregular_read_roots_are_refused_promptly_without_blocking() {
    use orbit_exec::{ScriptRootAccess, probe_script_root};
    use std::sync::mpsc;

    fn mkfifo(path: &Path) {
        let c_path = std::ffi::CString::new(path.as_os_str().to_string_lossy().into_owned())
            .expect("fifo path has no NUL");
        // SAFETY: `c_path` is a valid NUL-terminated path for the call.
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
        assert_eq!(
            rc,
            0,
            "mkfifo {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        );
    }

    fn probe_bounded(root: PathBuf) -> Result<PathBuf, String> {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(probe_script_root(
                &orbit_common::EnvSnapshot::capture(),
                &root,
                ScriptRootAccess::Read,
                None,
            ));
        });
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .expect("the root probe must not block on a non-regular root")
    }

    let dir = tempfile::tempdir_in(orbit_common::test_env::short_socket_temp_dir("socket"))
        .expect("fixture");
    let home = None;

    let fifo = dir.path().join("fifo");
    mkfifo(&fifo);
    let refused = probe_bounded(fifo.clone()).expect_err("a FIFO read root is refused");
    assert!(
        refused.contains(&fifo.display().to_string())
            && refused.contains("not a regular file or directory"),
        "{refused}"
    );

    let socket = dir.path().join("socket");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).expect("socket fixture");
    let refused = probe_bounded(socket.clone()).expect_err("a socket read root is refused");
    assert!(refused.contains(&socket.display().to_string()), "{refused}");

    // A granted regular file replaced by a FIFO at the same path.
    let data = dir.path().join("data");
    std::fs::write(&data, "data").expect("data file");
    probe_script_root(
        &orbit_common::EnvSnapshot::capture(),
        &data,
        ScriptRootAccess::Read,
        home,
    )
    .expect("a regular file passes");
    std::fs::remove_file(&data).expect("remove data");
    mkfifo(&data);
    let refused = probe_bounded(data.clone()).expect_err("a FIFO replacement is refused");
    assert!(
        refused.contains(&data.display().to_string())
            && refused.contains("not a regular file or directory"),
        "{refused}"
    );
}

/// A missing host program (`HostLine::Words`) and a failed script launch must
/// report phase-specific launch diagnostics with the OS cause, never a build
/// sandbox error and never echoing command arguments/secrets.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn missing_host_program_and_failed_script_launch_report_accurate_diagnostics() {
    use orbit_common::OrbitError;
    use orbit_exec::{HostLine, HostLineRequest, run_host_line};

    let dir = tempfile::tempdir().expect("fixture");
    let root = dir.path().canonicalize().expect("physical fixture");
    let cwd = root.join("work");
    std::fs::create_dir_all(&cwd).expect("cwd");

    let secret = "launch-secret-4f8e2c1a";
    let words = vec![
        "/orbit/nonexistent/host-program".to_string(),
        format!("--token={secret}"),
    ];
    let host_error = run_host_line(HostLineRequest {
        line: HostLine::Words(&words),
        cwd: &cwd,
        env: &[],
        timeout: Duration::from_secs(10),
        launch: orbit_common::process::Launch::plain(),
    })
    .expect_err("a missing host program must fail to start");
    let host_message = match &host_error {
        OrbitError::Execution(message) => message.as_str(),
        other => panic!("expected Execution error for missing host program, got {other:?}"),
    };
    assert!(
        host_message.contains("failed to start the host program"),
        "missing host program must report a host-program launch failure: {host_message}"
    );
    assert!(
        !host_message.contains("build sandbox"),
        "missing host program must not mention a build sandbox: {host_message}"
    );
    assert!(
        host_message.contains("No such file or directory") || host_message.contains("os error 2"),
        "missing host program must preserve OS cause: {host_message}"
    );
    assert!(
        !host_message.contains(secret),
        "launch failure must not echo command secrets: {host_message}"
    );

    let scratch = scratch_in(&root);
    let argv = vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        format!("echo {secret}"),
    ];
    #[cfg(target_os = "linux")]
    let (script_cwd, launcher) = {
        if orbit_exec::bwrap_path().is_none() {
            orbit_exec::report_bwrap_deferral(
                "missing_host_program_and_failed_script_launch_report_accurate_diagnostics",
                &format!(
                    "trusted Bubblewrap not available at {}",
                    orbit_exec::bwrap_program_for_audit()
                ),
            );
            return;
        }
        (
            cwd.clone(),
            vec!["/orbit/nonexistent/script-launcher".to_string()],
        )
    };
    #[cfg(target_os = "macos")]
    let (script_cwd, launcher) = {
        if !script_sandbox_available(
            "missing_host_program_and_failed_script_launch_report_accurate_diagnostics",
        ) {
            return;
        }
        (root.join("missing-script-cwd"), Vec::<String>::new())
    };
    let script_error = run_script_sandboxed(
        &orbit_common::EnvSnapshot::capture(),
        ScriptSandboxRequest {
            sandbox: ScriptSandboxSpec {
                cwd: &script_cwd,
                cwd_writable: true,
                scratch: &scratch,
                readable: &[],
                writable: &[],
                masked: &[],
                home: None,
                inputs: &[],
                network: ScriptSandboxNetwork::None,
            },
            argv: &argv,
            env: &[],
            launcher: &launcher,
            launcher_env: &[],
            stdin: Vec::new(),
            timeout: Duration::from_secs(10),
            scratch_cap_bytes: u64::MAX,
            launch: orbit_common::process::Launch::plain(),
        },
    )
    .expect_err("a script with an unstartable launcher/cwd must fail to start");
    let script_message = match &script_error {
        OrbitError::Execution(message) => message.as_str(),
        other => panic!("expected Execution error for failed script launch, got {other:?}"),
    };
    assert!(
        script_message.contains("failed to start the script sandbox"),
        "failed script launch must report a script-sandbox launch failure: {script_message}"
    );
    assert!(
        !script_message.contains("build sandbox"),
        "failed script launch must not mention a build sandbox: {script_message}"
    );
    assert!(
        script_message.contains("No such file or directory")
            || script_message.contains("os error 2"),
        "failed script launch must preserve OS cause: {script_message}"
    );
    assert!(
        !script_message.contains(secret),
        "failed script launch must not echo script secrets: {script_message}"
    );
}
