#![allow(missing_docs)]
// Tests use unwrap/expect to keep fixture setup readable.
#![allow(clippy::expect_used, clippy::unwrap_used)]

//! Binary-level coverage for workspace managed-artifact convergence through
//! `workspace sync` and `workspace init`.

use assert_cmd::assert::OutputAssertExt;
use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use serde_json::Value;
use std::path::{Path, PathBuf};
use tempfile::tempdir;

use crate::git_repo;

fn orbit(cwd: &Path, home: &Path) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("ORBIT_HOME");
    command.timeout(test_env::FIXTURE_STEP_DEADLINE);
    command
}

/// Run `command` to completion. A command killed at its
/// [`test_env::FIXTURE_STEP_DEADLINE`] guard fails naming `what` and the host
/// load, not as an interrupted failure of the command under test.
fn run(command: &mut assert_cmd::Command, what: &str) -> assert_cmd::assert::Assert {
    let started = std::time::Instant::now();
    let output = command
        .output()
        .unwrap_or_else(|error| panic!("run `{what}`: {error}"));
    test_env::assert_step_finished(what, started.elapsed(), &output.status);
    output.assert()
}

fn write_machine_identity(home: &Path) {
    let global = home.join(".orbit");
    std::fs::create_dir_all(&global).expect("create global root");
    std::fs::write(
        global.join("config.toml"),
        "[machine]\nid = \"hm_workspace_sync\"\nname = \"sync-machine\"\ntask_prefix = \"ORB\"\n",
    )
    .expect("write machine identity");
}

fn read(path: impl Into<PathBuf>) -> Vec<u8> {
    std::fs::read(path.into()).expect("read snapshot path")
}

fn read_optional(path: impl Into<PathBuf>) -> Option<Vec<u8>> {
    std::fs::read(path.into()).ok()
}

/// Upgrade actual previous-release bytes, rather than deriving a legacy fixture
/// from today's templates. Guards managed materialization provenance [DANI-10392].
fn workspace_sync_upgrades_previous_release_automation_with_provenance_intact() {
    use orbit_common::protocol::yaml::{parse_auto_task_yaml, parse_routine_yaml};
    use orbit_common::security::release::sha256_hex;

    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/automation-v0.24.0");
    for operator_edit in [false, true] {
        let home = tempdir().expect("isolated migration home");
        let repo = home.path().join("upgraded-workspace");
        git_repo::init(&repo);
        write_machine_identity(home.path());
        run(
            orbit(&repo, home.path()).args(["workspace", "init", "--name", "upgraded-workspace"]),
            "orbit workspace init",
        )
        .success();
        let root = repo.join(".orbit");
        for (directory, definition) in [
            ("routines", "task_pilot.yaml"),
            ("auto_tasks", "friction-curation.yaml"),
            ("auto_tasks", "delivery-qa.yaml"),
        ] {
            for name in [definition, ".orbit-managed-assets.json"] {
                std::fs::copy(
                    fixture.join(directory).join(name),
                    root.join(directory).join(name),
                )
                .unwrap();
            }
        }
        let routine = root.join("routines/task_pilot.yaml");
        let auto_task = root.join("auto_tasks/friction-curation.yaml");
        let retired_auto_task = root.join("auto_tasks/delivery-qa.yaml");
        let routine_manifest = root.join("routines/.orbit-managed-assets.json");
        let auto_manifest = root.join("auto_tasks/.orbit-managed-assets.json");
        let old_routine: Value = serde_json::from_slice(&read(&routine_manifest)).unwrap();
        let old_auto: Value = serde_json::from_slice(&read(&auto_manifest)).unwrap();
        assert_eq!(
            old_routine["assets"]["task_pilot"],
            sha256_hex(read(&routine))
        );
        assert_eq!(
            old_auto["assets"]["friction-curation"],
            sha256_hex(read(&auto_task))
        );
        if operator_edit {
            // Routine opt-in and an auto-task's handwritten schedule are
            // supported settings; both survive the body upgrade.
            let opted_in = std::fs::read_to_string(&routine)
                .unwrap()
                .replace("enabled: false", "enabled: true");
            std::fs::write(&routine, opted_in).unwrap();
            let edited = std::fs::read_to_string(&auto_task)
                .unwrap()
                .replace("cron: 15 7 * * *", "cron: 45 7 * * *");
            std::fs::write(&auto_task, edited).unwrap();
        }
        let auto_before = read(&auto_task);
        let retired_auto_before = read(&retired_auto_task);
        assert_eq!(
            old_auto["assets"]["delivery-qa"],
            sha256_hex(&retired_auto_before),
            "the historical fixture's delivery-qa digest must match its bytes"
        );
        let output = run(
            orbit(&repo, home.path()).args(["workspace", "sync", "--json"]),
            "orbit workspace sync",
        )
        .success()
        .get_output()
        .stdout
        .clone();
        let report: Value = serde_json::from_slice(&output).unwrap();
        let actions = report["actions"].as_array().unwrap();
        assert!(
            actions.iter().any(|a| a["kind"] == "routine"
                && a["name"] == "task_pilot"
                && (a["outcome"] == "refreshed" || (operator_edit && a["outcome"] == "migrated"))),
            "a previous template must converge, including an operator's opt-in: {report}"
        );
        let definition = parse_routine_yaml(&std::fs::read_to_string(&routine).unwrap()).unwrap();
        assert_eq!(
            definition.name,
            old_routine["routineProvenance"]["task_pilot"]["binding"]["name"]
                .as_str()
                .unwrap()
        );
        assert_eq!(
            definition.enabled, operator_edit,
            "migration preserves the operator's lifecycle choice"
        );
        let state = definition.trigger.state.unwrap();
        let binding = &old_routine["routineProvenance"]["task_pilot"]["binding"];
        assert_eq!(
            state.owner_machine,
            binding["ownerMachine"].as_str().unwrap()
        );
        assert_eq!(state.branch, binding["branch"].as_str().unwrap());
        let migrated: Value = serde_json::from_slice(&read(&routine_manifest)).unwrap();
        let provenance = &migrated["routineProvenance"]["task_pilot"];
        assert_eq!(
            provenance["binding"], *binding,
            "registered workspace renaming must preserve the recorded binding"
        );
        assert_ne!(
            provenance["templateDigest"],
            old_routine["routineProvenance"]["task_pilot"]["templateDigest"],
            "upgrade records the new template provenance"
        );
        assert_eq!(provenance["renderedDigest"], sha256_hex(read(&routine)));
        assert_eq!(
            migrated["assets"]["task_pilot"],
            provenance["renderedDigest"]
        );

        let migrated_auto: Value = serde_json::from_slice(&read(&auto_manifest)).unwrap();
        let definition =
            parse_auto_task_yaml(&std::fs::read_to_string(&auto_task).unwrap()).unwrap();
        assert_eq!(definition.name, "friction-curation");
        if operator_edit {
            assert_ne!(
                read(&auto_task),
                auto_before,
                "a known shipped body upgrades even with a handwritten schedule"
            );
            assert_eq!(
                migrated_auto["assets"]["friction-curation"],
                sha256_hex(read(&auto_task)),
                "migration records the current managed body's digest"
            );
            assert!(
                actions.iter().any(|a| a["kind"] == "auto_task"
                    && a["name"] == "friction-curation"
                    && a["outcome"] == "migrated"),
                "{report}"
            );
            let output = run(
                orbit(&repo, home.path()).args([
                    "auto-task",
                    "show",
                    "friction-curation",
                    "--json",
                ]),
                "orbit auto-task show",
            )
            .success()
            .get_output()
            .stdout
            .clone();
            let effective: Value = serde_json::from_slice(&output).unwrap();
            assert_eq!(effective["schedule"]["cron"], "45 7 * * *");
            assert_eq!(
                effective["layering"]["settings"]["schedule"]["cron"],
                "45 7 * * *"
            );
            assert_eq!(effective["layering"]["body"], "managed");
        } else {
            assert!(
                actions.iter().any(|a| a["kind"] == "auto_task"
                    && a["name"] == "friction-curation"
                    && a["outcome"] == "refreshed"),
                "{report}"
            );
            assert_ne!(
                read(&auto_task),
                auto_before,
                "an unchanged previous-release definition receives current material"
            );
            assert_eq!(
                migrated_auto["assets"]["friction-curation"],
                sha256_hex(read(&auto_task))
            );
        }
        assert!(
            !retired_auto_task.exists(),
            "an unmodified previous-release delivery-qa definition is retired on refresh"
        );
        assert!(
            migrated_auto["assets"].get("delivery-qa").is_none(),
            "retirement drops delivery-qa provenance: {migrated_auto}"
        );
        assert!(
            actions.iter().any(|action| {
                action["kind"] == "auto_task"
                    && action["name"] == "delivery-qa"
                    && action["outcome"] == "retired"
            }),
            "{report}"
        );
        let paths = [&routine, &routine_manifest, &auto_task, &auto_manifest];
        let snapshot: Vec<_> = paths.iter().map(|p| read(*p)).collect();
        orbit(&repo, home.path())
            .args(["workspace", "sync", "--json"])
            .assert()
            .success();
        for (path, expected) in paths.iter().zip(snapshot) {
            assert_eq!(
                read(*path),
                expected,
                "repeat materialization is inert at {}",
                path.display()
            );
        }
        assert!(
            !retired_auto_task.exists(),
            "repeat sync must not reseed the retired delivery-qa definition"
        );
    }
}

/// `delivery-qa` is no longer a shipped default. Init leaves it absent, doctor
/// warns while a locally modified seeded copy is still in the catalog, and
/// refresh keeps those bytes outside the active catalog instead of deleting them.
fn retired_delivery_qa_is_absent_after_init_and_a_modified_copy_is_kept() {
    use orbit_common::security::release::sha256_hex;

    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/automation-v0.24.0");
    let home = tempdir().expect("home tempdir");
    let repo = home.path().join("workspace");
    git_repo::init(&repo);
    write_machine_identity(home.path());
    orbit(&repo, home.path())
        .args(["workspace", "init", "--name", "retired-delivery-qa"])
        .assert()
        .success();

    let auto_tasks = repo.join(".orbit/auto_tasks");
    let definition = auto_tasks.join("delivery-qa.yaml");
    assert!(
        !definition.exists(),
        "orbit workspace init must not seed delivery-qa"
    );
    let manifest_path = auto_tasks.join(".orbit-managed-assets.json");
    let mut manifest: Value =
        serde_json::from_slice(&read(&manifest_path)).expect("parse auto-task manifest");
    assert!(
        manifest["assets"].get("delivery-qa").is_none(),
        "a fresh manifest must not record delivery-qa: {manifest}"
    );

    let original = read(fixture.join("auto_tasks/delivery-qa.yaml"));
    let mut modified = original.clone();
    modified.extend(b"# operator edit\n");
    std::fs::write(&definition, &modified).expect("plant a modified retired default");
    manifest["assets"]["delivery-qa"] = Value::String(sha256_hex(&original));
    std::fs::write(
        &manifest_path,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&manifest).expect("serialize manifest")
        ),
    )
    .expect("record the seeded digest");

    // Doctor audits stores a writable command created; it never creates them.
    orbit(&repo, home.path())
        .args(["task", "list"])
        .output()
        .expect("create stores");
    let doctor = orbit(&repo, home.path())
        .args(["doctor", "--json"])
        .output()
        .expect("run doctor");
    let rows: Value = serde_json::from_slice(&doctor.stdout).unwrap_or_else(|_| {
        panic!(
            "parse doctor JSON (status {:?}): {}",
            doctor.status,
            String::from_utf8_lossy(&doctor.stderr)
        )
    });
    let row = rows
        .as_array()
        .expect("doctor rows")
        .iter()
        .find(|row| row["check"] == "artifacts-auto-tasks")
        .expect("auto-task artifact row");
    assert_eq!(row["status"], "warning", "{row}");
    let message = row["message"].as_str().expect("doctor message");
    assert!(
        message.contains("delivery-qa") && message.contains("no longer ships"),
        "doctor must name the retirement: {row}"
    );
    assert_eq!(
        read(&definition),
        modified,
        "doctor leaves a modified retired copy in place"
    );

    let synced = orbit(&repo, home.path())
        .args(["workspace", "sync", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&synced).expect("parse sync JSON");
    assert!(
        report["actions"]
            .as_array()
            .expect("actions")
            .iter()
            .any(|action| {
                action["kind"] == "auto_task"
                    && action["name"] == "delivery-qa"
                    && action["outcome"] == "preserved"
                    && action["detail"].as_str().is_some_and(|detail| {
                        detail.contains("locally modified") && detail.contains("delivery-qa")
                    })
            }),
        "refresh must report that the modified copy was kept: {report}"
    );
    assert!(
        !definition.exists(),
        "refresh takes the modified copy out of the active catalog"
    );
    let preserved = repo.join(".orbit/.retired-managed/auto_tasks/delivery-qa.yaml");
    assert_eq!(
        read(&preserved),
        modified,
        "refresh keeps the operator's bytes instead of deleting them"
    );
    let migrated: Value = serde_json::from_slice(&read(&manifest_path)).expect("reread manifest");
    assert!(
        migrated["assets"].get("delivery-qa").is_none(),
        "the preserved copy is no longer managed provenance: {migrated}"
    );
}

/// A default a release demoted for unproven yield is no longer seeded, but a
/// workspace's existing copy stays: it loads with its operator settings,
/// doctor does not call it deprecated, sync keeps its bytes and releases it
/// as a workspace-local definition, and it still mints. ORB-27816 demoted
/// three more defaults the same way, so every demoted name runs the check.
fn demoted_default_copy_is_kept_as_a_workspace_local_definition() {
    let sources: Value = serde_json::from_slice(&read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/auto-task-body-history/sources.json"),
    ))
    .expect("parse shipped body sources");
    // Each copy plants a shipped body already in the current tool-name spelling,
    // so the tool-name migration that sync also runs leaves it alone. The
    // newest `recovery-fault-audit` body still spells its tools with dots, so
    // that copy plants the earlier revision; `run-failure-patterns` plants the
    // bundled reference body.
    let run_failure =
        include_str!("../../../orbit-core/assets/auto_tasks/run-failure-patterns.yaml");
    for (demoted, body) in [
        (
            "backlog-hygiene",
            shipped_body(
                &sources,
                "backlog-hygiene",
                "4c84ad7a63527d297d01ba42b3bf25b523f80074",
            ),
        ),
        (
            "pilot-block-patterns",
            shipped_body(
                &sources,
                "pilot-block-patterns",
                "29b3a1d572eb2f860518da5ce0cd84134b2e36cc",
            ),
        ),
        (
            "recovery-fault-audit",
            shipped_body(
                &sources,
                "recovery-fault-audit",
                "ece2cce0fa66cdec8e5bf16d30cfd813df4bc1a6",
            ),
        ),
        ("run-failure-patterns", run_failure.to_string()),
    ] {
        keep_demoted_copy(demoted, &body);
    }
}

fn shipped_body(sources: &Value, name: &str, revision: &str) -> String {
    sources[name][revision]
        .as_str()
        .expect("a previously shipped body")
        .to_string()
}

fn keep_demoted_copy(demoted: &str, body: &str) {
    use orbit_common::security::release::sha256_hex;

    let home = tempdir().expect("home tempdir");
    let repo = home.path().join("workspace");
    git_repo::init(&repo);
    write_machine_identity(home.path());
    run(
        orbit(&repo, home.path()).args(["workspace", "init", "--name", "demoted-default"]),
        "orbit workspace init",
    )
    .success();

    let auto_tasks = repo.join(".orbit/auto_tasks");
    let definition = auto_tasks.join(format!("{demoted}.yaml"));
    assert!(!definition.exists(), "init must not seed a demoted default");
    let manifest_path = auto_tasks.join(".orbit-managed-assets.json");
    let mut manifest: Value =
        serde_json::from_slice(&read(&manifest_path)).expect("parse auto-task manifest");

    // A previous release seeded this exact body, recorded its digest, and the
    // operator enabled it through the settings table. The workspace still
    // lists it in its seeding policy.
    std::fs::write(&definition, body).expect("plant the previously seeded copy");
    manifest["assets"][demoted] = Value::String(sha256_hex(body.as_bytes()));
    std::fs::write(
        &manifest_path,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&manifest).expect("serialize manifest")
        ),
    )
    .expect("record the seeded digest");
    std::fs::write(
        auto_tasks.join(".orbit-auto-task-settings.json"),
        format!(r#"{{"schemaVersion":1,"definitions":{{"{demoted}":{{"enabled":true}}}}}}"#),
    )
    .expect("enable the copy through operator settings");
    let config_path = repo.join(".orbit/config.toml");
    let mut config = read_optional(&config_path).unwrap_or_default();
    config.extend(format!("\n[seeding]\nauto_tasks = [\"{demoted}\", \"qa-sweep\"]\n").bytes());
    std::fs::write(&config_path, config).expect("list the demoted default in seeding");

    let shown = |what: &str| -> Value {
        let output = run(
            orbit(&repo, home.path()).args(["auto-task", "show", demoted, "--json"]),
            what,
        )
        .success()
        .get_output()
        .stdout
        .clone();
        serde_json::from_slice(&output).expect("parse auto-task show JSON")
    };
    assert_eq!(
        shown("show before sync")["enabled"],
        true,
        "settings still apply"
    );

    let doctor = orbit(&repo, home.path())
        .args(["doctor", "--json"])
        .output()
        .expect("run doctor");
    let rows: Value = serde_json::from_slice(&doctor.stdout).unwrap_or_else(|_| {
        panic!(
            "parse doctor JSON (status {:?}): {}",
            doctor.status,
            String::from_utf8_lossy(&doctor.stderr)
        )
    });
    let row = rows
        .as_array()
        .expect("doctor rows")
        .iter()
        .find(|row| row["check"] == "artifacts-auto-tasks")
        .expect("auto-task artifact row");
    assert!(
        !row.to_string().contains(demoted),
        "doctor must not report a kept demoted copy: {row}"
    );

    let sync = |what: &str| -> Value {
        let output = run(
            orbit(&repo, home.path()).args(["workspace", "sync", "--json"]),
            what,
        )
        .success()
        .get_output()
        .stdout
        .clone();
        serde_json::from_slice(&output).expect("parse sync JSON")
    };
    let report = sync("orbit workspace sync");
    let actions: Vec<&Value> = report["actions"]
        .as_array()
        .expect("actions")
        .iter()
        .filter(|action| action["kind"] == "auto_task" && action["name"] == demoted)
        .collect();
    assert!(
        actions.len() == 1
            && actions[0]["outcome"] == "migrated"
            && actions[0]["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("workspace-local")),
        "sync must release the copy and nothing else: {report}"
    );
    assert!(
        !report["warnings"].to_string().contains(demoted),
        "releasing a demoted copy is not a warning: {report}"
    );
    assert_eq!(
        read(&definition),
        body.as_bytes(),
        "sync keeps the copy's bytes"
    );
    let released: Value = serde_json::from_slice(&read(&manifest_path)).expect("reread manifest");
    assert!(
        released["assets"].get(demoted).is_none(),
        "the kept copy is no longer managed provenance: {released}"
    );
    let layered = shown("show after sync");
    assert_eq!(layered["enabled"], true, "sync keeps the operator settings");

    let repeat = sync("repeat orbit workspace sync");
    assert!(
        !repeat.to_string().contains(demoted),
        "a released copy is user-authored on the next sync: {repeat}"
    );
    assert_eq!(read(&definition), body.as_bytes());

    run(
        orbit(&repo, home.path()).args(["auto-task", "mint", demoted, "--json"]),
        "orbit auto-task mint",
    )
    .success();
}

/// `orbit doctor --root <workspace>` from outside the checkout judges
/// shipped auto-tasks against the registered base branch (`master` here),
/// not the unbound `[workflow] base_branch` default `main`.
fn doctor_with_explicit_root_outside_checkout_uses_registered_base_branch() {
    use orbit_common::security::release::sha256_hex;

    let home = tempdir().expect("home tempdir");
    let repo = home.path().join("workspace");
    git_repo::SeededRepo::new(&repo)
        .branch("master")
        .no_commit()
        .build();
    // The disposable root is both the host-global root and, through
    // `workspace init --root`, this workspace's orbit dir — the QA layout.
    let root = home.path().join("qa-root");
    std::fs::create_dir_all(&root).expect("create disposable root");
    let root_arg = root.to_string_lossy().into_owned();
    run(
        orbit(home.path(), home.path()).args([
            "init",
            "--non-interactive",
            "--machine-name",
            "qa",
            "--task-prefix",
            "QAZ",
            "--root",
            &root_arg,
        ]),
        "orbit init",
    )
    .success();
    run(
        orbit(&repo, home.path()).args([
            "--root",
            &root_arg,
            "workspace",
            "init",
            "--name",
            "doctor-root",
        ]),
        "orbit workspace init",
    )
    .success();
    let seeded = std::fs::read_to_string(root.join("auto_tasks/qa-sweep.yaml"))
        .expect("read seeded auto-task");
    assert!(
        seeded.contains("ref: master"),
        "seed must render the registered branch: {seeded}"
    );

    let doctor_row = |cwd: &Path| -> Value {
        let doctor = orbit(cwd, home.path())
            .args(["--root", &root_arg, "doctor", "--json"])
            .output()
            .expect("run doctor");
        let rows: Value = serde_json::from_slice(&doctor.stdout).unwrap_or_else(|_| {
            panic!(
                "parse doctor JSON (status {:?}): {}",
                doctor.status,
                String::from_utf8_lossy(&doctor.stderr)
            )
        });
        rows.as_array()
            .expect("doctor rows")
            .iter()
            .find(|row| row["check"] == "artifacts-auto-tasks")
            .expect("auto-task artifact row")
            .clone()
    };

    let outside = home.path().join("outside");
    std::fs::create_dir_all(&outside).expect("create outside directory");
    assert_eq!(
        doctor_row(&outside)["status"],
        "ok",
        "doctor outside the checkout must not report fresh auto-tasks stale"
    );
    assert_eq!(
        doctor_row(&repo)["status"],
        "ok",
        "doctor inside the checkout stays ok"
    );

    run(
        orbit(&repo, home.path()).args([
            "--root",
            &root_arg,
            "workspace",
            "sync",
            "--check",
            "--json",
        ]),
        "orbit workspace sync --check",
    )
    .success();

    // A file Orbit wrote whose bytes differ for a reason other than the
    // registered branch token is still stale.
    let stale_path = root.join("auto_tasks/qa-sweep.yaml");
    let stale_body = format!("{seeded}# older release\n");
    std::fs::write(&stale_path, &stale_body).expect("plant older-release auto-task");
    let manifest_path = root.join("auto_tasks/.orbit-managed-assets.json");
    let mut manifest: Value =
        serde_json::from_slice(&read(&manifest_path)).expect("parse auto-task manifest");
    manifest["assets"]["qa-sweep"] = Value::String(sha256_hex(stale_body.as_bytes()));
    std::fs::write(
        &manifest_path,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&manifest).expect("serialize manifest")
        ),
    )
    .expect("record the planted digest");
    let row = doctor_row(&outside);
    assert_eq!(row["status"], "warning", "{row}");
    assert!(
        row["message"]
            .as_str()
            .is_some_and(|message| message.contains("qa-sweep") && message.contains("stale")),
        "doctor must still report a genuinely stale auto-task: {row}"
    );
}

fn workspace_sync_creates_missing_defaults_preserves_operator_content_and_is_idempotent() {
    let home = tempdir().expect("home tempdir");
    let repo = home.path().join("workspace");
    git_repo::init(&repo);
    write_machine_identity(home.path());
    orbit(&repo, home.path())
        .args(["workspace", "init"])
        .assert()
        .success();

    // `workspace sync` reports each action's path as the process resolves it,
    // so fixtures compared against those paths have to resolve the same way.
    // A macOS temp dir arrives as `/var/...` and resolves to `/private/var/...`.
    let repo_root = std::fs::canonicalize(&repo).expect("canonical workspace root");
    let workspace_root = repo_root.join(".orbit");
    let auto_tasks = workspace_root.join("auto_tasks");
    let missing = auto_tasks.join("code-review.yaml");
    std::fs::remove_file(&missing).expect("remove a shipped auto-task");

    let locally_modified = auto_tasks.join("security-review.yaml");
    let local_body = format!(
        "{}# operator edit\n",
        std::fs::read_to_string(&locally_modified).expect("read managed auto-task")
    );
    std::fs::write(&locally_modified, &local_body).expect("edit managed auto-task");

    let collision = auto_tasks.join("qa-sweep.yaml");
    let collision_body = "operator-authored definition using a bundled file name\n";
    std::fs::write(&collision, collision_body).expect("write colliding auto-task");
    let manifest_path = auto_tasks.join(".orbit-managed-assets.json");
    let mut manifest: Value =
        serde_json::from_slice(&read(&manifest_path)).expect("parse manifest");
    manifest["assets"]
        .as_object_mut()
        .expect("assets object")
        .remove("qa-sweep");
    std::fs::write(
        &manifest_path,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&manifest).expect("serialize manifest")
        ),
    )
    .expect("remove collision provenance");

    let registry = home.path().join(".orbit/workspaces.json");
    let identity = workspace_root.join("config.yaml");
    let registry_before = read(&registry);
    let identity_before = read(&identity);
    let gitignore_before = read_optional(repo.join(".gitignore"));

    let check = orbit(&repo, home.path())
        .args(["workspace", "sync", "--check", "--json"])
        .assert()
        .code(3)
        .get_output()
        .stdout
        .clone();
    let checked: Value = serde_json::from_slice(&check).expect("parse check JSON");
    assert!(checked["check"].as_bool().expect("check flag"));
    assert!(
        checked["actions"]
            .as_array()
            .expect("actions")
            .iter()
            .any(|action| {
                action["outcome"] == "created"
                    && action["kind"] == "auto_task"
                    && action["path"]
                        .as_str()
                        .is_some_and(|path| path.ends_with("code-review.yaml"))
            })
    );
    assert!(
        !missing.exists(),
        "--check must not create the missing file"
    );
    assert_eq!(read(&registry), registry_before);
    assert_eq!(read(&identity), identity_before);
    assert_eq!(read_optional(repo.join(".gitignore")), gitignore_before);

    let applied = orbit(&repo, home.path())
        .args(["workspace", "sync", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let applied: Value = serde_json::from_slice(&applied).expect("parse apply JSON");
    let actions = applied["actions"].as_array().expect("actions");
    assert!(actions.iter().any(|action| {
        action["outcome"] == "preserved"
            && action["path"] == locally_modified.to_string_lossy().as_ref()
    }));
    assert!(actions.iter().any(|action| {
        action["outcome"] == "preserved" && action["path"] == collision.to_string_lossy().as_ref()
    }));
    assert!(
        missing.exists(),
        "apply creates the missing shipped definition"
    );
    assert_eq!(
        std::fs::read_to_string(&locally_modified).expect("read local edit"),
        local_body
    );
    assert_eq!(
        std::fs::read_to_string(&collision).expect("read collision"),
        collision_body
    );
    assert_eq!(read(&registry), registry_before);
    assert_eq!(read(&identity), identity_before);
    assert_eq!(read_optional(repo.join(".gitignore")), gitignore_before);

    let managed_after = read(&missing);
    orbit(&repo, home.path())
        .args(["workspace", "sync", "--check", "--json"])
        .assert()
        .success();
    assert_eq!(
        read(&missing),
        managed_after,
        "second run is byte-for-byte inert"
    );
}

/// A workspace definition that predates a bundled default of the same name
/// (Orbit's own `qa-full-sweep`, written before the generic default shipped)
/// is that workspace's override: sync and `orbit update` keep its bytes, never
/// record provenance that would let a later sync refresh it, never retire it,
/// and it stays the definition the workspace loads.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn a_predating_workspace_definition_overrides_a_new_default_across_sync_and_update() {
    let temp = tempdir().expect("fixture tempdir");
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(&home).expect("create home");
    git_repo::init(&repo);
    let mirror = temp.path().join("release-mirror");
    std::fs::create_dir_all(&mirror).expect("create release mirror");
    std::fs::write(mirror.join("latest-version.txt"), env!("CARGO_PKG_VERSION"))
        .expect("publish the running version");
    let command = |executable: Option<&Path>| {
        let mut command = match executable {
            Some(executable) => assert_cmd::Command::new(executable),
            None => cargo_bin_cmd!("orbit"),
        };
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(&repo)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("ORBIT_UPDATE_RELEASE_DIR", &mirror)
            .env_remove("ORBIT_HOME")
            .env_remove("ORBIT_ROOT")
            .env_remove("ORBIT_INSTALL_REPO")
            .env_remove("ORBIT_REGISTRY_ROOT")
            .env_remove("ORBIT_WORKSPACE");
        command.timeout(test_env::FIXTURE_STEP_DEADLINE);
        command
    };
    run(
        command(None).args([
            "init",
            "--non-interactive",
            "--machine-name",
            "override-machine",
            "--task-prefix",
            "OV",
        ]),
        "orbit init",
    )
    .success();
    run(
        command(None).args(["workspace", "init", "--name", "override"]),
        "orbit workspace init",
    )
    .success();

    let auto_tasks = std::fs::canonicalize(&repo)
        .expect("canonical workspace root")
        .join(".orbit/auto_tasks");
    let definition = auto_tasks.join("qa-full-sweep.yaml");
    let manifest_path = auto_tasks.join(".orbit-managed-assets.json");
    // The previous release's manifest never recorded the name.
    let mut manifest: Value =
        serde_json::from_slice(&read(&manifest_path)).expect("parse manifest");
    manifest["assets"]
        .as_object_mut()
        .expect("assets object")
        .remove("qa-full-sweep")
        .expect("init seeds the bundled qa-full-sweep");
    std::fs::write(
        &manifest_path,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&manifest).expect("serialize manifest")
        ),
    )
    .expect("write the previous release's manifest");
    let workspace_body = "schemaVersion: 1
name: qa-full-sweep
description: Intentional full pre-release end-to-end sign-off for this workspace
enabled: false
schedule:
  cron: 0 3 * * 0
template:
  title: Perform complete pre-release QA sign-off
  description: |
    Run this repository's own full sweep harness and attach its report.
  acceptance_criteria:
  - Every inventory scenario has a recorded outcome in the attached report.
  task_type: chore
  tags:
  - qa-full-sweep
  - no-diff-expected
  priority: high
  complexity: hard
  crew: opus
  status: backlog
dedupe: skip_if_open
created_by: codex
created_at: 2026-09-10T07:20:00Z
updated_by: human:operator
updated_at: 2026-09-19T06:45:34.930746394+00:00
";
    std::fs::write(&definition, workspace_body).expect("write the workspace definition");

    let assert_override_is_active = |when: &str| {
        assert_eq!(
            std::fs::read_to_string(&definition).expect("read the workspace definition"),
            workspace_body,
            "{when} must keep the workspace definition byte for byte"
        );
        let manifest: Value =
            serde_json::from_slice(&read(&manifest_path)).expect("parse manifest");
        assert!(
            manifest["assets"].get("qa-full-sweep").is_none(),
            "{when} must not record provenance a later sync could refresh: {manifest}"
        );
        assert!(
            !repo
                .join(".orbit/.retired-managed/auto_tasks/qa-full-sweep.yaml")
                .exists(),
            "{when} must not retire the workspace definition"
        );
        let shown: Value = serde_json::from_slice(
            &run(
                command(None).args(["auto-task", "show", "qa-full-sweep", "--json"]),
                "orbit auto-task show qa-full-sweep",
            )
            .success()
            .get_output()
            .stdout,
        )
        .expect("parse auto-task show");
        assert_eq!(
            shown["template"]["title"], "Perform complete pre-release QA sign-off",
            "after {when} the workspace definition is the active one: {shown}"
        );
        assert_eq!(shown["template"]["crew"], "opus", "{shown}");
        assert_eq!(shown["layering"]["body"], "forked", "{shown}");
    };

    let synced: Value = serde_json::from_slice(
        &run(
            command(None).args(["workspace", "sync", "--json"]),
            "orbit workspace sync",
        )
        .success()
        .get_output()
        .stdout,
    )
    .expect("parse sync JSON");
    assert!(
        synced["actions"]
            .as_array()
            .expect("actions")
            .iter()
            .any(|action| {
                action["outcome"] == "preserved"
                    && action["path"] == definition.to_string_lossy().as_ref()
            }),
        "sync reports the workspace definition preserved: {synced}"
    );
    assert_override_is_active("workspace sync");

    let installed = temp.path().join("managed-bin/orbit");
    std::fs::create_dir_all(installed.parent().expect("install directory"))
        .expect("create managed install directory");
    std::fs::copy(env!("CARGO_BIN_EXE_orbit"), &installed).expect("install the tested binary");
    let mut update = command(Some(&installed));
    update
        .env(
            "ORBIT_INSTALL_DIR",
            installed.parent().expect("install directory"),
        )
        .args(["update", "--json"]);
    let started = std::time::Instant::now();
    #[cfg(target_os = "linux")]
    let output = orbit_common::test_process::retry_executable_busy(|| update.output());
    #[cfg(not(target_os = "linux"))]
    let output = update.output();
    let output = output.expect("run orbit update");
    test_env::assert_step_finished("orbit update", started.elapsed(), &output.status);
    assert!(
        output.status.success(),
        "update failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("parse update report");
    assert!(
        report["steps"]
            .as_array()
            .expect("update steps")
            .iter()
            .any(|step| { step["command"] == "workspace sync" && step["status"] == "succeeded" }),
        "update converges the workspace: {report}"
    );
    assert_override_is_active("orbit update");
}

fn workspace_sync_outside_registered_workspace_fails_before_writing() {
    let parent = tempdir().expect("parent tempdir");
    let home = parent.path().join("home");
    let repo = home.join("outside-workspace");
    let uninitialized_root = home.join("uninitialized-root");
    git_repo::init(parent.path());
    git_repo::init(&repo);
    std::fs::create_dir_all(&uninitialized_root).expect("create uninitialized root");
    write_machine_identity(&home);
    orbit(parent.path(), &home)
        .args(["workspace", "init", "--name", "initialized-parent"])
        .assert()
        .success();
    let parent_state = read(parent.path().join(".orbit/config.yaml"));
    let before: Vec<_> = std::fs::read_dir(&repo).expect("read empty repo").collect();
    orbit(&repo, &home)
        .args([
            "workspace",
            "sync",
            "--root",
            uninitialized_root.to_str().expect("utf8 root"),
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("orbit workspace init"));
    let after: Vec<_> = std::fs::read_dir(&repo)
        .expect("reread empty repo")
        .collect();
    assert_eq!(after.len(), before.len());
    assert!(!repo.join(".orbit").exists());
    assert_eq!(read(parent.path().join(".orbit/config.yaml")), parent_state);
}

/// Exact shipped jobs whose manifest cannot be written: both the JSON report
/// and the human summary name the skipped provenance write, and neither
/// claims the catalog converged or its provenance was recorded.
#[cfg(unix)]
fn workspace_sync_reports_a_denied_manifest_write_without_claiming_convergence() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempdir().expect("home tempdir");
    let repo = home.path().join("workspace");
    git_repo::init(&repo);
    write_machine_identity(home.path());
    orbit(&repo, home.path())
        .args(["workspace", "init"])
        .assert()
        .success();
    let jobs = home.path().join(".orbit/resources/jobs");
    let manifest = jobs.join(".orbit-managed-assets.json");
    std::fs::remove_file(&manifest).expect("drop the job manifest");

    std::fs::set_permissions(&jobs, std::fs::Permissions::from_mode(0o555))
        .expect("make the job catalog read-only");
    let json = orbit(&repo, home.path())
        .args(["workspace", "sync", "--json"])
        .output()
        .expect("run JSON sync");
    let human = orbit(&repo, home.path())
        .args(["workspace", "sync"])
        .output()
        .expect("run human sync");
    std::fs::set_permissions(&jobs, std::fs::Permissions::from_mode(0o755))
        .expect("restore job catalog permissions");

    assert!(json.status.success(), "{json:?}");
    assert!(!manifest.exists(), "the denied write left no manifest");
    let report: Value = serde_json::from_slice(&json.stdout).expect("parse sync JSON");
    assert!(
        report["warnings"]
            .as_array()
            .expect("warnings array")
            .iter()
            .any(|warning| warning.as_str().is_some_and(|warning| {
                warning.contains("could not write managed job asset manifest")
            })),
        "{report}"
    );
    let migrated: Vec<_> = report["actions"]
        .as_array()
        .expect("actions")
        .iter()
        .filter(|action| action["kind"] == "job" && action["outcome"] == "migrated")
        .collect();
    assert!(!migrated.is_empty(), "{report}");
    for action in migrated {
        assert!(
            action["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("not recorded")),
            "{action}"
        );
    }

    assert!(human.status.success(), "{human:?}");
    let stdout = String::from_utf8(human.stdout).expect("utf8 human output");
    assert!(
        stdout.contains("warning: could not write managed job asset manifest"),
        "{stdout}"
    );
    assert!(stdout.contains("not fully converged"), "{stdout}");
    assert!(!stdout.contains("managed artifacts converged"), "{stdout}");
    assert!(!stdout.contains("already converged"), "{stdout}");
}

/// [ORB-10726, ORB-12718] `workspace init` replaces a legacy bare `.orbit`
/// ignore line, and lines retired from older managed blocks, with one ignore
/// of the whole `.orbit/` directory while keeping the operator's own lines. A
/// forced re-init then leaves every checkout file byte-identical.
fn workspace_init_migrates_legacy_gitignore_and_reinit_is_byte_idempotent() {
    let home = tempdir().expect("home tempdir");
    let repo = home.path().join("workspace");
    git_repo::init(&repo);
    write_machine_identity(home.path());
    let gitignore = repo.join(".gitignore");
    std::fs::write(
        &gitignore,
        "target/\n/.orbit/\n.orbit/*\n!.orbit/config.toml\n",
    )
    .expect("write legacy .gitignore");

    orbit(&repo, home.path())
        .args(["workspace", "init", "--name", "gitignore-migration"])
        .assert()
        .success();

    let migrated = std::fs::read_to_string(&gitignore).expect("read migrated .gitignore");
    let lines = migrated.lines().collect::<Vec<_>>();
    assert_eq!(
        lines.first(),
        Some(&"target/"),
        "operator lines keep their place: {migrated}"
    );
    for legacy in ["/.orbit/", ".orbit/*", "!.orbit/config.toml"] {
        assert!(
            !lines.contains(&legacy),
            "legacy line `{legacy}` must be replaced: {migrated}"
        );
    }
    assert_eq!(
        lines.iter().filter(|line| **line == ".orbit/").count(),
        1,
        "exactly one `.orbit/` ignore: {migrated}"
    );
    for path in [".orbit/config.toml", ".orbit/config.yaml"] {
        let ignored = git_repo::command()
            .args(["check-ignore", "--quiet", path])
            .current_dir(&repo)
            .status()
            .expect("run git check-ignore");
        assert!(ignored.success(), "{path} must be ignored: {migrated}");
    }

    let before = checkout_files(&repo);
    assert!(
        before.contains_key(Path::new(".gitignore")) && before.len() > 1,
        "the snapshot covers the checkout's managed files: {:?}",
        before.keys().collect::<Vec<_>>()
    );
    orbit(&repo, home.path())
        .args([
            "workspace",
            "init",
            "--name",
            "gitignore-migration",
            "--force",
        ])
        .assert()
        .success();
    let after = checkout_files(&repo);
    let changed = before
        .keys()
        .chain(after.keys())
        .filter(|path| before.get(*path) != after.get(*path))
        .collect::<std::collections::BTreeSet<_>>();
    assert!(
        changed.is_empty(),
        "re-init must leave every checkout file byte-identical; changed: {changed:?}"
    );
}

/// Delivery creates its worktrees under `<checkout>/.orbit/state/worktrees/`
/// even when `--root` keeps Orbit's data directory outside the checkout. If
/// the checkout does not ignore `.orbit/`, each worktree is an untracked
/// nested checkout that the primary-checkout Git snapshot cannot hash, and the
/// first local ship fails in its implement step. `workspace init` must ignore
/// it, and `workspace sync` must restore the ignore for an existing checkout.
fn relocated_root_checkout_ignores_its_delivery_worktrees() {
    let home = tempdir().expect("home tempdir");
    let repo = home.path().join("workspace");
    git_repo::init(&repo);
    git(
        &repo,
        &["commit", "--quiet", "--allow-empty", "-m", "initial"],
    );
    let root = home.path().join("relocated-orbit-root");
    std::fs::create_dir_all(&root).expect("create relocated root");
    std::fs::write(
        root.join("config.toml"),
        "[machine]\nid = \"hm_relocated_root\"\nname = \"relocated\"\ntask_prefix = \"TST\"\n",
    )
    .expect("write machine identity");
    let root_arg = root.to_str().expect("utf-8 root");

    orbit(&repo, home.path())
        .args([
            "--root",
            root_arg,
            "workspace",
            "init",
            "--ship-mode",
            "local",
        ])
        .assert()
        .success();
    git(
        &repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            ".orbit/state/worktrees/orbit-delivery",
        ],
    );
    assert_snapshot_omits_orbit_dir(&repo, "after workspace init");

    std::fs::remove_file(repo.join(".gitignore")).expect("drop the managed ignore");
    orbit(&repo, home.path())
        .args(["--root", root_arg, "workspace", "sync"])
        .assert()
        .success();
    assert_snapshot_omits_orbit_dir(&repo, "after workspace sync");
}

/// The untracked set the primary-checkout snapshot reads must not reach into
/// `.orbit/`, where Orbit keeps its own nested delivery worktrees.
fn assert_snapshot_omits_orbit_dir(repo: &Path, when: &str) {
    let output = git_repo::command()
        .args(["status", "--porcelain=v2", "--untracked-files=all"])
        .current_dir(repo)
        .output()
        .expect("run git status");
    assert!(output.status.success(), "git status failed {when}");
    let status = String::from_utf8_lossy(&output.stdout);
    assert!(
        !status.lines().any(|line| line.contains(".orbit/")),
        "the checkout's .orbit/ must be ignored {when}:\n{status}"
    );
}

fn git(repo: &Path, args: &[&str]) {
    let output = git_repo::command()
        .args([
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.com",
        ])
        .args(args)
        .current_dir(repo)
        .output()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// [ORB-12107] Without `--force`, `workspace init` refuses a second name for
/// an initialized checkout and an existing name for a second checkout. Neither
/// refusal writes the registry or a checkout identity.
fn workspace_init_refuses_checkout_and_name_collisions_without_writing() {
    let home = tempdir().expect("home tempdir");
    let first = home.path().join("first");
    let second = home.path().join("second");
    for repo in [&first, &second] {
        git_repo::init(repo);
    }
    write_machine_identity(home.path());
    orbit(&first, home.path())
        .args(["workspace", "init", "--name", "shared-name"])
        .assert()
        .success();

    let registry = home.path().join(".orbit/workspaces.json");
    let identity = first.join(".orbit/config.yaml");
    let registry_before = read(&registry);
    let identity_before = read(&identity);

    orbit(&first, home.path())
        .args(["workspace", "init", "--name", "another-name"])
        .assert()
        .failure();
    assert_eq!(
        read(&registry),
        registry_before,
        "a renamed checkout collision must preserve the registry"
    );
    assert_eq!(
        read(&identity),
        identity_before,
        "a renamed checkout collision must preserve its identity"
    );

    orbit(&second, home.path())
        .args(["workspace", "init", "--name", "shared-name"])
        .assert()
        .failure();
    assert_eq!(
        read(&registry),
        registry_before,
        "a durable-name collision must preserve the registry"
    );
    assert!(
        !second.join(".orbit").exists(),
        "a durable-name collision must not initialize the second checkout"
    );
}

fn selected_workspace_sync_uses_only_the_named_checkout() {
    let home = tempdir().expect("home");
    let first = home.path().join("first");
    let second = home.path().join("second");
    for (repo, name) in [(&first, "first"), (&second, "second")] {
        git_repo::init(repo);
        write_machine_identity(home.path());
        orbit(repo, home.path())
            .args(["workspace", "init", "--name", name])
            .assert()
            .success();
    }
    let missing = second.join(".orbit/auto_tasks/code-review.yaml");
    std::fs::remove_file(&missing).expect("create pending change");
    let second_root = std::fs::canonicalize(&second).expect("canonical second checkout");
    let first_before = checkout_files(&first);
    let second_before = checkout_files(&second);
    for cwd in [&first, &home.path().to_path_buf()] {
        let output = orbit(cwd, home.path())
            .args([
                "--workspace",
                "second",
                "workspace",
                "sync",
                "--check",
                "--json",
            ])
            .assert()
            .code(3)
            .get_output()
            .stdout
            .clone();
        let report: Value = serde_json::from_slice(&output).expect("report");
        let local: Vec<_> = report["actions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|action| action["scope"] == "workspace_local")
            .collect();
        assert!(!local.is_empty(), "{report}");
        for action in local {
            assert!(
                Path::new(action["path"].as_str().unwrap()).starts_with(&second_root),
                "{action}"
            );
        }
    }
    assert_eq!(checkout_files(&second), second_before);
    orbit(&first, home.path())
        .args(["--workspace", "second", "workspace", "sync"])
        .assert()
        .success();
    assert!(missing.exists());
    assert_eq!(checkout_files(&first), first_before);
    orbit(&first, home.path())
        .args(["--workspace", "second", "workspace", "sync", "--all"])
        .assert()
        .failure();

    let registry_path = home.path().join(".orbit/workspaces.json");
    let mut registry: Value = serde_json::from_slice(&read(&registry_path)).unwrap();
    let second_id = registry["workspaces"]
        .as_array()
        .unwrap()
        .iter()
        .find(|workspace| workspace["name"] == "second")
        .unwrap()["id"]
        .clone();
    registry["checkouts"]
        .as_array_mut()
        .unwrap()
        .retain(|checkout| checkout["workspace_id"] != second_id);
    std::fs::write(
        &registry_path,
        serde_json::to_vec_pretty(&registry).unwrap(),
    )
    .unwrap();
    let first_before = checkout_files(&first);
    let second_before = checkout_files(&second);
    let registry_before = read(&registry_path);
    for selector in ["missing-workspace", "second"] {
        for check in [true, false] {
            let mut cmd = orbit(&first, home.path());
            cmd.args(["--workspace", selector, "workspace", "sync"]);
            if check {
                cmd.arg("--check");
            }
            cmd.assert()
                .failure()
                .stderr(predicates::str::contains(selector));
        }
    }
    assert_eq!(checkout_files(&first), first_before);
    assert_eq!(checkout_files(&second), second_before);
    assert_eq!(read(&registry_path), registry_before);
}

#[test]
fn workspace_sync_selected_checkout_refuses_an_uninitialized_data_directory() {
    let home = tempdir().expect("home");
    let first = home.path().join("first");
    let second = home.path().join("second");
    for (repo, name) in [(&first, "first"), (&second, "second")] {
        git_repo::init(repo);
        write_machine_identity(home.path());
        orbit(repo, home.path())
            .args(["workspace", "init", "--name", name])
            .assert()
            .success();
    }
    // The registered checkout's data directory is gone, and a stray write has
    // recreated only a `state` directory: no config marks it initialized.
    std::fs::remove_dir_all(second.join(".orbit")).expect("remove data directory");
    std::fs::create_dir_all(second.join(".orbit/state")).expect("stray state directory");
    let first_before = checkout_files(&first);
    let second_before = checkout_files(&second);
    for check in [true, false] {
        let mut command = orbit(&first, home.path());
        command.args(["--workspace", "second", "workspace", "sync"]);
        if check {
            command.arg("--check");
        }
        command
            .assert()
            .failure()
            .stderr(predicates::str::contains("second"));
        assert_eq!(checkout_files(&second), second_before, "check={check}");
        assert!(
            !second.join(".orbit/auto_tasks").exists(),
            "sync must not bootstrap a data directory (check={check})"
        );
    }
    assert_eq!(checkout_files(&first), first_before);
}

#[test]
fn workspace_sync_selected_checkout_hint_reruns_the_selected_workspace() {
    let home = tempdir().expect("home");
    let first = home.path().join("first");
    let second = home.path().join("second");
    for (repo, name) in [(&first, "first"), (&second, "second")] {
        git_repo::init(repo);
        write_machine_identity(home.path());
        orbit(repo, home.path())
            .args(["workspace", "init", "--name", name])
            .assert()
            .success();
    }
    std::fs::remove_file(second.join(".orbit/auto_tasks/code-review.yaml"))
        .expect("create pending change");
    // Run from the other checkout, so a bare rerun would target the wrong one.
    let output = orbit(&first, home.path())
        .args(["--workspace", "second", "workspace", "sync", "--check"])
        .assert()
        .code(3)
        .get_output()
        .stdout
        .clone();
    let report = String::from_utf8(output).expect("utf-8 report");
    assert!(
        report.contains("orbit --workspace second workspace sync"),
        "the rerun hint must keep the selector: {report}"
    );
}

/// Every file in a checkout, outside `.git` and the runtime's own
/// `.orbit/state`, mapped to its bytes.
fn checkout_files(repo: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut files = std::collections::BTreeMap::new();
    let mut pending = vec![repo.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).expect("read checkout directory") {
            let path = entry.expect("checkout entry").path();
            let relative = path
                .strip_prefix(repo)
                .expect("inside checkout")
                .to_path_buf();
            if relative == Path::new(".git") || relative == Path::new(".orbit/state") {
                continue;
            }
            if path.is_dir() {
                pending.push(path);
            } else {
                files.insert(relative, read(&path));
            }
        }
    }
    files
}

#[test]
fn workspace_sync_contracts_0() {
    for (name, check) in [
        (
            "workspace_sync_upgrades_previous_release_automation_with_provenance_intact",
            workspace_sync_upgrades_previous_release_automation_with_provenance_intact as fn(),
        ),
        (
            "retired_delivery_qa_is_absent_after_init_and_a_modified_copy_is_kept",
            retired_delivery_qa_is_absent_after_init_and_a_modified_copy_is_kept as fn(),
        ),
        (
            "demoted_default_copy_is_kept_as_a_workspace_local_definition",
            demoted_default_copy_is_kept_as_a_workspace_local_definition as fn(),
        ),
        (
            "doctor_with_explicit_root_outside_checkout_uses_registered_base_branch",
            doctor_with_explicit_root_outside_checkout_uses_registered_base_branch as fn(),
        ),
        (
            "workspace_sync_creates_missing_defaults_preserves_operator_content_and_is_idempotent",
            workspace_sync_creates_missing_defaults_preserves_operator_content_and_is_idempotent
                as fn(),
        ),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        (
            "a_predating_workspace_definition_overrides_a_new_default_across_sync_and_update",
            a_predating_workspace_definition_overrides_a_new_default_across_sync_and_update
                as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
    }
}

#[test]
fn workspace_sync_contracts_1() {
    for (name, check) in [
        (
            "workspace_sync_outside_registered_workspace_fails_before_writing",
            workspace_sync_outside_registered_workspace_fails_before_writing as fn(),
        ),
        #[cfg(unix)]
        (
            "workspace_sync_reports_a_denied_manifest_write_without_claiming_convergence",
            workspace_sync_reports_a_denied_manifest_write_without_claiming_convergence as fn(),
        ),
        (
            "workspace_init_migrates_legacy_gitignore_and_reinit_is_byte_idempotent",
            workspace_init_migrates_legacy_gitignore_and_reinit_is_byte_idempotent as fn(),
        ),
        (
            "relocated_root_checkout_ignores_its_delivery_worktrees",
            relocated_root_checkout_ignores_its_delivery_worktrees as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
    }
}

#[test]
fn workspace_sync_contracts_2() {
    tracing::info!(
        case = "workspace_init_refuses_checkout_and_name_collisions_without_writing",
        "CLI contract row"
    );
    workspace_init_refuses_checkout_and_name_collisions_without_writing();
}

#[test]
fn workspace_sync_selected_checkout() {
    selected_workspace_sync_uses_only_the_named_checkout();
}
