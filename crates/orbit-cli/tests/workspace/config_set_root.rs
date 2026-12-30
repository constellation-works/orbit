//! `orbit --root <dir> config set` with no distinct workspace layer.
//!
//! `--root` pins one config root for both layers, so a bare `config set` has
//! no workspace file to edit. It must refuse with a message that names
//! `--global` and the file that flag edits, and leave every config file
//! untouched; `--global` against the same root must then apply the edit.

#![allow(missing_docs)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use std::fs;
use std::path::PathBuf;
use tempfile::{TempDir, tempdir};

use crate::git_repo::SeededRepo;

struct Fixture {
    _temp: TempDir,
    home: PathBuf,
    repo: PathBuf,
    root: PathBuf,
}

impl Fixture {
    fn initialized_with_workspace() -> Self {
        Self::initialized(true)
    }

    fn layered() -> Self {
        Self::initialized(false)
    }

    fn initialized(override_root: bool) -> Self {
        let temp = tempdir().expect("tempdir");
        let root = if override_root {
            temp.path().join("repo/scratch-root")
        } else {
            temp.path().join("home/.orbit")
        };
        let home = temp.path().join("home");
        let repo = temp.path().join("repo");
        let fixture = Self {
            _temp: temp,
            home,
            repo,
            root,
        };
        fs::create_dir_all(&fixture.home).expect("home");
        fs::create_dir_all(&fixture.repo).expect("repo");
        SeededRepo::new(&fixture.repo)
            .branch("agent-main")
            .identity("test", "test@example.invalid")
            .empty_commit("init")
            .build();
        let root = fixture.root.to_string_lossy().into_owned();
        let prefix = if override_root {
            vec!["--root", &root]
        } else {
            vec![]
        };
        let mut args = prefix.clone();
        args.extend([
            "init",
            "--non-interactive",
            "--machine-name",
            "config-root-host",
            "--task-prefix",
            "CR",
        ]);
        fixture.orbit(&args).success();
        let mut args = prefix;
        args.extend(["workspace", "init"]);
        fixture.orbit(&args).success();
        fixture
    }

    fn global_config(&self) -> PathBuf {
        self.root.join("config.toml")
    }

    fn orbit(&self, args: &[&str]) -> assert_cmd::assert::Assert {
        let mut command = cargo_bin_cmd!("orbit");
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .args(args);
        command.assert()
    }
}

#[test]
fn config_get_toml_only_table_names_the_config_files_to_read() {
    if crate::isolated_test::run_in_child(
        "config_set_root::config_get_toml_only_table_names_the_config_files_to_read",
    ) {
        return;
    }
    let fixture = Fixture::layered();
    let root = fixture.root.to_string_lossy().into_owned();
    for json in [true, false] {
        let mut args = vec![
            "--root",
            &root,
            "config",
            "get",
            "workflow.tag_instructions",
        ];
        if json {
            args.push("--json");
        }
        let output = fixture.orbit(&args).failure().get_output().clone();
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&output.stderr);
        if json {
            let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(error["code"], "invalid_input");
        }
        for fact in [
            "workflow.tag_instructions",
            "TOML-only table",
            "<workspace>/.orbit/config.toml",
            "~/.orbit/config.toml",
        ] {
            assert!(stderr.contains(fact), "missing {fact:?}: {stderr}");
        }
        assert!(!stderr.contains("orbit config keys"), "{stderr}");
    }
}

#[test]
fn unknown_config_keys_offer_bounded_recovery_without_writes() {
    if crate::isolated_test::run_in_child(
        "config_set_root::unknown_config_keys_offer_bounded_recovery_without_writes",
    ) {
        return;
    }
    let fixture = Fixture::layered();
    let root = fixture.root.to_string_lossy().into_owned();
    let workspace = fixture.repo.join(".orbit/config.toml");
    let before = (
        fs::read(fixture.global_config()).unwrap(),
        fs::read(&workspace).unwrap(),
    );
    for key in ["workflow.base_branc", "not_a_config_key"] {
        for verb in ["get", "set"] {
            for json in [true, false] {
                let mut args = vec!["--root", &root, "config", verb, key];
                if verb == "set" {
                    args.extend(["x", "--global"]);
                }
                if json {
                    args.push("--json");
                }
                let output = fixture.orbit(&args).failure().get_output().clone();
                assert!(output.stdout.is_empty());
                let stderr = String::from_utf8_lossy(&output.stderr);
                if json {
                    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
                    assert_eq!(error["code"], "invalid_input");
                    if key == "workflow.base_branc" {
                        let suggestions = error["did_you_mean"].as_array().unwrap();
                        assert_eq!(suggestions.first().unwrap(), "workflow.base_branch");
                        assert!(suggestions.len() <= 3, "{error}");
                    } else {
                        assert!(error.get("did_you_mean").is_none(), "{error}");
                    }
                } else {
                    assert!(stderr.contains("orbit config keys"), "{stderr}");
                    if key == "workflow.base_branc" {
                        assert!(stderr.contains("workflow.base_branch"), "{stderr}");
                    }
                }
                assert_eq!(
                    (
                        fs::read(fixture.global_config()).unwrap(),
                        fs::read(&workspace).unwrap(),
                    ),
                    before,
                    "refused {args:?} must preserve both config layers"
                );
            }
        }
    }
    fixture
        .orbit(&["--root", &root, "config", "keys"])
        .success();
    fixture
        .orbit(&[
            "--root",
            &root,
            "config",
            "set",
            "workflow.base_branch",
            "recovery-check",
            "--global",
        ])
        .success();
    let output = fixture
        .orbit(&[
            "--root",
            &root,
            "config",
            "get",
            "workflow.base_branch",
            "--json",
        ])
        .success()
        .get_output()
        .clone();
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["value"], "recovery-check");
}

#[test]
fn config_set_under_root_refuses_without_workspace_layer_and_names_global() {
    let fixture = Fixture::initialized_with_workspace();
    let root = fixture.root.to_string_lossy().into_owned();
    let before = fs::read_to_string(fixture.global_config()).expect("global config");

    let refused = fixture
        .orbit(&[
            "--root",
            &root,
            "config",
            "set",
            "workflow.base_branch",
            "agent-main",
        ])
        .failure();
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr).into_owned();
    assert!(
        stderr.contains("--global"),
        "refusal must name the --global remedy: {stderr}"
    );
    assert!(
        stderr.contains(&*fixture.global_config().to_string_lossy()),
        "refusal must name the file --global edits: {stderr}"
    );
    assert_eq!(
        fs::read_to_string(fixture.global_config()).expect("global config"),
        before,
        "a refused bare set must not write the override root's config"
    );

    fixture
        .orbit(&[
            "--root",
            &root,
            "config",
            "set",
            "--global",
            "workflow.base_branch",
            "agent-main",
        ])
        .success();
    let written = fs::read_to_string(fixture.global_config()).expect("global config");
    assert!(
        written.contains("agent-main"),
        "--global must apply the edit the refusal pointed at: {written}"
    );
}

#[test]
fn global_machine_web_public_url_can_be_set_read_and_validated() {
    if crate::isolated_test::run_in_child(
        "config_set_root::global_machine_web_public_url_can_be_set_read_and_validated",
    ) {
        return;
    }
    let fixture = Fixture::layered();
    let root = fixture.root.to_string_lossy().into_owned();
    let key = "machine.web.public_url";
    let origin = "https://node.tailnet.ts.net";

    fixture
        .orbit(&["--root", &root, "config", "set", key, origin, "--global"])
        .success();
    let output = fixture
        .orbit(&["--root", &root, "config", "get", key, "--json"])
        .success()
        .get_output()
        .clone();
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["value"], origin);

    let before = fs::read(fixture.global_config()).unwrap();
    let refused = fixture
        .orbit(&[
            "--root",
            &root,
            "config",
            "set",
            key,
            "ftp://node.tailnet.ts.net",
            "--global",
        ])
        .failure();
    let error = String::from_utf8_lossy(&refused.get_output().stderr);
    assert!(error.contains(key), "{error}");
    assert!(error.contains("http or https origin"), "{error}");
    assert_eq!(fs::read(fixture.global_config()).unwrap(), before);
}

/// Literal syntax, file preservation, init modes and confirmation output are
/// local CLI contracts even though the write transaction is shared with HTTP.
#[test]
fn config_set_preserves_bytes_and_confirmations_in_each_mode() {
    let fixture = Fixture::layered();
    let workspace = fixture.repo.join(".orbit/config.toml");
    let mut identity = fs::read_to_string(fixture.global_config())
        .unwrap()
        .parse::<toml_edit::DocumentMut>()
        .unwrap();
    let keys = identity
        .iter()
        .map(|(key, _)| key.to_string())
        .collect::<Vec<_>>();
    for key in keys {
        if key != "machine" {
            identity.remove(&key);
        }
    }
    let policy =
        "[workflow]\nbase_branch = 'before' # keep comment\n\n[execution.env]\npass = ['TOKEN']\n";
    let global = format!("{identity}{policy}");
    for (mode, flags) in [
        ("existing", vec![]),
        ("existing-seed", vec!["--seed-from-global"]),
        ("existing-fresh", vec!["--fresh"]),
        ("seed", vec!["--seed-from-global"]),
        ("fresh", vec!["--fresh"]),
        ("global", vec!["--global"]),
    ] {
        for format in ["plain", "json"] {
            fs::write(fixture.global_config(), &global).unwrap();
            if workspace.exists() {
                fs::remove_file(&workspace).unwrap();
            }
            if mode == "existing" || mode.starts_with("existing-") {
                fs::write(&workspace, policy).unwrap();
            }
            let mut args = vec!["--format", format, "config", "set"];
            args.extend(&flags);
            args.extend(["workflow.base_branch", "feature branch"]);
            let output = fixture.orbit(&args).success().get_output().stdout.clone();
            let (scope, path, before) = if mode == "global" {
                ("global", fixture.global_config(), global.as_str())
            } else {
                (
                    "workspace",
                    workspace.clone(),
                    if mode == "fresh" { "" } else { policy },
                )
            };
            let expected = if before.is_empty() {
                "[workflow]\nbase_branch = \"feature branch\"\n".to_string()
            } else {
                before.replace("'before' # keep comment", "\"feature branch\"")
            };
            let expected = if mode == "seed" {
                format!("\n{expected}")
            } else {
                expected
            };
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                expected,
                "{mode}/{format}"
            );
            let path = if scope == "workspace" {
                fs::canonicalize(&path).unwrap()
            } else {
                path
            };
            if format == "json" {
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(&output).unwrap(),
                    serde_json::json!({"key":"workflow.base_branch", "scope":scope, "path":path})
                );
            } else {
                assert_eq!(
                    String::from_utf8(output).unwrap(),
                    format!(
                        "set workflow.base_branch ({scope} config: {})\n",
                        path.display()
                    )
                );
            }
            if scope == "workspace" {
                assert_eq!(fs::read_to_string(fixture.global_config()).unwrap(), global);
            }
        }
    }
    fixture
        .orbit(&[
            "config",
            "set",
            "--fresh",
            "execution.env.pass",
            "['A', 'B']",
        ])
        .success();
    let parsed: toml::Value = toml::from_str(&fs::read_to_string(&workspace).unwrap()).unwrap();
    assert_eq!(
        parsed["execution"]["env"]["pass"].as_array().unwrap(),
        &vec![
            toml::Value::String("A".into()),
            toml::Value::String("B".into())
        ]
    );
}

#[test]
fn config_set_seed_and_fresh_preserve_plugin_toggles_on_a_policy_first_write() {
    let fixture = Fixture::layered();
    let workspace = fixture.repo.join(".orbit/config.toml");

    for (mode, flag) in [("seed", "--seed-from-global"), ("fresh", "--fresh")] {
        fs::write(&workspace, "[plugin_enablement]\ngraph = false\n")
            .expect("write plugin-only workspace config");
        fixture
            .orbit(&[
                "config",
                "set",
                flag,
                "workflow.base_branch",
                "plugin-toggle-check",
            ])
            .success();

        let written = fs::read_to_string(&workspace).expect("read initialized workspace config");
        let document: toml::Value = toml::from_str(&written).expect("parse initialized config");
        assert_eq!(
            document["plugin_enablement"]["graph"].as_bool(),
            Some(false),
            "{mode} keeps the pre-existing plugin toggle: {written}"
        );
        assert_eq!(
            document["workflow"]["base_branch"].as_str(),
            Some("plugin-toggle-check"),
            "{mode} applies the requested key: {written}"
        );
    }
}

#[test]
fn config_set_rejects_supplied_type_without_blaming_the_saved_file() {
    if crate::isolated_test::run_in_child(
        "config_set_root::config_set_rejects_supplied_type_without_blaming_the_saved_file",
    ) {
        return;
    }
    let fixture = Fixture::layered();
    let root = fixture.root.to_string_lossy().into_owned();
    let workspace = fixture.repo.join(".orbit/config.toml");
    for global in [true, false] {
        let before = (
            fs::read(fixture.global_config()).unwrap(),
            fs::read(&workspace).unwrap(),
        );
        let mut args = if global {
            vec!["--root", &root, "config", "set", "--global"]
        } else {
            vec!["config", "set"]
        };
        args.extend(["review.minutes", "abc", "--json"]);
        let output = fixture.orbit(&args).failure().get_output().clone();
        let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(error["code"], "invalid_input");
        let message = error["error"].as_str().unwrap();
        for fact in ["supplied", "review.minutes", "abc", "integer", "not saved"] {
            assert!(message.contains(fact), "missing {fact:?}: {message}");
        }
        assert!(
            !message.contains("invalid runtime config"),
            "a rejected supplied value must not blame the saved file: {message}"
        );
        assert_eq!(
            (
                fs::read(fixture.global_config()).unwrap(),
                fs::read(&workspace).unwrap(),
            ),
            before,
            "refused edits leave both layers byte-identical"
        );
        let value_index = args.len() - 2;
        args[value_index] = "30";
        fixture.orbit(&args).success();
        let path = if global {
            fixture.global_config()
        } else {
            workspace.clone()
        };
        let document: toml::Value = toml::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(document["review"]["minutes"].as_integer(), Some(30));
    }

    // A bad value actually saved in a file still needs a load-time file diagnosis.
    let mut document = fs::read_to_string(fixture.global_config())
        .unwrap()
        .parse::<toml_edit::DocumentMut>()
        .unwrap();
    document["review"]["minutes"] = toml_edit::value("abc");
    fs::write(fixture.global_config(), document.to_string()).unwrap();
    let output = fixture
        .orbit(&["--root", &root, "config", "show", "--json"])
        .failure()
        .get_output()
        .clone();
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    let message = error["error"].as_str().unwrap();
    assert!(message.contains("invalid runtime config"), "{message}");
    let file_label = PathBuf::from("~").join(".orbit/config.toml");
    assert!(
        message.contains(&*file_label.to_string_lossy()),
        "{message}"
    );
    assert!(message.contains("review.minutes"), "{message}");
}

#[test]
fn config_set_refusals_match_shared_admission_without_writes() {
    if crate::isolated_test::run_in_child(
        "config_set_root::config_set_refusals_match_shared_admission_without_writes",
    ) {
        return;
    }
    let fixture = Fixture::layered();
    let workspace = fixture.repo.join(".orbit/config.toml");
    // Exercise first-write admission without the policy workspace init now seeds.
    fs::remove_file(&workspace).expect("remove fixture workspace policy");
    let unknown = orbit_config::admit_config_key("workflow.base_brunch")
        .unwrap_err()
        .to_string();
    let refused = fixture
        .orbit(&["config", "set", "workflow.base_brunch", "main"])
        .failure();
    assert!(String::from_utf8_lossy(&refused.get_output().stderr).contains(&unknown));
    assert!(
        !workspace.exists(),
        "unknown-key refusal precedes init admission"
    );
    let missing_refusal = fixture
        .orbit(&["config", "set", "workflow.base_branch", "main"])
        .failure();
    let missing_message = String::from_utf8_lossy(&missing_refusal.get_output().stderr);
    assert!(
        missing_message.contains("no workspace config exists yet"),
        "a missing file keeps the existing explanation: {missing_message}"
    );
    assert!(
        !workspace.exists(),
        "require-existing never creates a policy layer"
    );
    let toggles_only = "[plugin_enablement]\ngraph = false\n";
    fs::write(&workspace, toggles_only).expect("write plugin toggles");
    let refused = fixture
        .orbit(&["config", "set", "workflow.base_branch", "main"])
        .failure();
    let toggles_message = String::from_utf8_lossy(&refused.get_output().stderr);
    for expected in [
        "workspace config exists",
        "contains only plugin enablement toggles",
        "not a policy layer yet",
        "--seed-from-global",
        "--fresh",
        "security-sensitive sandbox, approval, and environment settings",
    ] {
        assert!(
            toggles_message.contains(expected),
            "plugin-only refusal must include {expected:?}: {toggles_message}"
        );
    }
    assert!(
        !toggles_message.contains("no workspace config exists yet"),
        "an existing plugin-only file must not be described as missing: {toggles_message}"
    );
    assert_eq!(fs::read_to_string(&workspace).unwrap(), toggles_only);
    fs::remove_file(&workspace).expect("remove plugin-only config before policy test");
    let mut global = fs::read_to_string(fixture.global_config())
        .unwrap()
        .parse::<toml_edit::DocumentMut>()
        .unwrap();
    global["workflow"]["resource_throttle"]["cpu_resume_percent"] = toml_edit::value(70);
    fs::write(fixture.global_config(), global.to_string()).unwrap();
    fs::write(
        &workspace,
        "[workflow.resource_throttle]\ncpu_high_percent = 80\n",
    )
    .unwrap();
    let runtime =
        orbit_core::composition::from_roots(&fixture.root, workspace.parent().unwrap()).unwrap();
    for (key, value, flags, typed) in [
        (
            "workflow.base_brunch",
            "main",
            vec![],
            serde_json::json!("main"),
        ),
        (
            "workflow.resource_throttle.cpu_resume_percent",
            "85",
            vec!["--global"],
            serde_json::json!(85),
        ),
    ] {
        let before = (
            fs::read(fixture.global_config()).unwrap(),
            fs::read(&workspace).unwrap(),
        );
        let scope = if flags.is_empty() {
            orbit_config::ConfigScope::Workspace
        } else {
            orbit_config::ConfigScope::Global
        };
        let expected = orbit_core::app::config::set_key(
            &runtime,
            key,
            &typed,
            scope,
            orbit_core::app::config::ConfigWriteInit::RequireExisting,
        )
        .unwrap_err()
        .to_string();
        let mut args = vec!["config", "set"];
        args.extend(flags);
        args.extend([key, value]);
        let output = fixture.orbit(&args).failure().get_output().stderr.clone();
        assert!(
            String::from_utf8_lossy(&output).contains(&expected),
            "{}",
            String::from_utf8_lossy(&output)
        );
        assert_eq!(
            (
                fs::read(fixture.global_config()).unwrap(),
                fs::read(&workspace).unwrap()
            ),
            before
        );
    }
    let events = orbit_core::app::audit::list_audit_events_filtered(
        runtime.stored(),
        &orbit_core::test_support::fixture_store::AuditEventFilter::default(),
    )
    .unwrap();
    assert!(
        events
            .iter()
            .any(|event| event.command == "config" && event.subcommand.as_deref() == Some("set")),
        "CLI config writes keep their persistent invocation audit"
    );
    // Global has no workspace init choice; its conflicting flags stay rejected.
    for flag in ["--fresh", "--seed-from-global"] {
        fixture
            .orbit(&[
                "config",
                "set",
                "--global",
                flag,
                "workflow.base_branch",
                "main",
            ])
            .failure();
    }
}

#[test]
fn selected_workspace_shared_root_is_one_config_layer() {
    let fixture = Fixture::initialized_with_workspace();
    let absolute = fixture.root.to_string_lossy().into_owned();
    for root in ["scratch-root", absolute.as_str()] {
        for scope in [false, true] {
            let mut args = vec!["--root", root, "--workspace", "repo", "config", "show"];
            if scope {
                args.extend(["--scope", "global"]);
            }
            let output = fixture.orbit(&args).success();
            let text = String::from_utf8_lossy(&output.get_output().stdout);
            assert!(
                text.contains("config-root-host"),
                "identity missing: {text}"
            );
            if !scope {
                assert!(!text.contains("→ workspace"), "duplicate layer: {text}");
                assert!(
                    !text.contains("do not inherit from global"),
                    "false warning: {text}"
                );
            }
            let mut args = vec![
                "--root",
                root,
                "--workspace",
                "repo",
                "config",
                "get",
                "machine.name",
            ];
            if scope {
                args.extend(["--scope", "global"]);
            }
            let output = fixture.orbit(&args).success();
            assert!(
                String::from_utf8_lossy(&output.get_output().stdout).contains("config-root-host")
            );
        }
        for global in [false, true] {
            let mut args = vec!["--root", root, "--workspace", "repo", "config", "path"];
            if global {
                args.push("--global");
            }
            fixture.orbit(&args).success();
        }
        let output = fixture
            .orbit(&[
                "--root",
                root,
                "--workspace",
                "repo",
                "config",
                "set",
                "execution.env.pass",
                "true",
            ])
            .failure();
        let stderr = String::from_utf8_lossy(&output.get_output().stderr);
        assert!(
            stderr.contains("--global") && stderr.contains("workspace") && stderr.contains("layer"),
            "{stderr}"
        );
        assert!(!stderr.contains("remove it"), "{stderr}");
    }
}
