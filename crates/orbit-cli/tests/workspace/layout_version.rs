//! A workspace whose `.orbit/` layout is newer than this binary: the runtime
//! refuses to open it, while `orbit_cmd::migrate_dry_run_at` still inspects it.
//! A build that is not the installed orbit cannot migrate the layout past it.
//! A host read outside any workspace leaves the global root's layout alone.

use std::fs;

#[test]
fn workspace_layout_newer_than_binary_refuses_to_open() {
    if crate::isolated_test::run_in_child(
        "layout_version::workspace_layout_newer_than_binary_refuses_to_open",
    ) {
        return;
    }

    let temp = tempfile::tempdir().expect("tempdir");
    let global_root = temp.path().join("global");
    let workspace_root = temp.path().join("repo").join(".orbit");
    let state_dir = workspace_root.join("state");
    fs::create_dir_all(&global_root).expect("create global root");
    fs::create_dir_all(&state_dir).expect("mkdir state");
    fs::write(state_dir.join("layout.version"), "99\n").expect("write marker");
    // The build that advanced the layout recorded itself.
    fs::write(
        state_dir.join("layout.writer"),
        r#"{"layout_version":99,"executable":"/candidate/target/debug/orbit"}"#,
    )
    .expect("write writer record");

    let Err(error) = orbit_core::composition::from_roots(&global_root, &workspace_root) else {
        panic!("open must refuse a newer layout");
    };
    let message = error.to_string();
    assert!(message.contains("layout version 99"), "{message}");
    assert!(message.contains("upgrade orbit"), "{message}");
    assert!(
        message.contains("layout version 99 was written by '/candidate/target/debug/orbit'"),
        "{message}"
    );

    // The dry-run surface still inspects it and flags the mismatch.
    let status =
        orbit_cmd::migrate_dry_run_at(&orbit_common::Env::capture(), &global_root, &workspace_root)
            .expect("dry run status");
    assert_eq!(status.layout_version, 99);
    assert!(status.newer_than_binary());
    assert!(status.pending_layout.is_empty());
}

/// The global root is not a workspace: a listing run outside one must neither
/// refuse nor migrate a layout stamp left there, whether it is old, newer than
/// this binary, or unreadable.
#[test]
fn host_reads_outside_a_workspace_leave_an_old_global_layout_alone() {
    assert_host_reads_leave_global_stamp("3\n");
}

#[test]
fn host_reads_outside_a_workspace_leave_a_newer_global_layout_alone() {
    assert_host_reads_leave_global_stamp("99\n");
}

#[test]
fn host_reads_outside_a_workspace_leave_a_corrupt_global_layout_alone() {
    assert_host_reads_leave_global_stamp("not a version\n");
}

/// Runs host reads outside any workspace against a global root whose layout
/// stamp is `stamp`, then asserts that stamp and the global authority files
/// are unchanged.
fn assert_host_reads_leave_global_stamp(stamp: &str) {
    let temp =
        tempfile::tempdir_in(orbit_common::test_env::unenclosed_temp_dir()).expect("tempdir");
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    let unregistered = temp.path().join("unregistered");
    let install_dir = temp.path().join("installed-bin");
    for dir in [&home, &repo, &unregistered, &install_dir] {
        fs::create_dir_all(dir).expect("fixture dir");
    }
    let init = crate::git_repo::command()
        .args(["init", "--quiet"])
        .current_dir(&repo)
        .output()
        .expect("git init");
    assert!(init.status.success(), "{init:?}");
    let orbit = |cwd: &std::path::Path, args: &[&str]| {
        let mut command = assert_cmd::cargo::cargo_bin_cmd!("orbit");
        orbit_common::test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        let output = command
            .current_dir(cwd)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("XDG_CONFIG_HOME", home.join("xdg"))
            .env("ORBIT_INSTALL_DIR", &install_dir)
            .args(args)
            .output()
            .expect("run orbit");
        assert!(output.status.success(), "{cwd:?} {args:?}: {output:?}");
        output.stdout
    };
    let json = |cwd: &std::path::Path, args: &[&str]| -> serde_json::Value {
        serde_json::from_slice(&orbit(cwd, args)).expect("orbit JSON")
    };
    orbit(
        &repo,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "host-read",
            "--task-prefix",
            "HR",
        ],
    );
    orbit(&repo, &["workspace", "init", "--name", "host-read"]);

    let global_root = home.join(".orbit");
    let state = global_root.join("state");
    fs::create_dir_all(&state).expect("global state dir");
    let marker = state.join("layout.version");
    fs::write(&marker, stamp).expect("stamp the global layout");
    let authority_files = [
        "generation-authority.json",
        "generation-authorities.json",
        "generation-authority.lock",
    ]
    .map(|name| state.join(name));
    let read_authority_files = || authority_files.each_ref().map(|path| fs::read(path).ok());
    let authority_before = read_authority_files();
    assert_eq!(
        authority_before[0], None,
        "the global root must start with no authority record"
    );

    let root = global_root.to_str().expect("UTF-8 root");
    for cwd in [&unregistered, &home] {
        let listed = json(cwd, &["workspace", "list", "--json"]);
        assert_eq!(listed[0]["name"], "host-read", "{listed}");
        let id = listed[0]["id"].as_str().expect("workspace id");

        let shown = json(cwd, &["workspace", "show", "--json"]);
        assert_eq!(shown["registered"], false, "{shown}");
        let selected = json(cwd, &["--workspace", id, "workspace", "show", "--json"]);
        assert_eq!(selected["workspace"]["id"], id, "{selected}");
        orbit(cwd, &["--root", root, "workspace", "list", "--json"]);
    }

    assert_eq!(fs::read_to_string(&marker).expect("marker"), stamp);
    assert_eq!(read_authority_files(), authority_before);
}

/// A build that is not the host's installed orbit (a development or candidate
/// build run for QA from a run worktree) must not migrate the workspace past
/// what the installed binary supports [ORB-20262]. The installed binary is a
/// stand-in in a private `ORBIT_INSTALL_DIR` that reports the layout before
/// this build's newest breaking migration.
#[cfg(unix)]
#[test]
fn a_build_that_is_not_installed_cannot_migrate_past_the_installed_orbit() {
    if crate::isolated_test::run_in_child(
        "layout_version::a_build_that_is_not_installed_cannot_migrate_past_the_installed_orbit",
    ) {
        return;
    }

    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    let install_dir = temp.path().join("installed-bin");
    for dir in [&home, &repo, &install_dir] {
        fs::create_dir_all(dir).expect("fixture dir");
    }
    let init = crate::git_repo::command()
        .args(["init", "--quiet"])
        .current_dir(&repo)
        .output()
        .expect("git init");
    assert!(init.status.success(), "{init:?}");
    let orbit = |args: &[&str]| {
        let mut command = assert_cmd::cargo::cargo_bin_cmd!("orbit");
        orbit_common::test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(&repo)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("XDG_CONFIG_HOME", home.join("xdg"))
            .env("ORBIT_INSTALL_DIR", &install_dir)
            .args(args)
            .output()
            .expect("run orbit")
    };
    for args in [
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "installed-guard",
            "--task-prefix",
            "IG",
        ][..],
        &["workspace", "init", "--name", "installed-guard"][..],
    ] {
        let output = orbit(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
    }

    // The first open records this home as the workspace's authority, which
    // admits its later layout migrations.
    let opened = orbit(&["task", "list", "--json"]);
    assert!(opened.status.success(), "{opened:?}");

    let compiled = orbit_core::composition::compiled_compatibility();
    let newest = compiled.workspace_layout.version;
    assert_eq!(
        compiled.workspace_layout.writer_floor, newest,
        "the fixture needs this build's newest layout migration to be breaking"
    );
    let older = newest - 1;
    let state = repo.join(".orbit").join("state");
    let marker = state.join("layout.version");
    fs::write(&marker, format!("{older}\n")).expect("rewind layout marker");
    let mut installed_identity = compiled.clone();
    installed_identity.workspace_layout.version = older;
    installed_identity.workspace_layout.writer_floor = older;
    installed_identity.workspace_layout.reader_floor = older;
    let installed = install_stand_in(&install_dir, &installed_identity);

    let refused = orbit(&["task", "list", "--json"]);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success(), "{refused:?}");
    assert!(stderr.contains("upgrade admission refused"), "{stderr}");
    assert!(stderr.contains(env!("CARGO_BIN_EXE_orbit")), "{stderr}");
    assert!(
        stderr.contains(&installed.display().to_string()),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!("supports workspace layout v{older}")),
        "{stderr}"
    );
    assert_eq!(
        fs::read_to_string(&marker).expect("marker"),
        format!("{older}\n"),
        "a build that is not installed advanced the layout past the installed orbit"
    );

    // Once the installed orbit supports this build's layout, it migrates and
    // records itself as the writer.
    install_stand_in(&install_dir, &compiled);
    let opened = orbit(&["task", "list", "--json"]);
    assert!(opened.status.success(), "{opened:?}");
    assert_eq!(
        fs::read_to_string(&marker).expect("marker"),
        format!("{newest}\n")
    );
    let writer: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(state.join("layout.writer")).expect("layout writer record"),
    )
    .expect("layout writer JSON");
    assert_eq!(writer["layout_version"], newest);
    assert_eq!(
        std::path::Path::new(writer["executable"].as_str().expect("writer executable"))
            .canonicalize()
            .expect("writer resolves"),
        std::path::Path::new(env!("CARGO_BIN_EXE_orbit"))
            .canonicalize()
            .expect("binary resolves")
    );

    // A present installed executable that does not report compatibility keeps
    // the migration warning path, while allowing the open to proceed.
    fs::write(&marker, format!("{older}\n")).expect("rewind layout marker");
    install_non_reporting_stand_in(&install_dir);
    let opened_without_report = orbit(&["task", "list", "--json"]);
    let stderr = String::from_utf8_lossy(&opened_without_report.stderr);
    assert!(
        opened_without_report.status.success(),
        "{opened_without_report:?}"
    );
    assert!(
        stderr.contains("the installed orbit did not report its state compatibility"),
        "{stderr}"
    );
    assert_eq!(
        fs::read_to_string(&marker).expect("marker"),
        format!("{newest}\n"),
        "the missing compatibility report must warn but allow the migration"
    );
}

/// When `orbit.db` exists and its read-only schema probe fails (for example
/// SQLite busy or an unreadable/corrupt file), the installed-binary guard must
/// fail closed rather than returning `Ok(())` and letting a non-installed
/// binary open and migrate the store past the installed executable.
#[cfg(unix)]
#[test]
fn installed_binary_guard_fails_closed_when_store_schema_probe_fails() {
    if crate::isolated_test::run_in_child(
        "layout_version::installed_binary_guard_fails_closed_when_store_schema_probe_fails",
    ) {
        return;
    }

    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    let install_dir = temp.path().join("installed-bin");
    for dir in [&home, &repo, &install_dir] {
        fs::create_dir_all(dir).expect("fixture dir");
    }
    let init = crate::git_repo::command()
        .args(["init", "--quiet"])
        .current_dir(&repo)
        .output()
        .expect("git init");
    assert!(init.status.success(), "{init:?}");
    let orbit = |args: &[&str]| {
        let mut command = assert_cmd::cargo::cargo_bin_cmd!("orbit");
        orbit_common::test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(&repo)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("XDG_CONFIG_HOME", home.join("xdg"))
            .env("ORBIT_INSTALL_DIR", &install_dir)
            .args(args)
            .output()
            .expect("run orbit")
    };
    for args in [
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "installed-store-guard",
            "--task-prefix",
            "ISG",
        ][..],
        &["workspace", "init", "--name", "installed-store-guard"][..],
        &["task", "list", "--json"][..],
    ] {
        let output = orbit(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
    }

    let global_root = home.join(".orbit");
    let workspace_root = repo.join(".orbit");
    let database = global_root.join("orbit.db");
    assert!(database.is_file(), "fixture must create orbit.db");

    let compiled = orbit_core::composition::compiled_compatibility();
    let mut installed_identity = compiled.clone();
    installed_identity.store_schema.version = compiled.store_schema.version.saturating_sub(1);
    installed_identity.store_schema.writer_floor = installed_identity.store_schema.version;
    installed_identity.store_schema.reader_floor = installed_identity.store_schema.version;
    let installed = install_stand_in(&install_dir, &installed_identity);

    let env = orbit_common::Env::from_vars([
        ("HOME", home.as_os_str()),
        ("USERPROFILE", home.as_os_str()),
        ("ORBIT_INSTALL_DIR", install_dir.as_os_str()),
    ]);

    // 1. SQLite busy: an exclusive lock held by another connection blocks the
    // read-only probe's first read. On a writable directory the probe is a
    // plain read-only open carrying rusqlite's default 5000 ms busy timeout
    // (not zero), so it waits out the lock before failing with SQLITE_BUSY.
    // The guard must refuse rather than fall through to a writable open.
    {
        let blocker = rusqlite::Connection::open(&database).expect("open orbit.db");
        blocker
            .execute_batch(
                "PRAGMA locking_mode = EXCLUSIVE; \
                 BEGIN EXCLUSIVE; \
                 CREATE TABLE _installed_guard_lock_probe (id INTEGER);",
            )
            .expect("hold exclusive SQLite lock");

        let Err(error) = orbit_core::composition::verify_workspace_layout_authority(
            &env,
            &global_root,
            &workspace_root,
        ) else {
            panic!("guard must fail closed when orbit.db schema probe hits SQLITE_BUSY");
        };
        let message = error.to_string();
        assert!(message.contains("upgrade admission refused"), "{message}");
        assert!(message.contains("cannot read store schema"), "{message}");
        assert!(
            message.contains(&installed.display().to_string()),
            "{message}"
        );
        assert!(
            message.contains("may still hold the store lock"),
            "{message}"
        );

        let refused = orbit(&["task", "list", "--json"]);
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(!refused.status.success(), "{refused:?}");
        assert!(stderr.contains("upgrade admission refused"), "{stderr}");
        assert!(stderr.contains("cannot read store schema"), "{stderr}");
        assert!(stderr.contains("may still hold the store lock"), "{stderr}");
    }

    // Once unlocked, probing succeeds (the store is already at the compiled schema).
    orbit_core::composition::verify_workspace_layout_authority(&env, &global_root, &workspace_root)
        .expect("unlocked current store passes installed-binary guard");

    // 2. Unreadable / corrupt orbit.db: the guard must also fail closed rather
    // than swallowing the read-only probe error.
    for sidecar in ["orbit.db-wal", "orbit.db-shm"] {
        let _ = fs::remove_file(global_root.join(sidecar));
    }
    fs::write(&database, b"not a sqlite database").expect("corrupt orbit.db");

    let Err(error) = orbit_core::composition::verify_workspace_layout_authority(
        &env,
        &global_root,
        &workspace_root,
    ) else {
        panic!("guard must fail closed when orbit.db cannot be read as SQLite");
    };
    let message = error.to_string();
    assert!(message.contains("upgrade admission refused"), "{message}");
    assert!(message.contains("cannot read store schema"), "{message}");
    assert!(message.contains("orbit doctor --deep"), "{message}");

    let refused = orbit(&["task", "list", "--json"]);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success(), "{refused:?}");
    assert!(stderr.contains("upgrade admission refused"), "{stderr}");
    assert!(stderr.contains("cannot read store schema"), "{stderr}");
    assert!(stderr.contains("orbit doctor --deep"), "{stderr}");

    // The probe refuses before the installed binary reports: with a
    // non-reporting stand-in the corrupt store still refuses with the probe
    // error instead of warning and allowing the open. Checking on the corrupt
    // arm exercises the same pre-report refusal path without another busy wait.
    install_non_reporting_stand_in(&install_dir);
    let Err(error) = orbit_core::composition::verify_workspace_layout_authority(
        &env,
        &global_root,
        &workspace_root,
    ) else {
        panic!("probe must refuse before the installed binary reports compatibility");
    };
    let message = error.to_string();
    assert!(message.contains("upgrade admission refused"), "{message}");
    assert!(message.contains("cannot read store schema"), "{message}");
    assert!(message.contains("orbit doctor --deep"), "{message}");
    install_stand_in(&install_dir, &installed_identity);
}

/// A build that is not the installed `orbit` running `orbit workspace init`
/// or `orbit init` against an existing host store with a breaking migration
/// pending must refuse before changing the store (or registering a checkout).
#[cfg(unix)]
#[test]
fn workspace_init_and_init_cannot_migrate_host_store_past_installed_orbit() {
    if crate::isolated_test::run_in_child(
        "layout_version::workspace_init_and_init_cannot_migrate_host_store_past_installed_orbit",
    ) {
        return;
    }

    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let first_repo = temp.path().join("first-repo");
    let second_repo = temp.path().join("second-repo");
    let install_dir = temp.path().join("installed-bin");
    for dir in [&home, &first_repo, &second_repo, &install_dir] {
        fs::create_dir_all(dir).expect("fixture dir");
    }
    for repo in [&first_repo, &second_repo] {
        let init = crate::git_repo::command()
            .args(["init", "--quiet"])
            .current_dir(repo)
            .output()
            .expect("git init");
        assert!(init.status.success(), "{init:?}");
    }
    let orbit = |cwd: &std::path::Path, args: &[&str]| {
        let mut command = assert_cmd::cargo::cargo_bin_cmd!("orbit");
        orbit_common::test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(cwd)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("XDG_CONFIG_HOME", home.join("xdg"))
            .env("ORBIT_INSTALL_DIR", &install_dir)
            .args(args)
            .output()
            .expect("run orbit")
    };

    let seeded = orbit(
        &first_repo,
        &["workspace", "init", "--name", "host-store-seed"],
    );
    assert!(seeded.status.success(), "{seeded:?}");

    let database = home.join(".orbit").join("orbit.db");
    assert!(database.is_file(), "workspace init must create orbit.db");

    let compiled = orbit_core::composition::compiled_compatibility();
    let breaking = compiled
        .store_schema
        .writer_floor
        .max(compiled.store_schema.reader_floor);
    assert!(
        breaking > 1,
        "fixture needs a breaking store schema migration: {compiled:?}"
    );
    let older = breaking - 1;
    let max_migration = || -> String {
        let conn = rusqlite::Connection::open_with_flags(
            &database,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("read orbit.db");
        conn.query_row(
            "SELECT max(key) FROM schema_meta WHERE key LIKE 'migration.v%'",
            [],
            |row| row.get(0),
        )
        .expect("max migration key")
    };
    {
        let conn = rusqlite::Connection::open(&database).expect("open orbit.db");
        let deleted = conn
            .execute(
                "DELETE FROM schema_meta WHERE key LIKE 'migration.v%' AND key >= ?1",
                [format!("migration.v{breaking:04}")],
            )
            .expect("rewind store schema ledger");
        assert!(
            deleted > 0,
            "expected migration ledger rows >= v{breaking:04}"
        );
    }
    let rewound = max_migration();
    assert!(
        rewound.as_str() < format!("migration.v{breaking:04}").as_str(),
        "expected rewound schema below v{breaking:04}, got {rewound}"
    );

    let mut installed_identity = compiled.clone();
    installed_identity.store_schema.version = older;
    installed_identity.store_schema.writer_floor = older;
    installed_identity.store_schema.reader_floor = older;
    let installed = install_stand_in(&install_dir, &installed_identity);

    let refused_workspace_init = orbit(
        &second_repo,
        &["workspace", "init", "--name", "host-store-blocked"],
    );
    let stderr = String::from_utf8_lossy(&refused_workspace_init.stderr);
    assert!(
        !refused_workspace_init.status.success(),
        "{refused_workspace_init:?}"
    );
    assert!(stderr.contains("upgrade admission refused"), "{stderr}");
    assert!(
        stderr.contains(&installed.display().to_string()),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!("supports store schema v{older}")),
        "{stderr}"
    );
    assert_eq!(
        max_migration(),
        rewound,
        "workspace init migrated the host store past the installed orbit"
    );
    assert!(
        !second_repo.join(".orbit").exists(),
        "refused workspace init must not create checkout .orbit state"
    );

    let refused_init = orbit(
        &first_repo,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "host-store-guard",
            "--task-prefix",
            "HSG",
        ],
    );
    let stderr = String::from_utf8_lossy(&refused_init.stderr);
    assert!(!refused_init.status.success(), "{refused_init:?}");
    assert!(stderr.contains("upgrade admission refused"), "{stderr}");
    assert!(
        stderr.contains(&format!("supports store schema v{older}")),
        "{stderr}"
    );
    assert_eq!(
        max_migration(),
        rewound,
        "orbit init migrated the host store past the installed orbit"
    );

    // Once the installed orbit supports this build's schema, workspace init
    // succeeds and applies the pending migration.
    install_stand_in(&install_dir, &compiled);
    let allowed = orbit(
        &second_repo,
        &["workspace", "init", "--name", "host-store-allowed"],
    );
    assert!(allowed.status.success(), "{allowed:?}");
    assert_eq!(
        max_migration(),
        format!("migration.v{:04}", compiled.store_schema.version)
    );
}

/// Install an `orbit` stand-in that reports `identity` through
/// `update --contract --json`, replacing any earlier one by rename.
#[cfg(unix)]
fn install_stand_in(
    install_dir: &std::path::Path,
    identity: &orbit_common::fs::generation::CompatibilityIdentity,
) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let report = serde_json::json!({
        "schema_version": 1,
        "contract": orbit_common::fs::generation::LEGACY_GENERATION_CONTRACT,
        "admission_contract": orbit_common::fs::generation::GENERATION_CONTRACT,
        "compatibility": identity,
        "resume": [],
    });
    let staged = install_dir.join(".orbit.staged");
    fs::write(
        &staged,
        format!("#!/bin/sh\ncat <<'JSON'\n{report}\nJSON\n"),
    )
    .expect("write stand-in");
    fs::set_permissions(&staged, fs::Permissions::from_mode(0o755)).expect("chmod stand-in");
    let installed = install_dir.join("orbit");
    fs::rename(&staged, &installed).expect("install stand-in");
    installed
}

#[cfg(unix)]
fn install_non_reporting_stand_in(install_dir: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let staged = install_dir.join(".orbit.staged");
    fs::write(&staged, "#!/bin/sh\nexit 1\n").expect("write non-reporting stand-in");
    fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))
        .expect("chmod non-reporting stand-in");
    fs::rename(staged, install_dir.join("orbit")).expect("install non-reporting stand-in");
}
