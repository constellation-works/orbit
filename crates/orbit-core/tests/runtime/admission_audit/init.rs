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

    use std::os::unix::fs::{MetadataExt, PermissionsExt};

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

    let product_markers = [
        global_root.join(".orbit-product"),
        workspace_root.join(".orbit-product"),
    ];
    for (label, marker) in ["global", "workspace"].into_iter().zip(&product_markers) {
        let metadata = fs::metadata(marker).expect("product marker metadata");
        assert_eq!(
            metadata.permissions().mode() & 0o777,
            0o600,
            "new {label} product marker is owner-only"
        );
        assert_eq!(
            fs::read_to_string(marker).expect("product marker identity"),
            "orbit:v1\n",
            "new {label} product marker has the Orbit identity"
        );
    }

    // A valid marker already in place is accepted without replacing it or
    // changing its existing permissions.
    for marker in &product_markers {
        fs::set_permissions(marker, fs::Permissions::from_mode(0o644))
            .expect("set pre-existing product marker permissions");
    }
    let original_inodes: Vec<_> = product_markers
        .iter()
        .map(|marker| fs::metadata(marker).expect("product marker metadata").ino())
        .collect();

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
    .expect("re-initialize global root");
    init_workspace_at_root(
        &orbit_common::Env::capture(),
        &workspace_root,
        InitOptions {
            global_root_override: Some(global_root.clone()),
            ..Default::default()
        },
    )
    .expect("re-initialize workspace root");

    for ((label, marker), original_inode) in ["global", "workspace"]
        .into_iter()
        .zip(&product_markers)
        .zip(original_inodes)
    {
        let metadata = fs::metadata(marker).expect("product marker metadata after re-init");
        assert_eq!(
            metadata.ino(),
            original_inode,
            "re-initialization preserves the {label} product marker inode"
        );
        assert_eq!(
            metadata.permissions().mode() & 0o777,
            0o644,
            "re-initialization preserves the {label} product marker permissions"
        );
        assert_eq!(
            fs::read_to_string(marker).expect("product marker identity after re-init"),
            "orbit:v1\n",
            "re-initialization preserves the {label} product marker identity"
        );
    }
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

    use orbit_types::policy::{FsOperation, FsProfile, PolicyDef};
    use orbit_types::resource::PolicyResource;

    struct MergeCase {
        name: &'static str,
        mutate: fn(&mut PolicyResource),
        verify: fn(&PolicyResource, &orbit_core::bootstrap::init::InitResult, &Path, &Path),
    }

    fn read_policy(path: &Path) -> PolicyResource {
        orbit_common::protocol::yaml::parse_policy_resource(
            &fs::read_to_string(path).expect("read default policy"),
            "default policy",
        )
        .expect("parse default policy")
    }

    fn write_policy(path: &Path, policy: &PolicyResource) {
        fs::write(
            path,
            serde_yaml::to_string(policy).expect("serialize policy"),
        )
        .expect("write policy");
    }

    fn assert_modify_denied(policy: &PolicyResource, rel_path: &str, label: &str) {
        let def = PolicyDef::from_resource(policy.clone(), true);
        let verdict = def
            .check_path("implementer", FsOperation::Modify, rel_path)
            .expect("policy check");
        assert!(
            !verdict.allowed,
            "{label}: expected `{rel_path}` to remain denied, got {verdict:?}"
        );
    }

    // The operator writes a workspace-root deny ahead of `.orbit/**` and drops
    // every shipped `!.orbit/` exception. The merge must not re-add any of them:
    // each one overlaps the root deny.
    fn lock_workspace_root_before_orbit(policy: &mut PolicyResource, root_rule: &str) {
        policy
            .spec
            .deny_modify
            .retain(|rule| !rule.starts_with("!.orbit/"));
        let pos = policy
            .spec
            .deny_modify
            .iter()
            .position(|rule| rule == ".orbit/**")
            .expect("shipped .orbit/** deny");
        policy.spec.deny_modify.insert(pos, root_rule.to_string());
    }

    fn assert_orbit_exceptions_skipped(
        after: &PolicyResource,
        result: &orbit_core::bootstrap::init::InitResult,
        root_rule: &str,
    ) {
        // Every exception is skipped, so the merge inserts nothing and does not
        // rewrite the operator's policy.
        assert_eq!(
            result.refreshed_default_policies, 0,
            "workspace-root deny `{root_rule}` must leave the policy unrewritten"
        );
        assert!(
            !after
                .spec
                .deny_modify
                .iter()
                .any(|rule| rule.starts_with("!.orbit/")),
            "workspace-root deny `{root_rule}` must block every shipped .orbit exception: {:?}",
            after.spec.deny_modify
        );
        for exception in [
            "!.orbit/auto_tasks/**",
            "!.orbit/routines/**",
            "!.orbit/config.toml",
            "!.orbit/resources/**",
            "!.orbit/tmp/**",
        ] {
            let expected = format!(
                "skipped shipped denyModify exception `{exception}` while merging default policy: operator deny rule `{root_rule}` covers or overlaps it"
            );
            assert!(
                result
                    .managed_asset_warnings
                    .iter()
                    .any(|warning| warning.contains(&expected)),
                "expected overlap warning for `{exception}`: {:?}",
                result.managed_asset_warnings
            );
        }
        assert_modify_denied(after, ".orbit/config.toml", "workspace-root deny");
        assert_modify_denied(
            after,
            ".orbit/resources/policies/default.yaml",
            "workspace-root deny",
        );
        assert_modify_denied(after, ".orbit/tmp/scratch", "workspace-root deny");
    }

    let cases: &[MergeCase] = &[
        MergeCase {
            name: "older stock policy receives missing shipped rule",
            mutate: |policy| {
                policy.spec.deny_read.retain(|rule| rule != "**/.env.*");
            },
            verify: |after, result, _, _| {
                assert_eq!(result.refreshed_default_policies, 1);
                assert!(after.spec.deny_read.iter().any(|rule| rule == "**/.env.*"));
            },
        },
        MergeCase {
            name: "older stock policy without tmp exception still receives it",
            mutate: |policy| {
                policy
                    .spec
                    .deny_modify
                    .retain(|rule| rule != "!.orbit/tmp/**");
            },
            verify: |after, result, _, _| {
                assert_eq!(result.refreshed_default_policies, 1);
                assert!(
                    result.managed_asset_warnings.is_empty(),
                    "unexpected warnings: {:?}",
                    result.managed_asset_warnings
                );
                assert!(
                    after
                        .spec
                        .deny_modify
                        .iter()
                        .any(|rule| rule == "!.orbit/tmp/**")
                );
                let def = PolicyDef::from_resource(after.clone(), true);
                assert!(
                    def.check_path("implementer", FsOperation::Modify, ".orbit/tmp/scratch")
                        .expect("check tmp")
                        .allowed
                );
            },
        },
        MergeCase {
            name: "literal own deny .orbit in middle blocks config and resources exceptions",
            mutate: |policy| {
                policy
                    .spec
                    .deny_modify
                    .retain(|rule| rule != "!.orbit/config.toml" && rule != "!.orbit/resources/**");
                let pos = policy
                    .spec
                    .deny_modify
                    .iter()
                    .position(|rule| rule == "!.orbit/tmp/**")
                    .expect("tmp exception");
                policy.spec.deny_modify.insert(pos, ".orbit".to_string());
            },
            verify: |after, result, _, _| {
                assert!(
                    !after
                        .spec
                        .deny_modify
                        .iter()
                        .any(|rule| rule == "!.orbit/config.toml"
                            || rule == "!.orbit/resources/**"),
                    "literal `.orbit` deny must block both exceptions: {:?}",
                    after.spec.deny_modify
                );
                assert!(
                    result.managed_asset_warnings.iter().any(|warning| {
                        warning.contains("!.orbit/config.toml") && warning.contains(".orbit")
                    }),
                    "expected config warning: {:?}",
                    result.managed_asset_warnings
                );
                assert!(
                    result.managed_asset_warnings.iter().any(|warning| {
                        warning.contains("!.orbit/resources/**") && warning.contains(".orbit")
                    }),
                    "expected resources warning: {:?}",
                    result.managed_asset_warnings
                );
                assert_modify_denied(after, ".orbit/config.toml", "literal .orbit own deny");
                assert_modify_denied(
                    after,
                    ".orbit/resources/policies/default.yaml",
                    "literal .orbit own deny",
                );
            },
        },
        MergeCase {
            name: "shipped .orbit/** moved to end blocks all five orbit exceptions",
            mutate: |policy| {
                policy
                    .spec
                    .deny_modify
                    .retain(|rule| rule != ".orbit/**" && !rule.starts_with("!.orbit/"));
                policy.spec.deny_modify.push(".orbit/**".to_string());
            },
            verify: |after, result, _, _| {
                assert!(
                    !after
                        .spec
                        .deny_modify
                        .iter()
                        .any(|rule| rule.starts_with("!.orbit/")),
                    "trailing `.orbit/**` must block all five exceptions: {:?}",
                    after.spec.deny_modify
                );
                assert!(
                    result.managed_asset_warnings.iter().any(|warning| {
                        warning.contains("!.orbit/resources/**") && warning.contains(".orbit/**")
                    }),
                    "expected warning for trailing .orbit/**: {:?}",
                    result.managed_asset_warnings
                );
                assert_modify_denied(after, ".orbit/config.toml", "trailing .orbit/**");
                assert_modify_denied(
                    after,
                    ".orbit/resources/policies/default.yaml",
                    "trailing .orbit/**",
                );
            },
        },
        MergeCase {
            name: "deleted resources exception with middle own deny stays denied",
            mutate: |policy| {
                policy
                    .spec
                    .deny_modify
                    .retain(|rule| rule != "!.orbit/resources/**");
                let pos = policy
                    .spec
                    .deny_modify
                    .iter()
                    .position(|rule| rule == "!.orbit/tmp/**")
                    .expect("tmp exception");
                policy
                    .spec
                    .deny_modify
                    .insert(pos, ".orbit/resources/**".to_string());
                policy.spec.deny_read.retain(|rule| rule != "**/.env.*");
            },
            verify: |after, result, _, _| {
                assert_eq!(result.refreshed_default_policies, 1);
                assert!(
                    !after
                        .spec
                        .deny_modify
                        .iter()
                        .any(|rule| rule == "!.orbit/resources/**"),
                    "must not re-add shipped exception covered by middle own deny: {:?}",
                    after.spec.deny_modify
                );
                assert!(
                    result.managed_asset_warnings.iter().any(|warning| {
                        warning.contains("!.orbit/resources/**")
                            && warning.contains(".orbit/resources/**")
                    }),
                    "expected overlap warning: {:?}",
                    result.managed_asset_warnings
                );
                assert_modify_denied(
                    after,
                    ".orbit/resources/policies/default.yaml",
                    "middle own deny",
                );
            },
        },
        MergeCase {
            name: "deleted resources exception with overlapping glob own deny stays denied",
            mutate: |policy| {
                policy
                    .spec
                    .deny_modify
                    .retain(|rule| rule != "!.orbit/resources/**");
                policy
                    .spec
                    .deny_modify
                    .insert(1, ".orbit/r*/**".to_string());
            },
            verify: |after, result, _, _| {
                assert!(
                    !after
                        .spec
                        .deny_modify
                        .iter()
                        .any(|rule| rule == "!.orbit/resources/**")
                );
                assert!(
                    result.managed_asset_warnings.iter().any(|warning| {
                        warning.contains("!.orbit/resources/**") && warning.contains(".orbit/r*/**")
                    }),
                    "expected glob overlap warning: {:?}",
                    result.managed_asset_warnings
                );
                assert_modify_denied(
                    after,
                    ".orbit/resources/policies/default.yaml",
                    "overlapping glob own deny",
                );
            },
        },
        MergeCase {
            name: "deleted config exception with overlapping own glob stays denied",
            mutate: |policy| {
                policy
                    .spec
                    .deny_modify
                    .retain(|rule| rule != "!.orbit/config.toml");
                policy
                    .spec
                    .deny_modify
                    .insert(1, ".orbit/*.toml".to_string());
            },
            verify: |after, result, _, _| {
                assert!(
                    !after
                        .spec
                        .deny_modify
                        .iter()
                        .any(|rule| rule == "!.orbit/config.toml")
                );
                assert!(
                    result.managed_asset_warnings.iter().any(|warning| {
                        warning.contains("!.orbit/config.toml") && warning.contains(".orbit/*.toml")
                    }),
                    "expected config overlap warning: {:?}",
                    result.managed_asset_warnings
                );
                assert_modify_denied(after, ".orbit/config.toml", "overlapping config own deny");
            },
        },
        MergeCase {
            name: "uncertain overlap glob leaves shipped exception out with warning",
            mutate: |policy| {
                policy
                    .spec
                    .deny_modify
                    .retain(|rule| rule != "!.orbit/resources/**");
                policy.spec.deny_modify.push(".orbit/a**b/foo".to_string());
            },
            verify: |after, result, _, _| {
                assert!(
                    !after
                        .spec
                        .deny_modify
                        .iter()
                        .any(|rule| rule == "!.orbit/resources/**")
                );
                assert!(
                    result.managed_asset_warnings.iter().any(|warning| {
                        warning.contains("!.orbit/resources/**")
                            && warning.contains(".orbit/a**b/foo")
                    }),
                    "expected uncertain-overlap warning: {:?}",
                    result.managed_asset_warnings
                );
            },
        },
        MergeCase {
            name: "operator workspace-root deny `.` blocks every shipped .orbit exception",
            mutate: |policy| lock_workspace_root_before_orbit(policy, "."),
            verify: |after, result, _, _| assert_orbit_exceptions_skipped(after, result, "."),
        },
        MergeCase {
            name: "operator workspace-root deny `./` blocks every shipped .orbit exception",
            mutate: |policy| lock_workspace_root_before_orbit(policy, "./"),
            verify: |after, result, _, _| assert_orbit_exceptions_skipped(after, result, "./"),
        },
        MergeCase {
            name: "own deny at end of denyModify stays effective",
            mutate: |policy| {
                policy
                    .spec
                    .deny_modify
                    .push(".orbit/resources/**".to_string());
                policy.spec.deny_read.retain(|rule| rule != "**/.env.*");
            },
            verify: |after, result, _, _| {
                assert_eq!(result.refreshed_default_policies, 1);
                assert_modify_denied(
                    after,
                    ".orbit/resources/policies/default.yaml",
                    "trailing own deny",
                );
            },
        },
        MergeCase {
            name: "conflicting profile rule warns with rule and profile while adding other rules",
            mutate: |policy| {
                policy.spec.deny_read.retain(|rule| rule != "**/.env.*");
                policy.spec.deny_read.retain(|rule| rule != "**/*.env");
                policy.spec.fs_profiles.insert(
                    "env_reader".to_string(),
                    FsProfile {
                        read: vec!["**/.env.*".to_string()],
                        modify: Vec::new(),
                    },
                );
            },
            verify: |after, result, _, _| {
                assert_eq!(result.refreshed_default_policies, 1);
                assert!(
                    after.spec.deny_read.iter().any(|rule| rule == "**/*.env"),
                    "valid missing shipped rule must still be added: {:?}",
                    after.spec.deny_read
                );
                assert!(
                    !after.spec.deny_read.iter().any(|rule| rule == "**/.env.*"),
                    "conflicting rule must stay skipped"
                );
                assert!(
                    result.managed_asset_warnings.iter().any(|warning| {
                        warning.contains("**/.env.*") && warning.contains("env_reader")
                    }),
                    "warning must name both rule and profile: {:?}",
                    result.managed_asset_warnings
                );
            },
        },
        MergeCase {
            name: "merge preserves labels and stock dotenv opt-out across second start",
            mutate: |policy| {
                policy
                    .metadata
                    .labels
                    .insert("owner".to_string(), "ops".to_string());
                policy
                    .metadata
                    .annotations
                    .insert("orbit.stock-dotenv-sidecars".to_string(), "0".to_string());
                policy
                    .metadata
                    .annotations
                    .insert("custom.note".to_string(), "keep".to_string());
                policy.spec.deny_read.retain(|rule| rule != "**/*.env");
            },
            verify: |after, result, global_root, workspace_root| {
                assert_eq!(result.refreshed_default_policies, 1);
                assert!(after.spec.deny_read.iter().any(|rule| rule == "**/*.env"));
                assert_eq!(
                    after.metadata.labels.get("owner").map(String::as_str),
                    Some("ops")
                );
                assert_eq!(
                    after
                        .metadata
                        .annotations
                        .get("custom.note")
                        .map(String::as_str),
                    Some("keep")
                );
                assert_eq!(
                    after
                        .metadata
                        .annotations
                        .get("orbit.stock-dotenv-sidecars")
                        .map(String::as_str),
                    Some("0")
                );
                // Simulate a second start/release by clearing any defaults stamp
                // and opening the runtime again, then re-running `orbit init`.
                let _ = fs::remove_dir_all(global_root.join("state"));
                let _ = fs::create_dir_all(workspace_root);
                let _rt = orbit_core::composition::from_roots(global_root, workspace_root)
                    .expect("reopen runtime on second start");
                let second = init_workspace_at_root(
                    &orbit_common::Env::capture(),
                    global_root,
                    InitOptions {
                        global_only: true,
                        refresh_defaults: true,
                        ..Default::default()
                    },
                )
                .expect("second init after opt-out merge");
                assert_eq!(second.refreshed_default_policies, 0);
                let after_second =
                    read_policy(&global_root.join("resources/policies/default.yaml"));
                assert_eq!(
                    after_second
                        .metadata
                        .annotations
                        .get("orbit.stock-dotenv-sidecars")
                        .map(String::as_str),
                    Some("0"),
                    "opt-out annotation must survive second start and init"
                );
                let def = PolicyDef::from_resource(after_second, true);
                assert!(
                    !def.skip_rustdoc_env_pages,
                    "rustdoc Env exception must stay off after second start"
                );
                assert!(
                    !def.check_path(
                        "implementer",
                        FsOperation::Modify,
                        "target/doc/macro.env.html"
                    )
                    .expect("check macro.env.html")
                    .allowed
                );
            },
        },
        MergeCase {
            name: "only orbit init --force resets customized policy",
            mutate: |policy| {
                policy.spec.deny_read.retain(|rule| rule != "**/.env.*");
                policy.spec.deny_modify.retain(|rule| rule != "**/.env.*");
                policy.spec.deny_read.push("**/operator.secret".to_string());
                policy.spec.deny_modify.push("**/operator.lock".to_string());
                policy.spec.fs_profiles.insert(
                    "operator_custom".to_string(),
                    FsProfile {
                        read: vec!["**".to_string()],
                        modify: vec!["notes/**".to_string()],
                    },
                );
            },
            verify: |after, result, global_root, workspace_root| {
                let env = orbit_common::Env::capture();
                let policy_path = global_root.join("resources/policies/default.yaml");
                assert_eq!(result.refreshed_default_policies, 1);
                assert!(
                    after
                        .spec
                        .deny_read
                        .iter()
                        .any(|r| r == "**/operator.secret")
                );
                assert!(
                    after
                        .spec
                        .deny_modify
                        .iter()
                        .any(|r| r == "**/operator.lock")
                );
                assert!(after.spec.fs_profiles.contains_key("operator_custom"));
                assert!(after.spec.deny_read.iter().any(|r| r == "**/.env.*"));

                // Second ordinary init is a no-op.
                let noop = init_workspace_at_root(
                    &env,
                    global_root,
                    InitOptions {
                        global_only: true,
                        refresh_defaults: true,
                        ..Default::default()
                    },
                )
                .expect("second ordinary init");
                assert_eq!(noop.refreshed_default_policies, 0);

                // `orbit workspace init` (including `--force`) merges without resetting.
                let mut before_ws = read_policy(&policy_path);
                before_ws.spec.deny_modify.retain(|r| r != "**/*.env");
                write_policy(&policy_path, &before_ws);
                let ws_res = init_workspace_at_root(
                    &env,
                    workspace_root,
                    InitOptions {
                        global_root_override: Some(global_root.to_path_buf()),
                        force: true,
                        refresh_defaults: true,
                        config_seed: Some(ConfigSeed::default()),
                        ..Default::default()
                    },
                )
                .expect("workspace init --force keeps global policy customizations");
                assert_eq!(ws_res.refreshed_default_policies, 1);
                let after_ws = read_policy(&policy_path);
                assert!(
                    after_ws
                        .spec
                        .deny_read
                        .iter()
                        .any(|r| r == "**/operator.secret")
                );
                assert!(after_ws.spec.fs_profiles.contains_key("operator_custom"));
                assert!(after_ws.spec.deny_modify.iter().any(|r| r == "**/*.env"));

                // Only `orbit init --force` resets the global default policy.
                let forced = init_workspace_at_root(
                    &env,
                    global_root,
                    InitOptions {
                        global_only: true,
                        force: true,
                        refresh_defaults: true,
                        config_seed: Some(ConfigSeed::default()),
                        ..Default::default()
                    },
                )
                .expect("orbit init --force resets default policy");
                assert_eq!(forced.refreshed_default_policies, 1);
                let after_force = read_policy(&policy_path);
                assert!(
                    !after_force
                        .spec
                        .deny_read
                        .iter()
                        .any(|r| r == "**/operator.secret")
                );
                assert!(!after_force.spec.fs_profiles.contains_key("operator_custom"));
                assert!(after_force.spec.deny_read.iter().any(|r| r == "**/.env.*"));
            },
        },
    ];

    let env = orbit_common::Env::capture();
    for case in cases {
        let temp = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");
        let global_root = temp.path().join("global/.orbit");
        let workspace_root = temp.path().join("workspace/.orbit");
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
        .expect(case.name);

        let policy_path = global_root.join("resources/policies/default.yaml");
        let mut policy = read_policy(&policy_path);
        (case.mutate)(&mut policy);
        write_policy(&policy_path, &policy);

        let result = init_workspace_at_root(
            &env,
            &global_root,
            InitOptions {
                global_only: true,
                refresh_defaults: true,
                ..Default::default()
            },
        )
        .expect(case.name);
        let after = read_policy(&policy_path);
        (case.verify)(&after, &result, &global_root, &workspace_root);
    }
}

// Related boundary scenarios share the isolated table fixture.

/// Regression [ORB-44615]: an unannotated older default policy that carries
/// only YAML comments (no labels, no `"0"` annotation, and no custom rules)
/// and is missing a shipped rule must keep `orbit.stock-dotenv-sidecars` off
/// across both the merge rewrite (which drops YAML comments) and any later
/// `orbit init` or version startup.
#[test]
fn commented_unannotated_older_default_policy_stays_opted_out_after_merge_rewrite() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "commented_unannotated_older_default_policy_stays_opted_out_after_merge_rewrite",
    ) {
        return;
    }

    use orbit_types::policy::{
        FsOperation, PolicyDef, PolicyTimestamp, STOCK_DOTENV_SIDECAR_ANNOTATION,
    };
    use std::time::SystemTime;

    let env = orbit_common::Env::capture();
    let temp = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");
    let global_root = temp.path().join("global/.orbit");
    let workspace_root = temp.path().join("workspace/.orbit");
    let policy_path = global_root.join("resources/policies/default.yaml");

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

    let bundled = include_str!("../../../assets/policies/default.yaml");
    let mut older_def = PolicyDef::from_resource(
        orbit_common::protocol::yaml::parse_policy_resource(bundled, "shipped default")
            .expect("shipped default"),
        false,
    );
    let then = PolicyTimestamp::try_from(SystemTime::now()).expect("timestamp");
    older_def.created_at = Some(then);
    older_def.updated_at = Some(then);
    older_def.deny_read.retain(|rule| rule != "**/*.env");
    let commented_older = format!(
        "# operator keeps strict dotenv handling\n{}",
        serde_yaml::to_string(&older_def.to_resource(false)).expect("older rendered yaml")
    );
    fs::write(&policy_path, commented_older).expect("write commented older default policy");

    let first = init_workspace_at_root(
        &env,
        &global_root,
        InitOptions {
            global_only: true,
            refresh_defaults: true,
            ..Default::default()
        },
    )
    .expect("first merge adds missing rule");
    assert_eq!(first.refreshed_default_policies, 1);

    let after_first = orbit_common::protocol::yaml::parse_policy_resource(
        &fs::read_to_string(&policy_path).expect("read merged policy"),
        "merged policy",
    )
    .expect("parse merged policy");
    assert!(
        after_first.spec.deny_read.iter().any(|r| r == "**/*.env"),
        "missing shipped rule must be added"
    );
    assert_eq!(
        after_first
            .metadata
            .annotations
            .get(STOCK_DOTENV_SIDECAR_ANNOTATION)
            .map(String::as_str),
        Some("0"),
        "merge rewrite of commented unannotated policy must record opt-out"
    );
    let first_def = PolicyDef::from_resource(after_first, true);
    assert!(
        !first_def.skip_rustdoc_env_pages,
        "rustdoc Env exception must stay off after first merge"
    );

    // Simulate a subsequent version startup by resetting the defaults stamp,
    // reopening the runtime, and running `orbit init` again.
    let _ = fs::remove_dir_all(global_root.join("state"));
    let stamp = global_root.join("resources/.orbit-global-defaults.json");
    if stamp.exists() {
        fs::write(&stamp, "{}").expect("reset defaults stamp");
    }
    let _ = fs::create_dir_all(&workspace_root);
    let runtime = orbit_core::composition::from_roots(&global_root, &workspace_root)
        .expect("reopen runtime on second start");
    assert!(
        !runtime.base().policy_engine().def().skip_rustdoc_env_pages,
        "rustdoc Env exception must stay off on second startup"
    );
    assert!(
        !runtime
            .base()
            .policy_engine()
            .check(
                "implementer",
                FsOperation::Modify,
                "target/doc/macro.env.html",
            )
            .expect("check macro.env.html")
            .allowed,
        "target/doc/macro.env.html must remain denied after second startup"
    );
    drop(runtime);

    let second = init_workspace_at_root(
        &env,
        &global_root,
        InitOptions {
            global_only: true,
            refresh_defaults: true,
            ..Default::default()
        },
    )
    .expect("second init after merge");
    assert_eq!(second.refreshed_default_policies, 0);

    let after_second = orbit_common::protocol::yaml::parse_policy_resource(
        &fs::read_to_string(&policy_path).expect("read policy after second init"),
        "policy after second init",
    )
    .expect("parse policy after second init");
    assert_eq!(
        after_second
            .metadata
            .annotations
            .get(STOCK_DOTENV_SIDECAR_ANNOTATION)
            .map(String::as_str),
        Some("0"),
        "opt-out annotation must survive second startup and init"
    );
    let second_def = PolicyDef::from_resource(after_second, true);
    assert!(
        !second_def.skip_rustdoc_env_pages,
        "rustdoc Env exception must stay off after second init"
    );
}

/// Regression [ORB-44631]: a canonical unannotated default policy with a
/// custom deny rule (so `primary_matches_unannotated_render` is true) that is
/// missing a shipped rule must receive `orbit.stock-dotenv-sidecars: "0"` on
/// the merge rewrite and keep `skip_rustdoc_env_pages` off on later init and
/// startup.
#[test]
fn canonical_unannotated_custom_deny_stays_opted_out_after_merge_rewrite() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "canonical_unannotated_custom_deny_stays_opted_out_after_merge_rewrite",
    ) {
        return;
    }

    use orbit_types::policy::{
        FsOperation, PolicyDef, PolicyTimestamp, STOCK_DOTENV_SIDECAR_ANNOTATION,
    };
    use std::time::SystemTime;

    let env = orbit_common::Env::capture();
    let temp = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");
    let global_root = temp.path().join("global/.orbit");
    let workspace_root = temp.path().join("workspace/.orbit");
    let policy_path = global_root.join("resources/policies/default.yaml");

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

    let bundled = include_str!("../../../assets/policies/default.yaml");
    let mut older_def = PolicyDef::from_resource(
        orbit_common::protocol::yaml::parse_policy_resource(bundled, "shipped default")
            .expect("shipped default"),
        false,
    );
    let then = PolicyTimestamp::try_from(SystemTime::now()).expect("timestamp");
    older_def.created_at = Some(then);
    older_def.updated_at = Some(then);
    older_def.deny_read.retain(|rule| rule != "**/*.env");
    older_def.deny_read.insert(0, "vault/**".to_string());
    let canonical_custom =
        serde_yaml::to_string(&older_def.to_resource(false)).expect("canonical custom yaml");
    assert!(
        !canonical_custom.contains(STOCK_DOTENV_SIDECAR_ANNOTATION),
        "fixture must be unannotated"
    );
    fs::write(&policy_path, &canonical_custom).expect("write canonical custom default policy");

    let first = init_workspace_at_root(
        &env,
        &global_root,
        InitOptions {
            global_only: true,
            refresh_defaults: true,
            ..Default::default()
        },
    )
    .expect("first merge adds missing rule");
    assert_eq!(first.refreshed_default_policies, 1);

    let after_first = orbit_common::protocol::yaml::parse_policy_resource(
        &fs::read_to_string(&policy_path).expect("read merged policy"),
        "merged policy",
    )
    .expect("parse merged policy");
    assert!(
        after_first
            .spec
            .deny_read
            .iter()
            .any(|rule| rule == "**/*.env"),
        "missing shipped rule must be added"
    );
    assert!(
        after_first
            .spec
            .deny_read
            .iter()
            .any(|rule| rule == "vault/**"),
        "custom deny rule must be kept: {:?}",
        after_first.spec.deny_read
    );
    assert_eq!(
        after_first
            .metadata
            .annotations
            .get(STOCK_DOTENV_SIDECAR_ANNOTATION)
            .map(String::as_str),
        Some("0"),
        "merge rewrite of canonical unannotated custom policy must record opt-out"
    );
    let first_def = PolicyDef::from_resource(after_first, true);
    assert!(
        !first_def.skip_rustdoc_env_pages,
        "rustdoc Env exception must stay off after first merge"
    );

    let _ = fs::remove_dir_all(global_root.join("state"));
    let stamp = global_root.join("resources/.orbit-global-defaults.json");
    if stamp.exists() {
        fs::write(&stamp, "{}").expect("reset defaults stamp");
    }
    let _ = fs::create_dir_all(&workspace_root);
    let runtime = orbit_core::composition::from_roots(&global_root, &workspace_root)
        .expect("reopen runtime on second start");
    assert!(
        !runtime.base().policy_engine().def().skip_rustdoc_env_pages,
        "rustdoc Env exception must stay off on second startup"
    );
    assert!(
        !runtime
            .base()
            .policy_engine()
            .check(
                "implementer",
                FsOperation::Modify,
                "target/doc/macro.env.html",
            )
            .expect("check macro.env.html")
            .allowed,
        "target/doc/macro.env.html must remain denied after second startup"
    );
    drop(runtime);

    let second = init_workspace_at_root(
        &env,
        &global_root,
        InitOptions {
            global_only: true,
            refresh_defaults: true,
            ..Default::default()
        },
    )
    .expect("second init after merge");
    assert_eq!(second.refreshed_default_policies, 0);

    let after_second = orbit_common::protocol::yaml::parse_policy_resource(
        &fs::read_to_string(&policy_path).expect("read policy after second init"),
        "policy after second init",
    )
    .expect("parse policy after second init");
    assert_eq!(
        after_second
            .metadata
            .annotations
            .get(STOCK_DOTENV_SIDECAR_ANNOTATION)
            .map(String::as_str),
        Some("0"),
        "opt-out annotation must survive second startup and init"
    );
    let second_def = PolicyDef::from_resource(after_second, true);
    assert!(
        !second_def.skip_rustdoc_env_pages,
        "rustdoc Env exception must stay off after second init"
    );
}

/// An exact older stock file that is missing only a shipped rule keeps the
/// upgrade path: the merge does not stamp `orbit.stock-dotenv-sidecars: "0"`,
/// and a later startup turns the exception on once the body matches.
#[test]
fn exact_older_stock_missing_shipped_rule_keeps_dotenv_upgrade_path() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "exact_older_stock_missing_shipped_rule_keeps_dotenv_upgrade_path",
    ) {
        return;
    }

    use orbit_types::policy::{PolicyDef, PolicyTimestamp, STOCK_DOTENV_SIDECAR_ANNOTATION};
    use std::time::SystemTime;

    let env = orbit_common::Env::capture();
    let temp = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");
    let global_root = temp.path().join("global/.orbit");
    let workspace_root = temp.path().join("workspace/.orbit");
    let policy_path = global_root.join("resources/policies/default.yaml");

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

    let bundled = include_str!("../../../assets/policies/default.yaml");
    let mut older_def = PolicyDef::from_resource(
        orbit_common::protocol::yaml::parse_policy_resource(bundled, "shipped default")
            .expect("shipped default"),
        false,
    );
    let then = PolicyTimestamp::try_from(SystemTime::now()).expect("timestamp");
    older_def.created_at = Some(then);
    older_def.updated_at = Some(then);
    older_def.deny_read.retain(|rule| rule != "**/*.env");
    let older_rendered =
        serde_yaml::to_string(&older_def.to_resource(false)).expect("older rendered yaml");
    fs::write(&policy_path, &older_rendered).expect("write exact older stock missing a rule");

    let first = init_workspace_at_root(
        &env,
        &global_root,
        InitOptions {
            global_only: true,
            refresh_defaults: true,
            ..Default::default()
        },
    )
    .expect("first merge adds missing rule");
    assert_eq!(first.refreshed_default_policies, 1);

    let after_first = orbit_common::protocol::yaml::parse_policy_resource(
        &fs::read_to_string(&policy_path).expect("read merged policy"),
        "merged policy",
    )
    .expect("parse merged policy");
    assert!(
        after_first
            .spec
            .deny_read
            .iter()
            .any(|rule| rule == "**/*.env"),
        "missing shipped rule must be added"
    );
    assert_eq!(
        after_first
            .metadata
            .annotations
            .get(STOCK_DOTENV_SIDECAR_ANNOTATION)
            .map(String::as_str),
        None,
        "exact older stock missing only a shipped rule must not be stamped opted out"
    );
    let first_def = PolicyDef::from_resource(after_first, true);
    assert!(
        !first_def.skip_rustdoc_env_pages,
        "exception stays off until a later run sees the restored stock body"
    );

    let _ = fs::remove_dir_all(global_root.join("state"));
    let stamp = global_root.join("resources/.orbit-global-defaults.json");
    if stamp.exists() {
        fs::write(&stamp, "{}").expect("reset defaults stamp");
    }
    let _ = fs::create_dir_all(&workspace_root);
    let runtime = orbit_core::composition::from_roots(&global_root, &workspace_root)
        .expect("reopen runtime on second start");
    assert!(
        runtime.base().policy_engine().def().skip_rustdoc_env_pages,
        "later startup must turn the exception on for restored exact older stock"
    );
    drop(runtime);

    let upgraded = orbit_common::protocol::yaml::parse_policy_resource(
        &fs::read_to_string(&policy_path).expect("read upgraded policy"),
        "upgraded policy",
    )
    .expect("parse upgraded policy");
    assert_eq!(
        upgraded
            .metadata
            .annotations
            .get(STOCK_DOTENV_SIDECAR_ANNOTATION)
            .map(String::as_str),
        Some("1"),
        "upgrade must record orbit.stock-dotenv-sidecars: \"1\""
    );
}

#[test]
fn force_swap_rolls_back_on_error_and_persists_backup_on_rollback_failure() {
    use orbit_core::bootstrap::init::{SwapFaults, swap_paths_with_rollback_for_test};
    use std::cell::Cell;
    use std::io;

    let temp = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");

    // Case 1: backup-dir mkdir fails on item #2 after item #1 was swapped -> item #1 restored.
    {
        let root = temp.path().join("case1/root");
        let stage = temp.path().join("case1/stage");
        fs::create_dir_all(root.join("resources")).expect("root resources");
        fs::create_dir_all(stage.join("resources")).expect("stage resources");
        fs::write(root.join("a.txt"), b"orig-a").expect("orig a");
        fs::write(stage.join("a.txt"), b"new-a").expect("new a");
        fs::write(root.join("resources/b.txt"), b"orig-b").expect("orig b");
        fs::write(stage.join("resources/b.txt"), b"new-b").expect("new b");
        let backup = tempfile::Builder::new()
            .prefix(".bk-")
            .tempdir_in(&root)
            .expect("backup");
        let calls = Cell::new(0usize);
        let err = swap_paths_with_rollback_for_test(
            &root,
            &stage,
            backup,
            &["a.txt", "resources/b.txt"],
            SwapFaults {
                rename: Box::new(|src, dst| fs::rename(src, dst)),
                mkdir: Box::new(move |dir| {
                    let n = calls.get();
                    calls.set(n + 1);
                    if n == 1 {
                        Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "simulated mkdir failure",
                        ))
                    } else {
                        fs::create_dir_all(dir)
                    }
                }),
            },
        )
        .expect_err("second backup mkdir must fail");
        assert!(
            err.to_string().contains("previous state restored"),
            "clean rollback should report restoration: {err}"
        );
        assert_eq!(fs::read(root.join("a.txt")).expect("a restored"), b"orig-a");
        assert_eq!(
            fs::read(root.join("resources/b.txt")).expect("b untouched"),
            b"orig-b"
        );
    }

    // Case 2: install of item #2 fails AND rollback rename of item #1 fails ->
    // backup directory is preserved on disk and named in the error message.
    {
        let root = temp.path().join("case2/root");
        let stage = temp.path().join("case2/stage");
        fs::create_dir_all(&root).expect("root");
        fs::create_dir_all(&stage).expect("stage");
        fs::write(root.join("a.txt"), b"orig-a").expect("orig a");
        fs::write(stage.join("a.txt"), b"new-a").expect("new a");
        fs::write(root.join("b.txt"), b"orig-b").expect("orig b");
        fs::write(stage.join("b.txt"), b"new-b").expect("new b");
        let backup = tempfile::Builder::new()
            .prefix(".bk-")
            .tempdir_in(&root)
            .expect("backup");
        let backup_path = backup.path().to_path_buf();
        let err = swap_paths_with_rollback_for_test(
            &root,
            &stage,
            backup,
            &["a.txt", "b.txt"],
            SwapFaults {
                rename: Box::new(|src, dst| {
                    // Fail installing staged b.txt into live root.
                    if src.ends_with("b.txt") && dst.ends_with("b.txt") && !src.starts_with(dst) {
                        let s = src.to_string_lossy();
                        if s.contains("stage") {
                            return Err(io::Error::new(
                                io::ErrorKind::PermissionDenied,
                                "simulated install failure",
                            ));
                        }
                        if s.contains(".bk-") {
                            return Err(io::Error::new(
                                io::ErrorKind::PermissionDenied,
                                "simulated rollback failure",
                            ));
                        }
                    }
                    // Fail restoring a.txt from backup.
                    if src.to_string_lossy().contains(".bk-") && dst.ends_with("a.txt") {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "simulated a.txt restore failure",
                        ));
                    }
                    fs::rename(src, dst)
                }),
                mkdir: Box::new(|dir| fs::create_dir_all(dir)),
            },
        )
        .expect_err("install + rollback failure must error");
        let msg = err.to_string();
        assert!(
            !msg.contains("previous state restored"),
            "failed rollback must never claim restoration: {msg}"
        );
        assert!(
            msg.contains(&backup_path.display().to_string()),
            "error must name preserved backup path: {msg}"
        );
        assert!(
            backup_path.is_dir(),
            "backup dir must remain on disk when rollback fails: {}",
            backup_path.display()
        );
        assert_eq!(
            fs::read(backup_path.join("a.txt")).expect("preserved orig-a"),
            b"orig-a"
        );
        assert_eq!(
            fs::read(backup_path.join("b.txt")).expect("preserved orig-b"),
            b"orig-b"
        );
    }
}

#[test]
fn init_global_tx_rollback_restores_state_for_force_and_wipe_all() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "init_global_tx_rollback_restores_state_for_force_and_wipe_all",
    ) {
        return;
    }

    use orbit_core::bootstrap::init::init_global_tx;

    let env = orbit_common::Env::capture();
    for wipe_all in [false, true] {
        let label = if wipe_all { "wipe_all" } else { "force" };
        let temp = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");
        let global_root = temp.path().join("global/.orbit");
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
        .expect("seed initial global root");

        let bin_file = global_root.join("bin/sentinel");
        let tasks_file = global_root.join("tasks/sentinel.db");
        let hosts_file = global_root.join("hosts.toml");
        let workspaces_file = global_root.join("workspaces.json");
        let gen_lock = global_root.join(".generation.lock");
        let policy_file = global_root.join("resources/policies/default.yaml");
        let config_file = global_root.join("config.toml");
        for (path, bytes) in [
            (&bin_file, b"binary".as_slice()),
            (&tasks_file, b"tasks".as_slice()),
            (&hosts_file, b"hosts".as_slice()),
            (&workspaces_file, b"workspaces".as_slice()),
            (&gen_lock, b"gen-lock".as_slice()),
        ] {
            fs::create_dir_all(path.parent().expect("parent")).expect("parent dir");
            fs::write(path, bytes).expect("write sentinel");
        }
        let mut policy = fs::read_to_string(&policy_file).expect("read policy");
        policy.push_str("\n# custom-rollback-marker\n");
        fs::write(&policy_file, &policy).expect("write customized policy");
        let config_before = fs::read(&config_file).expect("read original config");
        #[cfg(unix)]
        let gen_ino_before = {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(&gen_lock).expect("gen lock meta").ino()
        };

        let (_, reset_tx) = init_global_tx(
            &env,
            Some(&global_root),
            InitOptions {
                force: !wipe_all,
                wipe_all,
                refresh_defaults: true,
                config_seed: Some(ConfigSeed::default()),
                ..Default::default()
            },
        )
        .unwrap_or_else(|error| panic!("{label} init_global_tx failed: {error}"));
        let tx = reset_tx.unwrap_or_else(|| panic!("{label} must return a live GlobalResetTx"));

        // While the transaction is open, the swap has already landed.
        let swapped_policy = fs::read_to_string(&policy_file).expect("read swapped policy");
        assert!(
            !swapped_policy.contains("# custom-rollback-marker"),
            "{label}: swap should have replaced customized policy"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                fs::metadata(&gen_lock).expect("gen lock meta mid-tx").ino(),
                gen_ino_before,
                "{label}: .generation.lock inode must survive swap in place"
            );
        }

        let err = tx.rollback("simulated post-init failure".to_string());
        assert!(
            err.to_string().contains("previous state restored"),
            "{label}: clean rollback should report restoration: {err}"
        );
        assert_eq!(fs::read(&bin_file).expect("bin restored"), b"binary");
        assert_eq!(fs::read(&tasks_file).expect("tasks restored"), b"tasks");
        assert_eq!(fs::read(&hosts_file).expect("hosts restored"), b"hosts");
        assert_eq!(
            fs::read(&workspaces_file).expect("workspaces restored"),
            b"workspaces"
        );
        assert_eq!(
            fs::read(&config_file).expect("config restored"),
            config_before
        );
        assert_eq!(
            fs::read_to_string(&policy_file).expect("policy restored"),
            policy
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                fs::metadata(&gen_lock)
                    .expect("gen lock meta after rollback")
                    .ino(),
                gen_ino_before,
                "{label}: .generation.lock inode must survive rollback in place"
            );
        }
    }
}

#[test]
fn absent_root_destructive_init_holds_exclusive_lock_from_creation_through_swap() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "absent_root_destructive_init_holds_exclusive_lock_from_creation_through_swap",
    ) {
        return;
    }

    use orbit_common::fs::generation::acquire_exclusive_maintenance;
    use orbit_core::bootstrap::init::{ensure_exclusive_maintenance_root, init_global_tx_locked};

    let env = orbit_common::Env::capture();
    for wipe_all in [false, true] {
        let label = if wipe_all { "wipe_all" } else { "force" };
        let temp = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");
        let absent_root = temp.path().join("fresh/.orbit");
        assert!(!absent_root.exists(), "{label}: root starts absent");

        let (guard, normalized) =
            ensure_exclusive_maintenance_root(&absent_root).expect("create and lock absent root");
        assert_eq!(normalized, absent_root);
        let gen_lock = absent_root.join(".generation.lock");
        assert!(gen_lock.is_file(), "{label}: lock created with root");
        #[cfg(unix)]
        let lock_ino_initial = {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(&gen_lock).expect("lock meta").ino()
        };

        // A competing join / maintenance caller must refuse immediately while
        // the absent-root guard is held.
        let competing = acquire_exclusive_maintenance(&absent_root);
        assert!(
            competing.is_err(),
            "{label}: competing maintenance lock must refuse while guard is held"
        );
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let lock_file = fs::OpenOptions::new()
                .read(true)
                .open(&gen_lock)
                .expect("open generation lock");
            // SAFETY: `lock_file` is an open file descriptor owned by this scope.
            let rc = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) };
            assert_ne!(
                rc, 0,
                "{label}: competing shared join must block while absent-root guard is held"
            );
        }

        let (_, reset_tx) = init_global_tx_locked(
            &env,
            Some(&normalized),
            InitOptions {
                force: !wipe_all,
                wipe_all,
                refresh_defaults: true,
                config_seed: Some(ConfigSeed::default()),
                ..Default::default()
            },
            guard,
        )
        .unwrap_or_else(|error| panic!("{label} init_global_tx_locked failed: {error}"));
        let tx = reset_tx.unwrap_or_else(|| panic!("{label} must return GlobalResetTx"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                fs::metadata(&gen_lock).expect("lock meta after swap").ino(),
                lock_ino_initial,
                "{label}: .generation.lock inode must stay identical across swap"
            );
        }
        // Still exclusively locked while `tx` is live, even though `guard` was
        // moved into `tx`.
        assert!(
            acquire_exclusive_maintenance(&absent_root).is_err(),
            "{label}: lock remains held while GlobalResetTx is live"
        );
        assert!(tx.commit().is_empty(), "{label}: commit warnings");
        assert!(
            acquire_exclusive_maintenance(&absent_root).is_ok(),
            "{label}: lock releases cleanly when GlobalResetTx commits"
        );
    }
}

#[test]
fn prepare_destructive_init_root_rejects_trailing_slash_dot_and_product_mismatch() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "prepare_destructive_init_root_rejects_trailing_slash_dot_and_product_mismatch",
    ) {
        return;
    }

    use orbit_core::bootstrap::init::prepare_destructive_init_root;

    let temp = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");
    // Foreign product marker must fail BEFORE any lock files are created.
    let foreign = temp.path().join("foreign");
    fs::create_dir_all(&foreign).expect("foreign dir");
    fs::write(foreign.join(".orbit-product"), "other-product:v1\n").expect("foreign marker");
    let err = prepare_destructive_init_root(&foreign).expect_err("foreign product must refuse");
    assert!(
        err.to_string().contains("product"),
        "expected product ownership error: {err}"
    );
    assert!(
        !foreign.join(".generation.lock").exists(),
        "product mismatch must fail before creating lock files"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let outside = temp.path().join("outside");
        fs::create_dir_all(&outside).expect("outside dir");
        let alias = temp.path().join("alias");
        symlink(&outside, &alias).expect("symlink alias -> outside");
        for suffix in ["", "/", "/."] {
            let candidate = PathBuf::from(format!("{}{suffix}", alias.display()));
            let err =
                prepare_destructive_init_root(&candidate).expect_err("symlink alias must refuse");
            assert!(
                err.to_string().contains("symlink"),
                "expected symlink error for {candidate:?}: {err}"
            );
        }
        assert!(
            !outside.join(".generation.lock").exists(),
            "symlink refusal must not create locks in target"
        );
    }
}

#[test]
fn init_global_tx_holds_lock_until_finish_and_rejects_wrong_root_guard() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "init_global_tx_holds_lock_until_finish_and_rejects_wrong_root_guard",
    ) {
        return;
    }

    use orbit_common::fs::generation::acquire_exclusive_maintenance;
    use orbit_core::bootstrap::init::{
        ensure_exclusive_maintenance_root, init_global_tx, init_global_tx_locked,
    };

    let env = orbit_common::Env::capture();
    let temp = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");

    // (a) Guard bound to root A must be refused when passed for root B.
    let root_a = temp.path().join("root-a/.orbit");
    let root_b = temp.path().join("root-b/.orbit");
    fs::create_dir_all(&root_b).expect("root B dir");
    let (guard_a, _) = ensure_exclusive_maintenance_root(&root_a).expect("lock root A");
    let err = init_global_tx_locked(
        &env,
        Some(&root_b),
        InitOptions {
            wipe_all: true,
            refresh_defaults: true,
            config_seed: Some(ConfigSeed::default()),
            ..Default::default()
        },
        guard_a,
    )
    .err()
    .expect("wrong-root guard must be rejected");
    assert!(
        err.to_string().contains("maintenance guard is bound to"),
        "expected root-binding error: {err}"
    );
    assert!(
        !root_b.join("config.toml").exists() && !root_b.join("resources").exists(),
        "rejected wrong-root call must not modify target root"
    );

    // (b) Returned `GlobalResetTx` from `init_global_tx` keeps exclusive lock
    // held against a competing shared join (`flock(LOCK_SH|LOCK_NB)`) until
    // commit, rollback, or Drop finishes.
    #[cfg(unix)]
    fn assert_shared_join_blocked(root: &Path, expected_blocked: bool, label: &str) {
        use std::os::unix::io::AsRawFd;
        let lock_file = fs::OpenOptions::new()
            .read(true)
            .open(root.join(".generation.lock"))
            .expect("open generation lock");
        // SAFETY: `lock_file` is an open file descriptor owned by this scope.
        let rc = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) };
        if expected_blocked {
            assert_ne!(
                rc, 0,
                "{label}: competing shared join must be blocked while GlobalResetTx is live"
            );
        } else {
            assert_eq!(
                rc, 0,
                "{label}: competing shared join must succeed after GlobalResetTx finishes"
            );
        }
    }

    for (mode, action) in [("commit", 0u8), ("rollback", 1u8), ("drop", 2u8)] {
        let root = temp.path().join(format!("tx-{mode}/.orbit"));
        let (_, reset_tx) = init_global_tx(
            &env,
            Some(&root),
            InitOptions {
                wipe_all: true,
                refresh_defaults: true,
                config_seed: Some(ConfigSeed::default()),
                ..Default::default()
            },
        )
        .unwrap_or_else(|error| panic!("{mode} init_global_tx failed: {error}"));
        let tx = reset_tx.unwrap_or_else(|| panic!("{mode} must return live GlobalResetTx"));

        assert!(
            acquire_exclusive_maintenance(&root).is_err(),
            "{mode}: lock must stay held while GlobalResetTx is live"
        );
        #[cfg(unix)]
        assert_shared_join_blocked(&root, true, mode);

        match action {
            0 => {
                assert!(tx.commit().is_empty(), "{mode}: commit warnings");
            }
            1 => {
                let err = tx.rollback("simulated failure".to_string());
                assert!(
                    err.to_string().contains("previous state restored"),
                    "{mode}: clean rollback expected: {err}"
                );
            }
            _ => drop(tx),
        }

        #[cfg(unix)]
        assert_shared_join_blocked(&root, false, mode);
        assert!(
            acquire_exclusive_maintenance(&root).is_ok(),
            "{mode}: lock must release cleanly after GlobalResetTx finishes"
        );
    }
}

#[test]
fn init_workspace_at_root_global_force_and_wipe_on_absent_root_use_maintenance_lock() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "init_workspace_at_root_global_force_and_wipe_on_absent_root_use_maintenance_lock",
    ) {
        return;
    }

    let env = orbit_common::Env::capture();
    for wipe_all in [false, true] {
        let label = if wipe_all { "wipe_all" } else { "force" };
        let temp = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");
        let absent_root = temp.path().join("fresh/.orbit");
        assert!(!absent_root.exists(), "{label}: root starts absent");

        init_workspace_at_root(
            &env,
            &absent_root,
            InitOptions {
                global_only: true,
                force: !wipe_all,
                wipe_all,
                refresh_defaults: true,
                config_seed: Some(ConfigSeed::default()),
                ..Default::default()
            },
        )
        .unwrap_or_else(|error| panic!("{label} init_workspace_at_root failed: {error}"));

        assert!(
            absent_root.join(".generation.lock").is_file(),
            "{label}: absent-root global init_workspace_at_root must acquire .generation.lock"
        );
        assert!(
            absent_root.join(".generation-admission.lock").is_file(),
            "{label}: absent-root global init_workspace_at_root must acquire admission lock"
        );
        assert!(absent_root.join("config.toml").is_file());
        assert!(absent_root.join("resources/executors").is_dir());
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let temp = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("tempdir");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&outside).expect("outside dir");
        let alias = temp.path().join("alias");
        symlink(&outside, &alias).expect("symlink alias -> outside");
        let err = init_workspace_at_root(
            &env,
            &PathBuf::from(format!("{}/", alias.display())),
            InitOptions {
                global_only: true,
                force: true,
                refresh_defaults: true,
                config_seed: Some(ConfigSeed::default()),
                ..Default::default()
            },
        )
        .expect_err("symlinked global_only force root must refuse");
        assert!(
            err.to_string().contains("symlink"),
            "expected symlink error: {err}"
        );
        assert!(
            !outside.join(".generation.lock").exists(),
            "symlink refusal must not create locks in target"
        );
    }
}
