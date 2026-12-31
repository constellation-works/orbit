//! Forced init must validate its replacement identity before deleting the root.

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use orbit_registry::load_machine_identity;
use std::fs;
use std::path::PathBuf;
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

fn force_with_valid_identity_flags_resets_the_root_and_creates_a_new_identity() {
    let fixture = Fixture::initialized();
    let root = fixture.root();
    let before = load_machine_identity(&root).expect("original identity");
    let sentinel = root.join("operator-data");
    fs::write(&sentinel, b"old state").expect("operator state");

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
        "explicit wipe-all reset: {output:?}"
    );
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
            "force_resets_defaults_while_preserving_bin_tasks_hosts_workspaces_and_identity",
            force_resets_defaults_while_preserving_bin_tasks_hosts_workspaces_and_identity
                as fn(),
        ),
        #[cfg(unix)]
        (
            "force_permission_error_preserves_existing_state_without_partial_wipe",
            force_permission_error_preserves_existing_state_without_partial_wipe as fn(),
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
