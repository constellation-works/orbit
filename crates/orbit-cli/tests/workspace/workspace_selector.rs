#![allow(missing_docs)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use tempfile::tempdir;

use crate::git_repo::SeededRepo;

#[test]
fn teardown_preview_and_execution_preserve_a_foreign_catalog_partition() {
    const TEST: &str =
        "workspace_selector::teardown_preview_and_execution_preserve_a_foreign_catalog_partition";
    const CHILD: &str = "ORBIT_TEST_TEARDOWN_PARTITION_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let home = tempdir().expect("isolated child home");
        let output_dir = tempdir().expect("child output directory");
        let mut command = StdCommand::new(std::env::current_exe().expect("test binary"));
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .args(["--exact", TEST, "--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .current_dir(home.path());
        let output = test_env::run_child_test(&mut command, TEST, output_dir.path());
        test_env::assert_child_test_passed(TEST, output.status, &output.stdout, &output.stderr);
        return;
    }

    let temp = tempdir().expect("fixture tempdir");
    let home = temp.path().join("home");
    let target = temp.path().join("target");
    let foreign = temp.path().join("foreign");
    fs::create_dir_all(&home).expect("home");
    SeededRepo::new(&target).build();
    SeededRepo::new(&foreign).build();
    // Teardown is invoked from neither checkout. That cwd still needs its
    // own lookup boundary, or a nested TMPDIR discovers the enclosing
    // config before the named workspace can be resolved.
    let operator = temp.path().join("operator");
    crate::git_repo::seal_lookup_boundary(&operator);
    run_orbit(
        &target,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "teardown-host",
            "--task-prefix",
            "TD",
        ],
    )
    .success();
    let global_root = home.join(".orbit");
    let mut bundles = Vec::new();
    for (repo, name) in [(&target, "target"), (&foreign, "foreign")] {
        run_orbit(repo, &home, &["workspace", "init", "--name", name]).success();
        let shown = run_orbit_json(repo, &home, &["workspace", "show", "--format", "json"]);
        assert_eq!(
            shown["checkout"]["repo_root"],
            repo.canonicalize()
                .expect("fixture checkout")
                .to_string_lossy()
                .as_ref(),
            "fixture must resolve its disposable checkout before adding tasks"
        );
        let task = run_orbit_json(
            repo,
            &home,
            &[
                "task",
                "add",
                "--title",
                name,
                "--complexity",
                "low",
                "--json",
            ],
        );
        bundles.push(
            orbit_cmd::task_store_partition_path(&global_root, &format!("ws_{name}"))
                .join(task["id"].as_str().expect("created task id")),
        );
    }
    let target_partition = bundles[0].parent().expect("target partition");
    let foreign_partition = bundles[1].parent().expect("foreign partition");
    let foreign_envelope = bundles[1].join("task.yaml");
    let preserved = fs::read(&foreign_envelope).expect("foreign task envelope");

    // Model legacy cross-ID state: the target's catalog id names the foreign
    // partition, while both task-registry checkout bindings remain intact.
    let registry_path = orbit_registry::workspace_registry::registry_path_for(&global_root);
    let mut registry = orbit_registry::workspace_registry::load_registry_from(&registry_path)
        .expect("fixture catalog");
    registry
        .workspaces
        .retain(|workspace| workspace.name != "foreign");
    registry
        .checkouts
        .retain(|checkout| checkout.workspace_id != "ws_foreign");
    registry
        .workspaces
        .iter_mut()
        .find(|workspace| workspace.name == "target")
        .expect("target catalog workspace")
        .id = "ws_foreign".to_string();
    registry
        .checkouts
        .iter_mut()
        .find(|checkout| checkout.workspace_id == "ws_target")
        .expect("target catalog checkout")
        .workspace_id = "ws_foreign".to_string();
    orbit_registry::workspace_registry::save_registry_to(&registry, &registry_path)
        .expect("save cross-ID catalog");

    let preview =
        run_orbit_as_operator(&operator, &home, &["workspace", "teardown", "target"]).failure();
    let stderr = String::from_utf8_lossy(&preview.get_output().stderr);
    let partitions: Vec<_> = stderr
        .lines()
        .filter(|line| line.starts_with("task-store partition:"))
        .collect();
    assert_eq!(
        partitions,
        vec![format!(
            "task-store partition: {} (1 bundle)",
            target_partition.display()
        )],
        "preview must list only the partition this teardown can delete: {stderr}"
    );
    assert!(bundles[0].is_dir(), "preview must preserve target bundles");
    assert_eq!(
        fs::read(&foreign_envelope).expect("foreign bundle after preview"),
        preserved
    );

    run_orbit_as_operator(
        &operator,
        &home,
        &["workspace", "teardown", "target", "--confirm"],
    )
    .success();
    assert!(
        !target_partition.exists(),
        "target's bound partition must be removed"
    );
    assert!(
        !target.join(".orbit").exists(),
        "target data root must be removed"
    );
    assert!(foreign_partition.is_dir(), "foreign partition must survive");
    assert!(
        foreign.join(".orbit").is_dir(),
        "foreign data root must survive"
    );
    assert_eq!(
        fs::read(&foreign_envelope).expect("preserved foreign bundle"),
        preserved
    );
    assert_eq!(
        orbit_cmd::bound_partition_id(&global_root, &foreign.join(".orbit"))
            .expect("foreign binding"),
        Some("ws_foreign".to_string()),
        "teardown must preserve the foreign partition's checkout binding"
    );
    assert_eq!(
        orbit_cmd::bound_partition_id(&global_root, &target.join(".orbit"))
            .expect("target binding"),
        None,
        "teardown must retire the target partition's checkout binding"
    );
}

fn workspace_remove_deregisters_deleted_checkout_by_name_id_and_path() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let survivor_repo = temp.path().join("survivor");
    let deleted_by_name = temp.path().join("deleted-by-name");
    let deleted_by_id = temp.path().join("deleted-by-id");
    let deleted_by_path = temp.path().join("deleted-by-path");
    let missing_parent = temp.path().join("missing-parent");
    let empty_checkout = missing_parent.join("empty");
    fs::create_dir_all(&home).expect("home");

    for repo in [
        &survivor_repo,
        &deleted_by_name,
        &deleted_by_id,
        &deleted_by_path,
        &empty_checkout,
    ] {
        SeededRepo::new(repo).build();
    }

    run_orbit(
        &survivor_repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "remove-host",
            "--task-prefix",
            "REM",
        ],
    )
    .success();
    run_orbit(
        &survivor_repo,
        &home,
        &["workspace", "init", "--name", "survivor"],
    )
    .success();

    for (repo, name) in [
        (&deleted_by_name, "deleted-by-name"),
        (&deleted_by_id, "deleted-by-id"),
        (&deleted_by_path, "deleted-by-path"),
        (&empty_checkout, "empty"),
    ] {
        run_orbit(repo, &home, &["workspace", "init", "--name", name]).success();
    }

    fs::remove_dir_all(&deleted_by_name).expect("delete name-selected checkout");
    fs::remove_dir_all(&deleted_by_id).expect("delete id-selected checkout");
    fs::remove_dir_all(&deleted_by_path).expect("delete path-selected checkout");
    fs::remove_dir_all(&missing_parent).expect("remove parent of empty-store checkout");

    let global_root = home.join(".orbit");
    for id in ["ws_deleted-by-name", "ws_deleted-by-id"] {
        let partition = orbit_cmd::task_store_partition_path(&global_root, id);
        assert!(
            !partition.exists(),
            "{id} must have no store in this fixture"
        );
    }
    let empty_store = orbit_cmd::task_store_partition_path(&global_root, "ws_deleted-by-path");
    fs::create_dir_all(&empty_store).expect("create an empty task store");

    run_orbit_as_operator(
        &survivor_repo,
        &home,
        &["workspace", "remove", "deleted-by-name"],
    )
    .success()
    .stdout(predicates::str::diff(
        "workspace 'deleted-by-name' removed from registry\n",
    ));
    let removed = run_orbit_as_operator(
        &survivor_repo,
        &home,
        &["workspace", "remove", "ws_deleted-by-id", "--json"],
    )
    .success();
    let json: Value = serde_json::from_slice(&removed.get_output().stdout).expect("removal JSON");
    assert_eq!(json.get("left_task_store"), Some(&Value::Null));

    let removed = run_orbit_as_operator(
        &survivor_repo,
        &home,
        &[
            "workspace",
            "remove",
            deleted_by_path.to_str().expect("deleted path is utf8"),
            "--json",
        ],
    )
    .success();
    let json: Value = serde_json::from_slice(&removed.get_output().stdout).expect("removal JSON");
    assert_eq!(
        json["left_task_store"],
        serde_json::json!({"path": empty_store, "task_bundles": 0}),
    );
    assert!(empty_store.is_dir(), "removal must keep an empty store");

    let empty_store = orbit_cmd::task_store_partition_path(&global_root, "ws_empty");
    fs::create_dir_all(&empty_store).expect("create an empty store with a missing checkout parent");
    let removed =
        run_orbit_as_operator(&survivor_repo, &home, &["workspace", "remove", "empty"]).success();
    let stdout = String::from_utf8_lossy(&removed.get_output().stdout);
    assert!(
        stdout.contains("`orbit doctor --fix-orphan-task-stores --confirm`")
            && stdout.contains("can reclaim this empty partition")
            && !stdout.contains("as unreachable"),
        "remove must explain that doctor can reclaim the empty store despite the missing parent: {stdout}"
    );
    assert!(empty_store.is_dir(), "removal must keep an empty store");

    let registry: Value = serde_json::from_slice(
        &fs::read(home.join(".orbit/workspaces.json")).expect("read workspace registry"),
    )
    .expect("parse workspace registry");
    let workspace_names = registry["workspaces"]
        .as_array()
        .expect("workspace array")
        .iter()
        .filter_map(|workspace| workspace["name"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(workspace_names, vec!["survivor"]);
}

fn workspace_remove_keeps_partition_and_teardown_names_the_reregister_route() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    // The checkout directory differs from the workspace name, so a bare
    // `workspace init` would pick another name and could not restore it.
    let kept_repo = temp.path().join("checkout-dir");
    orbit_common::fs::io::create_private_dir_all(&home).expect("home");
    SeededRepo::new(&kept_repo).build();
    let global_root = home.join(".orbit");

    run_orbit(
        &kept_repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "retain-host",
            "--task-prefix",
            "RET",
        ],
    )
    .success();
    run_orbit(&kept_repo, &home, &["workspace", "init", "--name", "kept"]).success();
    let task = run_orbit_json(
        &kept_repo,
        &home,
        &[
            "task",
            "add",
            "--title",
            "kept",
            "--complexity",
            "low",
            "--json",
        ],
    );
    let partition = orbit_cmd::task_store_partition_path(&global_root, "ws_kept");
    let bundle = partition.join(task["id"].as_str().expect("created task id"));
    assert!(bundle.is_dir(), "fixture must hold a task bundle");

    let operator = temp.path().join("operator");
    crate::git_repo::seal_lookup_boundary(&operator);
    let checkout_before = removal_file_tree(&kept_repo);
    let store_before = removal_file_tree(&partition);
    let removed = run_orbit_as_operator(&operator, &home, &["workspace", "remove", "kept"]);
    let removed = removed.success();
    let output = removed.get_output();
    let removal_text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        removal_text.contains(&partition.display().to_string()),
        "remove must name the kept task partition: {removal_text}"
    );
    assert!(
        removal_text.contains("When you no longer need the task records")
            && removal_text.contains("orbit workspace teardown kept --confirm"),
        "remove must give the cleanup route for unneeded records: {removal_text}"
    );
    assert!(
        removal_text.contains("`orbit workspace init --name kept`"),
        "remove must name the original workspace name for re-registration: {removal_text}"
    );
    assert!(
        removal_file_tree(&kept_repo) == checkout_before,
        "catalog removal must preserve the checkout tree and its contents"
    );
    let mut store_after = removal_file_tree(&partition);
    // Deregistration records the original display name for the teardown route.
    let (kind, name) = store_after
        .remove(&partition.join(".workspace-name"))
        .expect("teardown recovery name");
    assert!(kind.is_file());
    assert_eq!(name, b"kept");
    assert!(
        store_after == store_before,
        "catalog removal must preserve all existing task-store files"
    );

    let unknown = run_orbit_as_operator(
        &kept_repo,
        &home,
        &["workspace", "teardown", "ws_nothing", "--confirm"],
    )
    .failure();
    let unknown_stderr = String::from_utf8_lossy(&unknown.get_output().stderr).into_owned();
    assert!(
        unknown_stderr.contains("unknown workspace selector 'ws_nothing'")
            && !unknown_stderr.contains("orbit workspace init"),
        "a selector with no retained partition keeps the plain refusal: {unknown_stderr}"
    );

    let checkout = kept_repo.canonicalize().expect("kept checkout");
    let mut printed_commands = Vec::new();
    for selector in [
        "kept",
        "ws_kept",
        checkout.to_str().expect("utf-8 checkout"),
    ] {
        let refused = run_orbit_as_operator(
            &kept_repo,
            &home,
            &["workspace", "teardown", selector, "--confirm"],
        )
        .failure();
        let refused_stderr = String::from_utf8_lossy(&refused.get_output().stderr).into_owned();
        assert!(
            refused_stderr.contains(&format!("unknown workspace selector '{selector}'"))
                && refused_stderr.contains("`orbit workspace init --name kept`")
                && refused_stderr.contains(&checkout.display().to_string()),
            "refusal must name the original workspace name, the re-register route and the \
             checkout: {refused_stderr}"
        );
        printed_commands.push(refused_stderr);
    }
    assert!(
        bundle.is_dir(),
        "refused teardown must keep the task bundle"
    );
    assert!(
        kept_repo.join(".orbit").is_dir(),
        "refused teardown must keep the checkout's .orbit"
    );

    // Follow the printed recovery commands verbatim.
    let printed = &printed_commands[0];
    let init_args = printed_orbit_args(printed, "workspace init");
    let teardown_args = printed_orbit_args(printed, "workspace teardown");
    let init_args: Vec<&str> = init_args.iter().map(String::as_str).collect();
    let teardown_args: Vec<&str> = teardown_args.iter().map(String::as_str).collect();
    run_orbit(&kept_repo, &home, &init_args).success();
    run_orbit_as_operator(&kept_repo, &home, &teardown_args).success();
    assert!(
        !partition.exists(),
        "teardown after re-registering must delete the retained partition"
    );
    assert!(
        !kept_repo.join(".orbit").exists(),
        "teardown after re-registering must delete the checkout's .orbit"
    );
}

fn removal_file_tree(root: &Path) -> BTreeMap<PathBuf, (fs::FileType, Vec<u8>)> {
    fn collect(path: &Path, tree: &mut BTreeMap<PathBuf, (fs::FileType, Vec<u8>)>) {
        let kind = fs::symlink_metadata(path)
            .expect("snapshot metadata")
            .file_type();
        let contents = if kind.is_dir() {
            for entry in fs::read_dir(path).expect("snapshot directory") {
                collect(&entry.expect("snapshot entry").path(), tree);
            }
            Vec::new()
        } else if kind.is_symlink() {
            fs::read_link(path)
                .expect("snapshot symlink")
                .as_os_str()
                .as_encoded_bytes()
                .to_vec()
        } else {
            fs::read(path).expect("snapshot file")
        };
        tree.insert(path.to_path_buf(), (kind, contents));
    }

    let mut tree = BTreeMap::new();
    collect(root, &mut tree);
    tree
}

fn workspace_remove_recovery_route_round_trips_a_name_with_whitespace_and_metacharacters() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let kept_repo = temp.path().join("checkout dir");
    orbit_common::fs::io::create_private_dir_all(&home).expect("home");
    SeededRepo::new(&kept_repo).build();
    let global_root = home.join(".orbit");
    // Boundary and internal whitespace, a quote, an expansion and a
    // separator each test whether recovery preserves the original argument.
    let name = " my project's $HOME; x ";

    run_orbit(
        &kept_repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "retain-host",
            "--task-prefix",
            "RET",
        ],
    )
    .success();
    run_orbit(&kept_repo, &home, &["workspace", "init", "--name", name]).success();
    let task = run_orbit_json(
        &kept_repo,
        &home,
        &[
            "task",
            "add",
            "--title",
            "kept",
            "--complexity",
            "low",
            "--json",
        ],
    );
    let partition = orbit_cmd::task_store_partition_path(&global_root, "ws_my-project-s-home-x");
    let bundle = partition.join(task["id"].as_str().expect("created task id"));
    assert!(bundle.is_dir(), "fixture must hold a task bundle");

    let removed = run_orbit_as_operator(&kept_repo, &home, &["workspace", "remove", name]);
    let removed = removed.success();
    let output = removed.get_output();
    let removal_text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    // Removal must print a name-restoring route that keeps boundary whitespace
    // in both arguments.
    let checkout = kept_repo.canonicalize().expect("kept checkout");
    let checkout_arg = checkout.to_str().expect("utf-8 checkout");
    let expected_init = ["workspace", "init", "--name", name];
    assert_eq!(
        printed_orbit_args(&removal_text, "workspace init"),
        expected_init,
        "removal must print a re-register command that restores the name: {removal_text}"
    );
    assert_eq!(
        printed_orbit_args(&removal_text, "workspace teardown"),
        ["workspace", "teardown", name, "--confirm"],
        "removal must print a teardown command for the name: {removal_text}"
    );

    // The checkout-path selector must find the retained record and complete
    // the printed route after re-registering the original name.
    let path_refusal = run_orbit_as_operator(
        &kept_repo,
        &home,
        &["workspace", "teardown", checkout_arg, "--confirm"],
    )
    .failure();
    let path_stderr = String::from_utf8_lossy(&path_refusal.get_output().stderr).into_owned();
    assert_eq!(
        printed_orbit_args(&path_stderr, "workspace init"),
        expected_init,
        "refused teardown by checkout path must print the original name: {path_stderr}"
    );
    assert_eq!(
        printed_orbit_args(&path_stderr, "workspace teardown"),
        ["workspace", "teardown", checkout_arg, "--confirm"],
        "refused teardown must print the checkout path as one argument: {path_stderr}"
    );
    assert!(
        bundle.is_dir(),
        "refused teardown must keep the task bundle"
    );
    let init_args = printed_orbit_args(&path_stderr, "workspace init");
    let init_args: Vec<&str> = init_args.iter().map(String::as_str).collect();
    run_orbit(&kept_repo, &home, &init_args).success();
    let teardown_args = printed_orbit_args(&path_stderr, "workspace teardown");
    let teardown_args: Vec<&str> = teardown_args.iter().map(String::as_str).collect();
    run_orbit_as_operator(&kept_repo, &home, &teardown_args).success();
    assert!(
        !partition.exists(),
        "teardown by checkout path must delete the retained partition"
    );
    assert!(
        !kept_repo.join(".orbit").exists(),
        "teardown by checkout path must delete the checkout's .orbit"
    );

    // Retain a second workspace with the same exact name to exercise recovery
    // when teardown is selected by that name, then follow its route verbatim.
    run_orbit(&kept_repo, &home, &["workspace", "init", "--name", name]).success();
    let task = run_orbit_json(
        &kept_repo,
        &home,
        &[
            "task",
            "add",
            "--title",
            "kept again",
            "--complexity",
            "low",
            "--json",
        ],
    );
    let bundle = partition.join(task["id"].as_str().expect("created task id"));
    assert!(bundle.is_dir(), "second fixture must hold a task bundle");
    let removed =
        run_orbit_as_operator(&kept_repo, &home, &["workspace", "remove", name, "--json"])
            .success();
    let json: Value = serde_json::from_slice(&removed.get_output().stdout).expect("removal JSON");
    assert_eq!(
        json["left_task_store"],
        serde_json::json!({"path": partition, "task_bundles": 1}),
    );

    let name_refusal = run_orbit_as_operator(
        &kept_repo,
        &home,
        &["workspace", "teardown", name, "--confirm"],
    )
    .failure();
    let name_stderr = String::from_utf8_lossy(&name_refusal.get_output().stderr).into_owned();
    assert_eq!(
        printed_orbit_args(&name_stderr, "workspace init"),
        expected_init,
        "refused teardown by the exact name must print that name: {name_stderr}"
    );
    assert_eq!(
        printed_orbit_args(&name_stderr, "workspace teardown"),
        ["workspace", "teardown", name, "--confirm"],
        "refused teardown must print the exact name as one argument: {name_stderr}"
    );
    assert!(
        bundle.is_dir(),
        "refused teardown must keep the task bundle"
    );

    let init_args = printed_orbit_args(&name_stderr, "workspace init");
    let init_args: Vec<&str> = init_args.iter().map(String::as_str).collect();
    run_orbit(&kept_repo, &home, &init_args).success();
    let teardown_args = printed_orbit_args(&name_stderr, "workspace teardown");
    let teardown_args: Vec<&str> = teardown_args.iter().map(String::as_str).collect();
    run_orbit_as_operator(&kept_repo, &home, &teardown_args).success();
    assert!(
        !partition.exists(),
        "teardown by the exact name must delete the retained partition"
    );
    assert!(
        !kept_repo.join(".orbit").exists(),
        "teardown by the exact name must delete the checkout's .orbit"
    );
}

fn global_workspace_flag_selects_by_name_and_id_from_a_foreign_checkout() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let orbit_repo = temp.path().join("orbit");
    let other_repo = temp.path().join("other");
    let elsewhere = temp.path().join("elsewhere");
    fs::create_dir_all(&home).expect("home");
    fs::create_dir_all(&elsewhere).expect("elsewhere");

    SeededRepo::new(&orbit_repo).build();
    SeededRepo::new(&other_repo).build();

    run_orbit(
        &orbit_repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "selector-host",
            "--task-prefix",
            "SEL",
        ],
    )
    .success();
    run_orbit(
        &orbit_repo,
        &home,
        &["workspace", "init", "--name", "orbit"],
    )
    .success();
    run_orbit(
        &other_repo,
        &home,
        &["workspace", "init", "--name", "other"],
    )
    .success();

    let created = run_orbit_json(
        &orbit_repo,
        &home,
        &[
            "task",
            "add",
            "--title",
            "Orbit-only task",
            "--description",
            "Must stay in the orbit workspace",
            "--complexity",
            "low",
            "--json",
        ],
    );
    let orbit_task_id = created["id"].as_str().expect("created id").to_string();

    let by_name = run_orbit_json(
        &elsewhere,
        &home,
        &[
            "--workspace",
            "orbit",
            "task",
            "list",
            "--limit",
            "10",
            "--json",
        ],
    );
    assert!(
        task_ids(&by_name).contains(&orbit_task_id),
        "name selector from a foreign cwd must list orbit tasks: {by_name}"
    );

    let post_subcommand = run_orbit_json(
        &elsewhere,
        &home,
        &[
            "task",
            "list",
            "--limit",
            "10",
            "--json",
            "--workspace",
            "orbit",
        ],
    );
    assert_eq!(
        post_subcommand, by_name,
        "a post-subcommand --workspace selector must match the top-level form"
    );

    let by_id = run_orbit_json(
        &elsewhere,
        &home,
        &[
            "--workspace",
            "ws_orbit",
            "task",
            "list",
            "--limit",
            "10",
            "--json",
        ],
    );
    assert!(
        task_ids(&by_id).contains(&orbit_task_id),
        "logical id selector from a foreign cwd must list orbit tasks: {by_id}"
    );

    let by_path = run_orbit_json(
        &elsewhere,
        &home,
        &[
            "--workspace",
            orbit_repo.to_str().expect("utf8"),
            "task",
            "list",
            "--limit",
            "10",
            "--json",
        ],
    );
    assert!(
        task_ids(&by_path).contains(&orbit_task_id),
        "absolute checkout path must list orbit tasks: {by_path}"
    );

    let other_cwd = run_orbit_json(
        &other_repo,
        &home,
        &["task", "list", "--limit", "10", "--json"],
    );
    assert!(
        !task_ids(&other_cwd).contains(&orbit_task_id),
        "cwd discovery without --workspace must keep binding the other checkout: {other_cwd}"
    );

    let selected_by_post_subcommand = run_orbit_json(
        &elsewhere,
        &home,
        &[
            "task",
            "add",
            "--title",
            "Selected workspace task",
            "--complexity",
            "low",
            "--workspace",
            "orbit",
            "--json",
        ],
    );
    let selected_task_id = selected_by_post_subcommand["id"]
        .as_str()
        .expect("selected task id")
        .to_string();
    let selected_from_workspace = run_orbit_json(
        &elsewhere,
        &home,
        &[
            "task",
            "list",
            "--limit",
            "10",
            "--json",
            "--workspace",
            "orbit",
        ],
    );
    assert!(
        task_ids(&selected_from_workspace).contains(&selected_task_id),
        "post-subcommand --workspace on task add must select the workspace: {selected_from_workspace}"
    );
}

fn global_workspace_flag_fails_closed_on_unknown_selector() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let repo = temp.path().join("repo");
    fs::create_dir_all(&home).expect("home");
    SeededRepo::new(&repo).build();
    run_orbit(
        &repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "selector-host",
            "--task-prefix",
            "SEL",
        ],
    )
    .success();
    run_orbit(&repo, &home, &["workspace", "init", "--name", "orbit"]).success();

    let assert = run_orbit(
        &repo,
        &home,
        &[
            "--workspace",
            "no-such-workspace",
            "task",
            "list",
            "--limit",
            "1",
        ],
    )
    .failure();
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr);
    assert!(
        stderr.contains("no-such-workspace"),
        "unknown selector must be named: {stderr}"
    );
}

fn global_workspace_flag_on_deleted_checkout_reports_inactive_status_and_recorded_path() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let survivor_repo = temp.path().join("survivor");
    let deleted_repo = temp.path().join("deleted");
    fs::create_dir_all(&home).expect("home");
    SeededRepo::new(&survivor_repo).build();
    SeededRepo::new(&deleted_repo).build();

    run_orbit(
        &survivor_repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "selector-host",
            "--task-prefix",
            "DEL",
        ],
    )
    .success();
    run_orbit(
        &survivor_repo,
        &home,
        &["workspace", "init", "--name", "survivor"],
    )
    .success();
    run_orbit(
        &deleted_repo,
        &home,
        &["workspace", "init", "--name", "deleted-ws"],
    )
    .success();

    let created = run_orbit_json(
        &deleted_repo,
        &home,
        &[
            "task",
            "add",
            "--title",
            "Task in deleted workspace",
            "--complexity",
            "low",
            "--json",
        ],
    );
    let task_id = created["id"].as_str().expect("task id").to_string();

    let deleted_path_str = deleted_repo.to_str().expect("utf8");
    // Orbit records the checkout at its resolved path, which is what an
    // inactive-workspace error reports; the selector below is spelled as given.
    let recorded_path = deleted_repo.canonicalize().expect("resolve checkout");
    let recorded_path_str = recorded_path.to_str().expect("utf8");

    // Delete checkout directory without teardown
    fs::remove_dir_all(&deleted_repo).expect("delete checkout directory");

    let selectors = [
        ("registered name", "deleted-ws"),
        ("logical id", "ws_deleted-ws"),
        ("checkout path", deleted_path_str),
    ];

    for (label, selector) in selectors {
        // Read-only verbs across task list, task show, workspace show, and doctor
        let commands: &[&[&str]] = &[
            &["--workspace", selector, "task", "list"],
            &["--workspace", selector, "task", "show", &task_id],
            &["--workspace", selector, "workspace", "show"],
            &["--workspace", selector, "doctor"],
        ];

        for cmd in commands {
            let assert = run_orbit(&survivor_repo, &home, cmd).failure();
            let stderr = String::from_utf8_lossy(&assert.get_output().stderr);
            assert!(
                stderr
                    .contains("workspace 'deleted-ws' (ws_deleted-ws) is invalid on this machine"),
                "command {:?} with {label} selector must report name, id, and invalid status: {stderr}",
                cmd
            );
            assert!(
                stderr.contains(recorded_path_str),
                "command {:?} with {label} selector must report recorded checkout path: {stderr}",
                cmd
            );
            assert!(
                !stderr.contains("unknown workspace selector"),
                "command {:?} with {label} selector must not report unknown workspace selector: {stderr}",
                cmd
            );
        }
    }

    // Contrast with an unknown workspace selector
    let unknown_assert = run_orbit(
        &survivor_repo,
        &home,
        &["--workspace", "unknown-workspace", "task", "list"],
    )
    .failure();
    let unknown_stderr = String::from_utf8_lossy(&unknown_assert.get_output().stderr);
    assert!(
        unknown_stderr.contains("unknown workspace selector 'unknown-workspace'"),
        "unknown selector must report unknown workspace selector: {unknown_stderr}"
    );
    assert!(
        !unknown_stderr.contains("is invalid on this machine"),
        "unknown selector must not report invalid workspace: {unknown_stderr}"
    );
}

fn migrate_dry_run_honors_selected_checkout_and_confirm_uses_the_same_one() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let alpha_repo = temp.path().join("alpha");
    let beta_repo = temp.path().join("beta");
    fs::create_dir_all(&home).expect("home");
    SeededRepo::new(&alpha_repo).build();
    SeededRepo::new(&beta_repo).build();
    // Orbit reports each checkout at its resolved path and the assertions
    // below compare with these, so spell them that way. The default macOS temp
    // directory sits behind `/var`, a symlink.
    let alpha_repo = alpha_repo.canonicalize().expect("resolve alpha checkout");
    let beta_repo = beta_repo.canonicalize().expect("resolve beta checkout");

    run_orbit(
        &alpha_repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "migration-selector-host",
            "--task-prefix",
            "MIG",
        ],
    )
    .success();
    run_orbit(
        &alpha_repo,
        &home,
        &["workspace", "init", "--name", "alpha"],
    )
    .success();
    run_orbit(&alpha_repo, &home, &["migrate", "--confirm"]).success();
    run_orbit(&beta_repo, &home, &["workspace", "init", "--name", "beta"]).success();
    run_orbit(&beta_repo, &home, &["migrate", "--confirm"]).success();

    let alpha_marker = alpha_repo.join(".orbit/state/layout.version");
    let beta_marker = beta_repo.join(".orbit/state/layout.version");
    let current_layout =
        fs::read_to_string(&alpha_marker).expect("read initialized current alpha layout");
    fs::write(&beta_marker, "1\n").expect("make beta pending");

    let alpha_path = alpha_repo.to_str().expect("alpha path");
    let preview = run_orbit(
        &beta_repo,
        &home,
        &["--workspace", alpha_path, "migrate", "--dry-run", "--json"],
    )
    .success();
    let preview: Value = serde_json::from_slice(&preview.get_output().stdout)
        .expect("selected migration preview JSON");
    assert_eq!(
        preview["orbit_dir"],
        alpha_repo.join(".orbit").to_string_lossy().as_ref()
    );
    assert_eq!(preview["up_to_date"], true);
    assert_eq!(
        fs::read_to_string(&beta_marker).expect("read beta marker after preview"),
        "1\n",
        "selected dry-run must not mutate the other workspace"
    );

    let pending = run_orbit(
        &beta_repo,
        &home,
        &["--workspace", "beta", "migrate", "--dry-run", "--json"],
    )
    .failure();
    let pending_stderr = String::from_utf8_lossy(&pending.get_output().stderr);
    assert!(pending_stderr.contains(&beta_repo.join(".orbit").display().to_string()));
    assert!(pending_stderr.contains("layout v2"), "{pending_stderr}");
    assert!(
        !pending_stderr.contains(&alpha_repo.join(".orbit").display().to_string()),
        "pending preview must not report alpha: {pending_stderr}"
    );
    assert_eq!(
        fs::read_to_string(&beta_marker).expect("read beta marker after pending preview"),
        "1\n",
        "pending dry-run must not advance the selected layout"
    );

    let confirmed = run_orbit(
        &beta_repo,
        &home,
        &["--workspace", "alpha", "migrate", "--confirm", "--json"],
    )
    .success();
    let confirmed: Value = serde_json::from_slice(&confirmed.get_output().stdout)
        .expect("selected migration confirmation JSON");
    assert_eq!(
        confirmed["orbit_dir"],
        alpha_repo.join(".orbit").to_string_lossy().as_ref()
    );
    assert_eq!(
        fs::read_to_string(&alpha_marker).expect("read alpha marker after confirm"),
        current_layout
    );

    let unknown = run_orbit(
        &beta_repo,
        &home,
        &[
            "--workspace",
            "no-such-workspace",
            "migrate",
            "--dry-run",
            "--json",
        ],
    )
    .failure();
    let unknown_stderr = String::from_utf8_lossy(&unknown.get_output().stderr);
    assert!(
        unknown_stderr.contains("no-such-workspace"),
        "{unknown_stderr}"
    );
    assert_eq!(
        fs::read_to_string(&beta_marker).expect("read beta marker after unknown selector"),
        "1\n"
    );

    let config = alpha_repo.join(".orbit/config.yaml");
    let original_config = fs::read(&config).expect("read alpha workspace config");
    fs::write(&config, "schema_version: 1\nworkspace_id: [\n")
        .expect("corrupt alpha workspace config");
    let malformed = run_orbit(
        &beta_repo,
        &home,
        &["--workspace", "alpha", "migrate", "--dry-run", "--json"],
    )
    .failure();
    let malformed_stderr = String::from_utf8_lossy(&malformed.get_output().stderr);
    assert!(
        malformed_stderr.contains("invalid workspace config"),
        "{malformed_stderr}"
    );
    fs::write(&config, &original_config).expect("restore alpha workspace config");

    fs::remove_file(&config).expect("remove alpha workspace config");
    let missing = run_orbit(
        &beta_repo,
        &home,
        &["--workspace", "alpha", "migrate", "--dry-run", "--json"],
    )
    .failure();
    let missing_stderr = String::from_utf8_lossy(&missing.get_output().stderr);
    assert!(
        missing_stderr.contains("workspace config is missing"),
        "{missing_stderr}"
    );
    fs::write(&config, original_config).expect("restore alpha workspace config after missing");
}

fn tool_run_workspace_selection_uses_global_flag_and_input_precedence() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let orbit_repo = temp.path().join("orbit");
    let other_repo = temp.path().join("other");
    let elsewhere = temp.path().join("elsewhere");
    fs::create_dir_all(&home).expect("home");
    fs::create_dir_all(&elsewhere).expect("elsewhere");

    SeededRepo::new(&orbit_repo).build();
    SeededRepo::new(&other_repo).build();

    run_orbit(
        &orbit_repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "selector-host",
            "--task-prefix",
            "SEL",
        ],
    )
    .success();
    run_orbit(
        &orbit_repo,
        &home,
        &["workspace", "init", "--name", "orbit"],
    )
    .success();
    run_orbit(
        &other_repo,
        &home,
        &["workspace", "init", "--name", "other"],
    )
    .success();

    let shown = run_orbit_json(
        &elsewhere,
        &home,
        &[
            "--workspace",
            "orbit",
            "--format",
            "json",
            "workspace",
            "show",
        ],
    );
    assert_eq!(
        Path::new(shown["checkout"]["repo_root"].as_str().expect("repo root")),
        fs::canonicalize(&orbit_repo).expect("canonical orbit repo")
    );
    assert_eq!(
        Path::new(shown["checkout"]["orbit_dir"].as_str().expect("orbit dir")),
        fs::canonicalize(orbit_repo.join(".orbit")).expect("canonical orbit dir")
    );

    let flag_only = run_orbit_json(
        &elsewhere,
        &home,
        &[
            "--workspace",
            "orbit",
            "tool",
            "run",
            "orbit.task.add",
            "--input",
            r#"{"title":"Selected by global flag","description":"Global selector","complexity":"low","model":"codex"}"#,
        ],
    );
    assert_eq!(flag_only["title"], "Selected by global flag");

    let input_only = run_orbit_json(
        &elsewhere,
        &home,
        &[
            "tool",
            "run",
            "orbit.task.add",
            "--input",
            r#"{"title":"Selected by input","description":"Input selector","workspace":"other","complexity":"low","model":"codex"}"#,
        ],
    );
    assert_eq!(input_only["title"], "Selected by input");

    let both_supplied = run_orbit_json(
        &elsewhere,
        &home,
        &[
            "--workspace",
            "other",
            "tool",
            "run",
            "orbit.task.add",
            "--input",
            r#"{"title":"Input wins","description":"Explicit input selector","workspace":"orbit","complexity":"low","model":"codex"}"#,
        ],
    );
    assert_eq!(both_supplied["title"], "Input wins");

    let orbit_tasks = run_orbit_json(
        &elsewhere,
        &home,
        &[
            "--workspace",
            "orbit",
            "tool",
            "run",
            "orbit.task.list",
            "--input",
            r#"{"limit":10,"model":"codex"}"#,
        ],
    );
    let orbit_titles = task_titles(&orbit_tasks);
    assert!(orbit_titles.contains(&"Selected by global flag".to_string()));
    assert!(orbit_titles.contains(&"Input wins".to_string()));
    assert!(!orbit_titles.contains(&"Selected by input".to_string()));

    let other_tasks = run_orbit_json(
        &elsewhere,
        &home,
        &[
            "tool",
            "run",
            "orbit.task.list",
            "--input",
            r#"{"workspace":"other","limit":10,"model":"codex"}"#,
        ],
    );
    let other_titles = task_titles(&other_tasks);
    assert!(other_titles.contains(&"Selected by input".to_string()));
    assert!(!other_titles.contains(&"Selected by global flag".to_string()));
    assert!(!other_titles.contains(&"Input wins".to_string()));
}

/// A workspace whose ID equals another workspace's name must still be reachable
/// from its checkout and by absolute path. The colliding token stays fail-closed
/// only when the operator types it as an id-or-name selector [ORB-11805].
fn checkout_path_and_cwd_resolve_an_id_that_collides_with_another_workspace_name() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let alpha_repo = temp.path().join("alpha");
    let shadow_repo = temp.path().join("ws-alpha");
    let elsewhere = temp.path().join("elsewhere");
    fs::create_dir_all(&home).expect("home");
    fs::create_dir_all(&elsewhere).expect("elsewhere");

    SeededRepo::new(&alpha_repo).build();
    SeededRepo::new(&shadow_repo).build();

    run_orbit(
        &alpha_repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "selector-host",
            "--task-prefix",
            "SEL",
        ],
    )
    .success();
    run_orbit(
        &alpha_repo,
        &home,
        &["workspace", "init", "--name", "alpha"],
    )
    .success();
    run_orbit(
        &shadow_repo,
        &home,
        &["workspace", "init", "--name", "ws_alpha"],
    )
    .success();

    let shown = run_orbit_json(
        &alpha_repo,
        &home,
        &["--format", "json", "workspace", "show"],
    );
    assert_eq!(shown["workspace"]["id"], "ws_alpha");
    assert_eq!(shown["workspace"]["name"], "alpha");

    let listed = run_orbit_json(
        &alpha_repo,
        &home,
        &["--format", "json", "task", "list", "--limit", "10"],
    );
    assert!(
        listed.as_array().is_some() || listed.get("tasks").and_then(Value::as_array).is_some(),
        "task list from the id-owning checkout must succeed: {listed}"
    );

    let by_path = run_orbit_json(
        &elsewhere,
        &home,
        &[
            "--workspace",
            alpha_repo.to_str().expect("utf8"),
            "--format",
            "json",
            "workspace",
            "show",
        ],
    );
    assert_eq!(by_path["workspace"]["id"], "ws_alpha");
    assert_eq!(by_path["workspace"]["name"], "alpha");

    let path_list = run_orbit_json(
        &elsewhere,
        &home,
        &[
            "--workspace",
            alpha_repo.to_str().expect("utf8"),
            "--format",
            "json",
            "task",
            "list",
            "--limit",
            "10",
        ],
    );
    assert!(
        path_list.as_array().is_some()
            || path_list.get("tasks").and_then(Value::as_array).is_some(),
        "absolute checkout path must list the id-owning workspace: {path_list}"
    );

    let registry_path = home.join(".orbit/workspaces.json");
    let before = fs::read(&registry_path).expect("registry before ambiguous selectors");
    for args in [
        ["workspace", "remove", "ws_alpha"].as_slice(),
        ["workspace", "role", "ws_alpha", "owner"].as_slice(),
        ["--workspace", "ws_alpha", "workspace", "ship-mode", "local"].as_slice(),
        [
            "--workspace",
            "ws_alpha",
            "workspace",
            "source-remote",
            "rebind",
            "--remote",
            "https://github.com/example/renamed.git",
        ]
        .as_slice(),
    ] {
        let assert = if args[1] == "remove" {
            run_orbit_as_operator(&alpha_repo, &home, args).failure()
        } else {
            run_orbit(&alpha_repo, &home, args).failure()
        };
        let stdout = String::from_utf8_lossy(&assert.get_output().stdout);
        let stderr = String::from_utf8_lossy(&assert.get_output().stderr);
        let combined = format!("{stdout}{stderr}");
        assert!(
            combined.contains("ws_alpha"),
            "ambiguous selector must be named for {args:?}: {combined}"
        );
        assert!(
            combined.contains("ambiguous workspace selector"),
            "typed selector {args:?} must fail closed: {combined}"
        );
    }
    assert_eq!(
        fs::read(&registry_path).expect("registry after ambiguous selectors"),
        before
    );
}

/// A workspace whose ID equals another workspace's name must still allow publication
/// binding, rebinding, showing, and removing when selected from its own checkout or
/// by its unambiguous name [ORB-11879].
fn publication_lifecycle_survives_id_collision_when_selected_by_checkout_or_name() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let alpha_repo = temp.path().join("alpha");
    let shadow_repo = temp.path().join("ws-alpha");
    let elsewhere = temp.path().join("elsewhere");
    fs::create_dir_all(&home).expect("home");
    fs::create_dir_all(&elsewhere).expect("elsewhere");

    SeededRepo::new(&alpha_repo).build();
    crate::git_repo::run(
        &alpha_repo,
        &[
            "remote",
            "add",
            "origin",
            "git@github.com:example/alpha.git",
        ],
    );
    SeededRepo::new(&shadow_repo).build();
    crate::git_repo::run(
        &shadow_repo,
        &[
            "remote",
            "add",
            "origin",
            "git@github.com:example/shadow.git",
        ],
    );

    run_orbit(
        &alpha_repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "selector-host",
            "--task-prefix",
            "SEL",
        ],
    )
    .success();
    run_orbit(
        &alpha_repo,
        &home,
        &["workspace", "init", "--name", "alpha"],
    )
    .success();
    run_orbit(
        &shadow_repo,
        &home,
        &["workspace", "init", "--name", "ws_alpha"],
    )
    .success();

    // 1. From alpha's checkout (selected by checkout), binding succeeds.
    let bound = run_orbit_json(
        &alpha_repo,
        &home,
        &[
            "workspace",
            "publication",
            "bind",
            "--remote",
            "git@github.com:example/pub.git",
            "--publication-id",
            "pub_alpha",
            "--json",
        ],
    );
    assert_eq!(bound["workspace_id"], "ws_alpha");
    assert_eq!(bound["publication_id"], "pub_alpha");

    // 2. From alpha's checkout, show succeeds.
    let shown = run_orbit_json(
        &alpha_repo,
        &home,
        &["workspace", "publication", "show", "--json"],
    );
    assert_eq!(shown["workspace_id"], "ws_alpha");
    assert_eq!(shown["bound"], true);

    // 3. From alpha's checkout, rebind succeeds.
    let rebound = run_orbit_json(
        &alpha_repo,
        &home,
        &[
            "workspace",
            "publication",
            "rebind",
            "--remote",
            "git@github.com:example/pub2.git",
            "--publication-id",
            "pub_alpha_v2",
            "--json",
        ],
    );
    assert_eq!(rebound["workspace_id"], "ws_alpha");
    assert_eq!(rebound["publication_id"], "pub_alpha_v2");

    // 4. From alpha's checkout, remove succeeds.
    let removed = run_orbit_json(
        &alpha_repo,
        &home,
        &["workspace", "publication", "remove", "--confirm", "--json"],
    );
    assert_eq!(removed["workspace_id"], "ws_alpha");
    assert_eq!(removed["removed"], true);

    // 5. From elsewhere, selected unambiguously by name (--workspace alpha), bind and remove succeed.
    let bound_by_name = run_orbit_json(
        &elsewhere,
        &home,
        &[
            "--workspace",
            "alpha",
            "workspace",
            "publication",
            "bind",
            "--remote",
            "git@github.com:example/pub.git",
            "--publication-id",
            "pub_alpha",
            "--json",
        ],
    );
    assert_eq!(bound_by_name["workspace_id"], "ws_alpha");

    let removed_by_name = run_orbit_json(
        &elsewhere,
        &home,
        &[
            "--workspace",
            "alpha",
            "workspace",
            "publication",
            "remove",
            "--confirm",
            "--json",
        ],
    );
    assert_eq!(removed_by_name["workspace_id"], "ws_alpha");
    assert_eq!(removed_by_name["removed"], true);

    // 6. Typing the ambiguous selector ws_alpha genuinely matches two workspaces and fails closed.
    let assert = run_orbit(
        &elsewhere,
        &home,
        &[
            "--workspace",
            "ws_alpha",
            "workspace",
            "publication",
            "show",
        ],
    )
    .failure();
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr);
    assert!(
        stderr.contains("ambiguous workspace selector"),
        "operator-typed colliding selector must fail closed: {stderr}"
    );
}

/// `task show` is the one verb whose target is a machine-global primary key, so
/// omitting `--workspace` follows the ID instead of the cwd [ORB-10797].
fn task_show_follows_the_global_task_id_and_explicit_workspace_stays_a_filter() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let orbit_repo = temp.path().join("orbit");
    let other_repo = temp.path().join("other");
    let elsewhere = temp.path().join("elsewhere");
    fs::create_dir_all(&home).expect("home");
    fs::create_dir_all(&elsewhere).expect("elsewhere");

    SeededRepo::new(&orbit_repo).build();
    SeededRepo::new(&other_repo).build();

    run_orbit(
        &orbit_repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "selector-host",
            "--task-prefix",
            "SEL",
        ],
    )
    .success();
    run_orbit(
        &orbit_repo,
        &home,
        &["workspace", "init", "--name", "orbit"],
    )
    .success();
    run_orbit(
        &other_repo,
        &home,
        &["workspace", "init", "--name", "other"],
    )
    .success();

    let created = run_orbit_json(
        &orbit_repo,
        &home,
        &[
            "task",
            "add",
            "--title",
            "Globally addressable task",
            "--description",
            "Reachable by ID from anywhere",
            "--complexity",
            "low",
            "--json",
        ],
    );
    let task_id = created["id"].as_str().expect("created id").to_string();

    // A foreign checkout, and a directory that is no workspace at all.
    for cwd in [&other_repo, &elsewhere] {
        let shown = run_orbit_json(cwd, &home, &["task", "show", &task_id, "--json"]);
        assert_eq!(
            shown["id"],
            Value::String(task_id.clone()),
            "task show from {} must follow the id: {shown}",
            cwd.display()
        );
        assert_eq!(shown["workspace"]["name"], "orbit");
        assert_eq!(shown["workspace"]["id"], "ws_orbit");
    }

    let human = run_orbit(&elsewhere, &home, &["task", "show", &task_id]).success();
    let stdout = String::from_utf8_lossy(&human.get_output().stdout).into_owned();
    assert!(
        stdout.contains("Workspace: orbit (ws_orbit)"),
        "human output must name the owning workspace: {stdout}"
    );

    // An explicit selector is a filter: the task is not in `other`, so the read
    // fails closed rather than falling back to the owner.
    let missed = run_orbit(
        &elsewhere,
        &home,
        &["--workspace", "other", "task", "show", &task_id],
    )
    .failure();
    let missed_stdout = String::from_utf8_lossy(&missed.get_output().stdout);
    assert!(
        !missed_stdout.contains("Globally addressable task"),
        "a foreign task must not be printed under `--workspace other`: {missed_stdout}"
    );
    let missed_stderr = String::from_utf8_lossy(&missed.get_output().stderr);
    assert!(
        missed_stderr.contains(&task_id),
        "the miss must name the task it looked for: {missed_stderr}"
    );
}

/// `orbit tool run orbit.task.show` is the agent-facing twin of `orbit task show`
/// and must follow the ID from a foreign checkout and from no workspace at all
/// [ORB-10961]. An explicit `workspace` in the tool input stays a filter.
fn tool_run_task_show_follows_the_global_task_id_and_explicit_workspace_stays_a_filter() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let orbit_repo = temp.path().join("orbit");
    let other_repo = temp.path().join("other");
    let elsewhere = temp.path().join("elsewhere");
    fs::create_dir_all(&home).expect("home");
    fs::create_dir_all(&elsewhere).expect("elsewhere");

    SeededRepo::new(&orbit_repo).build();
    SeededRepo::new(&other_repo).build();

    run_orbit(
        &orbit_repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "selector-host",
            "--task-prefix",
            "SEL",
        ],
    )
    .success();
    run_orbit(
        &orbit_repo,
        &home,
        &["workspace", "init", "--name", "orbit"],
    )
    .success();
    run_orbit(
        &other_repo,
        &home,
        &["workspace", "init", "--name", "other"],
    )
    .success();

    let created = run_orbit_json(
        &orbit_repo,
        &home,
        &[
            "task",
            "add",
            "--title",
            "Globally addressable task",
            "--description",
            "Reachable by ID from anywhere",
            "--complexity",
            "low",
            "--json",
        ],
    );
    let task_id = created["id"].as_str().expect("created id").to_string();
    let show_input = format!(r#"{{"id":"{task_id}","model":"codex"}}"#);

    for cwd in [&other_repo, &elsewhere] {
        let shown = run_orbit_json(
            cwd,
            &home,
            &["tool", "run", "orbit.task.show", "--input", &show_input],
        );
        assert_eq!(
            shown["id"],
            Value::String(task_id.clone()),
            "tool run task show from {} must follow the id: {shown}",
            cwd.display()
        );
        assert_eq!(shown["workspace"]["name"], "orbit");
        assert_eq!(shown["workspace"]["id"], "ws_orbit");
    }

    let filtered_input = format!(r#"{{"id":"{task_id}","workspace":"other","model":"codex"}}"#);
    let missed = run_orbit(
        &elsewhere,
        &home,
        &["tool", "run", "orbit.task.show", "--input", &filtered_input],
    )
    .failure();
    let missed_stdout = String::from_utf8_lossy(&missed.get_output().stdout);
    assert!(
        !missed_stdout.contains("Globally addressable task"),
        "a foreign task must not be printed under workspace other: {missed_stdout}"
    );
    let missed_stderr = String::from_utf8_lossy(&missed.get_output().stderr);
    assert!(
        missed_stderr.contains(&task_id),
        "the miss must name the task it looked for: {missed_stderr}"
    );

    let invalid = run_orbit(
        &elsewhere,
        &home,
        &[
            "tool",
            "run",
            "orbit.task.show",
            "--input",
            &format!(r#"{{"id":"{task_id}","workspace":"no-such-workspace","model":"codex"}}"#),
        ],
    )
    .failure();
    let invalid_stderr = String::from_utf8_lossy(&invalid.get_output().stderr);
    assert!(
        invalid_stderr.contains("no-such-workspace"),
        "an invalid explicit selector must be named: {invalid_stderr}"
    );
}

fn task_ids(value: &Value) -> Vec<String> {
    let items = value
        .as_array()
        .cloned()
        .or_else(|| value.get("tasks").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    items
        .iter()
        .filter_map(|task| {
            task.get("id")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .collect()
}

fn task_titles(value: &Value) -> Vec<String> {
    let items = value
        .as_array()
        .cloned()
        .or_else(|| value.get("tasks").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    items
        .iter()
        .filter_map(|task| {
            task.get("title")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .collect()
}

/// Arguments after `orbit` of the first `orbit <program> …` command quoted in
/// a printed recovery message, split the way a POSIX shell splits it.
fn printed_orbit_args(printed: &str, program: &str) -> Vec<String> {
    let start = printed
        .find(&format!("`orbit {program}"))
        .unwrap_or_else(|| panic!("printed `orbit {program}` command: {printed}"));
    let rest = &printed[start + 1..];
    let command = &rest[..rest.find('`').expect("closing backtick")];
    shell_words(command).into_iter().skip(1).collect()
}

/// Split one command line into words as a POSIX shell reads the forms that
/// `quote_posix_arg` emits: whitespace separates words, `'…'` is literal, and
/// a backslash outside quotes takes the next character literally.
fn shell_words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = command.chars();
    let mut in_single = false;
    while let Some(character) = chars.next() {
        if in_single {
            if character == '\'' {
                in_single = false;
            } else {
                word.get_or_insert_with(String::new).push(character);
            }
        } else if character == '\'' {
            in_single = true;
            word.get_or_insert_with(String::new);
        } else if character == '\\' {
            let escaped = chars.next().expect("escaped character");
            word.get_or_insert_with(String::new).push(escaped);
        } else if character.is_whitespace() {
            words.extend(word.take());
        } else {
            word.get_or_insert_with(String::new).push(character);
        }
    }
    assert!(!in_single, "unterminated quote in {command}");
    words.extend(word);
    words
}

fn run_orbit(cwd: &Path, home: &Path, args: &[&str]) -> assert_cmd::assert::Assert {
    let mut command = cargo_bin_cmd!("orbit");
    // ORB-11300: this fixture exercises selector resolution, so the inherited
    // `ORBIT_WORKSPACE`/`ORBIT_REGISTRY_ROOT` pair is exactly the input under
    // test. Take the whole shared list rather than a local subset.
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .args(args);
    command.assert()
}

fn run_orbit_as_operator(cwd: &Path, home: &Path, args: &[&str]) -> assert_cmd::assert::Assert {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(cwd)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("ORBIT_OPERATOR", "1")
        .args(args);
    command.assert()
}

fn run_orbit_json(cwd: &Path, home: &Path, args: &[&str]) -> Value {
    let assert = run_orbit(cwd, home, args).success();
    serde_json::from_slice(&assert.get_output().stdout).expect("orbit json output")
}

fn replica_workspace_init_uses_owner_name_when_checkout_differs() {
    let temp = tempdir().unwrap();
    let home = temp.path().join("home");
    let host_repo = temp.path().join("host");
    let replica_repo = temp.path().join("orbit-copy");
    fs::create_dir_all(&home).unwrap();
    SeededRepo::new(&host_repo).build();
    SeededRepo::new(&replica_repo).build();

    run_orbit(
        &host_repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "replica-host",
            "--task-prefix",
            "RP",
        ],
    )
    .success();
    run_orbit(
        &replica_repo,
        &home,
        &[
            "workspace",
            "init",
            "--name",
            "constellation",
            "--role",
            "replica",
            "--owner",
            "hm_fixture_remote",
            "--base-branch",
            "agent-main",
            "--ship-mode",
            "pr",
        ],
    )
    .success();

    let shown = run_orbit_json(
        &replica_repo,
        &home,
        &["workspace", "show", "--format", "json"],
    );
    assert_eq!(shown["workspace"]["id"], "ws_constellation");
    assert_eq!(shown["workspace"]["name"], "constellation");
    assert_eq!(shown["checkout"]["role"], "replica");
    assert_eq!(shown["workspace"]["owner_machine_id"], "hm_fixture_remote");
}

fn workspace_remove_replica_preserves_role_and_owner_in_reregister_hint() {
    let temp = tempdir().unwrap();
    let home = temp.path().join("home");
    let host_repo = temp.path().join("host");
    let replica_repo = temp.path().join("orbit-copy");
    fs::create_dir_all(&home).unwrap();
    SeededRepo::new(&host_repo).build();
    SeededRepo::new(&replica_repo).build();
    let global_root = home.join(".orbit");
    let owner = "hm_fixture_remote";

    run_orbit(
        &host_repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "replica-host",
            "--task-prefix",
            "RP",
        ],
    )
    .success();
    run_orbit(
        &replica_repo,
        &home,
        &[
            "workspace",
            "init",
            "--name",
            "constellation",
            "--role",
            "replica",
            "--owner",
            owner,
            "--base-branch",
            "agent-main",
            "--ship-mode",
            "pr",
        ],
    )
    .success();

    let partition = orbit_cmd::task_store_partition_path(&global_root, "ws_constellation");
    fs::create_dir_all(&partition).unwrap();

    let operator = temp.path().join("operator");
    crate::git_repo::seal_lookup_boundary(&operator);
    let removed =
        run_orbit_as_operator(&operator, &home, &["workspace", "remove", "constellation"])
            .success();
    let output = removed.get_output();
    let removal_text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let init_args = printed_orbit_args(&removal_text, "workspace init");
    assert_eq!(
        init_args,
        [
            "workspace",
            "init",
            "--role",
            "replica",
            "--name",
            "constellation",
            "--owner",
            owner,
        ],
        "replica removal hint must preserve role, name, and owner: {removal_text}"
    );

    let init_args: Vec<&str> = init_args.iter().map(String::as_str).collect();
    run_orbit(&replica_repo, &home, &init_args).success();
    let restored = run_orbit_json(
        &replica_repo,
        &home,
        &["workspace", "show", "--format", "json"],
    );
    assert_eq!(restored["workspace"]["id"], "ws_constellation");
    assert_eq!(restored["workspace"]["name"], "constellation");
    assert_eq!(restored["checkout"]["role"], "replica");
    assert_eq!(restored["workspace"]["owner_machine_id"], owner);
}

fn workspace_role_cli_reasserts_owner_and_replica_and_preserves_registry_on_refusal() {
    let temp = tempdir().unwrap();
    let home = temp.path().join("home");
    let owner_repo = temp.path().join("owner");
    let replica_repo = temp.path().join("replica");
    fs::create_dir_all(&home).unwrap();
    SeededRepo::new(&owner_repo).build();
    SeededRepo::new(&replica_repo).build();
    run_orbit(
        &owner_repo,
        &home,
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "roles-host",
            "--task-prefix",
            "RL",
        ],
    )
    .success();
    run_orbit(
        &owner_repo,
        &home,
        &["workspace", "init", "--name", "role-owner"],
    )
    .success();
    run_orbit(
        &replica_repo,
        &home,
        &[
            "workspace",
            "init",
            "--name",
            "role-replica",
            "--role",
            "replica",
            "--owner",
            "hm_fixture_remote",
        ],
    )
    .success();
    let owner = run_orbit_json(
        &owner_repo,
        &home,
        &[
            "workspace",
            "role",
            "role-owner",
            "owner",
            "--format",
            "json",
        ],
    );
    assert_eq!(owner["workspace_id"], "ws_role-owner");
    assert_eq!(owner["role"], "owner");
    assert!(
        owner["owner_machine_id"]
            .as_str()
            .unwrap()
            .starts_with("hm_")
    );
    let replica = run_orbit_json(
        &owner_repo,
        &home,
        &[
            "workspace",
            "role",
            "ws_role-replica",
            "replica",
            "--owner",
            "hm_fixture_remote",
            "--format",
            "json",
        ],
    );
    assert_eq!(replica["workspace_id"], "ws_role-replica");
    assert_eq!(replica["role"], "replica");
    assert_eq!(replica["owner_machine_id"], "hm_fixture_remote");
    for (repo, expected_role, expected_owner) in [
        (&owner_repo, "owner", owner["owner_machine_id"].clone()),
        (
            &replica_repo,
            "replica",
            replica["owner_machine_id"].clone(),
        ),
    ] {
        let shown = run_orbit_json(repo, &home, &["workspace", "show", "--format", "json"]);
        assert_eq!(shown["checkout"]["role"], expected_role);
        assert_eq!(shown["workspace"]["owner_machine_id"], expected_owner);
    }
    let registry = home.join(".orbit/workspaces.json");
    let before = fs::read(&registry).unwrap();
    for args in [
        vec![
            "workspace",
            "role",
            "role-owner",
            "owner",
            "--owner",
            "hm_fixture_remote",
        ],
        vec!["workspace", "role", "role-replica", "replica"],
        vec![
            "workspace",
            "role",
            "role-replica",
            "replica",
            "--owner",
            "not-a-machine",
        ],
        vec![
            "workspace",
            "role",
            "role-owner",
            "replica",
            "--owner",
            "hm_fixture_remote",
        ],
        vec!["workspace", "role", "missing-role-workspace", "owner"],
    ] {
        run_orbit(&owner_repo, &home, &args).failure();
        assert_eq!(
            fs::read(&registry).unwrap(),
            before,
            "refused {args:?} changed registry"
        );
    }
    assert_eq!(
        fs::read_to_string(owner_repo.join("README.md")).unwrap(),
        "# repo\n"
    );
    assert_eq!(
        fs::read_to_string(replica_repo.join("README.md")).unwrap(),
        "# repo\n"
    );
}

#[test]
fn workspace_selector_contracts_0() {
    for (name, check) in [
        (
            "workspace_remove_deregisters_deleted_checkout_by_name_id_and_path",
            workspace_remove_deregisters_deleted_checkout_by_name_id_and_path as fn(),
        ),
        (
            "workspace_remove_keeps_partition_and_teardown_names_the_reregister_route",
            workspace_remove_keeps_partition_and_teardown_names_the_reregister_route as fn(),
        ),
        (
            "workspace_remove_recovery_route_round_trips_a_name_with_whitespace_and_metacharacters",
            workspace_remove_recovery_route_round_trips_a_name_with_whitespace_and_metacharacters
                as fn(),
        ),
        (
            "global_workspace_flag_selects_by_name_and_id_from_a_foreign_checkout",
            global_workspace_flag_selects_by_name_and_id_from_a_foreign_checkout as fn(),
        ),
        (
            "global_workspace_flag_fails_closed_on_unknown_selector",
            global_workspace_flag_fails_closed_on_unknown_selector as fn(),
        ),
        (
            "global_workspace_flag_on_deleted_checkout_reports_inactive_status_and_recorded_path",
            global_workspace_flag_on_deleted_checkout_reports_inactive_status_and_recorded_path
                as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
        orbit_common::test_env::record_scenario_pass(name);
    }
}

#[test]
fn workspace_selector_contracts_1() {
    for (name, check) in [
        (
            "migrate_dry_run_honors_selected_checkout_and_confirm_uses_the_same_one",
            migrate_dry_run_honors_selected_checkout_and_confirm_uses_the_same_one as fn(),
        ),
        (
            "tool_run_workspace_selection_uses_global_flag_and_input_precedence",
            tool_run_workspace_selection_uses_global_flag_and_input_precedence as fn(),
        ),
        (
            "checkout_path_and_cwd_resolve_an_id_that_collides_with_another_workspace_name",
            checkout_path_and_cwd_resolve_an_id_that_collides_with_another_workspace_name as fn(),
        ),
        (
            "publication_lifecycle_survives_id_collision_when_selected_by_checkout_or_name",
            publication_lifecycle_survives_id_collision_when_selected_by_checkout_or_name as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
        orbit_common::test_env::record_scenario_pass(name);
    }
}

#[test]
fn workspace_selector_contracts_2() {
    for (name, check) in [
        (
            "replica_workspace_init_uses_owner_name_when_checkout_differs",
            replica_workspace_init_uses_owner_name_when_checkout_differs as fn(),
        ),
        (
            "workspace_remove_replica_preserves_role_and_owner_in_reregister_hint",
            workspace_remove_replica_preserves_role_and_owner_in_reregister_hint as fn(),
        ),
        (
            "task_show_follows_the_global_task_id_and_explicit_workspace_stays_a_filter",
            task_show_follows_the_global_task_id_and_explicit_workspace_stays_a_filter as fn(),
        ),
        (
            "tool_run_task_show_follows_the_global_task_id_and_explicit_workspace_stays_a_filter",
            tool_run_task_show_follows_the_global_task_id_and_explicit_workspace_stays_a_filter
                as fn(),
        ),
        (
            "workspace_role_cli_reasserts_owner_and_replica_and_preserves_registry_on_refusal",
            workspace_role_cli_reasserts_owner_and_replica_and_preserves_registry_on_refusal
                as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
        orbit_common::test_env::record_scenario_pass(name);
    }
}
