//! Pending checkout rebind keeps every runtime open closed, including the
//! observational open used by routine status and other read-only callers.
//!
//! The decision is produced by `workspace rebind` itself. A file at the
//! history directory path stops finish while it archives that decision, so
//! the pending record stays in place. Removing the file and repeating the
//! command is the documented recovery.

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_cmd::registry_runtime::RegisteredRuntimeFactory;
use orbit_common::OrbitError;
use orbit_common::test_env;
use orbit_core::runtime::Run;
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Output;
use tempfile::tempdir;

const WORKSPACE: &str = "rebind-observe";

const RECOVERY: &str = "interrupted checkout rebind needs recovery";

#[test]
fn observational_open_refuses_a_pending_checkout_rebind_until_recovery() {
    if crate::isolated_test::run_in_child(
        "workspace_rebind::observational_open_refuses_a_pending_checkout_rebind_until_recovery",
    ) {
        return;
    }

    let temp = tempdir().expect("fixture root");
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    fs::create_dir_all(&home).expect("home");
    crate::git_repo::SeededRepo::new(&repo)
        .readme("# rebind observe\n")
        .build();
    crate::git_repo::run(&repo, &["config", "maintenance.auto", "false"]);
    crate::git_repo::run(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            "https://example.com/rebind-observe.git",
        ],
    );

    succeed(
        &repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "rebind-observe-host",
            "--task-prefix",
            "RB",
        ],
    );
    succeed(&repo, &home, &["workspace", "init", "--name", WORKSPACE]);
    // The rebind command refuses to start until the host store exists.
    succeed(
        &repo,
        &home,
        &["tool", "run", "orbit.task.list", "--input", "{}"],
    );

    let moved = temp.path().join("moved-repo");
    fs::rename(&repo, &moved).expect("move the checkout");
    let global = home.join(".orbit");
    let pending = global.join("workspace-rebind-pending.json");
    let history = global.join("workspace-rebinds");
    assert!(
        !history.exists(),
        "a fresh host has no rebind history path yet"
    );
    fs::write(&history, "not a directory\n").expect("block rebind history creation");

    let interrupted = run(
        &home,
        &home,
        &[
            "--workspace",
            WORKSPACE,
            "workspace",
            "rebind",
            "--path",
            &moved.to_string_lossy(),
            "--json",
        ],
    );
    assert!(
        !interrupted.status.success(),
        "the blocked finish must leave the rebind pending\n{}",
        text(&interrupted)
    );
    assert!(
        pending.is_file(),
        "the rebind decision must be durable before finish fails\n{}",
        text(&interrupted)
    );

    let pending_message = refusal_message(&global);
    assert!(
        pending_message.contains(RECOVERY),
        "observational refusal must name recovery: {pending_message}"
    );

    let listed = succeed_json(
        &home,
        &home,
        &[
            "--workspace",
            WORKSPACE,
            "routine",
            "list",
            "--format",
            "json",
        ],
    );
    let load_errors = listed["load_errors"]
        .as_array()
        .expect("routine list load_errors");
    assert!(
        load_errors.iter().any(|error| error["message"]
            .as_str()
            .is_some_and(|message| message.contains(&pending_message))),
        "routine list must report the observational refusal: {listed}"
    );
    assert_eq!(
        listed["routines"],
        serde_json::json!([]),
        "a refused observational open must not list that workspace's routines: {listed}"
    );

    let tasks = run(&moved, &home, &["--workspace", WORKSPACE, "task", "list"]);
    assert!(
        !tasks.status.success(),
        "a sibling runtime open must refuse while the rebind is pending\n{}",
        text(&tasks)
    );
    assert!(
        text(&tasks).contains(&pending_message),
        "task list must return the same recovery error\nobservational: {pending_message}\n{}",
        text(&tasks)
    );

    fs::remove_file(&history).expect("remove the history blocker");
    succeed(
        &home,
        &home,
        &[
            "--workspace",
            WORKSPACE,
            "workspace",
            "rebind",
            "--path",
            &moved.to_string_lossy(),
            "--json",
        ],
    );
    assert!(
        !pending.exists(),
        "recovery must retire the pending rebind decision"
    );
    assert!(history.is_dir(), "recovery must keep the rebind decision");

    open_normally(&global);
    let recovered = succeed_json(
        &home,
        &home,
        &[
            "--workspace",
            WORKSPACE,
            "routine",
            "list",
            "--format",
            "json",
        ],
    );
    assert!(
        recovered["load_errors"]
            .as_array()
            .is_some_and(|errors| errors.is_empty()),
        "routine list must open the workspace after recovery: {recovered}"
    );
    assert!(
        recovered["routines"]
            .as_array()
            .is_some_and(|routines| !routines.is_empty()),
        "routine list must see the recovered workspace: {recovered}"
    );
    succeed(&moved, &home, &["--workspace", WORKSPACE, "task", "list"]);
}

#[test]
fn torn_rebind_retry_survives_registry_normalization() {
    if crate::isolated_test::run_in_child(
        "workspace_rebind::torn_rebind_retry_survives_registry_normalization",
    ) {
        return;
    }

    let temp =
        tempfile::tempdir_in(orbit_common::test_env::canonical_temp_dir()).expect("fixture root");
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    fs::create_dir_all(&home).expect("home");
    crate::git_repo::SeededRepo::new(&repo)
        .readme("# rebind normalization\n")
        .build();
    crate::git_repo::run(&repo, &["config", "maintenance.auto", "false"]);
    crate::git_repo::run(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            "https://example.com/rebind-observe.git",
        ],
    );
    succeed(
        &repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "rebind-observe-host",
            "--task-prefix",
            "RB",
        ],
    );
    succeed(&repo, &home, &["workspace", "init", "--name", WORKSPACE]);
    succeed(
        &repo,
        &home,
        &["tool", "run", "orbit.task.list", "--input", "{}"],
    );

    // Sorted under the old root, but the prefix rewrite to `moved-repo`
    // makes this order unsorted, so registry validation re-sorts it when
    // it saves the rebound checkout.
    let global = home.join(".orbit");
    let registry_path = global.join("workspaces.json");
    let outside = temp.path().join("p-outside");
    let inside = repo.join("aaa");
    let mut registry: Value =
        serde_json::from_slice(&fs::read(&registry_path).expect("registry before rebind"))
            .expect("parse registry before rebind");
    registry["checkouts"][0]["path_overrides"] =
        serde_json::json!([outside.to_string_lossy(), inside.to_string_lossy(),]);
    fs::write(
        &registry_path,
        serde_json::to_vec_pretty(&registry).expect("registry JSON"),
    )
    .expect("write registry with path overrides");

    let moved = temp.path().join("moved-repo");
    fs::rename(&repo, &moved).expect("move the checkout");
    let pending = global.join("workspace-rebind-pending.json");
    let history = global.join("workspace-rebinds");
    fs::write(&history, "not a directory\n").expect("block rebind history creation");

    let interrupted = run(
        &home,
        &home,
        &[
            "--workspace",
            WORKSPACE,
            "workspace",
            "rebind",
            "--path",
            &moved.to_string_lossy(),
            "--json",
        ],
    );
    assert!(
        !interrupted.status.success(),
        "the blocked finish must leave the rebind pending\n{}",
        text(&interrupted)
    );
    assert!(
        pending.is_file(),
        "pending decision must survive the torn rebind"
    );

    // Restore the pre-validation form a pending decision recorded before
    // the validated snapshot existed: its `new` checkout still carries
    // the unsorted overrides the registry save canonicalized.
    let mut pending_json: Value =
        serde_json::from_slice(&fs::read(&pending).expect("pending decision"))
            .expect("parse pending decision");
    pending_json["new"]["path_overrides"] = serde_json::json!([
        outside.to_string_lossy(),
        moved.join("aaa").to_string_lossy(),
    ]);
    fs::write(
        &pending,
        serde_json::to_vec_pretty(&pending_json).expect("pending JSON"),
    )
    .expect("write pre-validation pending decision");
    let saved_registry: Value =
        serde_json::from_slice(&fs::read(&registry_path).expect("saved registry"))
            .expect("parse saved registry");
    let pending_overrides = pending_json["new"]["path_overrides"]
        .as_array()
        .expect("pending path_overrides")
        .clone();
    let saved_overrides = saved_registry["checkouts"][0]["path_overrides"]
        .as_array()
        .expect("saved path_overrides")
        .clone();
    assert_ne!(
        pending_overrides, saved_overrides,
        "fixture must torn-save a checkout validation normalized"
    );
    let mut pending_sorted = pending_overrides.clone();
    pending_sorted.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    assert_eq!(
        pending_sorted, saved_overrides,
        "saved checkout must differ only by validation sorting"
    );

    fs::remove_file(&history).expect("remove the history blocker");

    // A decision from a newer schema is refused before any registry change.
    let checkouts = |path: &Path| -> Value {
        let registry: Value =
            serde_json::from_slice(&fs::read(path).expect("registry")).expect("parse registry");
        registry["checkouts"].clone()
    };
    let checkouts_before = checkouts(&registry_path);
    let mut newer = pending_json.clone();
    newer["schema_version"] = serde_json::json!(2);
    fs::write(
        &pending,
        serde_json::to_vec_pretty(&newer).expect("newer pending JSON"),
    )
    .expect("write schema 2 pending decision");
    let refused = run(
        &home,
        &home,
        &[
            "--workspace",
            WORKSPACE,
            "workspace",
            "rebind",
            "--path",
            &moved.to_string_lossy(),
            "--json",
        ],
    );
    assert!(
        !refused.status.success(),
        "a schema 2 pending decision must be refused\n{}",
        text(&refused)
    );
    assert!(
        text(&refused).contains("unsupported schema 2; upgrade Orbit"),
        "refusal must carry the upgrade message\n{}",
        text(&refused)
    );
    assert_eq!(
        checkouts_before,
        checkouts(&registry_path),
        "the refusal must not change the registered checkouts"
    );
    assert!(pending.is_file(), "the refusal must keep the decision");

    // Schema 1 resumes to completion.
    fs::write(
        &pending,
        serde_json::to_vec_pretty(&pending_json).expect("pending JSON"),
    )
    .expect("restore schema 1 pending decision");
    succeed(
        &home,
        &home,
        &[
            "--workspace",
            WORKSPACE,
            "workspace",
            "rebind",
            "--path",
            &moved.to_string_lossy(),
            "--json",
        ],
    );
    assert!(
        !pending.exists(),
        "recovery must retire the pending rebind decision"
    );
    open_normally(&global);
    succeed(&moved, &home, &["--workspace", WORKSPACE, "task", "list"]);
}

/// Git 2.34 has no `worktree list --porcelain -z` (added in 2.36), so a
/// rebind must fall back to the line-delimited listing. An ambiguous legacy
/// listing still refuses instead of authorizing the rebind.
#[cfg(unix)]
#[test]
fn rebind_falls_back_to_legacy_worktree_listing_on_old_git() {
    if crate::isolated_test::run_in_child(
        "workspace_rebind::rebind_falls_back_to_legacy_worktree_listing_on_old_git",
    ) {
        return;
    }

    let temp = tempdir().expect("fixture root");
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    fs::create_dir_all(&home).expect("home");
    crate::git_repo::SeededRepo::new(&repo)
        .readme("# rebind legacy git\n")
        .build();
    crate::git_repo::run(&repo, &["config", "maintenance.auto", "false"]);
    crate::git_repo::run(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            "https://example.com/rebind-observe.git",
        ],
    );
    // A locked linked worktree outside Orbit's managed roots, as in the QA
    // reproduction: the listing must decode it and still allow the rebind.
    let linked = temp.path().join("linked");
    crate::git_repo::run(
        &repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            linked.to_string_lossy().as_ref(),
        ],
    );
    crate::git_repo::run(
        &repo,
        &[
            "worktree",
            "lock",
            "--reason",
            "qa fixture",
            linked.to_string_lossy().as_ref(),
        ],
    );

    succeed(
        &repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "rebind-observe-host",
            "--task-prefix",
            "RB",
        ],
    );
    succeed(&repo, &home, &["workspace", "init", "--name", WORKSPACE]);
    succeed(
        &repo,
        &home,
        &["tool", "run", "orbit.task.list", "--input", "{}"],
    );

    // Git 2.34 shim: reject `-z` as unsupported, serve the real Git for
    // everything else, and serve an ambiguous legacy listing while the
    // malformed marker exists.
    let real_git = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("git"))
        .find(|path| path.is_file())
        .expect("real git on PATH");
    let bin = temp.path().join("legacy-bin");
    fs::create_dir_all(&bin).expect("shim bin");
    let rejected = temp.path().join("rejected-z");
    let malformed = temp.path().join("malformed-legacy");
    let shim = bin.join("git");
    fs::write(
        &shim,
        format!(
            concat!(
                "#!/bin/sh\ncase \"$*\" in ",
                "*'worktree list --porcelain -z'*) echo rejected >> '{}'; ",
                "echo \"error: unknown switch \\`z'\" >&2; exit 129;; ",
                "*'worktree list --porcelain'*) if [ -f '{}' ]; then printf 'worktree /broken\\npath\\n\\n'; exit 0; fi;; esac\n",
                "exec '{}' \"$@\"\n",
            ),
            rejected.display(),
            malformed.display(),
            real_git.display()
        ),
    )
    .expect("write git shim");
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).expect("chmod git shim");
    }
    let legacy_path = std::env::join_paths(
        std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .expect("legacy PATH");

    let moved = temp.path().join("moved-repo");
    fs::rename(&repo, &moved).expect("move the checkout");
    let global = home.join(".orbit");
    let pending = global.join("workspace-rebind-pending.json");
    let moved_str = moved.to_string_lossy().into_owned();
    let rebind_args: [&str; 6] = [
        "--workspace",
        WORKSPACE,
        "workspace",
        "rebind",
        "--path",
        &moved_str,
    ];

    // An ambiguous legacy listing fails closed.
    fs::write(&malformed, "").expect("arm malformed legacy listing");
    let refused = run_with_path(&home, &home, &rebind_args, Some(&legacy_path));
    assert!(
        !refused.status.success(),
        "an ambiguous legacy listing must refuse the rebind\n{}",
        text(&refused)
    );
    assert!(
        text(&refused)
            .contains("cannot inspect Git worktrees; resolve the Git error before rebinding"),
        "refusal must name the Git inspection failure\n{}",
        text(&refused)
    );
    assert!(
        text(&refused)
            .contains("cannot decode legacy git worktree list unambiguously; upgrade Git"),
        "refusal must include the underlying legacy-ambiguity cause and its remedy\n{}",
        text(&refused)
    );
    assert!(
        rejected.exists(),
        "the rebind must have tried `-z` and fallen back to the legacy listing"
    );
    assert!(
        !pending.exists(),
        "a refused dry-run must not pend a decision"
    );

    // With a readable legacy listing, dry-run and apply both succeed even
    // though `-z` is rejected.
    fs::remove_file(&malformed).expect("disarm malformed legacy listing");
    let mut dry_run_args = rebind_args.to_vec();
    dry_run_args.extend(["--dry-run", "--json"]);
    let dry_run = succeed_json_with_path(&home, &home, &dry_run_args, Some(&legacy_path));
    assert_eq!(
        dry_run["dry_run"],
        serde_json::json!(true),
        "legacy fallback must serve the dry-run: {dry_run}"
    );
    assert!(!pending.exists(), "a dry-run must not pend a decision");

    succeed_with_path(&home, &home, &rebind_args, Some(&legacy_path));
    assert!(
        rejected.exists(),
        "the applied rebind must have exercised the legacy fallback"
    );
    assert!(
        !pending.exists(),
        "the applied rebind must retire the pending decision"
    );
    open_normally(&global);
    succeed(&moved, &home, &["--workspace", WORKSPACE, "task", "list"]);
}

/// A `worktree list --porcelain -z` that outlives the bounded Git deadline
/// must keep its timeout error class (`process_timeout`) instead of
/// collapsing into the generic workspace refusal.
#[cfg(unix)]
#[test]
fn rebind_preserves_worktree_listing_timeout_error_class() {
    if crate::isolated_test::run_in_child(
        "workspace_rebind::rebind_preserves_worktree_listing_timeout_error_class",
    ) {
        return;
    }

    let temp = tempdir().expect("fixture root");
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    fs::create_dir_all(&home).expect("home");
    crate::git_repo::SeededRepo::new(&repo)
        .readme("# rebind timeout\n")
        .build();
    crate::git_repo::run(&repo, &["config", "maintenance.auto", "false"]);
    crate::git_repo::run(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            "https://example.com/rebind-observe.git",
        ],
    );
    succeed(
        &repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "rebind-observe-host",
            "--task-prefix",
            "RB",
        ],
    );
    succeed(&repo, &home, &["workspace", "init", "--name", WORKSPACE]);
    succeed(
        &repo,
        &home,
        &["tool", "run", "orbit.task.list", "--input", "{}"],
    );

    // Git shim: delegate everything except the worktree listing, which
    // sleeps past the bounded Git deadline so the listing times out.
    let real_git = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("git"))
        .find(|path| path.is_file())
        .expect("real git on PATH");
    let bin = temp.path().join("timeout-bin");
    fs::create_dir_all(&bin).expect("shim bin");
    let shim = bin.join("git");
    fs::write(
        &shim,
        format!(
            concat!(
                "#!/bin/sh\ncase \"$*\" in ",
                "*'worktree list --porcelain -z'*) sleep 60;; esac\n",
                "exec '{}' \"$@\"\n",
            ),
            real_git.display()
        ),
    )
    .expect("write git shim");
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).expect("chmod git shim");
    }
    let timeout_path = std::env::join_paths(
        std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .expect("timeout PATH");

    let moved = temp.path().join("moved-repo");
    fs::rename(&repo, &moved).expect("move the checkout");
    let pending = home.join(".orbit").join("workspace-rebind-pending.json");
    let moved_str = moved.to_string_lossy().into_owned();
    let timed_out = run_with_path(
        &home,
        &home,
        &[
            "--workspace",
            WORKSPACE,
            "workspace",
            "rebind",
            "--path",
            &moved_str,
            "--json",
        ],
        Some(&timeout_path),
    );
    assert!(
        !timed_out.status.success(),
        "a timed-out worktree listing must refuse the rebind\n{}",
        text(&timed_out)
    );
    let output = text(&timed_out);
    assert!(
        output.contains("\"process_timeout\""),
        "rebind must preserve the timeout error class\n{output}"
    );
    assert!(
        !output.contains("workspace_error"),
        "rebind must not collapse a timeout into workspace_error\n{output}"
    );
    assert!(
        output.contains("process timed out"),
        "rebind must report the timeout cause\n{output}"
    );
    assert!(
        !pending.exists(),
        "a timed-out rebind must not pend a decision"
    );
}

/// The observational and writable factory opens must fail as one error while
/// the decision is pending.
fn refusal_message(global: &Path) -> String {
    let selected = RegisteredRuntimeFactory::resolve_workspace_selector(
        &orbit_common::EnvSnapshot::capture(),
        global,
        WORKSPACE,
    )
    .expect("resolve the workspace the rebind left registered");
    let observational = expect_refused(
        orbit_cmd::test_support::open_registered_checkout_observational(
            global,
            &selected.workspace,
            &selected.checkout,
        )
        .and_then(orbit_core::composition::Opening::into_run),
        "observational open",
    );
    let registered = expect_refused(
        orbit_cmd::test_support::open_registered_checkout(
            global,
            &selected.workspace,
            &selected.checkout,
        )
        .and_then(orbit_core::composition::Opening::into_run),
        "writable factory open",
    );
    assert_eq!(
        observational, registered,
        "observational open must refuse with the same error as the other factory opens"
    );
    observational
}

fn expect_refused(result: Result<Run, OrbitError>, label: &str) -> String {
    match result {
        Ok(_) => panic!("{label} opened a runtime while a checkout rebind is pending"),
        Err(error) => error.to_string(),
    }
}

fn open_normally(global: &Path) {
    let selected = RegisteredRuntimeFactory::resolve_workspace_selector(
        &orbit_common::EnvSnapshot::capture(),
        global,
        WORKSPACE,
    )
    .expect("resolve the recovered workspace");
    expect_opened(
        orbit_cmd::test_support::open_registered_checkout_observational(
            global,
            &selected.workspace,
            &selected.checkout,
        )
        .and_then(orbit_core::composition::Opening::into_run),
        "observational open after recovery",
    );
    expect_opened(
        orbit_cmd::test_support::open_registered_checkout(
            global,
            &selected.workspace,
            &selected.checkout,
        )
        .and_then(orbit_core::composition::Opening::into_run),
        "writable factory open after recovery",
    );
}

fn expect_opened(result: Result<Run, OrbitError>, label: &str) {
    if let Err(error) = result {
        panic!("{label}: {error}");
    }
}

fn succeed(cwd: &Path, home: &Path, args: &[&str]) {
    succeed_with_path(cwd, home, args, None);
}

fn succeed_with_path(cwd: &Path, home: &Path, args: &[&str], path: Option<&std::ffi::OsStr>) {
    let output = run_with_path(cwd, home, args, path);
    assert!(
        output.status.success(),
        "orbit {} failed\n{}",
        args.join(" "),
        text(&output)
    );
}

fn succeed_json(cwd: &Path, home: &Path, args: &[&str]) -> Value {
    succeed_json_with_path(cwd, home, args, None)
}

fn succeed_json_with_path(
    cwd: &Path,
    home: &Path,
    args: &[&str],
    path: Option<&std::ffi::OsStr>,
) -> Value {
    let output = run_with_path(cwd, home, args, path);
    assert!(
        output.status.success(),
        "orbit {} failed\n{}",
        args.join(" "),
        text(&output)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "orbit {} did not print JSON: {error}\n{}",
            args.join(" "),
            text(&output)
        )
    })
}

fn run(cwd: &Path, home: &Path, args: &[&str]) -> Output {
    run_with_path(cwd, home, args, None)
}

fn run_with_path(cwd: &Path, home: &Path, args: &[&str], path: Option<&std::ffi::OsStr>) -> Output {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env_remove("ORBIT_HOME")
        .env_remove("ORBIT_ROOT")
        .args(args);
    if let Some(path) = path {
        command.env("PATH", path);
    }
    command.output().expect("spawn orbit")
}

fn text(output: &Output) -> String {
    format!(
        "status: {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}
