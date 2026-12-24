//! Plugin inspection uses the same workspace pins as sync and runtime loading.

use orbit_common::OrbitError;
use orbit_common::fs::io::create_dir_symlink;
use orbit_core::app::doctor::{ArtifactCondition, ArtifactKind, inspect_definition_artifacts};
use orbit_core::app::plugin::{
    PluginAddOptions, PluginEnableOptions, PluginUpgradeOptions, enable_plugin, install_plugin,
    list_plugins, plugin_doctor, show_plugin, sync_plugins, upgrade_plugin,
};
use orbit_core::bootstrap::init::{InitOptions, init_workspace_at_root};
use orbit_core::runtime::Run;
use orbit_types::plugin::PluginStatus;
use std::path::{Path, PathBuf};

fn git(repo: &Path, args: &[&str]) {
    let mut command = crate::git_test_support::command();
    let output = command.current_dir(repo).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn linked_worktree_doctor_validates_shared_pins_and_ignores_local_pins() {
    let original_cwd = std::env::current_dir().unwrap();
    let fixture = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let fixture_root = fixture.path().canonicalize().unwrap();
    let main = fixture_root.join("main");
    let linked = fixture_root.join("linked");
    std::fs::create_dir_all(&main).unwrap();
    git(&main, &["init"]);
    git(
        &main,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "fixture",
        ],
    );
    // Bootstrap this exact root before ordinary lookup can see an ancestor's
    // .orbit when TMPDIR is inside a managed checkout.
    init_workspace_at_root(
        &orbit_common::EnvSnapshot::capture(),
        &main.join(".orbit"),
        InitOptions::default(),
    )
    .expect("initialize the fixture's main workspace");
    git(
        &main,
        &[
            "worktree",
            "add",
            "--detach",
            linked.to_str().unwrap(),
            "HEAD",
        ],
    );

    let shared_root = main.join(".orbit");
    let local_root = linked.join(".orbit");
    let malformed_pins = "schemaVersion: 1\nplugins: [\n";
    std::fs::write(shared_root.join("plugins.yaml"), malformed_pins).unwrap();
    std::env::set_current_dir(&linked).unwrap();
    let runtime = orbit_core::composition::initialize(&orbit_common::EnvSnapshot::capture())
        .expect("initialize from a linked worktree");
    assert_eq!(runtime.base().shared_root(), shared_root);
    assert_eq!(runtime.base().paths().orbit_dir, shared_root);
    assert_eq!(runtime.base().paths().local_dir, local_root);

    let sync_error = sync_plugins(runtime.host(), true, &[]).expect_err("shared pins do not parse");
    assert!(matches!(sync_error, OrbitError::InvalidInput(_)));
    assert!(
        sync_error
            .to_string()
            .contains(shared_root.join("plugins.yaml").to_str().unwrap())
    );
    for error in [
        list_plugins(runtime.host()).unwrap_err(),
        show_plugin(runtime.host(), "unknown").unwrap_err(),
        enable_plugin(runtime.host(), "unknown", &PluginEnableOptions::default()).unwrap_err(),
    ] {
        assert_eq!(error.to_string(), sync_error.to_string());
    }
    let rows = plugin_doctor(runtime.host()).expect("doctor returns a finding for invalid pins");
    assert_eq!(
        rows.len(),
        1,
        "invalid shared pins must produce one finding"
    );
    assert_eq!(rows[0].plugin, "pin file");
    assert_eq!(rows[0].status, PluginStatus::Inactive);
    assert!(!rows[0].intentional);
    assert_eq!(rows[0].message, sync_error.to_string());
    std::fs::remove_file(shared_root.join("plugins.yaml")).unwrap();
    std::fs::create_dir(shared_root.join("plugins.yaml")).unwrap();
    let io_error = list_plugins(runtime.host()).unwrap_err().to_string();
    assert!(io_error.contains("plugins.yaml"), "{io_error}");
    assert_eq!(
        show_plugin(runtime.host(), "unknown")
            .unwrap_err()
            .to_string(),
        io_error
    );
    assert_eq!(
        enable_plugin(runtime.host(), "unknown", &PluginEnableOptions::default())
            .unwrap_err()
            .to_string(),
        io_error
    );
    let rows = plugin_doctor(runtime.host()).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].message, io_error);
    std::fs::remove_dir(shared_root.join("plugins.yaml")).unwrap();
    drop(runtime);

    // A stale worktree-local file is unrelated to the shared pins in use.
    std::fs::write(
        shared_root.join("plugins.yaml"),
        "schemaVersion: 1\nplugins: []\n",
    )
    .unwrap();
    std::fs::create_dir_all(&local_root).unwrap();
    std::fs::write(local_root.join("plugins.yaml"), malformed_pins).unwrap();
    let runtime = orbit_core::composition::initialize(&orbit_common::EnvSnapshot::capture())
        .expect("reload with valid shared pins");
    assert!(plugin_doctor(runtime.host()).unwrap().is_empty());
    assert!(sync_plugins(runtime.host(), true, &[]).unwrap().is_empty());
    assert!(list_plugins(runtime.host()).unwrap().is_empty());
    assert!(
        show_plugin(runtime.host(), "unknown")
            .unwrap_err()
            .to_string()
            .contains("neither installed")
    );
    assert!(
        enable_plugin(runtime.host(), "unknown", &PluginEnableOptions::default())
            .unwrap_err()
            .to_string()
            .contains("plugin add")
    );
    std::fs::write(
        shared_root.join("plugins.yaml"),
        "schemaVersion: 1\nplugins:\n  - name: unknown\n",
    )
    .unwrap();
    assert!(show_plugin(runtime.host(), "unknown").unwrap().pinned);
    assert!(
        enable_plugin(runtime.host(), "unknown", &PluginEnableOptions::default())
            .unwrap_err()
            .to_string()
            .contains("plugin sync")
    );
    std::fs::remove_file(shared_root.join("plugins.yaml")).unwrap();
    assert!(list_plugins(runtime.host()).unwrap().is_empty());
    assert!(
        show_plugin(runtime.host(), "unknown")
            .unwrap_err()
            .to_string()
            .contains("neither installed")
    );
    drop(runtime);
    std::env::set_current_dir(original_cwd).unwrap();
}

fn linked_worktree_doctor_reports_faulty_routine_in_shared_catalog() {
    let original_cwd = std::env::current_dir().unwrap();
    let fixture = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let fixture_root = fixture.path().canonicalize().unwrap();
    let main = fixture_root.join("main");
    let linked = fixture_root.join("linked");
    std::fs::create_dir_all(&main).unwrap();
    git(&main, &["init"]);
    git(
        &main,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-m",
            "fixture",
        ],
    );
    init_workspace_at_root(
        &orbit_common::EnvSnapshot::capture(),
        &main.join(".orbit"),
        InitOptions::default(),
    )
    .expect("initialize the fixture's main workspace");
    git(
        &main,
        &[
            "worktree",
            "add",
            "--detach",
            linked.to_str().unwrap(),
            "HEAD",
        ],
    );

    let shared_root = main.join(".orbit");
    let local_root = linked.join(".orbit");
    let shared_routines = shared_root.join("routines");
    let local_routines = local_root.join("routines");
    std::fs::create_dir_all(&shared_routines).unwrap();
    std::fs::create_dir_all(&local_routines).unwrap();
    let malformed = "schemaVersion: 1\nkind: [\n";
    let shared_fault = shared_routines.join("broken-shared.yaml");
    std::fs::write(&shared_fault, malformed).unwrap();
    // A worktree-local fault must not satisfy the check: doctor used to scan
    // this directory and miss the shared catalog entirely.
    std::fs::write(local_routines.join("broken-local.yaml"), malformed).unwrap();

    std::env::set_current_dir(&linked).unwrap();
    let runtime = orbit_core::composition::initialize(&orbit_common::EnvSnapshot::capture())
        .expect("initialize from a linked worktree");
    assert_eq!(runtime.base().shared_root(), shared_root);
    assert_eq!(runtime.base().paths().local_dir, local_root);
    assert_ne!(
        runtime.base().shared_root(),
        runtime.base().paths().local_dir
    );

    let report = inspect_definition_artifacts(runtime.host())
        .expect("definition-artifact health from the linked worktree");
    let routines = report
        .iter()
        .find(|health| health.kind == ArtifactKind::Routine)
        .expect("routine catalog is part of the doctor report");
    let faulty = routines
        .findings
        .iter()
        .find(|finding| {
            finding.condition == ArtifactCondition::Faulty && finding.name == "broken-shared"
        })
        .expect("shared catalog fault must be reported");
    assert_eq!(faulty.path, shared_fault);
    assert!(
        routines
            .findings
            .iter()
            .all(|finding| !finding.path.starts_with(&local_routines)),
        "doctor must ignore the worktree-local routines directory: {:?}",
        routines.findings
    );
    assert!(
        routines.scanned >= 1,
        "the shared routine file must be scanned"
    );
    drop(runtime);
    std::env::set_current_dir(original_cwd).unwrap();
}

struct SkillPluginFixture {
    root: tempfile::TempDir,
    runtime: Run,
}

impl SkillPluginFixture {
    fn new() -> Self {
        let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let runtime = orbit_core::composition::from_roots(
            &root.path().join("global"),
            &root.path().join("repo/.orbit"),
        )
        .unwrap();
        Self { root, runtime }
    }

    fn source(&self, version: &str, skills: &[&str]) -> PathBuf {
        let source = self
            .root
            .path()
            .join("sources")
            .join(version)
            .join(orbit_types::plugin::PLUGIN_DIR_NAME);
        std::fs::create_dir_all(source.join("bin")).unwrap();
        std::fs::write(source.join("bin/backend.sh"), "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                source.join("bin/backend.sh"),
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }
        for skill in skills {
            let directory = source.join("skills").join(skill);
            std::fs::create_dir_all(&directory).unwrap();
            std::fs::write(directory.join("SKILL.md"), "# Fixture skill\n").unwrap();
        }
        let skill_paths: Vec<_> = skills
            .iter()
            .map(|skill| format!("skills/{skill}"))
            .collect();
        std::fs::write(
            source.join("plugin.yaml"),
            format!(
                "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: guide\n  version: {version}\n  \
                 description: Skill lifecycle fixture.\nspec:\n  backend:\n    type: exec\n    \
                 command: bin/backend.sh\n  skills: [{}]\n  tools:\n    - name: hello\n      \
                 description: Hello.\n      execution_kind: read_only\n",
                skill_paths.join(", ")
            ),
        )
        .unwrap();
        source
    }

    fn discovery_roots(&self) -> Vec<PathBuf> {
        [".agents", ".claude"]
            .into_iter()
            .map(|directory| self.root.path().join(directory).join("skills"))
            .collect()
    }
}

fn enabled_upgrade_reconciles_dropped_and_renamed_skills() {
    let fixture = SkillPluginFixture::new();
    let source = fixture.source("1.0.0", &["keep", "drop", "rename"]);
    let installed = install_plugin(
        fixture.runtime.host(),
        source.to_str().unwrap(),
        &PluginAddOptions {
            enable: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut old_install = PathBuf::from(installed.install_path);
    let foreign = fixture
        .root
        .path()
        .join("global/plugins/other/1.0.0/skills/guide");
    std::fs::create_dir_all(&foreign).unwrap();
    let namespace = old_install.parent().unwrap();
    let escaped = namespace.join("../other/1.0.0/skills/guide");
    for root in fixture.discovery_roots() {
        assert!(root.join("guide-drop").exists());
        create_dir_symlink(&escaped, &root.join("foreign")).unwrap();
        // A nonstandard discovery name and a relative target must still be
        // cleaned by ownership, rather than by the current manifest's names.
        let relative = PathBuf::from("../../global/plugins/guide/1.0.0/skills/drop");
        create_dir_symlink(&relative, &root.join("custom-old")).unwrap();
        std::fs::write(root.join("notes"), "keep").unwrap();
    }
    for (version, skills) in [("2.0.0", vec!["keep", "renamed"]), ("3.0.0", vec![])] {
        let source = fixture.source(version, &skills);
        let upgraded = upgrade_plugin(
            fixture.runtime.host(),
            "guide",
            Some(source.to_str().unwrap()),
            &PluginUpgradeOptions::default(),
        )
        .unwrap();
        assert!(upgraded.summary.host_enabled);
        assert!(!old_install.exists(), "upgrade prunes the old version");
        let current = PathBuf::from(upgraded.summary.install_path);
        for root in fixture.discovery_roots() {
            for removed in ["guide-drop", "guide-rename", "custom-old"] {
                assert!(std::fs::symlink_metadata(root.join(removed)).is_err());
            }
            for name in ["keep", "renamed"] {
                let link = root.join(format!("guide-{name}"));
                if skills.contains(&name) {
                    assert_eq!(
                        link.canonicalize().unwrap(),
                        current.join("skills").join(name).canonicalize().unwrap()
                    );
                } else {
                    assert!(std::fs::symlink_metadata(link).is_err());
                }
            }
            assert_eq!(std::fs::read_link(root.join("foreign")).unwrap(), escaped);
            assert_eq!(std::fs::read_to_string(root.join("notes")).unwrap(), "keep");
            create_dir_symlink(&current, &root.join("current-alias")).unwrap();
        }
        // Re-enable preserves custom links owned by the current install.
        let enabled = enable_plugin(
            fixture.runtime.host(),
            "guide",
            &PluginEnableOptions::default(),
        )
        .unwrap();
        assert!(enabled.warnings.is_empty(), "{:?}", enabled.warnings);
        for root in fixture.discovery_roots() {
            assert_eq!(
                std::fs::read_link(root.join("current-alias")).unwrap(),
                current
            );
        }
        // The next upgrade must clean this custom link into the old version.
        old_install = current;
    }
}

fn doctor_reports_dangling_skill_links_across_namespace_versions() {
    let fixture = SkillPluginFixture::new();
    let source = fixture.source("2.0.0", &["keep"]);
    let installed = install_plugin(
        fixture.runtime.host(),
        source.to_str().unwrap(),
        &PluginAddOptions {
            enable: true,
            ..Default::default()
        },
    )
    .unwrap();
    let current = PathBuf::from(installed.install_path);
    let runtime = orbit_core::composition::from_roots(
        &fixture.runtime.base().global_root(),
        &fixture.runtime.base().shared_root(),
    )
    .unwrap();
    let baseline = plugin_doctor(runtime.host()).unwrap();
    let mut expected = Vec::new();
    for root in fixture.discovery_roots() {
        for version in ["1.0.0", "2.0.0", "9.0.0"] {
            let target = current
                .parent()
                .unwrap()
                .join(version)
                .join("skills/missing");
            let link = root.join(format!("missing-{version}"));
            create_dir_symlink(&target, &link).unwrap();
            expected.push(link);
        }
        let foreign = fixture
            .root
            .path()
            .join("global/plugins/other/1.0.0/skills/missing");
        create_dir_symlink(&foreign, &root.join("foreign-missing")).unwrap();
    }
    let rows = plugin_doctor(runtime.host()).unwrap();
    let findings: Vec<_> = rows.iter().filter(|row| !baseline.contains(row)).collect();
    assert_eq!(findings.len(), expected.len(), "{rows:?}");
    for link in expected {
        assert!(
            findings.iter().any(|row| {
                row.plugin == "guide"
                    && !row.intentional
                    && row.message.contains(link.to_str().unwrap())
            }),
            "doctor must report dangling link {}: {rows:?}",
            link.display()
        );
    }
}

fn extract_backtick_command<'a>(message: &'a str, prefix: &str) -> &'a str {
    let start = message
        .find(prefix)
        .unwrap_or_else(|| panic!("expected `{prefix}` in message: {message}"));
    let rest = &message[start..];
    let end = rest
        .find('`')
        .unwrap_or_else(|| panic!("expected closing backtick in message: {message}"));
    &rest[..end]
}

#[cfg(unix)]
fn assert_shell_command_passes_literal_args(
    parent: &Path,
    command: &str,
    expected_args: &[&str],
    forbidden_marker: &Path,
) {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir_in(parent).unwrap();
    let capture = temp.path().join("argv");
    let fake_orbit = temp.path().join("orbit");
    std::fs::write(
        &fake_orbit,
        "#!/bin/sh\nset -eu\nfor arg in \"$@\"; do printf '%s\\n' \"$arg\"; done > \"$ORBIT_TEST_CAPTURE\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake_orbit, std::fs::Permissions::from_mode(0o755)).unwrap();

    let path_env = format!("{}:/bin:/usr/bin", temp.path().display());
    let output = std::process::Command::new("sh")
        .args(["-c", command])
        .env("PATH", path_env)
        .env("ORBIT_TEST_CAPTURE", &capture)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "rendered command `{command}` failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !forbidden_marker.exists(),
        "shell metacharacters executed side effect via `{command}`"
    );
    let captured = std::fs::read_to_string(&capture).unwrap();
    let actual_args: Vec<&str> = captured.lines().collect();
    assert_eq!(actual_args, expected_args, "command: {command}");
}

fn archive_digest_drift_doctor_quotes_metacharacters_and_neutralizes_controls() {
    let fixture = SkillPluginFixture::new();
    let source = fixture.source("1.0.0", &[]);
    install_plugin(
        fixture.runtime.host(),
        source.to_str().unwrap(),
        &PluginAddOptions::default(),
    )
    .unwrap();
    let pins_path = fixture.runtime.base().shared_root().join("plugins.yaml");
    let expected_digest = "a".repeat(64);
    let marker = fixture.root.path().join("archive-pwned");

    // 1. Crafted URL with shell metacharacters when install records no archive_digest.
    let crafted_url = format!(
        "https://example.com/guide.tar.gz?x=$(touch {});'q'",
        marker.display()
    );
    std::fs::write(
        &pins_path,
        format!(
            "schemaVersion: 1\nplugins:\n  - name: guide\n    source: \"{crafted_url}\"\n    \
             digest: \"sha256:{expected_digest}\"\n"
        ),
    )
    .unwrap();
    let rows = plugin_doctor(fixture.runtime.host()).unwrap();
    let row = rows
        .iter()
        .find(|row| row.plugin == "guide" && row.message.contains("reinstall it with"))
        .unwrap_or_else(|| panic!("expected archive drift row: {rows:?}"));
    #[cfg(unix)]
    assert_shell_command_passes_literal_args(
        fixture.root.path(),
        extract_backtick_command(&row.message, "orbit plugin upgrade "),
        &[
            "plugin",
            "upgrade",
            "guide",
            &crafted_url,
            "--digest",
            &format!("sha256:{expected_digest}"),
        ],
        &marker,
    );

    // 2. Crafted URL when install records a different archive_digest.
    let actual_digest = "b".repeat(64);
    let store = fixture.runtime.stored().sqlite_store().unwrap();
    let mut installed = store
        .read()
        .and_then(|snapshot| snapshot.plugin().get("guide"))
        .unwrap()
        .unwrap();
    installed.archive_digest = Some(actual_digest);
    store.write(|tx| tx.plugin().put(&installed)).unwrap();

    let rows = plugin_doctor(fixture.runtime.host()).unwrap();
    let row = rows
        .iter()
        .find(|row| row.plugin == "guide" && row.message.contains("now names sha256:"))
        .unwrap_or_else(|| panic!("expected archive digest mismatch row: {rows:?}"));
    #[cfg(unix)]
    assert_shell_command_passes_literal_args(
        fixture.root.path(),
        extract_backtick_command(&row.message, "orbit plugin upgrade "),
        &[
            "plugin",
            "upgrade",
            "guide",
            &crafted_url,
            "--digest",
            &format!("sha256:{expected_digest}"),
        ],
        &marker,
    );

    // 3. Ordinary archive URL continues to render a valid runnable command.
    let ordinary_url = "https://example.com/guide.tar.gz";
    std::fs::write(
        &pins_path,
        format!(
            "schemaVersion: 1\nplugins:\n  - name: guide\n    source: \"{ordinary_url}\"\n    \
             digest: \"sha256:{expected_digest}\"\n"
        ),
    )
    .unwrap();
    let rows = plugin_doctor(fixture.runtime.host()).unwrap();
    let row = rows
        .iter()
        .find(|row| row.plugin == "guide" && row.message.contains("now names sha256:"))
        .unwrap_or_else(|| panic!("expected ordinary archive drift row: {rows:?}"));
    #[cfg(unix)]
    assert_shell_command_passes_literal_args(
        fixture.root.path(),
        extract_backtick_command(&row.message, "orbit plugin upgrade "),
        &[
            "plugin",
            "upgrade",
            "guide",
            ordinary_url,
            "--digest",
            &format!("sha256:{expected_digest}"),
        ],
        &marker,
    );

    // 4. Control / ESC bytes in pin.source are rejected without emitting raw ESC bytes.
    std::fs::write(
        &pins_path,
        format!(
            "schemaVersion: 1\nplugins:\n  - name: guide\n    source: \
             \"https://example.com/guide.tar.gz?x=\\u001b[31mpwn\"\n    digest: \
             \"sha256:{expected_digest}\"\n"
        ),
    )
    .unwrap();
    let rows = plugin_doctor(fixture.runtime.host()).unwrap();
    assert!(
        rows.iter().any(|row| row.plugin == "pin file"),
        "expected invalid pin file row: {rows:?}"
    );
    for row in &rows {
        assert!(
            !row.message.contains('\x1b'),
            "doctor output must not contain raw ESC bytes: {row:?}"
        );
    }
    let sync_err = sync_plugins(fixture.runtime.host(), false, &[]).unwrap_err();
    assert!(
        !sync_err.to_string().contains('\x1b'),
        "sync error must not contain raw ESC bytes: {sync_err}"
    );
}

fn sync_version_drift_and_missing_pin_quote_metacharacters_and_neutralize_controls() {
    let fixture = SkillPluginFixture::new();
    let source = fixture.source("1.0.0", &[]);
    install_plugin(
        fixture.runtime.host(),
        source.to_str().unwrap(),
        &PluginAddOptions::default(),
    )
    .unwrap();
    let pins_path = fixture.runtime.base().shared_root().join("plugins.yaml");
    let marker = fixture.root.path().join("sync-pwned");
    let crafted_source = format!("local-plugin;touch {};$(id);'q'", marker.display());
    let missing_source = format!(
        "https://example.com/missing.tar.gz?x=$(touch {});'q'",
        marker.display()
    );
    let missing_digest = "c".repeat(64);
    std::fs::write(
        &pins_path,
        format!(
            "schemaVersion: 1\nplugins:\n  - name: guide\n    version: \"^2.0.0\"\n    source: \
             \"{crafted_source}\"\n  - name: missing\n    source: \"{missing_source}\"\n    \
             digest: \"sha256:{missing_digest}\"\n"
        ),
    )
    .unwrap();

    let outcomes = sync_plugins(fixture.runtime.host(), true, &[]).unwrap();
    let guide_outcome = outcomes
        .iter()
        .find(|outcome| outcome.name == "guide")
        .unwrap();
    #[cfg(unix)]
    assert_shell_command_passes_literal_args(
        fixture.root.path(),
        extract_backtick_command(&guide_outcome.message, "orbit plugin add "),
        &["plugin", "add", &crafted_source],
        &marker,
    );

    let reopened = orbit_core::composition::from_roots(
        &fixture.runtime.base().global_root(),
        &fixture.runtime.base().shared_root(),
    )
    .unwrap();
    let doctor_rows = plugin_doctor(reopened.host()).unwrap();
    let missing_row = doctor_rows
        .iter()
        .find(|row| row.plugin == "missing")
        .unwrap_or_else(|| panic!("expected missing pin row: {doctor_rows:?}"));
    #[cfg(unix)]
    assert_shell_command_passes_literal_args(
        fixture.root.path(),
        extract_backtick_command(&missing_row.message, "orbit plugin add "),
        &["plugin", "add", &missing_source],
        &marker,
    );
}

fn sync_reports_relocated_host_disabled_row_as_inactive() {
    let fixture = SkillPluginFixture::new();
    let source = fixture.source("1.0.0", &[]);
    install_plugin(
        fixture.runtime.host(),
        source.to_str().unwrap(),
        &PluginAddOptions::default(),
    )
    .unwrap();
    let pins_path = fixture.runtime.base().shared_root().join("plugins.yaml");
    std::fs::write(
        &pins_path,
        "schemaVersion: 1\nplugins:\n  - name: guide\n    enabled: false\n",
    )
    .unwrap();

    // A verified host-disabled row still projects as Disabled, with no
    // install-path diagnostic appended.
    let outcomes = sync_plugins(fixture.runtime.host(), true, &[]).unwrap();
    let verified = outcomes
        .iter()
        .find(|outcome| outcome.name == "guide")
        .unwrap();
    assert_eq!(verified.status, PluginStatus::Disabled);
    assert!(
        !verified.message.contains("does not resolve beneath"),
        "verified host-disabled row must carry no install-path diagnostic: {verified:?}"
    );

    // Relocate the stored row outside this host's plugin namespace while it
    // stays host-disabled, as a tampered `orbit.db` row would present. The
    // loader refuses such a row, so sync must project the same refusal
    // instead of reporting the row as merely Disabled.
    let relocated = fixture.root.path().join("outside/guide/1.0.0");
    let store = fixture.runtime.stored().sqlite_store().unwrap();
    let mut installed = store
        .read()
        .and_then(|snapshot| snapshot.plugin().get("guide"))
        .unwrap()
        .unwrap();
    assert!(
        !installed.enabled,
        "fixture install must be host-disabled: {installed:?}"
    );
    installed.install_path = relocated.to_string_lossy().into_owned();
    store.write(|tx| tx.plugin().put(&installed)).unwrap();

    let outcomes = sync_plugins(fixture.runtime.host(), true, &[]).unwrap();
    let refused = outcomes
        .iter()
        .find(|outcome| outcome.name == "guide")
        .unwrap();
    assert_eq!(refused.status, PluginStatus::Inactive, "{refused:?}");
    assert!(
        refused.message.contains("does not resolve beneath")
            && refused.message.contains(relocated.to_str().unwrap()),
        "sync must surface the verify_install_path diagnostic: {refused:?}"
    );
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    linked_worktree_doctor_validates_shared_pins_and_ignores_local_pins_scenarios,
    linked_worktree_doctor_validates_shared_pins_and_ignores_local_pins,
    linked_worktree_doctor_reports_faulty_routine_in_shared_catalog,
    enabled_upgrade_reconciles_dropped_and_renamed_skills,
    doctor_reports_dangling_skill_links_across_namespace_versions,
    archive_digest_drift_doctor_quotes_metacharacters_and_neutralizes_controls,
    sync_version_drift_and_missing_pin_quote_metacharacters_and_neutralize_controls,
    sync_reports_relocated_host_disabled_row_as_inactive
);
