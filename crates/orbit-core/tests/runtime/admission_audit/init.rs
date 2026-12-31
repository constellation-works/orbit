//! What `orbit init` must guarantee: private directory trees, inert seeded
//! defaults that survive operator edits, and skill-link reconciliation that
//! reaps Orbit's own stale links without touching anyone else's.

use orbit_common::fs::io::create_dir_symlink;
use orbit_config::ConfigSeed;
use orbit_core::app::skill::{self, Command, Outcome};
use orbit_core::bootstrap::init::{InitOptions, init_workspace_at_root};
use orbit_core::composition::core_for_command;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::tempdir_in;

#[cfg(unix)]
#[test]
fn global_and_workspace_init_create_private_directory_trees_under_permissive_umask() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "global_and_workspace_init_create_private_directory_trees_under_permissive_umask",
    ) {
        return;
    }

    use std::os::unix::fs::PermissionsExt;

    const CHILD_MARKER: &str = "ORBIT_TEST_PRIVATE_INIT_DIRECTORIES";
    if std::env::var_os(CHILD_MARKER).is_none() {
        const TEST: &str = "admission_audit::init::global_and_workspace_init_create_private_directory_trees_under_permissive_umask";
        let mut command = std::process::Command::new("sh");
        orbit_common::test_env::clear_inherited_authority(|key| {
            command.env_remove(key);
        });
        let output = command
            .args(["-c", "umask 000; exec \"$@\"", "sh"])
            .arg(std::env::current_exe().expect("current test executable"))
            .args(["--exact", TEST])
            .env(CHILD_MARKER, "1")
            .output()
            .expect("run test under permissive umask");
        orbit_common::test_env::assert_child_test_passed(
            TEST,
            output.status,
            &output.stdout,
            &output.stderr,
        );
        return;
    }

    fn assert_private_directories<'a>(directories: impl IntoIterator<Item = &'a Path>) {
        for directory in directories {
            let mode = fs::metadata(directory)
                .expect("directory metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(
                mode,
                0o700,
                "Orbit-owned directory {} has mode {mode:04o}",
                directory.display()
            );
        }
    }

    let temp = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");
    let global_root = temp.path().join("global/.orbit");
    init_workspace_at_root(
        &orbit_common::Env::capture(),
        &global_root,
        InitOptions {
            global_only: true,
            refresh_defaults: true,
            config_seed: Some(ConfigSeed::default()),
            ..Default::default()
        },
    )
    .expect("initialize global root");

    let workspace_root = temp.path().join("workspace/.orbit");
    init_workspace_at_root(
        &orbit_common::Env::capture(),
        &workspace_root,
        InitOptions {
            global_root_override: Some(global_root.clone()),
            ..Default::default()
        },
    )
    .expect("initialize workspace root");

    let global = orbit_types::workspace::WorkspacePaths::new(
        global_root.parent().unwrap().to_path_buf(),
        global_root.clone(),
        global_root.clone(),
    );
    assert_private_directories(
        [
            &global_root,
            &global.resources_dir,
            &global.activities_dir,
            &global.jobs_dir,
            &global.executors_dir,
            &global.policies_dir,
            &global_root.join("skills"),
        ]
        .into_iter()
        .map(PathBuf::as_path),
    );
    let workspace = orbit_types::workspace::WorkspacePaths::new(
        workspace_root.parent().unwrap().to_path_buf(),
        workspace_root.clone(),
        workspace_root.clone(),
    );
    assert_private_directories(
        [
            &workspace_root,
            &workspace.resources_dir,
            &workspace.state_dir,
            &workspace.audit_dir,
            &workspace.job_runs_dir,
            &workspace.logs_dir,
            &workspace.worktrees_dir,
        ]
        .into_iter()
        .map(PathBuf::as_path),
    );
    assert!(
        !workspace.state_dir.join("diagnostics").exists(),
        "workspace init must not scaffold unused state/diagnostics"
    );
    assert!(
        !workspace_root.join("knowledge").exists(),
        "workspace init must not scaffold unused knowledge/"
    );
}

fn write_skill_dir(dir: &Path) {
    fs::create_dir_all(dir).expect("create skill dir");
    fs::write(dir.join("SKILL.md"), "# skill\n").expect("write SKILL.md");
}

#[test]
fn refresh_defaults_preserves_a_user_authored_terra_crew() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "refresh_defaults_preserves_a_user_authored_terra_crew",
    ) {
        return;
    }

    let temp = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");
    let global_root = temp.path().join("global/.orbit");
    let seed = ConfigSeed::from_families(["codex", "claude"]);

    init_workspace_at_root(
        &orbit_common::Env::capture(),
        &global_root,
        InitOptions {
            global_only: true,
            refresh_defaults: true,
            config_seed: Some(seed.clone()),
            ..Default::default()
        },
    )
    .expect("initialization seeds config");

    let config_path = global_root.join("config.toml");
    // Model an existing installation where the user supplied Terra before it
    // became a built-in crew, without appending a duplicate TOML table.
    let mut config: toml::Table = fs::read_to_string(&config_path)
        .expect("read seeded config")
        .parse()
        .expect("seeded config is valid TOML");
    config["crews"]["terra"] = toml::Value::Table(toml::Table::from_iter([
        ("model".into(), toml::Value::String("gpt-5.6-terra".into())),
        ("provider".into(), toml::Value::String("codex".into())),
    ]));
    fs::write(
        &config_path,
        toml::to_string(&config).expect("serialize config"),
    )
    .expect("write user-authored crew");

    init_workspace_at_root(
        &orbit_common::Env::capture(),
        &global_root,
        InitOptions {
            global_only: true,
            refresh_defaults: true,
            config_seed: Some(seed),
            ..Default::default()
        },
    )
    .expect("refresh managed defaults");

    let config: toml::Table = fs::read_to_string(&config_path)
        .expect("read refreshed config")
        .parse()
        .expect("refreshed config remains valid TOML");
    assert_eq!(
        config["crews"]["terra"]["model"].as_str(),
        Some("gpt-5.6-terra")
    );
    assert_eq!(config["crews"]["terra"]["provider"].as_str(), Some("codex"));
}

#[test]
fn unlink_skills_does_not_follow_a_symlinked_discovery_directory() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "unlink_skills_does_not_follow_a_symlinked_discovery_directory",
    ) {
        return;
    }

    let temp = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");
    let root = temp.path().join("isolated");
    let global_root = root.join(".orbit");
    let skills_root = global_root.join("skills");
    let catalog = temp.path().join("catalog/.orbit");
    init_workspace_at_root(
        &orbit_common::Env::capture(),
        &catalog,
        InitOptions {
            global_only: true,
            config_seed: Some(ConfigSeed::default()),
            ..Default::default()
        },
    )
    .unwrap();
    let live_id = fs::read_dir(catalog.join("skills"))
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.path().join("SKILL.md").is_file())
        .map(|entry| entry.file_name())
        .next()
        .expect("at least one core skill id");
    let live_target = skills_root.join(&live_id);
    write_skill_dir(&live_target);
    let live_body = fs::read_to_string(live_target.join("SKILL.md")).expect("read live skill");

    let claude_skills = root.join(".claude").join("skills");
    fs::create_dir_all(&claude_skills).expect("create real discovery dir");
    create_dir_symlink(&live_target, &claude_skills.join(&live_id)).expect("link core skill");

    let foreign = temp.path().join("foreign-skills");
    fs::create_dir_all(&foreign).expect("create foreign discovery target");
    let foreign_custom = temp.path().join("foreign-custom");
    write_skill_dir(&foreign_custom);
    let foreign_body =
        fs::read_to_string(foreign_custom.join("SKILL.md")).expect("read foreign skill");
    create_dir_symlink(&foreign_custom, &foreign.join("my-skill")).expect("foreign custom link");
    create_dir_symlink(&temp.path().join("nowhere"), &foreign.join("gone"))
        .expect("foreign dangling link");
    create_dir_symlink(&live_target, &foreign.join(&live_id)).expect("foreign core-shaped link");
    fs::write(foreign.join("notes.txt"), "keep-foreign").expect("foreign regular file");
    write_skill_dir(&foreign.join("operator-dir"));

    fs::create_dir_all(root.join(".agents")).expect("create agents parent");
    create_dir_symlink(&foreign, &root.join(".agents").join("skills"))
        .expect("redirect discovery dir");

    let workspace_root = root.join("workspace/.orbit");
    fs::create_dir_all(&workspace_root).expect("create workspace root");
    let runtime =
        orbit_core::composition::from_roots(&global_root, &workspace_root).expect("build runtime");
    let Outcome::Unlinked(result) =
        skill::exec(&core_for_command(runtime), Command::Unlink).expect("unlink skills")
    else {
        panic!("expected unlink outcome");
    };
    assert_eq!(result.removed_count, 1);
    let mut cleaned = result.cleaned_dirs.clone();
    cleaned.sort();
    let mut expected = vec![root.join(".claude"), claude_skills.clone()];
    expected.sort();
    assert_eq!(cleaned, expected);
    assert!(!claude_skills.exists());
    assert!(!root.join(".claude").exists());

    assert_eq!(
        fs::read_to_string(live_target.join("SKILL.md")).expect("core target survives"),
        live_body
    );
    assert_eq!(
        fs::read_link(foreign.join("my-skill")).expect("foreign custom link"),
        foreign_custom
    );
    assert_eq!(
        fs::read_to_string(foreign_custom.join("SKILL.md")).expect("foreign target survives"),
        foreign_body
    );
    assert_eq!(
        fs::read_link(foreign.join("gone")).expect("foreign dangling link"),
        temp.path().join("nowhere")
    );
    assert_eq!(
        fs::read_link(foreign.join(&live_id)).expect("core-shaped link in foreign dir"),
        live_target
    );
    assert_eq!(
        fs::read_to_string(foreign.join("notes.txt")).expect("foreign file"),
        "keep-foreign"
    );
    assert!(foreign.join("operator-dir").join("SKILL.md").exists());
    assert_eq!(
        fs::read_link(root.join(".agents").join("skills")).expect("discovery symlink remains"),
        foreign
    );
    assert!(root.join(".agents").is_dir());
}

#[test]
fn workspace_init_propagates_created_config_from_global_seed() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "workspace_init_propagates_created_config_from_global_seed",
    ) {
        return;
    }

    let temp = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");
    let global_root = temp.path().join("global/.orbit");
    let workspace_root = temp.path().join("workspace/.orbit");
    let env = orbit_common::Env::capture();

    let first = init_workspace_at_root(
        &env,
        &workspace_root,
        InitOptions {
            global_root_override: Some(global_root.clone()),
            config_seed: Some(ConfigSeed::default()),
            ..Default::default()
        },
    )
    .expect("first workspace init seeds fresh global config");
    assert!(
        first.created_config,
        "workspace init must report created_config when it seeds a new global config.toml"
    );
    assert!(global_root.join("config.toml").is_file());

    let second = init_workspace_at_root(
        &env,
        &workspace_root,
        InitOptions {
            global_root_override: Some(global_root),
            config_seed: Some(ConfigSeed::default()),
            ..Default::default()
        },
    )
    .expect("second workspace init reuses existing global config");
    assert!(
        !second.created_config,
        "workspace init must report created_config = false when global config.toml already exists"
    );
}

#[test]
fn init_and_workspace_init_merge_customized_default_policy_unless_forced() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "init_and_workspace_init_merge_customized_default_policy_unless_forced",
    ) {
        return;
    }

    let temp = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");
    let global_root = temp.path().join("global/.orbit");
    let workspace_root = temp.path().join("workspace/.orbit");
    let env = orbit_common::Env::capture();

    let policy_path = global_root.join("resources/policies/default.yaml");
    let read_policy = |path: &Path| {
        orbit_common::protocol::yaml::parse_policy_resource(
            &fs::read_to_string(path).expect("read default policy"),
            "default policy",
        )
        .expect("parse default policy")
    };

    init_workspace_at_root(
        &env,
        &global_root,
        InitOptions {
            global_only: true,
            refresh_defaults: true,
            config_seed: Some(ConfigSeed::default()),
            ..Default::default()
        },
    )
    .expect("seed global root");

    // Simulate an older unchanged stock policy missing a shipped deny rule.
    let mut stock = read_policy(&policy_path);
    stock.spec.deny_read.retain(|rule| rule != "**/.env.*");
    fs::write(
        &policy_path,
        serde_yaml::to_string(&stock).expect("serialize stock policy"),
    )
    .expect("write older stock policy");

    let stock_refresh = init_workspace_at_root(
        &env,
        &global_root,
        InitOptions {
            global_only: true,
            refresh_defaults: true,
            ..Default::default()
        },
    )
    .expect("refresh unchanged stock policy");
    assert_eq!(stock_refresh.refreshed_default_policies, 1);
    assert!(
        read_policy(&policy_path)
            .spec
            .deny_read
            .iter()
            .any(|rule| rule == "**/.env.*"),
        "unchanged stock policy must receive missing shipped rules"
    );

    // Customize default.yaml with operator deny rules and a custom profile,
    // while omitting one shipped rule to prove additive merge runs.
    let mut custom = read_policy(&policy_path);
    custom.spec.deny_read.retain(|rule| rule != "**/.env.*");
    custom.spec.deny_modify.retain(|rule| rule != "**/.env.*");
    custom.spec.deny_read.push("**/operator.secret".to_string());
    custom.spec.deny_modify.push("**/operator.lock".to_string());
    custom.spec.fs_profiles.insert(
        "operator_custom".to_string(),
        orbit_types::policy::FsProfile {
            read: vec!["**".to_string()],
            modify: vec!["notes/**".to_string()],
        },
    );
    fs::write(
        &policy_path,
        serde_yaml::to_string(&custom).expect("serialize custom policy"),
    )
    .expect("write custom policy");

    let global_refresh = init_workspace_at_root(
        &env,
        &global_root,
        InitOptions {
            global_only: true,
            refresh_defaults: true,
            ..Default::default()
        },
    )
    .expect("ordinary orbit init merges customized policy");
    assert_eq!(global_refresh.refreshed_default_policies, 1);
    let after_global = read_policy(&policy_path);
    assert!(
        after_global
            .spec
            .deny_read
            .iter()
            .any(|rule| rule == "**/operator.secret")
    );
    assert!(
        after_global
            .spec
            .deny_modify
            .iter()
            .any(|rule| rule == "**/operator.lock")
    );
    assert!(
        after_global
            .spec
            .fs_profiles
            .contains_key("operator_custom")
    );
    assert!(
        after_global
            .spec
            .deny_read
            .iter()
            .any(|rule| rule == "**/.env.*")
    );
    assert!(
        after_global
            .spec
            .deny_modify
            .iter()
            .any(|rule| rule == "**/.env.*")
    );

    // Repeating ordinary init with all shipped rules present leaves it untouched.
    let noop_refresh = init_workspace_at_root(
        &env,
        &global_root,
        InitOptions {
            global_only: true,
            refresh_defaults: true,
            ..Default::default()
        },
    )
    .expect("second ordinary init is a no-op for default policy");
    assert_eq!(noop_refresh.refreshed_default_policies, 0);

    // Remove a different shipped rule and run `orbit workspace init` without `--force`.
    let mut before_ws = read_policy(&policy_path);
    before_ws.spec.deny_modify.retain(|rule| rule != "**/*.env");
    fs::write(
        &policy_path,
        serde_yaml::to_string(&before_ws).expect("serialize pre-workspace policy"),
    )
    .expect("write pre-workspace policy");

    let ws_refresh = init_workspace_at_root(
        &env,
        &workspace_root,
        InitOptions {
            global_root_override: Some(global_root.clone()),
            refresh_defaults: true,
            config_seed: Some(ConfigSeed::default()),
            ..Default::default()
        },
    )
    .expect("workspace init merges customized global policy");
    assert_eq!(ws_refresh.refreshed_default_policies, 1);
    let after_ws = read_policy(&policy_path);
    assert!(
        after_ws
            .spec
            .deny_read
            .iter()
            .any(|rule| rule == "**/operator.secret")
    );
    assert!(
        after_ws
            .spec
            .deny_modify
            .iter()
            .any(|rule| rule == "**/operator.lock")
    );
    assert!(after_ws.spec.fs_profiles.contains_key("operator_custom"));
    assert!(
        after_ws
            .spec
            .deny_modify
            .iter()
            .any(|rule| rule == "**/*.env")
    );

    // `--force` still resets the policy to the shipped default.
    let forced = init_workspace_at_root(
        &env,
        &global_root,
        InitOptions {
            global_only: true,
            force: true,
            refresh_defaults: true,
            config_seed: Some(ConfigSeed::default()),
            ..Default::default()
        },
    )
    .expect("forced init resets default policy");
    assert_eq!(forced.refreshed_default_policies, 1);
    let after_force = read_policy(&policy_path);
    assert!(
        !after_force
            .spec
            .deny_read
            .iter()
            .any(|rule| rule == "**/operator.secret")
    );
    assert!(
        !after_force
            .spec
            .deny_modify
            .iter()
            .any(|rule| rule == "**/operator.lock")
    );
    assert!(!after_force.spec.fs_profiles.contains_key("operator_custom"));
    assert!(
        after_force
            .spec
            .deny_read
            .iter()
            .any(|rule| rule == "**/.env.*")
    );
}

// Related boundary scenarios share the isolated table fixture.
