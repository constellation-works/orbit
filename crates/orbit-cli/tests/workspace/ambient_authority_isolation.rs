//! ORB-11300: an integration fixture must never inherit live workspace
//! authority.
//!
//! `ORBIT_REGISTRY_ROOT` selects the host-global registry and `ORBIT_WORKSPACE`
//! selects a workspace inside it, both outranking `HOME`. A suite launched from
//! inside a managed Orbit run inherits that pair, so fixtures that reset only
//! `HOME`/`ORBIT_ROOT` routed their `task add` writes into the *live*
//! workspace — three real task records were created that way before it was
//! caught.
//!
//! Every assertion here targets a disposable **sentinel**: a registry and
//! workspace built in a `TempDir` for this test alone. The reproducer names
//! that sentinel explicitly on the child command, so even the deliberately
//! unisolated case cannot reach production authority no matter what the
//! ambient environment holds.
//!
//! ORB-32228 applies the same rule to a built `orbit` run on scratch data under
//! a managed worker: scratch `HOME` alone leaves the inherited registry in
//! charge, while an explicit scratch root with the authority variables unset
//! initializes on its own and leaves that registry untouched.

#![allow(missing_docs)]
// Tests use unwrap/expect to keep fixture setup readable.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use assert_cmd::Command;
use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::fs::generation::GenerationGuard;
use orbit_common::test_env;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::Arc;
use tempfile::{TempDir, tempdir};

/// Digest no executable in this build carries. A pin under it is a live foreign
/// generation: any writing admission against that root is refused while it holds.
const FOREIGN_GENERATION_DIGEST: &str =
    "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// A disposable registry plus one registered workspace, standing in for the
/// live managed authority a leaking fixture would otherwise reach.
struct Sentinel {
    _temp: TempDir,
    parent: PathBuf,
    home: PathBuf,
    work: PathBuf,
    workspace_id: String,
}

impl Sentinel {
    fn new() -> Self {
        let temp = tempdir().expect("sentinel tempdir");
        let parent = temp.path().join("hostile-parent");
        let home = parent.join("home");
        let work = home.join("work");
        std::fs::create_dir_all(parent.join(".git")).expect("create hostile parent repo");
        std::fs::create_dir_all(parent.join(".orbit")).expect("create hostile parent state");
        std::fs::write(parent.join(".orbit/sentinel"), "must remain unchanged\n")
            .expect("write hostile parent sentinel");
        std::fs::create_dir_all(&home).expect("create sentinel home");
        crate::git_repo::init(&work);

        let mut command = isolated_orbit(&work, &home);
        run_ok(
            &mut command,
            &[
                "init",
                "--non-interactive",
                "--skip-host-prerequisites",
                "--machine-name",
                "ambient-sentinel-host",
                "--task-prefix",
                "SEN",
            ],
            "initialize sentinel machine identity",
        );
        let mut command = isolated_orbit(&work, &home);
        run_ok(
            &mut command,
            &["workspace", "init", "--name", "orb-11300-sentinel"],
            "initialize sentinel workspace",
        );

        let registry: Value = serde_json::from_slice(
            &std::fs::read(home.join(".orbit/workspaces.json")).expect("read sentinel registry"),
        )
        .expect("parse sentinel registry");
        let workspace_id = registry["workspaces"][0]["id"]
            .as_str()
            .expect("sentinel workspace id")
            .to_string();

        Self {
            _temp: temp,
            parent,
            home,
            work,
            workspace_id,
        }
    }

    fn registry_root(&self) -> PathBuf {
        self.home.join(".orbit")
    }

    fn task_dir(&self) -> PathBuf {
        self.registry_root()
            .join("tasks/workspaces")
            .join(&self.workspace_id)
    }

    /// Every byte the sentinel owns: its global registry and its workspace's
    /// task store.
    fn snapshot(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = BTreeMap::new();
        // Label each half: the registry and the task store both contain a
        // `.orbit/config.yaml`, and a colliding key would hide a change.
        collect_files(
            Path::new("hostile-parent"),
            &self.parent.join(".orbit"),
            &self.parent.join(".orbit"),
            &mut files,
        );
        collect_files(Path::new("registry"), &self.home, &self.home, &mut files);
        collect_files(Path::new("workspace"), &self.work, &self.work, &mut files);
        assert!(
            !files.is_empty(),
            "a sentinel with no files would make every assertion vacuous"
        );
        files
    }

    fn assert_unchanged(&self, before: &BTreeMap<PathBuf, Vec<u8>>) {
        let after = self.snapshot();
        let changed = before
            .iter()
            .filter(|(path, bytes)| after.get(*path).map(Vec::as_slice) != Some(bytes.as_slice()))
            .map(|(path, _)| path.display().to_string())
            .chain(
                after
                    .keys()
                    .filter(|path| !before.contains_key(*path))
                    .map(|path| format!("{} (created)", path.display())),
            )
            .collect::<Vec<_>>();
        assert!(
            changed.is_empty(),
            "fixture work reached the sentinel authority: {changed:?}"
        );
    }

    /// Present the sentinel to a child exactly the way a managed Orbit run
    /// presents the live authority to the suite it launches.
    fn export_authority(&self, command: &mut Command) {
        command
            .env("ORBIT_MANAGED_RUN_CONTEXT", "1")
            .env("ORBIT_RUN_ID", "jrun-orb-11300-regression")
            .env("ORBIT_REGISTRY_ROOT", self.registry_root())
            .env("ORBIT_WORKSPACE", &self.workspace_id);
    }
}

/// A temp workspace built the way every `orbit-cli` fixture builds one.
struct Fixture {
    _temp: TempDir,
    home: PathBuf,
    work: PathBuf,
}

impl Fixture {
    /// Initialize under an ambient sentinel authority. The shared scrub inside
    /// [`isolated_orbit`] is the only thing keeping this off the sentinel.
    fn new(sentinel: &Sentinel) -> Self {
        let temp = tempdir().expect("fixture tempdir");
        let home = temp.path().join("home");
        let work = home.join("work");
        std::fs::create_dir_all(&home).expect("create fixture home");
        crate::git_repo::init(&work);

        let fixture = Self {
            _temp: temp,
            home,
            work,
        };
        let mut command = fixture.orbit(sentinel);
        run_ok(
            &mut command,
            &[
                "init",
                "--non-interactive",
                "--skip-host-prerequisites",
                "--machine-name",
                "ambient-fixture-host",
                "--task-prefix",
                "FIX",
            ],
            "initialize fixture machine identity",
        );
        let mut command = fixture.orbit(sentinel);
        run_ok(
            &mut command,
            &["workspace", "init", "--name", "orb-11300-fixture"],
            "initialize fixture workspace",
        );
        fixture
    }

    fn orbit(&self, sentinel: &Sentinel) -> Command {
        let mut command = cargo_bin_cmd!("orbit");
        sentinel.export_authority(&mut command);
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(&self.work)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home);
        command
    }

    fn add_task(&self, sentinel: &Sentinel, title: &str) -> Value {
        let mut command = self.orbit(sentinel);
        let output = run_ok(
            &mut command,
            &[
                "task",
                "add",
                "--title",
                title,
                "--description",
                "ORB-11300 isolation regression.",
                "--complexity",
                "low",
                "--json",
            ],
            "add fixture task",
        );
        serde_json::from_slice(&output.stdout).expect("task add JSON")
    }

    fn task_dir(&self) -> PathBuf {
        let config: Value = serde_yaml::from_slice(
            &std::fs::read(self.work.join(".orbit/config.yaml"))
                .expect("read fixture workspace config"),
        )
        .expect("parse fixture workspace config");
        self.home.join(".orbit/tasks/workspaces").join(
            config["workspace_id"]
                .as_str()
                .expect("fixture workspace id"),
        )
    }
}

/// The registry a managed child inherits, held by a foreign generation so any
/// writing admission against it is refused. It stands in for the live registry.
struct HeldRegistry {
    _pin: GenerationGuard,
    _temp: TempDir,
    root: PathBuf,
}

impl HeldRegistry {
    fn new() -> Self {
        let temp = tempdir().expect("held registry tempdir");
        let root = temp.path().join("live-registry");
        std::fs::create_dir_all(&root).expect("create live registry");
        let pin = GenerationGuard::acquire(
            &orbit_common::Env::capture(),
            &root,
            FOREIGN_GENERATION_DIGEST,
        )
        .expect("hold the live registry under a foreign generation");
        Self {
            _pin: pin,
            _temp: temp,
            root,
        }
    }
}

/// A sweep agent's scratch checkout, with its own `HOME` and data root.
struct ScratchRun {
    _temp: TempDir,
    home: PathBuf,
    work: PathBuf,
    root: PathBuf,
}

impl ScratchRun {
    fn new() -> Self {
        let temp = tempdir().expect("scratch run tempdir");
        let scratch = temp.path().join("scratch");
        let home = scratch.join("home");
        let work = scratch.join("work");
        std::fs::create_dir_all(&home).expect("create scratch home");
        crate::git_repo::init(&work);
        let root = scratch.join(".orbit");
        Self {
            _temp: temp,
            home,
            work,
            root,
        }
    }
}

/// A leaking fixture is one that never clears the inherited pair. Point it at
/// the sentinel and it writes there — that is the defect this file guards, and
/// running it proves the sentinel is a real, reachable authority rather than an
/// inert directory that would make the isolated assertions vacuous.
#[test]
fn an_unscrubbed_child_routes_its_write_into_the_ambient_authority() {
    let sentinel = Sentinel::new();
    let before = sentinel.snapshot();

    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&home).expect("create home");
    crate::git_repo::init(&work);

    // The pre-ORB-11300 fixture shape: pin `HOME`, drop `ORBIT_ROOT`, and
    // leave everything else inherited. Clear the worker refusal marker so the
    // intentionally ambient sentinel authority remains reachable.
    let mut command = cargo_bin_cmd!("orbit");
    sentinel.export_authority(&mut command);
    command.env_remove("ORBIT_WORKER_CONTEXT_REQUIRED");
    let output = run_ok(
        command
            .current_dir(&work)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env_remove("ORBIT_ROOT"),
        &[
            "task",
            "add",
            "--title",
            "Unscrubbed probe",
            "--description",
            "ORB-11300 leak reproducer.",
            "--complexity",
            "low",
            "--json",
        ],
        "add task without the shared scrub",
    );

    let created: Value = serde_json::from_slice(&output.stdout).expect("task add JSON");
    let task_id = created["id"].as_str().expect("task id");
    assert!(
        sentinel.task_dir().join(task_id).exists(),
        "the reproducer must land in the sentinel, or the isolated cases below \
         prove nothing"
    );
    assert!(
        !home.join(".orbit").exists(),
        "resetting HOME did not redirect the write: {task_id}"
    );
    assert_ne!(
        sentinel.snapshot(),
        before,
        "the sentinel must be observably mutable"
    );
}

/// An explicit data root is a complete authority boundary even inside a
/// managed executor. The task-local `--workspace` remains task metadata; the
/// inherited managed selector must not be resolved in the scratch registry
/// before the command can use its explicitly selected root and cwd.
#[test]
fn explicit_root_allows_a_managed_child_to_round_trip_a_scratch_task_artifact() {
    let sentinel = Sentinel::new();
    let before = sentinel.snapshot();

    let scratch = tempdir().expect("scratch tempdir");
    let home = scratch.path().join("home");
    let root = scratch.path().join("root");
    let work = scratch.path().join("work");
    std::fs::create_dir_all(&home).expect("create scratch home");
    std::fs::create_dir_all(&work).expect("create scratch workspace");

    let root_arg = root.to_string_lossy().into_owned();
    let work_arg = work.to_string_lossy().into_owned();
    let mut command = managed_orbit(&work, &home, &sentinel);
    run_ok(
        &mut command,
        &[
            "--root",
            &root_arg,
            "init",
            "--non-interactive",
            "--machine-name",
            "scratch-host",
            "--task-prefix",
            "SCR",
        ],
        "initialize scratch root",
    );

    let mut command = managed_orbit(&work, &home, &sentinel);
    run_ok(
        &mut command,
        &[
            "--root",
            &root_arg,
            "workspace",
            "init",
            "--name",
            "scratch-workspace",
            "--ship-mode",
            "local",
        ],
        "initialize scratch workspace",
    );

    let mut command = managed_orbit(&work, &home, &sentinel);
    let created = run_ok(
        &mut command,
        &[
            "--root",
            &root_arg,
            "task",
            "add",
            "--title",
            "Scratch artifact round trip",
            "--description",
            "Must stay inside the explicit scratch root.",
            "--complexity",
            "low",
            "--workspace",
            &work_arg,
            "--json",
        ],
        "add scratch task",
    );
    let created: Value = serde_json::from_slice(&created.stdout).expect("task add JSON");
    let task_id = created["id"].as_str().expect("task id");

    let source = work.join("summary.txt");
    let round_trip = work.join("round-trip.txt");
    std::fs::write(&source, "stored in scratch\n").expect("write source artifact");

    let source_arg = source.to_string_lossy().into_owned();
    let mut command = managed_orbit(&work, &home, &sentinel);
    run_ok(
        &mut command,
        &[
            "--root",
            &root_arg,
            "task",
            "artifact",
            "put",
            task_id,
            &source_arg,
            "--path",
            "reports/summary.txt",
            "--json",
        ],
        "store scratch task artifact",
    );

    let round_trip_arg = round_trip.to_string_lossy().into_owned();
    let mut command = managed_orbit(&work, &home, &sentinel);
    run_ok(
        &mut command,
        &[
            "--root",
            &root_arg,
            "task",
            "artifact",
            "get",
            task_id,
            "reports/summary.txt",
            "--out",
            &round_trip_arg,
            "--json",
        ],
        "read scratch task artifact",
    );

    assert_eq!(
        std::fs::read_to_string(&round_trip).expect("read round-trip artifact"),
        "stored in scratch\n"
    );
    assert!(
        root.join("tasks/workspaces/ws_scratch-workspace")
            .join(task_id)
            .is_dir(),
        "task must be stored in the scratch workspace partition"
    );
    // Tracing was not dropped: with `RUST_LOG=debug` the startup feed lands
    // under the explicit scratch root, not in the managed registry.
    let scratch_log = root.join("state/logs/orbit.jsonl");
    assert!(
        std::fs::read_to_string(&scratch_log).is_ok_and(|log| !log.trim().is_empty()),
        "explicit-root startup tracing must be kept under the scratch root at {}",
        scratch_log.display()
    );
    sentinel.assert_unchanged(&before);
}

/// A `backlog` task is ready for a drain at once, so a managed run may not file
/// one into its own registry by hand, as a bug reproduction with only `HOME`
/// moved to scratch would. A disposable `--root` is a different registry, and a
/// caller outside a managed run is unaffected.
#[test]
fn a_managed_run_cannot_file_a_backlog_task_into_its_own_registry() {
    let sentinel = Sentinel::new();
    let run = ScratchRun::new();
    let add = [
        "task",
        "add",
        "--title",
        "Hand reproduction",
        "--description",
        "Filed from inside a managed run.",
        "--complexity",
        "low",
        "--json",
    ];
    let backlog = [&add[..], &["--status", "backlog"]].concat();
    let listed = || -> Value {
        let output = run_ok(
            &mut isolated_orbit(&sentinel.work, &sentinel.home),
            &["task", "list", "--json"],
            "list sentinel tasks",
        );
        serde_json::from_slice(&output.stdout).expect("task list JSON")
    };

    let output = managed_orbit(&run.work, &run.home, &sentinel)
        .args(&backlog)
        .output()
        .expect("run orbit");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "a managed backlog create must be refused:\n{stderr}"
    );
    for part in [sentinel.workspace_id.as_str(), "orbit.task.add", "--root"] {
        assert!(stderr.contains(part), "refusal omits `{part}`:\n{stderr}");
    }
    assert_eq!(listed(), serde_json::json!([]), "nothing may be stored");

    let created = run_ok(
        &mut managed_orbit(&run.work, &run.home, &sentinel),
        &add,
        "add a managed task without a status",
    );
    let created: Value = serde_json::from_slice(&created.stdout).expect("task add JSON");
    assert_eq!(created["status"], "proposed");

    let root_arg = run.root.to_string_lossy().into_owned();
    let work_arg = run.work.to_string_lossy().into_owned();
    for args in [
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "scratch-host",
            "--task-prefix",
            "SCR",
        ][..],
        &["workspace", "init", "--name", "scratch-workspace"][..],
    ] {
        run_ok(
            managed_orbit(&run.work, &run.home, &sentinel).args(["--root", &root_arg]),
            args,
            "initialize the disposable root",
        );
    }
    let created = run_ok(
        managed_orbit(&run.work, &run.home, &sentinel).args([
            "--root",
            &root_arg,
            "--workspace",
            &work_arg,
        ]),
        &backlog,
        "add a backlog task under a disposable root",
    );
    let created: Value = serde_json::from_slice(&created.stdout).expect("task add JSON");
    assert_eq!(created["status"], "backlog");

    let created = run_ok(
        &mut isolated_orbit(&sentinel.work, &sentinel.home),
        &backlog,
        "add a backlog task outside a managed run",
    );
    let created: Value = serde_json::from_slice(&created.stdout).expect("task add JSON");
    assert_eq!(created["status"], "backlog");
}

/// Initialization, creation, and mutation all route to the fixture's own
/// authority and leave the ambient sentinel byte-for-byte unchanged.
#[test]
fn fixture_lifecycle_leaves_the_ambient_authority_byte_for_byte_unchanged() {
    let sentinel = Sentinel::new();
    // Taken after `Sentinel::new`, so workspace initialization is the first
    // thing measured against it.
    let before = sentinel.snapshot();

    let fixture = Fixture::new(&sentinel);
    sentinel.assert_unchanged(&before);

    let created = fixture.add_task(&sentinel, "Isolated task");
    let task_id = created["id"].as_str().expect("task id").to_string();
    sentinel.assert_unchanged(&before);

    let mut command = fixture.orbit(&sentinel);
    let updated = run_ok(
        &mut command,
        &["task", "update", &task_id, "--tag", "docs", "--json"],
        "update fixture task",
    );
    let updated: Value = serde_json::from_slice(&updated.stdout).expect("task update JSON");
    assert_eq!(updated["tags"], serde_json::json!(["docs"]));
    sentinel.assert_unchanged(&before);

    assert!(
        fixture.task_dir().join(&task_id).exists(),
        "the write must land in the fixture's own workspace"
    );
    assert!(
        !fixture.work.join(".orbit/tasks").exists(),
        "fixture task mutations must not create checkout projections"
    );
}

/// The scrub is per-command and holds no shared state, so repeated fixtures
/// running concurrently under the same ambient authority must all stay off it.
#[test]
fn parallel_repeated_fixtures_all_stay_off_the_ambient_authority() {
    const THREADS: usize = 4;
    const ROUNDS: usize = 2;

    let sentinel = Arc::new(Sentinel::new());
    let before = sentinel.snapshot();

    let workers = (0..THREADS)
        .map(|thread| {
            let sentinel = Arc::clone(&sentinel);
            std::thread::spawn(move || {
                for round in 0..ROUNDS {
                    let fixture = Fixture::new(&sentinel);
                    let created =
                        fixture.add_task(&sentinel, &format!("Parallel {thread}-{round}"));
                    let task_id = created["id"].as_str().expect("task id");
                    assert!(
                        fixture.task_dir().join(task_id).exists(),
                        "thread {thread} round {round} wrote outside its own workspace"
                    );
                    assert!(!fixture.work.join(".orbit/tasks").exists());
                }
            })
        })
        .collect::<Vec<_>>();

    for worker in workers {
        worker.join().expect("fixture thread panicked");
    }

    sentinel.assert_unchanged(&before);
}

/// A claimed executor marks every `orbit` command its agent runs as a managed
/// worker child. Without the binding its parent recorded, that child must not
/// open a runtime. The affected-test gate drops the marker for test processes
/// only; a real worker child keeps failing closed.
#[test]
fn a_managed_worker_child_without_a_binding_is_refused() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let work = home.join("work");
    std::fs::create_dir_all(&home).expect("create home");
    crate::git_repo::init(&work);
    run_ok(
        &mut isolated_orbit(&work, &home),
        &["workspace", "init", "--name", "worker-binding"],
        "initialize fixture workspace",
    );
    run_ok(
        &mut isolated_orbit(&work, &home),
        &["task", "list", "--json"],
        "an unmarked child opens the runtime",
    );

    let output = isolated_orbit(&work, &home)
        .env("ORBIT_WORKER_CONTEXT_REQUIRED", "1")
        .args(["task", "list", "--json"])
        .output()
        .expect("run orbit");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "an unbound worker child must be refused:\n{stderr}"
    );
    assert!(
        stderr.contains("managed worker runtime binding unavailable"),
        "the refusal must be the missing worker binding:\n{stderr}"
    );
}

/// An `orbit` command with no inherited authority and no ambient sentinel —
/// used to build the sentinel itself.
fn isolated_orbit(cwd: &Path, home: &Path) -> Command {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home);
    command
}

/// A child with a complete, controlled managed-run authority envelope.
fn managed_orbit(cwd: &Path, home: &Path, sentinel: &Sentinel) -> Command {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    sentinel.export_authority(&mut command);
    // This fixture exercises write destinations with a valid managed actor.
    // Identity-less agent envelopes intentionally emit attribution warnings.
    command
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("ORBIT_AGENT_NAME", "codex")
        // Startup tracing must actually emit, so the sentinel assertion
        // below cannot pass by suppressing every event.
        .env("RUST_LOG", "debug");
    command
}

fn run_ok(command: &mut Command, args: &[&str], label: &str) -> Output {
    let output = command.args(args).output().expect("run orbit");
    assert!(
        output.status.success(),
        "{label} failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn collect_files(label: &Path, root: &Path, dir: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        let entry = entry.expect("read sentinel entry");
        let path = entry.path();
        let kind = entry.file_type().expect("sentinel entry type");
        if kind.is_dir() {
            collect_files(label, root, &path, files);
        } else if kind.is_file() {
            let relative = label.join(path.strip_prefix(root).expect("relative path"));
            files.insert(relative, std::fs::read(&path).expect("read sentinel file"));
        }
    }
}

/// A managed worker's child: the ambient environment is scrubbed, then the
/// managed-run markers and the inherited registry are re-established, with
/// `HOME` moved to scratch.
fn managed_child(run: &ScratchRun, registry: &HeldRegistry) -> Command {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(&run.work)
        .env("HOME", &run.home)
        .env("USERPROFILE", &run.home)
        .env("ORBIT_MANAGED_RUN_CONTEXT", "1")
        .env("ORBIT_RUN_ID", "jrun-orb-32228-scratch")
        .env("ORBIT_REGISTRY_ROOT", &registry.root);
    command
}

/// The documented scratch isolation on that same envelope: an explicit scratch
/// data root, with the registry and managed-run authority variables unset.
fn isolated_child(run: &ScratchRun, registry: &HeldRegistry) -> Command {
    let mut command = managed_child(run, registry);
    for name in [
        "ORBIT_REGISTRY_ROOT",
        "ORBIT_MANAGED_RUN_CONTEXT",
        "ORBIT_WORKSPACE",
        "ORBIT_RUN_ID",
        "ORBIT_TASK_ID",
        "ORBIT_ACTIVE_TASK_ID",
        "ORBIT_SESSION_ID",
    ] {
        command.env_remove(name);
    }
    command.env("ORBIT_ROOT", &run.root);
    command
}

fn entry_names(dir: &Path) -> Vec<String> {
    let mut names = std::fs::read_dir(dir)
        .expect("read registry directory")
        .map(|entry| {
            entry
                .expect("registry entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect::<Vec<_>>();
    names.sort();
    names
}

/// ORB-32228: `HOME` alone does not isolate a built `orbit` run from the
/// inherited managed registry. The scratch `workspace init` resolves to that
/// registry, which a foreign generation holds, so it is refused before it
/// writes anywhere under scratch `HOME`.
#[test]
fn scratch_home_alone_resolves_a_managed_child_to_the_inherited_registry() {
    let registry = HeldRegistry::new();
    let run = ScratchRun::new();

    let output = managed_child(&run, &registry)
        .args(["workspace", "init", "--name", "orb-32228-home-only"])
        .output()
        .expect("run orbit with scratch HOME alone");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "scratch HOME alone must not initialize under the inherited registry:\n{stderr}"
    );
    assert!(
        stderr.contains("another executable generation is still running"),
        "the refusal must come from the inherited registry's generation:\n{stderr}"
    );
    assert!(
        !run.home.join(".orbit").exists(),
        "the refused write must not land under scratch HOME"
    );
}

/// ORB-32228: the documented isolation (an explicit scratch root with the
/// registry and managed-run authority variables unset) initializes cleanly
/// under the same held registry, writes only to the scratch root, and leaves
/// the registry's entries unchanged.
#[test]
fn explicit_scratch_root_with_authority_unset_initializes_under_the_held_registry() {
    let registry = HeldRegistry::new();
    let run = ScratchRun::new();
    let before = entry_names(&registry.root);

    let output = isolated_child(&run, &registry)
        .args(["workspace", "init", "--name", "orb-32228-scratch"])
        .output()
        .expect("run orbit with the documented scratch isolation");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "the documented isolation must initialize cleanly:\n{stderr}"
    );
    assert!(
        run.root.join("workspaces.json").is_file(),
        "the scratch registry must be written under the explicit scratch root"
    );
    assert_eq!(
        entry_names(&registry.root),
        before,
        "the inherited registry must not change"
    );
    assert!(
        !run.home.join(".orbit").exists(),
        "the scratch HOME must not receive state under the explicit root"
    );
}
