//! Forced init must validate its replacement identity before deleting the root.

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::security::release::sha256_hex;
use orbit_common::{Env, OrbitError, test_env};
use orbit_core::app::workspace::{InitOptions, init_global_tx, init_workspace_at_root};
use orbit_registry::load_machine_identity;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;
use tempfile::{TempDir, tempdir};

struct Fixture {
    _temp: TempDir,
    home: PathBuf,
    work: PathBuf,
}

impl Fixture {
    fn initialized() -> Self {
        let fixture = Self::empty();
        crate::git_repo::seal_lookup_boundary(&fixture.work);
        fixture.initial_init();
        fixture
    }

    fn empty() -> Self {
        let temp = tempdir().expect("fixture tempdir");
        let home = temp.path().join("home");
        let work = temp.path().join("work");
        let fixture = Self {
            _temp: temp,
            home,
            work,
        };
        fs::create_dir_all(&fixture.home).expect("fixture home");
        fs::create_dir_all(&fixture.work).expect("fixture work");
        fixture
    }

    fn initial_init(&self) {
        let fixture = self;
        let output = fixture.run(&[
            "--non-interactive",
            "--machine-name",
            "original-host",
            "--task-prefix",
            "QA",
        ]);
        assert!(output.status.success(), "initial init: {output:?}");
    }

    fn root(&self) -> PathBuf {
        self.home.join(".orbit")
    }

    fn run(&self, flags: &[&str]) -> Output {
        self.run_command(&[&["init"], flags].concat())
    }

    fn run_command(&self, args: &[&str]) -> Output {
        let mut command = cargo_bin_cmd!("orbit");
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(&self.work)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("ORBIT_SKIP_HOST_PREREQUISITES", "1")
            .env("PATH", self.work.join("empty-path"))
            .env_remove("RUST_LOG")
            .args(args)
            .output()
            .expect("run orbit")
    }
}

fn force_refuses_missing_or_invalid_identity_flags_before_deleting_the_root() {
    let fixture = Fixture::initialized();
    let root = fixture.root();
    let config_path = root.join("config.toml");
    let before_config = fs::read(&config_path).expect("original config");
    let before_identity = load_machine_identity(&root).expect("valid original identity");
    let sentinel = root.join("state/operator-data");
    fs::create_dir_all(sentinel.parent().expect("state directory")).expect("state directory");
    fs::write(&sentinel, b"preserve existing state").expect("operator state");

    // `--wipe-all` without `--confirm` must refuse non-interactively.
    let no_confirm = fixture.run(&[
        "--wipe-all",
        "--non-interactive",
        "--machine-name",
        "replacement",
        "--task-prefix",
        "ZZ",
    ]);
    assert!(
        !no_confirm.status.success(),
        "wipe-all without --confirm must refuse: {no_confirm:?}"
    );
    assert!(
        String::from_utf8_lossy(&no_confirm.stderr).contains("--confirm"),
        "refusal must mention --confirm: {no_confirm:?}"
    );
    // `--confirm` without `--wipe-all` must also refuse.
    let confirm_only = fixture.run(&["--confirm", "--non-interactive"]);
    assert!(
        !confirm_only.status.success(),
        "--confirm without --wipe-all must refuse: {confirm_only:?}"
    );

    // `--wipe-all` without `--confirm` must refuse even when root is absent.
    let empty_fixture = Fixture::empty();
    let absent_no_confirm = empty_fixture.run(&[
        "--wipe-all",
        "--machine-name",
        "replacement",
        "--task-prefix",
        "ZZ",
    ]);
    assert!(
        !absent_no_confirm.status.success(),
        "wipe-all without --confirm must refuse on absent root: {absent_no_confirm:?}"
    );
    assert!(
        String::from_utf8_lossy(&absent_no_confirm.stderr).contains("--confirm"),
        "absent-root refusal must mention --confirm: {absent_no_confirm:?}"
    );
    assert!(
        !empty_fixture.root().exists(),
        "refused wipe-all must leave absent root uncreated (no .generation* or Orbit state)"
    );

    // `--wipe-all --confirm` without `--non-interactive` and without identity
    // flags must refuse upfront with zero stdin read (naming the flags).
    let missing_flags_no_stdin = fixture.run(&["--wipe-all", "--confirm"]);
    assert!(
        !missing_flags_no_stdin.status.success(),
        "wipe-all without identity flags must refuse: {missing_flags_no_stdin:?}"
    );
    let missing_stderr = String::from_utf8_lossy(&missing_flags_no_stdin.stderr);
    assert!(
        missing_stderr.contains("--machine-name and --task-prefix"),
        "refusal must require --machine-name and --task-prefix: {missing_stderr}"
    );
    assert_eq!(
        load_machine_identity(&root).expect("identity survives missing-flag refusal"),
        before_identity
    );
    assert_eq!(
        fs::read(&sentinel).expect("operator state survives missing-flag refusal"),
        b"preserve existing state"
    );

    let cases: &[(&[&str], &str)] = &[
        (&[], "--machine-name and --task-prefix"),
        (&["--machine-name", "replacement"], "--task-prefix <PREFIX>"),
        (&["--task-prefix", "QA"], "--machine-name and --task-prefix"),
        (
            &["--machine-name", " ", "--task-prefix", "QA"],
            "machine name must not be empty",
        ),
        (
            &["--machine-name", "invalid/name", "--task-prefix", "QA"],
            "machine_name",
        ),
        (
            &["--machine-name", "replacement", "--task-prefix", "q"],
            "task prefix must be 2-5 uppercase ASCII letters",
        ),
    ];
    for (flags, cause) in cases {
        let mut reset_flags = vec!["--wipe-all", "--confirm", "--non-interactive"];
        reset_flags.extend_from_slice(flags);
        let output = fixture.run(&reset_flags);
        assert!(!output.status.success(), "reset must refuse: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(cause), "expected {cause:?}: {stderr}");
        assert_eq!(
            fs::read(&config_path).expect("config survives refusal"),
            before_config,
            "a rejected wipe-all init must not replace config.toml"
        );
        assert_eq!(
            load_machine_identity(&root).expect("identity survives refusal"),
            before_identity,
            "a rejected wipe-all init must preserve the valid machine identity"
        );
        assert_eq!(
            fs::read(&sentinel).expect("operator state survives refusal"),
            b"preserve existing state",
            "a rejected wipe-all init must not delete existing state"
        );
    }
}

fn force_with_wipe_all_is_refused_before_touching_the_root() {
    let identity_flags = ["--machine-name", "replacement", "--task-prefix", "ZZ"];
    let fixture = Fixture::initialized();
    let root = fixture.root();
    let config_path = root.join("config.toml");
    let before_config = fs::read(&config_path).expect("original config");
    let sentinel = root.join("operator-data");
    fs::write(&sentinel, b"keep").expect("operator state");
    let absent = Fixture::empty();

    for resets in [
        &["--force", "--wipe-all"][..],
        &["--force", "--wipe-all", "--confirm"][..],
    ] {
        let flags = [resets, &identity_flags[..]].concat();
        for target in [&fixture, &absent] {
            let output = target.run(&flags);
            assert!(!output.status.success(), "{flags:?}: {output:?}");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains("invalid input: `--force` cannot be combined with `--wipe-all`"),
                "refusal must name both flags: {stderr}"
            );
        }
    }

    // The library entry points refuse the same pair for callers that skip the
    // CLI, on a live root and without creating an absent one.
    let env = Env::capture();
    let options = |global_only| InitOptions {
        force: true,
        wipe_all: true,
        global_only,
        global_root_override: Some(absent.root()),
        ..Default::default()
    };
    for target in [&root, &absent.root()] {
        let refusals = [
            init_global_tx(&env, Some(target), options(true)).err(),
            init_workspace_at_root(&env, target, options(true)).err(),
            init_workspace_at_root(&env, target, options(false)).err(),
        ];
        for refusal in refusals {
            assert!(
                matches!(&refusal, Some(OrbitError::InvalidInput(message))
                    if message.contains("`force` and `wipe_all`")),
                "expected InvalidInput naming both options: {refusal:?}"
            );
        }
    }

    assert_eq!(fs::read(&config_path).expect("config kept"), before_config);
    assert_eq!(fs::read(&sentinel).expect("operator state kept"), b"keep");
    assert!(
        !absent.root().exists(),
        "a refusal must not create the root"
    );
}

fn force_resets_defaults_while_preserving_bin_tasks_hosts_workspaces_and_identity() {
    let fixture = Fixture::initialized();
    let root = fixture.root();
    let before = load_machine_identity(&root).expect("original identity");
    let bin_file = root.join("bin/orbit-sentinel");
    let hosts_file = root.join("hosts.toml");
    let workspaces_file = root.join("workspaces.json");
    let tasks_file = root.join("tasks/sentinel.db");
    for (path, bytes) in [
        (&bin_file, b"binary".as_slice()),
        (&hosts_file, b"hosts".as_slice()),
        (&workspaces_file, b"workspaces".as_slice()),
        (&tasks_file, b"tasks".as_slice()),
    ] {
        fs::create_dir_all(path.parent().expect("parent")).expect("parent dir");
        fs::write(path, bytes).expect("sentinel");
    }

    let policy_path = root.join("resources/policies/default.yaml");
    let mut policy = fs::read_to_string(&policy_path).expect("read policy");
    policy.push_str("\n# operator-custom-marker\n");
    fs::write(&policy_path, policy).expect("write customized policy");

    let output = fixture.run(&["--force", "--non-interactive"]);
    assert!(output.status.success(), "defaults reset: {output:?}");
    assert_eq!(
        load_machine_identity(&root).expect("preserved identity"),
        before
    );
    assert_eq!(fs::read(&bin_file).expect("bin survives"), b"binary");
    assert_eq!(fs::read(&hosts_file).expect("hosts survive"), b"hosts");
    assert_eq!(
        fs::read(&workspaces_file).expect("workspaces survive"),
        b"workspaces"
    );
    assert_eq!(fs::read(&tasks_file).expect("tasks survive"), b"tasks");
    let reset_policy = fs::read_to_string(&policy_path).expect("reset policy");
    assert!(
        !reset_policy.contains("# operator-custom-marker"),
        "defaults reset must replace customized default policy"
    );
    assert!(root.join("resources/executors").is_dir());
}

/// Every path under `root` with its bytes, a symlink's target standing in for
/// its bytes. Directories map to `None`.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut entries = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).expect("read snapshot directory") {
            let path = entry.expect("snapshot entry").path();
            let file_type = fs::symlink_metadata(&path).expect("metadata").file_type();
            let bytes = if file_type.is_symlink() {
                let target = fs::read_link(&path).expect("link target");
                Some(target.to_string_lossy().into_owned().into_bytes())
            } else if file_type.is_dir() {
                pending.push(path.clone());
                None
            } else {
                Some(fs::read(&path).expect("read snapshot file"))
            };
            entries.insert(path, bytes);
        }
    }
    entries
}

/// Plant a job an earlier release shipped: recorded in the managed-asset
/// manifest under the digest of `recorded`, holding `content`.
fn plant_retired_job(root: &Path, name: &str, recorded: &str, content: &str) {
    let jobs = root.join("resources/jobs");
    let manifest_path = jobs.join(".orbit-managed-assets.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest_path).expect("job manifest"))
            .expect("parse job manifest");
    manifest["assets"][name] = sha256_hex(recorded.as_bytes()).into();
    fs::write(&manifest_path, manifest.to_string()).expect("write job manifest");
    fs::write(jobs.join(format!("{name}.yaml")), content).expect("write retired job");
}

fn force_keeps_operator_added_definitions_and_restores_shipped_ones() {
    let fixture = Fixture::initialized();
    let root = fixture.root();
    let first_yaml = |dir: &str| {
        let mut files: Vec<_> = fs::read_dir(root.join(dir))
            .expect("shipped catalog")
            .map(|entry| entry.expect("catalog entry").path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "yaml"))
            .collect();
        files.sort();
        files.swap_remove(0)
    };
    let customized = [
        root.join("skills/orbit/SKILL.md"),
        first_yaml("resources/activities"),
        first_yaml("resources/jobs"),
        root.join("resources/executors/claude.yaml"),
        root.join("resources/policies/default.yaml"),
    ];
    let pristine = customized
        .each_ref()
        .map(|path| fs::read(path).expect("shipped content"));

    // Invalid YAML on purpose: the reset must not parse or rewrite these.
    let added = [
        "skills/my-skill/SKILL.md",
        "skills/orbit/references/my-notes.md",
        "resources/activities/mine.yaml",
        "resources/jobs/my-job.yaml.probe",
        "resources/jobs/nested/my-job.yaml",
        "resources/executors/mine.yaml",
        "resources/policies/mine.yaml",
    ]
    .map(|path| root.join(path));
    for (index, path) in added.iter().enumerate() {
        fs::create_dir_all(path.parent().expect("parent")).expect("operator directory");
        fs::write(path, format!("operator: [{index}\r\n")).expect("operator file");
    }
    #[cfg(unix)]
    let linked_skill = {
        let link = root.join("skills/linked-skill");
        std::os::unix::fs::symlink("my-skill", &link).expect("operator skill link");
        link
    };
    for path in &customized {
        let mut content = fs::read(path).expect("shipped content");
        content.extend_from_slice(b"\n# operator-custom-marker\n");
        fs::write(path, content).expect("customize shipped file");
    }
    plant_retired_job(&root, "retired-clean", "shipped\n", "shipped\n");
    plant_retired_job(&root, "retired-edited", "shipped\n", "edited\n");

    // A file where the client skill links belong fails the reset after every
    // default was already swapped in, so the whole swap must roll back.
    let claude_dir = fixture.home.join(".claude");
    let claude_aside = fixture.home.join("claude-aside");
    fs::rename(&claude_dir, &claude_aside).expect("move client directory aside");
    fs::write(&claude_dir, b"not a directory").expect("block skill links");
    let before = snapshot(&root);
    let failed = fixture.run(&["--force", "--non-interactive"]);
    assert!(!failed.status.success(), "blocked links: {failed:?}");
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(stderr.contains("previous state restored"), "{stderr}");
    assert!(
        snapshot(&root) == before,
        "a failed reset must leave the root unchanged"
    );
    fs::remove_file(&claude_dir).expect("unblock skill links");
    fs::rename(&claude_aside, &claude_dir).expect("restore client directory");

    // A directory at a shipped file's path may hold operator files, so the
    // reset refuses before it changes anything.
    fs::rename(&customized[3], root.join("claude-aside.yaml")).expect("move executor aside");
    fs::create_dir(&customized[3]).expect("directory at a shipped path");
    let before = snapshot(&root);
    let refused = fixture.run(&["--force", "--non-interactive"]);
    assert!(!refused.status.success(), "occupied path: {refused:?}");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("claude.yaml"), "{stderr}");
    assert!(snapshot(&root) == before, "a refusal must change nothing");
    fs::remove_dir(&customized[3]).expect("clear shipped path");
    fs::rename(root.join("claude-aside.yaml"), &customized[3]).expect("restore executor");

    // So may a directory at a retired executor's path, which the reset would
    // otherwise remove.
    let retired_executor = root.join("resources/executors/cursor.yaml");
    fs::create_dir(&retired_executor).expect("directory at a retired path");
    fs::write(retired_executor.join("notes.md"), b"operator notes").expect("operator file");
    let before = snapshot(&root);
    let refused = fixture.run(&["--force", "--non-interactive"]);
    assert!(!refused.status.success(), "retired path: {refused:?}");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("cursor.yaml"), "{stderr}");
    assert!(snapshot(&root) == before, "a refusal must change nothing");
    fs::remove_dir_all(&retired_executor).expect("clear retired path");
    // A retired executor stored as a file is stale and leaves with the reset.
    fs::write(&retired_executor, b"stale").expect("retired executor file");

    let output = fixture.run(&["--force", "--non-interactive"]);
    assert!(output.status.success(), "defaults reset: {output:?}");
    for (index, path) in added.iter().enumerate() {
        assert_eq!(
            fs::read(path).unwrap_or_else(|error| panic!("{} lost: {error}", path.display())),
            format!("operator: [{index}\r\n").into_bytes(),
            "{} must keep its bytes",
            path.display()
        );
    }
    #[cfg(unix)]
    assert_eq!(
        fs::read_link(&linked_skill).expect("operator link survives"),
        PathBuf::from("my-skill")
    );
    for (path, pristine) in customized.iter().zip(&pristine) {
        let restored = fs::read_to_string(path).expect("restored shipped file");
        assert!(
            !restored.contains("operator-custom-marker"),
            "{} must be reset",
            path.display()
        );
        // Executors and policies carry seed timestamps; the rest is verbatim.
        if !restored.contains("created_at") && !restored.contains("createdAt") {
            assert_eq!(restored.as_bytes(), pristine, "{}", path.display());
        }
    }

    // Files an earlier release shipped are not operator-added: they leave the
    // catalog, and an edited one is set aside.
    assert!(!retired_executor.exists());
    let jobs = root.join("resources/jobs");
    assert!(!jobs.join("retired-clean.yaml").exists());
    assert!(!jobs.join("retired-edited.yaml").exists());
    assert_eq!(
        fs::read(root.join("resources/.retired-managed/jobs/retired-edited.yaml"))
            .expect("edited retired job set aside"),
        b"edited\n"
    );
    assert!(
        fs::read_dir(&root)
            .expect("root entries")
            .all(|entry| !entry
                .expect("root entry")
                .file_name()
                .to_string_lossy()
                .starts_with(".reset-")),
        "a committed reset leaves no staging or backup directory"
    );
}

/// A regular file where Orbit ships the executors directory is operator state
/// the reset cannot replace, so it refuses before it changes anything.
fn force_refuses_a_file_where_the_executors_directory_belongs() {
    let fixture = Fixture::initialized();
    let root = fixture.root();
    let executors = root.join("resources/executors");
    let shipped_aside = fixture.home.join("executors-aside");
    fs::rename(&executors, &shipped_aside).expect("move executors aside");
    fs::write(&executors, b"operator file").expect("file at executors path");
    let before = snapshot(&root);

    let refused = fixture.run(&["--force", "--non-interactive"]);
    assert!(!refused.status.success(), "file at executors: {refused:?}");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("invalid input: cannot reset defaults:"),
        "refusal must be an input error: {stderr}"
    );
    assert!(
        stderr.contains(&executors.display().to_string())
            && stderr.contains("is a file where Orbit ships a directory")
            && stderr.contains("Nothing was modified"),
        "refusal must name the executors path and the file mismatch: {stderr}"
    );
    assert!(
        !stderr.contains("cursor.yaml"),
        "refusal must not blame a retired executor: {stderr}"
    );
    assert!(snapshot(&root) == before, "a refusal must change nothing");
    assert_eq!(
        fs::read(&executors).expect("operator file kept"),
        b"operator file"
    );
}

#[cfg(unix)]
fn force_permission_error_preserves_existing_state_without_partial_wipe() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::initialized();
    let root = fixture.root();
    let before = load_machine_identity(&root).expect("original identity");
    let bin_file = root.join("bin/orbit-sentinel");
    let hosts_file = root.join("hosts.toml");
    let workspaces_file = root.join("workspaces.json");
    let tasks_file = root.join("tasks/sentinel.db");
    for (path, bytes) in [
        (&bin_file, b"binary".as_slice()),
        (&hosts_file, b"hosts".as_slice()),
        (&workspaces_file, b"workspaces".as_slice()),
        (&tasks_file, b"tasks".as_slice()),
    ] {
        fs::create_dir_all(path.parent().expect("parent")).expect("parent dir");
        fs::write(path, bytes).expect("sentinel");
    }

    let policies_dir = root.join("resources/policies");
    let orig_perms = fs::metadata(&policies_dir).expect("meta").permissions();
    fs::set_permissions(&policies_dir, PermissionsExt::from_mode(0o555)).expect("chmod 0555");

    let output = fixture.run(&["--force", "--non-interactive"]);
    fs::set_permissions(&policies_dir, orig_perms).expect("restore perms");

    assert!(
        !output.status.success(),
        "force reset must fail on permission error: {output:?}"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("policies"),
        "error should name the failed path: {stderr}"
    );
    assert_eq!(
        load_machine_identity(&root).expect("identity intact"),
        before
    );
    assert_eq!(fs::read(&bin_file).expect("bin intact"), b"binary");
    assert_eq!(fs::read(&hosts_file).expect("hosts intact"), b"hosts");
    assert_eq!(
        fs::read(&workspaces_file).expect("workspaces intact"),
        b"workspaces"
    );
    assert_eq!(fs::read(&tasks_file).expect("tasks intact"), b"tasks");
}

#[cfg(unix)]
fn force_and_wipe_reject_symlinked_roots_and_ancestors() {
    use std::os::unix::fs::symlink;

    let fixture = Fixture::initialized();
    let root = fixture.root();
    let outside = fixture._temp.path().join("outside");
    let outside_marker = outside.join("keep.txt");
    fs::create_dir_all(&outside).expect("outside dir");
    fs::write(&outside_marker, b"outside-intact").expect("outside marker");

    // Symlinked `resources` directory under `orbit_root` must be rejected.
    let resources_dir = root.join("resources");
    let real_resources = fixture._temp.path().join("real-resources");
    fs::rename(&resources_dir, &real_resources).expect("move resources aside");
    symlink(&outside, &resources_dir).expect("symlink resources -> outside");

    let res = fixture.run(&["--force", "--non-interactive"]);
    assert!(!res.status.success(), "symlinked resources must fail");
    let stderr = String::from_utf8_lossy(&res.stderr);
    assert!(
        stderr.contains("symlink"),
        "expected symlink error: {stderr}"
    );
    assert_eq!(
        fs::read(&outside_marker).expect("outside untouched"),
        b"outside-intact"
    );

    // Restore `resources` and test symlinked `skills`.
    fs::remove_file(&resources_dir).expect("remove resources symlink");
    fs::rename(&real_resources, &resources_dir).expect("restore resources");
    let skills_dir = root.join("skills");
    let real_skills = fixture._temp.path().join("real-skills");
    fs::rename(&skills_dir, &real_skills).expect("move skills aside");
    symlink(&outside, &skills_dir).expect("symlink skills -> outside");

    let res_skills = fixture.run(&["--force", "--non-interactive"]);
    assert!(!res_skills.status.success(), "symlinked skills must fail");
    assert!(String::from_utf8_lossy(&res_skills.stderr).contains("symlink"));
    assert_eq!(
        fs::read(&outside_marker).expect("outside untouched after skills"),
        b"outside-intact"
    );
    fs::remove_file(&skills_dir).expect("remove skills symlink");
    fs::rename(&real_skills, &skills_dir).expect("restore skills");

    // Symlinked `orbit_root` (bare, trailing `/`, and trailing `/.`) must be
    // rejected via `--root` by both `--force` and `--wipe-all --confirm`
    // without touching the symlink target or creating lock files inside it.
    let alias_base = Fixture::empty();
    let alias = alias_base._temp.path().join("alias");
    symlink(&outside, &alias).expect("symlink alias -> outside");
    for suffix in ["", "/", "/."] {
        let root_arg = format!("{}{suffix}", alias.display());
        let root_force = alias_base.run_command(&[
            "--root",
            &root_arg,
            "init",
            "--force",
            "--non-interactive",
            "--machine-name",
            "replacement",
            "--task-prefix",
            "ZZ",
        ]);
        assert!(
            !root_force.status.success(),
            "symlinked --root {root_arg:?} --force must fail"
        );
        let stderr = String::from_utf8_lossy(&root_force.stderr);
        assert!(
            stderr.contains("symlink"),
            "expected symlink error for --root {root_arg:?} --force: {stderr}"
        );
        let root_wipe = alias_base.run_command(&[
            "--root",
            &root_arg,
            "init",
            "--wipe-all",
            "--confirm",
            "--machine-name",
            "replacement",
            "--task-prefix",
            "ZZ",
        ]);
        assert!(
            !root_wipe.status.success(),
            "symlinked --root {root_arg:?} --wipe-all must fail"
        );
        let stderr = String::from_utf8_lossy(&root_wipe.stderr);
        assert!(
            stderr.contains("symlink"),
            "expected symlink error for --root {root_arg:?} --wipe-all: {stderr}"
        );
    }
    assert!(
        !outside.join(".generation.lock").exists(),
        "symlink refusal must not create .generation.lock in target"
    );
    assert!(
        !outside.join(".generation-admission.lock").exists(),
        "symlink refusal must not create .generation-admission.lock in target"
    );

    // Symlinked default `~/.orbit` must also be rejected.
    let link_fixture = Fixture::empty();
    symlink(&outside, link_fixture.root()).expect("symlink .orbit -> outside");
    let link_force = link_fixture.run(&[
        "--force",
        "--non-interactive",
        "--machine-name",
        "replacement",
        "--task-prefix",
        "ZZ",
    ]);
    assert!(!link_force.status.success(), "symlinked root --force fails");
    let link_force_stderr = String::from_utf8_lossy(&link_force.stderr);
    assert!(
        link_force_stderr.contains("symlink"),
        "expected symlink error: {link_force_stderr}"
    );
    let link_wipe = link_fixture.run(&[
        "--wipe-all",
        "--confirm",
        "--non-interactive",
        "--machine-name",
        "replacement",
        "--task-prefix",
        "ZZ",
    ]);
    assert!(
        !link_wipe.status.success(),
        "symlinked root --wipe-all fails"
    );
    let link_wipe_stderr = String::from_utf8_lossy(&link_wipe.stderr);
    assert!(
        link_wipe_stderr.contains("symlink"),
        "expected symlink error: {link_wipe_stderr}"
    );
    assert_eq!(
        fs::read(&outside_marker).expect("outside untouched after root link"),
        b"outside-intact"
    );
    assert!(
        !outside.join(".generation.lock").exists(),
        "symlink refusal must not create .generation.lock in target"
    );
}

fn force_with_valid_identity_flags_resets_the_root_and_creates_a_new_identity() {
    let fixture = Fixture::initialized();
    let root = fixture.root();
    let before = load_machine_identity(&root).expect("original identity");
    let sentinel = root.join("operator-data");
    fs::write(&sentinel, b"old state").expect("operator state");
    #[cfg(unix)]
    let gen_lock_ino_before = {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(root.join(".generation.lock"))
            .expect("generation lock exists after initial init")
            .ino()
    };

    // Omit `--non-interactive`: `--wipe-all --confirm` must succeed with closed
    // stdin using the deterministic OS user name for human crew.
    let output = fixture.run(&[
        "--wipe-all",
        "--confirm",
        "--machine-name",
        "replacement-host",
        "--task-prefix",
        "ZZ",
    ]);
    assert!(
        output.status.success(),
        "explicit wipe-all reset: {output:?}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let gen_lock_ino_after = fs::metadata(root.join(".generation.lock"))
            .expect("generation lock survives wipe-all")
            .ino();
        assert_eq!(
            gen_lock_ino_after, gen_lock_ino_before,
            "wipe-all must preserve .generation.lock inode in place"
        );
    }
    let after = load_machine_identity(&root).expect("valid replacement identity");
    assert_ne!(after.id, before.id, "a full wipe creates a new machine ID");
    assert_eq!(after.name, "replacement-host");
    assert_eq!(after.task_prefix, "ZZ");
    assert!(
        !sentinel.exists(),
        "an accepted full wipe deletes old state"
    );
    assert!(root.join("resources/executors").is_dir());
}

#[cfg(unix)]
fn force_and_wipe_refuse_when_generation_lock_is_held_by_live_participant() {
    use std::os::unix::io::AsRawFd;

    let fixture = Fixture::initialized();
    let root = fixture.root();
    let before = load_machine_identity(&root).expect("original identity");
    let hosts_file = root.join("hosts.toml");
    let bin_file = root.join("bin/orbit-sentinel");
    let tasks_file = root.join("tasks/sentinel.db");
    for (path, bytes) in [
        (&hosts_file, b"hosts".as_slice()),
        (&bin_file, b"binary".as_slice()),
        (&tasks_file, b"tasks".as_slice()),
    ] {
        fs::create_dir_all(path.parent().expect("parent")).expect("parent dir");
        fs::write(path, bytes).expect("sentinel");
    }

    let lock_file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(".generation.lock"))
        .expect("open generation lock");
    // SAFETY: `lock_file` is an open file descriptor owned by this scope.
    let locked = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) };
    assert_eq!(locked, 0, "acquire shared generation lock");

    let force = fixture.run(&["--force", "--non-interactive"]);
    assert!(
        !force.status.success(),
        "--force must refuse under live lock"
    );
    let force_stderr = String::from_utf8_lossy(&force.stderr);
    assert!(
        force_stderr.contains("generation lock"),
        "expected generation lock refusal for --force: {force_stderr}"
    );

    let wipe = fixture.run(&[
        "--wipe-all",
        "--confirm",
        "--machine-name",
        "replacement",
        "--task-prefix",
        "ZZ",
    ]);
    assert!(
        !wipe.status.success(),
        "--wipe-all must refuse under live lock"
    );
    let wipe_stderr = String::from_utf8_lossy(&wipe.stderr);
    assert!(
        wipe_stderr.contains("generation lock"),
        "expected generation lock refusal for --wipe-all: {wipe_stderr}"
    );

    drop(lock_file);
    assert_eq!(
        load_machine_identity(&root).expect("identity intact"),
        before
    );
    assert_eq!(fs::read(&hosts_file).expect("hosts intact"), b"hosts");
    assert_eq!(fs::read(&bin_file).expect("bin intact"), b"binary");
    assert_eq!(fs::read(&tasks_file).expect("tasks intact"), b"tasks");
}

fn ordinary_reinit_still_ignores_identity_flags_and_preserves_the_identity() {
    let fixture = Fixture::initialized();
    let root = fixture.root();
    let before = load_machine_identity(&root).expect("original identity");
    let output = fixture.run(&[
        "--non-interactive",
        "--machine-name",
        "invalid/name",
        "--task-prefix",
        "q",
    ]);
    assert!(output.status.success(), "ordinary re-init: {output:?}");
    assert_eq!(
        load_machine_identity(&root).expect("existing identity"),
        before
    );
}

fn force_reset_may_choose_a_new_prefix_even_after_the_old_one_minted_task_ids() {
    // The reset deletes the task registry, so ids minted under the old prefix
    // cannot contradict the new identity.
    let fixture = Fixture::empty();
    crate::git_repo::init(&fixture.work);
    fixture.initial_init();
    let init = fixture.run_command(&["workspace", "init", "--name", "minted"]);
    assert!(init.status.success(), "workspace init: {init:?}");
    let add = fixture.run_command(&["task", "add", "--title", "first", "--complexity", "low"]);
    assert!(add.status.success(), "task add: {add:?}");
    assert!(
        String::from_utf8_lossy(&add.stdout).contains("QA-"),
        "ids mint under the original prefix: {add:?}"
    );

    let output = fixture.run(&[
        "--wipe-all",
        "--confirm",
        "--non-interactive",
        "--machine-name",
        "replacement-host",
        "--task-prefix",
        "ZZ",
    ]);
    assert!(
        output.status.success(),
        "force reset after minting: {output:?}"
    );
    let after = load_machine_identity(&fixture.root()).expect("valid replacement identity");
    assert_eq!(after.task_prefix, "ZZ");
}

#[test]
fn init_identity_contracts() {
    for (name, check) in [
        (
            "force_refuses_missing_or_invalid_identity_flags_before_deleting_the_root",
            force_refuses_missing_or_invalid_identity_flags_before_deleting_the_root as fn(),
        ),
        (
            "force_with_wipe_all_is_refused_before_touching_the_root",
            force_with_wipe_all_is_refused_before_touching_the_root as fn(),
        ),
        (
            "force_resets_defaults_while_preserving_bin_tasks_hosts_workspaces_and_identity",
            force_resets_defaults_while_preserving_bin_tasks_hosts_workspaces_and_identity
                as fn(),
        ),
        (
            "force_keeps_operator_added_definitions_and_restores_shipped_ones",
            force_keeps_operator_added_definitions_and_restores_shipped_ones as fn(),
        ),
        (
            "force_refuses_a_file_where_the_executors_directory_belongs",
            force_refuses_a_file_where_the_executors_directory_belongs as fn(),
        ),
        #[cfg(unix)]
        (
            "force_permission_error_preserves_existing_state_without_partial_wipe",
            force_permission_error_preserves_existing_state_without_partial_wipe as fn(),
        ),
        #[cfg(unix)]
        (
            "force_and_wipe_reject_symlinked_roots_and_ancestors",
            force_and_wipe_reject_symlinked_roots_and_ancestors as fn(),
        ),
        #[cfg(unix)]
        (
            "force_and_wipe_refuse_when_generation_lock_is_held_by_live_participant",
            force_and_wipe_refuse_when_generation_lock_is_held_by_live_participant as fn(),
        ),
        (
            "force_with_valid_identity_flags_resets_the_root_and_creates_a_new_identity",
            force_with_valid_identity_flags_resets_the_root_and_creates_a_new_identity as fn(),
        ),
        (
            "ordinary_reinit_still_ignores_identity_flags_and_preserves_the_identity",
            ordinary_reinit_still_ignores_identity_flags_and_preserves_the_identity as fn(),
        ),
        (
            "force_reset_may_choose_a_new_prefix_even_after_the_old_one_minted_task_ids",
            force_reset_may_choose_a_new_prefix_even_after_the_old_one_minted_task_ids as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
    }
}
