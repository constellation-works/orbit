//! `orbit update --local-candidate` through the public binary.
//!
//! The installation is a managed copy of this test's `orbit` in an isolated
//! `HOME`, beside an initialized workspace. A candidate "built at commit B" is
//! a distinct copy of the same binary: equal semantic version, different
//! bytes — exactly the shift-build case a release version cannot tell apart.
//! Every update runs through the candidate's own updater with an explicit
//! `--install-target`, the bootstrap an older installed binary needs.

use orbit_common::fs::generation::{
    Access, GenerationGuard, Participant, ParticipantRole, executable_generation,
};
use orbit_common::test_env;
use serde_json::Value;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

use super::image::Image;
use super::integrity::{
    ReapedChild, backup_path, mkfifo, open_fifo_writer, staging_remains, wait_exit,
};

const COMMIT_B: &str = "b1b2b3b4b5b6b7b8b9b0b1b2b3b4b5b6b7b8b9b0";

const OTHER_COMMIT: &str = "c0ffee00c0ffee00c0ffee00c0ffee00c0ffee00";

const RENDEZVOUS_DEADLINE: Duration = Duration::from_secs(60);

struct LocalInstall {
    root: TempDir,
    home: PathBuf,
    repo: PathBuf,
    bin: PathBuf,
    installed: PathBuf,
    builds: PathBuf,
}

impl LocalInstall {
    /// An initialized workspace and a managed installation of this build.
    fn new() -> Self {
        Self::with_bin_name("managed-bin")
    }

    /// An initialized workspace with the managed installation under `bin_name`.
    fn with_bin_name(bin_name: &str) -> Self {
        let root = tempfile::tempdir().expect("fixture root");
        let home = root.path().join("home");
        let repo = root.path().join("repo");
        let bin = root.path().join(bin_name);
        let builds = root.path().join("builds");
        let mirror = root.path().join("mirror");
        for directory in [&home, &builds, &mirror] {
            fs::create_dir_all(directory).expect("fixture directory");
        }
        crate::git_repo::SeededRepo::new(&repo)
            .host_default_branch()
            // Discovery needs a real Git boundary, but candidate provenance
            // is operator-attested, not inferred from a fixture seed commit.
            .no_commit()
            .build();
        super::orbit(&repo, &home, &mirror)
            .args([
                "init",
                "--non-interactive",
                "--skip-host-prerequisites",
                "--machine-name",
                "local-candidate",
                "--task-prefix",
                "LC",
            ])
            .assert()
            .success();
        super::orbit(&repo, &home, &mirror)
            .args(["workspace", "init", "--name", "local-candidate"])
            .assert()
            .success();
        let installed = super::install_test_binary(&bin);
        Self {
            root,
            home,
            repo,
            bin,
            installed,
            builds,
        }
    }

    /// `program` in the fixture's isolated environment, from the workspace.
    fn command(&self, program: &Path) -> Command {
        let mut command = Command::new(program);
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("ORBIT_INSTALL_DIR", &self.bin)
            .env_remove("ORBIT_HOME")
            .env_remove("ORBIT_ROOT")
            .env_remove("ORBIT_REGISTRY_ROOT")
            .env_remove("ORBIT_WORKSPACE")
            .env_remove("ORBIT_UPDATE_RELEASE_DIR")
            .stdin(Stdio::null());
        command
    }

    fn run(&self, program: &Path, args: &[OsString]) -> Output {
        let mut command = self.command(program);
        command.args(args);
        retry_busy(&mut command)
    }

    /// Run a reported recovery command without the install-dir override used
    /// by `command`, as when an operator copies it into a later shell.
    fn retry_command(&self, retry: &str) -> Output {
        let mut command = Command::new("sh");
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env_remove("ORBIT_INSTALL_DIR")
            .env_remove("ORBIT_HOME")
            .env_remove("ORBIT_ROOT")
            .env_remove("ORBIT_REGISTRY_ROOT")
            .env_remove("ORBIT_WORKSPACE")
            .env_remove("ORBIT_UPDATE_RELEASE_DIR")
            .stdin(Stdio::null())
            .arg("-c")
            .arg(retry);
        command.output().expect("run reported recovery command")
    }

    /// A candidate built at another commit, warmed by its required manifest
    /// producer before any timed staged-image probe: same version, distinct bytes.
    fn candidate(&self, name: &str) -> (PathBuf, PathBuf) {
        let candidate = self.builds.join(name);
        let manifest = crate::generation_fixture::distinct_copy_with_probe(
            Path::new(env!("CARGO_BIN_EXE_orbit")),
            &candidate,
            |producer| self.manifest(producer, COMMIT_B, &format!("{name}.json")),
        );
        (candidate, manifest)
    }

    /// Describe `candidate` with the public producer, run by the candidate.
    fn manifest(&self, candidate: &Path, commit: &str, name: &str) -> PathBuf {
        self.manifest_by(candidate, candidate, commit, name)
    }

    /// Describe `candidate` with `producer`'s public producer, for candidates
    /// that cannot run here.
    fn manifest_by(&self, producer: &Path, candidate: &Path, commit: &str, name: &str) -> PathBuf {
        let manifest = self.builds.join(name);
        let output = self.run(
            producer,
            &args(&[
                "update".as_ref(),
                "--local-candidate".as_ref(),
                candidate.as_os_str(),
                "--source-commit".as_ref(),
                commit.as_ref(),
                "--write-candidate-manifest".as_ref(),
                manifest.as_os_str(),
                "--json".as_ref(),
            ]),
        );
        assert_success(&output, "write the candidate manifest");
        manifest
    }

    fn install_args(&self, candidate: &Path, manifest: &Path, commit: &str) -> Vec<OsString> {
        args(&[
            "update".as_ref(),
            "--local-candidate".as_ref(),
            candidate.as_os_str(),
            "--candidate-manifest".as_ref(),
            manifest.as_os_str(),
            "--source-commit".as_ref(),
            commit.as_ref(),
            "--install-target".as_ref(),
            self.installed.as_os_str(),
            "--json".as_ref(),
        ])
    }

    fn generation_record(&self) -> Option<Vec<u8>> {
        fs::read(self.home.join(".orbit/.generation.lock")).ok()
    }

    /// The refusal changed neither the installation nor the generation record.
    fn assert_refused(
        &self,
        output: &Output,
        needle: &str,
        before: &Image,
        record: &Option<Vec<u8>>,
    ) {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(1),
            "expected refusal containing {needle:?}\nstdout:\n{}\nstderr:\n{stderr}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(stderr.contains(needle), "stderr lacks {needle:?}: {stderr}");
        assert_eq!(
            Image::of(&self.installed),
            *before,
            "{needle}: the installed executable changed"
        );
        assert!(
            !backup_path(&self.installed).exists(),
            "{needle}: wrote a backup"
        );
        assert!(!staging_remains(&self.bin), "{needle}: left a staging file");
        assert_eq!(
            &self.generation_record(),
            record,
            "{needle}: rewrote the generation record"
        );
    }
}

/// An idle federated session owns a generation even before its client sends
/// initialize. Recovery must refresh it without requiring client traffic.
#[test]
fn idle_federated_stdio_sessions_survive_an_already_current_update() {
    if crate::isolated_test::run_in_child(
        "update::local_candidate::idle_federated_stdio_sessions_survive_an_already_current_update",
    ) {
        return;
    }
    let install = LocalInstall::new();
    let manifest = install.manifest(&install.installed, COMMIT_B, "installed.json");
    let authority = install.home.join(".orbit");
    for initialized in [true, false] {
        let mut command = install.command(&install.installed);
        command
            .args(["mcp", "serve", "--mode", "federated", "--operator"])
            .env(orbit_mcp::LIFECYCLE_INTERVAL_ENV, "50")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        #[cfg(target_os = "linux")]
        let child = orbit_common::test_process::retry_executable_busy(|| command.spawn());
        #[cfg(not(target_os = "linux"))]
        let child = command.spawn();
        let mut server = crate::child_guard::ChildGuard::new(child.expect("stdio server"));
        let pid = server.id();
        let mut stdin = server.stdin.take().expect("client input");
        let stdout = server.stdout.take().expect("client output");
        let (send, receive) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        let initialize = serde_json::json!({
            "jsonrpc":"2.0", "id":1, "method":"initialize",
            "params":{"protocolVersion":"2024-11-05", "capabilities":{},
                      "clientInfo":{"name":"idle-recovery", "version":"1"}}
        });
        let exchange = |stdin: &mut std::process::ChildStdin, message: &Value| {
            writeln!(stdin, "{message}").expect("client request");
            stdin.flush().expect("flush request");
            let line = receive
                .recv_timeout(RENDEZVOUS_DEADLINE)
                .expect("session still answers")
                .expect("response line");
            let response: Value = serde_json::from_str(&line).expect("JSON response");
            assert_eq!(response["id"], message["id"], "{response}");
            assert!(response.get("result").is_some(), "{response}");
        };
        if initialized {
            exchange(&mut stdin, &initialize);
            writeln!(
                stdin,
                "{}",
                serde_json::json!({"jsonrpc":"2.0", "method":"notifications/initialized"})
            )
            .expect("initialized notification");
            stdin.flush().expect("flush notification");
            exchange(
                &mut stdin,
                &serde_json::json!({"jsonrpc":"2.0", "id":2, "method":"ping"}),
            );
        }
        let deadline = Instant::now() + RENDEZVOUS_DEADLINE;
        loop {
            if crate::generation_fixture::running_digest(&authority, pid).is_some() {
                break;
            }
            assert!(Instant::now() < deadline, "server did not register");
            assert!(server.try_wait().expect("server status").is_none());
            std::thread::sleep(Duration::from_millis(20));
        }
        let output = install
            .command(&install.installed)
            .env(orbit_common::fs::generation::QUIESCE_TIMEOUT_ENV, "5")
            .args(install.install_args(&install.installed, &manifest, COMMIT_B))
            .output()
            .expect("recovery update");
        assert_success(
            &output,
            &format!("recovery beside idle stdio (initialized={initialized})"),
        );
        let recovered = report(&output);
        assert_eq!(recovered["outcome"], "already_current", "{recovered}");
        assert_eq!(recovered["replaced"], false, "{recovered}");
        assert_converged(&recovered);
        assert_eq!(recovered["same_generation"][0]["pid"], pid, "{recovered}");
        assert!(server.try_wait().expect("same server status").is_none());
        if !initialized {
            exchange(&mut stdin, &initialize);
            writeln!(
                stdin,
                "{}",
                serde_json::json!({"jsonrpc":"2.0", "method":"notifications/initialized"})
            )
            .expect("initialized notification");
            stdin.flush().expect("flush notification");
        }
        exchange(
            &mut stdin,
            &serde_json::json!({"jsonrpc":"2.0", "id":3, "method":"ping"}),
        );
        drop(stdin);
        drop(server);
        reader.join().expect("stdout reader exited");
    }
}

fn args(values: &[&std::ffi::OsStr]) -> Vec<OsString> {
    values.iter().map(|value| value.to_os_string()).collect()
}

/// Run a freshly copied binary, absorbing the parallel-fork `ETXTBSY` race.
fn retry_busy(command: &mut Command) -> Output {
    #[cfg(target_os = "linux")]
    {
        orbit_common::test_process::retry_executable_busy(|| command.output()).expect("run orbit")
    }
    #[cfg(not(target_os = "linux"))]
    {
        command.output().expect("run orbit")
    }
}

fn assert_success(output: &Output, label: &str) {
    assert!(
        output.status.success(),
        "{label} failed ({:?})\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn report(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "update report is not JSON ({error})\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn sha256(path: &Path) -> String {
    executable_generation(path).expect("digest")
}

fn assert_converged(report: &Value) {
    let steps = report["steps"].as_array().expect("steps");
    let commands: Vec<&str> = steps
        .iter()
        .map(|step| step["command"].as_str().expect("command"))
        .collect();
    assert_eq!(
        commands,
        ["migrate --confirm", "workspace sync", "clock repair"],
        "{report}"
    );
    assert!(
        steps.iter().all(|step| step["status"] == "succeeded"),
        "{report}"
    );
}

/// The installed binary predates `--local-candidate` (a stand-in that knows
/// only `--version`, as an older release's argument parser would refuse the
/// option). The newly built candidate bootstraps the capability by running
/// the update itself, against the explicitly named installed target.
fn an_older_installation_is_bootstrapped_to_an_equal_version_candidate_and_replays_idempotently() {
    let install = LocalInstall::new();
    let version = env!("CARGO_PKG_VERSION");
    fs::write(
        &install.installed,
        format!(
            "#!/bin/sh\n\
             if [ \"$1\" = --version ]; then echo 'orbit {version}'; exit 0; fi\n\
             echo \"error: unexpected argument '$2' found\" >&2\nexit 2\n"
        ),
    )
    .expect("install the older binary");
    let older = fs::read(&install.installed).expect("older bytes");
    let (candidate, manifest) = install.candidate("orbit-b");

    // The installed updater cannot do this itself.
    let refused = install.run(
        &install.installed,
        &install.install_args(&candidate, &manifest, COMMIT_B),
    );
    assert_eq!(refused.status.code(), Some(2), "{refused:?}");
    assert_eq!(Image::of(&install.installed), Image::of_bytes(&older));

    let attested: Value =
        serde_json::from_slice(&fs::read(&manifest).expect("manifest")).expect("manifest JSON");
    assert_eq!(attested["kind"], "orbit-local-candidate");
    assert_eq!(attested["trust"], "operator_attested");
    assert_eq!(attested["source_commit"], COMMIT_B);
    assert_eq!(attested["executable_sha256"], sha256(&candidate));

    let output = install.run(
        &candidate,
        &install.install_args(&candidate, &manifest, COMMIT_B),
    );
    assert_success(&output, "bootstrap the local candidate");
    let updated = report(&output);
    assert_eq!(updated["outcome"], "updated", "{updated}");
    assert_eq!(updated["replaced"], true);
    assert_eq!(updated["current_version"], version);
    assert_eq!(
        updated["target_version"], version,
        "equal versions still replace"
    );
    assert!(updated.get("signing_key_id").is_none(), "{updated}");
    assert!(updated.get("archive_sha256").is_none(), "{updated}");
    let local = &updated["local_candidate"];
    assert_eq!(local["trust"], "operator_attested");
    assert_eq!(local["signed_release"], false);
    assert_eq!(local["source_commit"]["value"], COMMIT_B);
    assert_eq!(local["source_commit"]["evidence"], "operator_attested");
    assert_eq!(local["executable_sha256"]["value"], sha256(&candidate));
    assert_eq!(
        local["installed_sha256_before"],
        sha256(&backup_path(&install.installed))
    );
    assert_eq!(local["installed_sha256_after"], sha256(&candidate));
    let admission_roots = updated["admission_roots"]
        .as_array()
        .expect("admission roots");
    let host_global_root = install.home.join(".orbit");
    let workspace_root = updated["workspace_root"]
        .as_str()
        .expect("selected workspace root");
    assert!(
        admission_roots
            .iter()
            .any(|root| root.as_str() == host_global_root.to_str()),
        "host-global authority remains admitted: {updated}"
    );
    assert!(
        admission_roots
            .iter()
            .any(|root| root.as_str() == Some(workspace_root)),
        "the convergence workspace is admitted: {updated}"
    );
    assert_converged(&updated);
    assert_eq!(Image::of(&install.installed), Image::of(&candidate));
    assert_eq!(
        Image::of(&backup_path(&install.installed)),
        Image::of_bytes(&older)
    );

    // Replay through the now-installed updater: nothing is swapped again, and
    // convergence runs to completion.
    let replay = install.run(
        &install.installed,
        &install.install_args(&candidate, &manifest, COMMIT_B),
    );
    assert_success(&replay, "replay the accepted candidate");
    let replayed = report(&replay);
    assert_eq!(replayed["outcome"], "already_current", "{replayed}");
    assert_eq!(replayed["replaced"], false);
    assert_converged(&replayed);
    assert_eq!(
        Image::of(&backup_path(&install.installed)),
        Image::of_bytes(&older),
        "a replay must not overwrite the preserved previous executable"
    );
}

fn wrong_provenance_digest_target_or_ownership_refuses_before_replacement() {
    let install = LocalInstall::new();
    let before = Image::of(&install.installed);
    let record = install.generation_record();
    let (candidate, manifest) = install.candidate("orbit-b");
    let run = |program: &Path, args: Vec<OsString>| install.run(program, &args);

    // Provenance: the operator expects another commit, or abbreviates it.
    let output = run(
        &candidate,
        install.install_args(&candidate, &manifest, OTHER_COMMIT),
    );
    install.assert_refused(&output, "attests source commit", &before, &record);
    let output = run(
        &candidate,
        install.install_args(&candidate, &manifest, &COMMIT_B[..12]),
    );
    install.assert_refused(&output, "full Git commit", &before, &record);

    // Manifest: real consumer refusal on missing and malformed input.
    // The public parser matrix separately rejects unsupported schemas.
    let missing = install.builds.join("missing.json");
    let output = run(
        &candidate,
        install.install_args(&candidate, &missing, COMMIT_B),
    );
    install.assert_refused(
        &output,
        "cannot read the local-candidate manifest",
        &before,
        &record,
    );
    let malformed = install.builds.join("malformed.json");
    fs::write(&malformed, "{\"schema_version\":1").expect("malformed manifest");
    let output = run(
        &candidate,
        install.install_args(&candidate, &malformed, COMMIT_B),
    );
    install.assert_refused(
        &output,
        "not a valid orbit-local-candidate",
        &before,
        &record,
    );

    // Digest: the candidate changed after its manifest was written.
    let changed = install.builds.join("orbit-changed");
    fs::copy(&candidate, &changed).expect("copy candidate");
    fs::OpenOptions::new()
        .append(true)
        .open(&changed)
        .and_then(|mut file| file.write_all(b"rebuilt"))
        .expect("change candidate");
    let output = run(
        &candidate,
        install.install_args(&changed, &manifest, COMMIT_B),
    );
    install.assert_refused(
        &output,
        "changed after its manifest was written",
        &before,
        &record,
    );

    // Target: an executable built for another architecture.
    let foreign = install.builds.join("orbit-foreign");
    fs::copy(&candidate, &foreign).expect("copy candidate");
    retarget(&foreign);
    let foreign_manifest = install.manifest_by(&candidate, &foreign, COMMIT_B, "foreign.json");
    let output = run(
        &candidate,
        install.install_args(&foreign, &foreign_manifest, COMMIT_B),
    );
    install.assert_refused(&output, "but this installation needs", &before, &record);

    // Ownership: outside the managed directory, a symlink, or another name.
    let elsewhere = install.root.path().join("elsewhere");
    fs::create_dir_all(&elsewhere).expect("unmanaged directory");
    fs::copy(&install.installed, elsewhere.join("orbit")).expect("unmanaged copy");
    let link = install.bin.join("orbit-link");
    std::os::unix::fs::symlink(&install.installed, &link).expect("symlink");
    for (target, needle) in [
        (elsewhere.join("orbit"), "unknown owns it"),
        (link.clone(), "the managed `orbit` executable"),
    ] {
        let mut args = install.install_args(&candidate, &manifest, COMMIT_B);
        let position = args
            .iter()
            .position(|arg| arg == "--install-target")
            .expect("flag");
        args[position + 1] = target.into_os_string();
        let output = run(&candidate, args);
        install.assert_refused(&output, needle, &before, &record);
    }
    fs::remove_file(&install.installed).expect("unlink installed");
    std::os::unix::fs::symlink(elsewhere.join("orbit"), &install.installed).expect("symlink orbit");
    let output = run(
        &candidate,
        install.install_args(&candidate, &manifest, COMMIT_B),
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("symbolic link"), "{stderr}");
    assert_eq!(
        fs::read_link(&install.installed).expect("still a link"),
        elsewhere.join("orbit")
    );
    fs::remove_file(&install.installed).expect("remove link");
    // The unmanaged copy above was taken from the installed bytes, which the
    // refusals left alone; restoring from it keeps the image out of memory.
    fs::copy(elsewhere.join("orbit"), &install.installed).expect("restore installed");
    assert_eq!(
        Image::of(&install.installed),
        before,
        "the restored installed binary differs from the original"
    );
    fs::set_permissions(
        &install.installed,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .expect("chmod installed");

    // The install target is never inferred, and a release cannot be mixed in.
    let output = run(
        &candidate,
        args(&[
            "update".as_ref(),
            "--local-candidate".as_ref(),
            candidate.as_os_str(),
            "--source-commit".as_ref(),
            COMMIT_B.as_ref(),
            "--candidate-manifest".as_ref(),
            manifest.as_os_str(),
        ]),
    );
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("--install-target"));
    let mut mixed = install.install_args(&candidate, &manifest, COMMIT_B);
    mixed.extend(args(&["--version".as_ref(), "99.0.0".as_ref()]));
    assert_eq!(run(&candidate, mixed).status.code(), Some(2));
    let mut mixed = install.install_args(&candidate, &manifest, COMMIT_B);
    mixed.push("--contract".into());
    assert_eq!(
        run(&candidate, mixed).status.code(),
        Some(2),
        "--contract must not silently bypass a local-candidate update"
    );

    // The producer never overwrites a file, including the candidate itself.
    let produced_manifest: Value =
        serde_json::from_slice(&fs::read(&manifest).expect("candidate manifest"))
            .expect("produced manifest JSON");
    let candidate_digest = produced_manifest["executable_sha256"]
        .as_str()
        .expect("produced candidate digest")
        .to_owned();
    let output = run(
        &candidate,
        args(&[
            "update".as_ref(),
            "--local-candidate".as_ref(),
            candidate.as_os_str(),
            "--source-commit".as_ref(),
            COMMIT_B.as_ref(),
            "--write-candidate-manifest".as_ref(),
            candidate.as_os_str(),
        ]),
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("never overwritten"));
    assert_eq!(
        sha256(&candidate),
        candidate_digest,
        "a refused producer must preserve the candidate bytes"
    );

    // A live host-global client refuses an update whose --root names the
    // workspace instead: the override does not move the replaced executable.
    let _client = GenerationGuard::acquire(
        &orbit_common::EnvSnapshot::capture(),
        &install.home.join(".orbit"),
        &sha256(&install.installed),
    )
    .expect("live host-global pin");
    let record = install.generation_record();
    let mut overridden = args(&["--root".as_ref(), install.repo.join(".orbit").as_os_str()]);
    overridden.extend(install.install_args(&candidate, &manifest, COMMIT_B));
    let output = run(&candidate, overridden);
    install.assert_refused(&output, "upgrade admission refused", &before, &record);
}

/// A discovered workspace can differ from the isolated host-global authority.
/// Its live clients still have to block the executable replacement because
/// the update runs convergence against that workspace after the swap.
fn a_live_discovered_workspace_client_blocks_a_local_candidate_update() {
    let install = LocalInstall::new();
    let before = Image::of(&install.installed);
    let (candidate, manifest) = install.candidate("orbit-b");
    let workspace_root = install.repo.join(".orbit");
    let workspace_record = workspace_root.join(".generation.lock");
    let workspace_client = GenerationGuard::acquire(
        &orbit_common::EnvSnapshot::capture(),
        &workspace_root,
        &sha256(&install.installed),
    )
    .expect("pin the discovered workspace authority");
    let record = fs::read(&workspace_record).expect("workspace generation record");

    let output = install.run(
        &candidate,
        &install.install_args(&candidate, &manifest, COMMIT_B),
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("upgrade admission refused"), "{stderr}");
    assert_eq!(Image::of(&install.installed), before);
    assert!(!backup_path(&install.installed).exists());
    assert_eq!(
        fs::read(&workspace_record).expect("generation record"),
        record
    );
    drop(workspace_client);
}

/// A candidate that cannot coordinate with protected clients is refused
/// before it is installed, however correct its manifest.
#[cfg(target_os = "linux")]
fn a_candidate_without_the_admission_contract_is_refused_before_replacement() {
    let install = LocalInstall::new();
    let before = Image::of(&install.installed);
    let record = install.generation_record();
    let unprotected = install.builds.join("orbit-unprotected");
    fs::copy("/bin/true", &unprotected).expect("copy a native executable");
    let candidate = install.builds.join("orbit-b");
    let manifest = crate::generation_fixture::distinct_copy_with_probe(
        Path::new(env!("CARGO_BIN_EXE_orbit")),
        &candidate,
        |producer| install.manifest_by(producer, &unprotected, COMMIT_B, "unprotected.json"),
    );
    let output = install.run(
        &candidate,
        &install.install_args(&unprotected, &manifest, COMMIT_B),
    );
    install.assert_refused(
        &output,
        "does not support executable generation admission",
        &before,
        &record,
    );
}

/// The install lock is held from before the candidate is read until it is
/// pinned, and admission is taken only once it has been validated: the
/// manifest FIFO holds the updater mid-validation. Meanwhile clients still
/// run, a second update is refused, and replacing the candidate's pathname
/// changes nothing about what is installed.
fn clients_run_but_no_update_enters_mid_validation_and_the_accepted_bytes_are_installed() {
    let install = LocalInstall::new();
    let before = Image::of(&install.installed);
    let (candidate, manifest) = install.candidate("orbit-b");
    let accepted = Image::of(&candidate);
    let fifo = install.builds.join("manifest.fifo");
    mkfifo(&fifo);

    let stdout = install.root.path().join("update.stdout");
    let stderr = install.root.path().join("update.stderr");
    let mut command = install.command(&candidate);
    command
        .args(install.install_args(&candidate, &fifo, COMMIT_B))
        .stdout(fs::File::create(&stdout).expect("stdout"))
        .stderr(fs::File::create(&stderr).expect("stderr"));
    #[cfg(target_os = "linux")]
    let child = orbit_common::test_process::retry_executable_busy(|| command.spawn());
    #[cfg(not(target_os = "linux"))]
    let child = command.spawn();
    let mut child = ReapedChild {
        child: Some(child.expect("spawn update")),
    };
    let mut writer = open_fifo_writer(
        &fifo,
        child.child.as_mut().expect("child"),
        Instant::now() + RENDEZVOUS_DEADLINE,
    );

    // The candidate path now names other bytes.
    let replacement = install.builds.join("orbit-b.next");
    fs::copy(&candidate, &replacement).expect("copy candidate");
    fs::OpenOptions::new()
        .append(true)
        .open(&replacement)
        .and_then(|mut file| file.write_all(b"replaced mid-update"))
        .expect("change replacement");
    fs::rename(&replacement, &candidate).expect("replace the candidate path");

    // Validation holds no authority, so a client of the installed build runs.
    let client = install.run(
        &install.installed,
        &args(&["task".as_ref(), "list".as_ref(), "--json".as_ref()]),
    );
    assert_success(&client, "a client while the candidate is validated");
    // A second update is refused by the install lock, and the installation is
    // untouched so far.
    let second = install.run(
        &install.installed,
        &install.install_args(&candidate, &manifest, COMMIT_B),
    );
    assert_eq!(second.status.code(), Some(1), "{second:?}");
    assert!(
        String::from_utf8_lossy(&second.stderr).contains("another orbit update is already running"),
        "{second:?}"
    );
    assert_eq!(Image::of(&install.installed), before);

    writer
        .write_all(&fs::read(&manifest).expect("manifest"))
        .expect("deliver the manifest");
    drop(writer);
    let status = wait_exit(
        child.child.as_mut().expect("child"),
        Instant::now() + RENDEZVOUS_DEADLINE,
    );
    child.child = None;
    let output = Output {
        status,
        stdout: fs::read(&stdout).expect("stdout"),
        stderr: fs::read(&stderr).expect("stderr"),
    };
    assert_success(&output, "the admitted update");
    let updated = report(&output);
    assert_eq!(updated["outcome"], "updated", "{updated}");
    assert_converged(&updated);
    assert_eq!(
        Image::of(&install.installed),
        accepted,
        "the installed bytes are the ones accepted, not the replaced pathname"
    );
    assert_eq!(
        updated["local_candidate"]["executable_sha256"]["value"],
        sha256(&install.installed)
    );

    // Once the update has released admission, clients still run.
    let after = install.run(
        &install.installed,
        &args(&["task".as_ref(), "list".as_ref(), "--json".as_ref()]),
    );
    assert_success(&after, "a client after the update");
}

/// A convergence failure after the swap reports `needs_recovery` with the
/// exact command that retries this candidate; retrying it converges.
fn a_post_swap_failure_recovers_from_a_quoted_install_dir() {
    let install = LocalInstall::with_bin_name("managed tools' dir");
    let (candidate, manifest) = install.candidate("orbit-b");
    let layout = install.repo.join(".orbit/state/layout.version");
    let current_layout = fs::read(&layout).ok();
    fs::create_dir_all(layout.parent().expect("state directory")).expect("state directory");
    fs::write(&layout, "99\n").expect("make the workspace unmigratable");

    let output = install.run(
        &candidate,
        &install.install_args(&candidate, &manifest, COMMIT_B),
    );
    assert_eq!(output.status.code(), Some(4), "{output:?}");
    let failed = report(&output);
    assert_eq!(failed["outcome"], "needs_recovery", "{failed}");
    assert_eq!(failed["replaced"], true);
    assert_eq!(failed["steps"][0]["command"], "migrate --confirm");
    assert_eq!(failed["steps"][0]["status"], "failed");
    let retry = failed["local_candidate"]["retry_command"]
        .as_str()
        .expect("retry command");
    assert!(
        failed["recovery"]
            .as_str()
            .expect("recovery")
            .contains(retry),
        "{failed}"
    );
    assert!(
        retry.contains(COMMIT_B) && retry.contains("--install-target"),
        "{retry}"
    );
    assert_eq!(Image::of(&install.installed), Image::of(&candidate));

    match current_layout {
        Some(marker) => fs::write(&layout, marker).expect("repair the workspace"),
        None => fs::remove_file(&layout).expect("repair the workspace"),
    }
    let before_retry = Image::of(&install.installed);
    // Exercise the reported shell command itself. JSON changes only its
    // output view; a later independent replay must not hide a retry that
    // selected the wrong workspace or skipped convergence.
    let retried = install.retry_command(&format!("{retry} --json"));
    assert_success(&retried, "retry the same candidate");
    let converged = report(&retried);
    assert_eq!(converged["outcome"], "already_current", "{converged}");
    assert_eq!(converged["replaced"], false);
    assert_converged(&converged);
    assert_eq!(
        Image::of(&install.installed),
        before_retry,
        "the quoted recovery must converge without replacing accepted bytes"
    );
}

/// The updater pins the candidate in every authority it admitted, including
/// the discovered workspace's own `.orbit`, which that admission makes an
/// authority that has served. With a layout migration pending under the
/// recorded host-global authority, `migrate --confirm` fences that alternate
/// authority exclusively; the updater's unregistered pin used to refuse it
/// as an unknown client, leaving `needs_recovery` and a standalone migration
/// [ORB-20980]. The pin is now handed to that fence for the step.
///
/// Re-running the same candidate afterwards renames nothing and converges
/// again. A live session of the installed bytes that cannot hand over in
/// place, one running other bytes, or one that never registered still
/// refuses it; a session that hands over in place is covered with a real
/// `mcp serve` in the MCP upgrade contract.
fn a_pending_layout_migration_converges_and_same_generation_clients_survive_recovery() {
    let install = LocalInstall::new();
    let (candidate, manifest) = install.candidate("orbit-b");
    let host_global = install.home.join(".orbit");
    let workspace_root = install.repo.join(".orbit");
    // A writing open records the host-global authority, as any client's first
    // open of a freshly initialized workspace does.
    let client = install.run(
        &install.installed,
        &args(&["task".as_ref(), "list".as_ref(), "--json".as_ref()]),
    );
    assert_success(&client, "a client records the workspace's authority");
    let recorded: Value = serde_json::from_slice(
        &fs::read(workspace_root.join("state/generation-authority.json"))
            .expect("the workspace records its authority"),
    )
    .expect("authority record JSON");
    assert_eq!(
        Path::new(recorded["authority"].as_str().expect("recorded authority"))
            .canonicalize()
            .expect("recorded authority resolves"),
        host_global.canonicalize().expect("host-global resolves"),
        "the host-global authority protects the workspace"
    );
    let identity = orbit_core::composition::compiled_compatibility();
    let current = identity.workspace_layout.version;
    let marker = workspace_root.join("state/layout.version");
    fs::write(&marker, format!("{}\n", current - 1)).expect("leave a layout migration pending");

    let output = install.run(
        &candidate,
        &install.install_args(&candidate, &manifest, COMMIT_B),
    );
    assert_success(&output, "update with a pending layout migration");
    let updated = report(&output);
    assert_eq!(updated["outcome"], "updated", "{updated}");
    assert_converged(&updated);
    let workspace_root_reported = updated["workspace_root"].as_str().expect("workspace root");
    assert_eq!(
        updated["migration_fenced"],
        serde_json::json!([workspace_root_reported]),
        "only the alternate authority is handed to the migration's fence: {updated}"
    );
    assert_eq!(
        fs::read_to_string(&marker).expect("layout marker").trim(),
        current.to_string(),
        "the migration ran under the update"
    );
    let installed = sha256(&install.installed);
    assert_eq!(installed, sha256(&candidate));

    // Already-current recovery with nothing live re-pins and converges.
    let replay = install.run(
        &install.installed,
        &install.install_args(&candidate, &manifest, COMMIT_B),
    );
    assert_success(&replay, "already-current recovery");
    let replayed = report(&replay);
    assert_eq!(replayed["outcome"], "already_current", "{replayed}");
    assert_eq!(replayed["replaced"], false);
    assert_converged(&replayed);
    assert!(replayed.get("same_generation").is_none(), "{replayed}");

    // A session of the installed build that cannot hand over in place is
    // never proven to release the generation, so it still refuses.
    let session = Participant {
        digest: &installed,
        identity: &identity,
        role: ParticipantRole::McpServe,
        access: Access::Write,
        handover: None,
        in_activity: false,
    };
    let client = GenerationGuard::join(&host_global, &session, Duration::ZERO, || Ok(0))
        .expect("a same-generation session joins");
    let refused = install.run(
        &install.installed,
        &install.install_args(&candidate, &manifest, COMMIT_B),
    );
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("upgrade admission refused"),
        "{refused:?}"
    );
    drop(client);

    // Neither other bytes nor an incompatible identity is the installed
    // generation, even when the session advertises stdio handover.
    let other = sha256(&backup_path(&install.installed));
    assert_ne!(other, installed);
    let mut incompatible = identity.clone();
    incompatible.store_schema.version += 1;
    incompatible.store_schema.writer_floor = incompatible.store_schema.version;
    incompatible.store_schema.reader_floor = incompatible.store_schema.version;
    for (digest, identity) in [(&other, &identity), (&installed, &incompatible)] {
        let foreign = GenerationGuard::join(
            &host_global,
            &Participant {
                digest,
                identity,
                handover: Some(orbit_common::fs::generation::RESUME_MCP_STDIO),
                ..session
            },
            Duration::ZERO,
            || Ok(0),
        )
        .expect("a foreign session joins the empty authority");
        let record = install.generation_record();
        let refused = install.run(
            &install.installed,
            &install.install_args(&candidate, &manifest, COMMIT_B),
        );
        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(stderr.contains("upgrade admission refused"), "{refused:?}");
        assert!(stderr.contains("close its MCP client"), "{refused:?}");
        assert_eq!(install.generation_record(), record);
        drop(foreign);
    }

    // A holder that never registered is unknown, so it refuses too.
    let unregistered = GenerationGuard::acquire(
        &orbit_common::EnvSnapshot::capture(),
        &workspace_root,
        &installed,
    )
    .expect("an unregistered holder pins the workspace authority");
    let refused = install.run(
        &install.installed,
        &install.install_args(&candidate, &manifest, COMMIT_B),
    );
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("did not register"),
        "{refused:?}"
    );
    drop(unregistered);
}

/// The alternate authority the layout migration fences stays protected for
/// the rest of convergence, not only while the migration runs [ORB-20980].
/// The update used to release its pin there for `migrate --confirm`, and
/// nothing protected that authority again: `workspace sync` and the clock
/// step ran with it empty, so any executable could take it over. The pin
/// now becomes the migration's fence, lent to the child, and is pinned
/// again before admission is released.
///
/// `workspace sync`, unlike `migrate --confirm`, takes the workspace's
/// auto-task lock. Holding it stops convergence deterministically after the
/// migration, while sync waits for it.
#[cfg(target_os = "linux")]
fn the_fenced_alternate_authority_stays_pinned_after_its_layout_migration() {
    let install = LocalInstall::new();
    let (candidate, manifest) = install.candidate("orbit-b");
    let host_global = install.home.join(".orbit");
    let workspace_root = install.repo.join(".orbit");
    let client = install.run(
        &install.installed,
        &args(&["task".as_ref(), "list".as_ref(), "--json".as_ref()]),
    );
    assert_success(&client, "a client records the workspace's authority");
    let current = orbit_core::composition::compiled_compatibility()
        .workspace_layout
        .version;
    let marker = workspace_root.join("state/layout.version");
    fs::write(&marker, format!("{}\n", current - 1)).expect("leave a layout migration pending");

    let sync_gate = orbit_common::fs::file_lock::acquire_exclusive_file_lock(
        &workspace_root.join("state/.auto-tasks.json.lock"),
        "hold workspace sync after the migration",
        orbit_common::fs::file_lock::FileLockOptions::default(),
    )
    .expect("hold the auto-task lock");
    let update = install
        .command(&candidate)
        .args(install.install_args(&candidate, &manifest, COMMIT_B))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start the update");
    test_env::wait_until("workspace sync to wait behind the migration", || {
        fs::read_dir(host_global.join(".generation-participants"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                name.split('-').next()?.parse::<u32>().ok()
            })
            .any(|pid| {
                fs::read(format!("/proc/{pid}/cmdline"))
                    .is_ok_and(|cmdline| cmdline.windows(14).any(|w| w == b"workspace\0sync"))
            })
    });
    assert_eq!(
        fs::read_to_string(&marker).expect("layout marker").trim(),
        current.to_string(),
        "the migration ran before sync"
    );
    let takeover = orbit_common::fs::generation::GenerationUpdate::acquire(
        &orbit_common::EnvSnapshot::capture(),
        &workspace_root,
    );
    let unprotected = takeover.is_ok();
    drop(takeover);
    drop(sync_gate);
    let output = update.wait_with_output().expect("finish the update");
    assert!(
        !unprotected,
        "the alternate authority was left unpinned after its layout migration: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_success(&output, "update with a pending layout migration");
    let updated = report(&output);
    assert_converged(&updated);
}

/// Point an executable header at the other supported architecture. Only the
/// header is read and patched in place, so the image is never held in memory.
fn retarget(path: &Path) {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .expect("open executable");
    let mut header = [0u8; 20];
    file.read_exact(&mut header)
        .expect("read executable header");
    if header.starts_with(b"\x7fELF") {
        let machine = u16::from_le_bytes([header[18], header[19]]);
        let other: u16 = if machine == 62 { 183 } else { 62 };
        file.seek(SeekFrom::Start(18)).expect("seek ELF machine");
        file.write_all(&other.to_le_bytes())
            .expect("write retargeted ELF machine");
    } else {
        let cpu = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
        let other: u32 = if cpu == 0x0100_0007 {
            0x0100_000c
        } else {
            0x0100_0007
        };
        file.seek(SeekFrom::Start(4)).expect("seek Mach-O cpu type");
        file.write_all(&other.to_le_bytes())
            .expect("write retargeted Mach-O cpu type");
    }
}

#[test]
fn local_candidate_contracts_0() {
    for (name, check) in [
        ("an_older_installation_is_bootstrapped_to_an_equal_version_candidate_and_replays_idempotently", an_older_installation_is_bootstrapped_to_an_equal_version_candidate_and_replays_idempotently as fn()),
        ("wrong_provenance_digest_target_or_ownership_refuses_before_replacement", wrong_provenance_digest_target_or_ownership_refuses_before_replacement as fn()),
        ("a_live_discovered_workspace_client_blocks_a_local_candidate_update", a_live_discovered_workspace_client_blocks_a_local_candidate_update as fn()),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
    }
}

#[test]
fn local_candidate_contracts_1() {
    for (name, check) in [
        #[cfg(target_os = "linux")]
        (
            "a_candidate_without_the_admission_contract_is_refused_before_replacement",
            a_candidate_without_the_admission_contract_is_refused_before_replacement as fn(),
        ),
        (
            "clients_run_but_no_update_enters_mid_validation_and_the_accepted_bytes_are_installed",
            clients_run_but_no_update_enters_mid_validation_and_the_accepted_bytes_are_installed
                as fn(),
        ),
        (
            "a_post_swap_failure_recovers_from_a_quoted_install_dir",
            a_post_swap_failure_recovers_from_a_quoted_install_dir as fn(),
        ),
        (
            "a_pending_layout_migration_converges_and_same_generation_clients_survive_recovery",
            a_pending_layout_migration_converges_and_same_generation_clients_survive_recovery
                as fn(),
        ),
        #[cfg(target_os = "linux")]
        (
            "the_fenced_alternate_authority_stays_pinned_after_its_layout_migration",
            the_fenced_alternate_authority_stays_pinned_after_its_layout_migration as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
    }
}
