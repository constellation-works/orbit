use orbit_core::app::plugin::{
    PluginAddOptions, PluginUpgradeOptions, install_plugin, upgrade_plugin,
};
use orbit_types::plugin::PluginStatus;
use orbit_types::telemetry::AuditEventStatus;
use std::path::Path;

use super::plugin_fixture::{PluginFixture, PluginSpecFixture};
use super::store_support;

#[cfg(unix)]
fn enter_fake_git_install_child(test: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let module = module_path!()
        .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
        .unwrap_or(module_path!());
    let exact_test = format!("{module}::{test}");
    if std::env::var("ORBIT_TEST_PLUGIN_GIT_INSTALL_CHILD")
        .ok()
        .as_deref()
        == Some(&exact_test)
    {
        return true;
    }

    let temp = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir())
        .expect("fake git directory");
    let git = temp.path().join("git");
    std::fs::write(
        &git,
        r#"#!/bin/sh
set -eu
checkout=''
for arg in "$@"; do checkout=$arg; done
mkdir -p "$checkout/.git" "$checkout/.orbit-plugin/bin"
printf '%s' "$checkout" > "$checkout/.orbit-plugin/source-location"
printf '[remote "origin"]\n\turl = https://example.test/demo.git\n' > "$checkout/.git/config"
printf '# product code\n' > "$checkout/Cargo.lock"
cat > "$checkout/.orbit-plugin/plugin.yaml" <<'EOF'
schemaVersion: 2
kind: Plugin
metadata:
  name: demo
  version: 1.2.3
  description: Git fixture.
spec:
  backend:
    type: exec
    command: bin/backend.sh
  tools:
    - name: hello
      description: Hello.
      execution_kind: read_only
EOF
printf '#!/bin/sh\n' > "$checkout/.orbit-plugin/bin/backend.sh"
chmod +x "$checkout/.orbit-plugin/bin/backend.sh"
"#,
    )
    .expect("write fake git");
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755))
        .expect("make fake git executable");
    let mut paths = vec![temp.path().to_path_buf()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let mut child = Command::new(std::env::current_exe().expect("test executable"));
    super::plugin_fixture::clear_child_authority(&mut child);
    let output = child
        .args(["--exact", &exact_test, "--nocapture"])
        .env("ORBIT_TEST_PLUGIN_GIT_INSTALL_CHILD", &exact_test)
        .env("PATH", std::env::join_paths(paths).expect("fake git PATH"))
        .output()
        .expect("run isolated fake-git install test");
    super::plugin_fixture::assert_child_passed(&output, &exact_test);
    false
}

/// A refusal before the backend starts is audited as `Denied`, still naming
/// the plugin.
#[cfg(unix)]
#[test]
fn an_ungranted_plugin_call_is_audited_as_denied_with_plugin_provenance() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "an_ungranted_plugin_call_is_audited_as_denied_with_plugin_provenance",
    ) {
        return;
    }

    if !super::plugin_fixture::enter_isolated_child(
        module_path!(),
        "an_ungranted_plugin_call_is_audited_as_denied_with_plugin_provenance",
    ) {
        return;
    }
    let fixture = PluginFixture::new();
    let source = fixture.write_plugin(PluginSpecFixture::new("demo", "demo").requesting_fs_write());
    install_plugin(
        fixture.runtime.host(),
        source.to_str().expect("utf8 path"),
        &PluginAddOptions {
            digest: None,
            enable: true,
            ..PluginAddOptions::default()
        },
    )
    .expect("install");

    let runtime = fixture.reopen();
    fixture
        .call(&runtime, "demo.hello")
        .expect_err("the grant is missing");
    let events = orbit_core::app::audit::list_audit_events(
        runtime.stored(),
        None,
        Some("demo.hello".to_string()),
        None,
        None,
        10,
    )
    .expect("audit events");
    let event = events.first().expect("the refusal was audited");
    assert_eq!(event.status, AuditEventStatus::Denied);
    assert_eq!(
        event.plugin.as_ref().map(|plugin| plugin.name.as_str()),
        Some("demo")
    );
}

/// [ORB-12794] `git clone` writes the source URL (credentials included, when
/// present) into `.git/config`, and that root is the first entry in the
/// plugin backend's unconditional read set. The install must not carry the
/// clone's VCS metadata into the tree the backend can always read.
#[cfg(unix)]
#[test]
fn add_from_a_git_source_excludes_the_clone_metadata() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "add_from_a_git_source_excludes_the_clone_metadata",
    ) {
        return;
    }

    if !super::plugin_fixture::enter_isolated_child(
        module_path!(),
        "add_from_a_git_source_excludes_the_clone_metadata",
    ) {
        return;
    }
    if !enter_fake_git_install_child("add_from_a_git_source_excludes_the_clone_metadata") {
        return;
    }
    let fixture = PluginFixture::new();

    // Opening Orbit on its global data directory makes that directory
    // the runtime's repository root when no checkout is bound.
    let global = orbit_core::composition::from_roots(&fixture.global_root, &fixture.global_root)
        .expect("open global data directory");
    let summary = install_plugin(
        global.host(),
        "git+https://example.test/demo.git",
        &PluginAddOptions::default(),
    )
    .expect("install from an HTTPS Git source");

    let installed = Path::new(&summary.install_path);
    let checkout = std::fs::read_to_string(installed.join("source-location")).unwrap();
    assert!(
        Path::new(&checkout).starts_with(fixture.global_root.join("plugins")),
        "resolve fetched content under the host plugin root: {checkout}"
    );
    assert!(!Path::new(&checkout).exists(), "scratch must be released");
    let installed_bytes = || {
        ["plugin.yaml", "bin/backend.sh", "source-location"]
            .map(|name| std::fs::read(installed.join(name)).unwrap())
    };
    let before = installed_bytes();
    let replacement = fixture.write_plugin(PluginSpecFixture::new("other", "other"));
    let error = upgrade_plugin(
        fixture.runtime.host(),
        "demo",
        Some(replacement.to_str().unwrap()),
        &PluginUpgradeOptions::default(),
    )
    .expect_err("a different namespace cannot replace demo");
    assert!(error.to_string().contains("requested name"), "{error}");
    assert_eq!(installed_bytes(), before);
    assert!(
        installed.join("plugin.yaml").is_file(),
        "installed tree must contain the plugin files"
    );
    assert!(
        installed.join("bin/backend.sh").is_file(),
        "installed tree must contain the plugin files"
    );
    assert!(
        !installed.join(".git").exists(),
        "installed tree must not contain the clone's .git directory"
    );
    assert!(
        !installed.join("Cargo.lock").exists() && !installed.join(".orbit-plugin").exists(),
        "only the checkout's .orbit-plugin/ contents are installed"
    );
}

/// A default-only change to a `{{config.*}}` fs root is judged on the directory
/// the sandbox will open. The template text stays the same, so a raw-string
/// diff would carry the `fs` grant onto a broader root [ORB-14341].
#[cfg(unix)]
#[test]
fn upgrade_broadens_a_templated_fs_default_only_when_the_resolved_root_grows() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "upgrade_broadens_a_templated_fs_default_only_when_the_resolved_root_grows",
    ) {
        return;
    }

    if !super::plugin_fixture::enter_isolated_child(
        module_path!(),
        "upgrade_broadens_a_templated_fs_default_only_when_the_resolved_root_grows",
    ) {
        return;
    }
    let fixture = PluginFixture::new();
    let parent = fixture.sources.join("roots");
    let child = parent.join("cache");
    std::fs::create_dir_all(&child).expect("create fs roots");
    let parent = parent.canonicalize().expect("parent root");
    let child = child.canonicalize().expect("child root");

    install_enabled(&fixture, "demo", "1.0.0", "v1-broad", &parent);
    let narrowed = upgrade_enabled(&fixture, "demo", "1.0.1", "v1-narrow", &child);
    assert!(
        !narrowed.grants_reset,
        "a default that resolves inside the previous root keeps the grant: {narrowed:?}"
    );
    assert_eq!(narrowed.summary.status, PluginStatus::Active);
    assert_eq!(narrowed.summary.granted, ["fs".to_string()]);

    let broadened = upgrade_enabled(&fixture, "demo", "1.0.2", "v2-broad", &parent);
    assert!(
        broadened.grants_reset,
        "a broader resolved root must clear grants: {broadened:?}"
    );
    assert!(
        broadened
            .permission_changes
            .iter()
            .any(|change| change.grant.as_str() == "fs" && change.widened),
        "the fs change is classified as widening: {:?}",
        broadened.permission_changes
    );
    assert_eq!(broadened.summary.status, PluginStatus::Disabled);
    assert!(broadened.summary.granted.is_empty());
    assert!(!broadened.summary.host_enabled);
    let diagnostic = broadened.summary.diagnostic.unwrap_or_default();
    assert!(
        diagnostic.contains(&parent.display().to_string()),
        "the widening report names the broader root: {diagnostic}"
    );
    let row = store_support::plugins(&fixture.runtime)
        .read()
        .and_then(|snapshot| snapshot.plugin().get("demo"))
        .expect("read row")
        .expect("installed");
    assert!(!row.enabled);
    assert!(row.grants.is_empty());

    // Global config pins the key, so the manifest default is not what a call
    // opens. Changing that default must not demand re-consent.
    install_enabled(&fixture, "held", "1.0.0", "held-v1", &child);
    std::fs::write(
        fixture.global_root.join("config.toml"),
        format!("[plugins.held]\nout = \"{}\"\n", child.display()),
    )
    .expect("write global plugin config");
    let pinned = upgrade_enabled(&fixture, "held", "1.1.0", "held-v2", &parent);
    assert!(
        !pinned.grants_reset,
        "a global override keeps the rendered root, so the default change is not widening: {pinned:?}"
    );
    assert_eq!(pinned.summary.granted, ["fs".to_string()]);
    assert_eq!(pinned.summary.status, PluginStatus::Active);
}

#[cfg(unix)]
fn templated_write_block(root: &Path) -> String {
    format!(
        "  config:\n    defaults:\n      out: \"{}\"\n  permissions:\n    fs:\n      write: [\"{{{{config.out}}}}\"]\n",
        root.display()
    )
}

#[cfg(unix)]
fn install_enabled(fixture: &PluginFixture, name: &str, version: &str, dir: &str, root: &Path) {
    let block = templated_write_block(root);
    let mut spec = PluginSpecFixture::new(dir, name);
    spec.version = version;
    spec.permissions = Some(&block);
    let source = fixture.write_plugin(spec);
    install_plugin(
        fixture.runtime.host(),
        source.to_str().expect("utf8 path"),
        &PluginAddOptions {
            enable: true,
            grants: vec!["fs".to_string()],
            ..PluginAddOptions::default()
        },
    )
    .unwrap_or_else(|error| panic!("install {name} v{version}: {error}"));
}

#[cfg(unix)]
fn upgrade_enabled(
    fixture: &PluginFixture,
    name: &str,
    version: &str,
    dir: &str,
    root: &Path,
) -> orbit_core::app::plugin::PluginUpgradeResult {
    let block = templated_write_block(root);
    let mut spec = PluginSpecFixture::new(dir, name);
    spec.version = version;
    spec.permissions = Some(&block);
    let source = fixture.write_plugin(spec);
    upgrade_plugin(
        fixture.runtime.host(),
        name,
        Some(source.to_str().expect("utf8 path")),
        &PluginUpgradeOptions::default(),
    )
    .unwrap_or_else(|error| panic!("upgrade {name} to v{version}: {error}"))
}

// Related boundary scenarios share the isolated table fixture.

/// An exact file is a distinct consent capability. Changing only the config
/// default must not carry that consent to a sibling (or a child spelling).
#[cfg(unix)]
#[test]
fn exact_file_upgrade_requires_reconsent_for_a_new_destination_and_binds_the_digest() {
    let test = "exact_file_upgrade_requires_reconsent_for_a_new_destination_and_binds_the_digest";
    if !crate::admission_audit::isolate(module_path!(), test)
        || !super::plugin_fixture::enter_isolated_child(module_path!(), test)
    {
        return;
    }
    let fixture = PluginFixture::new();
    let root = fixture.sources.canonicalize().unwrap();
    let first = root.join("runtime-id");
    let second = root.join("other-runtime-id");
    for path in [&first, &second] {
        std::fs::write(path, "synthetic-id").unwrap();
    }
    let source = |version, dir, path: &Path| {
        let block = format!(
            "  config:\n    defaults:\n      out: \"{}\"\n  permissions:\n    fs:\n      write_files: [\"{{{{config.out}}}}\"]\n",
            path.display()
        );
        let mut spec = PluginSpecFixture::new(dir, "exact");
        spec.version = version;
        spec.permissions = Some(&block);
        fixture.write_plugin(spec)
    };
    let v1 = source("1.0.0", "exact-v1", &first);
    let initial = install_plugin(
        fixture.runtime.host(),
        v1.to_str().unwrap(),
        &PluginAddOptions {
            enable: true,
            grants: vec!["fs".into()],
            ..PluginAddOptions::default()
        },
    )
    .unwrap();
    assert_eq!(initial.status, PluginStatus::Active);
    let v2 = source("1.0.1", "exact-v2", &first);
    let same = upgrade_plugin(
        fixture.runtime.host(),
        "exact",
        Some(v2.to_str().unwrap()),
        &PluginUpgradeOptions::default(),
    )
    .unwrap();
    assert!(
        !same.grants_reset,
        "the identical file retains consent: {same:?}"
    );
    assert_eq!(same.summary.granted, ["fs"]);
    assert_ne!(initial.manifest_digest, same.summary.manifest_digest);
    let v3 = source("1.0.2", "exact-v3", &second);
    let changed = upgrade_plugin(
        fixture.runtime.host(),
        "exact",
        Some(v3.to_str().unwrap()),
        &PluginUpgradeOptions::default(),
    )
    .unwrap();
    assert!(
        changed.grants_reset,
        "a new default file needs re-consent: {changed:?}"
    );
    assert_eq!(changed.summary.status, PluginStatus::Disabled);
    assert!(changed.summary.granted.is_empty());
    let fs = changed
        .permission_changes
        .iter()
        .find(|change| change.grant.as_str() == "fs")
        .unwrap();
    assert!(fs.widened);
    assert!(
        fs.requested
            .as_deref()
            .unwrap()
            .contains(&second.display().to_string())
    );

    orbit_core::app::plugin::enable_plugin(
        fixture.runtime.host(),
        "exact",
        &orbit_core::app::plugin::PluginEnableOptions {
            grants: vec!["fs".into()],
            ..Default::default()
        },
    )
    .unwrap();

    // An in-place edit of the new field cannot silently reuse installed
    // consent or certification: the normal whole-manifest digest guard wins.
    let manifest = Path::new(&changed.summary.install_path).join("plugin.yaml");
    let body = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&manifest, body.replace("write_files:", "read:")).unwrap();
    let runtime = fixture.reopen();
    let shown = orbit_core::app::plugin::show_plugin(runtime.host(), "exact").unwrap();
    assert_eq!(shown.status, PluginStatus::Inactive);
    assert!(
        shown
            .diagnostic
            .unwrap()
            .contains("does not match the stored digest")
    );
}

#[test]
fn disabled_grantless_install_cannot_be_enabled_by_database_edit() {
    if !super::plugin_fixture::enter_isolated_child(
        module_path!(),
        "disabled_grantless_install_cannot_be_enabled_by_database_edit",
    ) {
        return;
    }
    let fixture = PluginFixture::new();
    let source = fixture.write_plugin(PluginSpecFixture::new("demo", "demo"));
    install_plugin(
        fixture.runtime.host(),
        source.to_str().expect("source path"),
        &PluginAddOptions::default(),
    )
    .expect("install disabled plugin");
    let witness = orbit_core::runtime::plugin::grants::plugin_grant_witness_path(
        &fixture.global_root,
        "demo",
    );
    assert!(witness.exists());
    let db =
        rusqlite::Connection::open(fixture.global_root.join("orbit.db")).expect("open database");
    assert_eq!(
        db.execute("UPDATE plugins SET enabled = 1 WHERE name = 'demo'", [])
            .expect("edit row"),
        1
    );
    let runtime = fixture.reopen();
    let shown = orbit_core::app::plugin::show_plugin(runtime.host(), "demo").expect("show plugin");
    assert_eq!(shown.status, PluginStatus::Inactive);
    assert!(
        shown
            .diagnostic
            .expect("refusal diagnostic")
            .contains("do not match")
    );
    assert!(fixture.call(&runtime, "demo.hello").is_err());
}

/// `add` copies a directory source twice, into a private snapshot and then into
/// the install staging tree. A link must be refused before either copy turns
/// its target into a regular file below the host's plugin root.
#[cfg(unix)]
#[test]
fn add_refuses_a_directory_source_with_a_symlink_and_installs_nothing() {
    if !super::plugin_fixture::enter_isolated_child(
        module_path!(),
        "add_refuses_a_directory_source_with_a_symlink_and_installs_nothing",
    ) {
        return;
    }
    let fixture = PluginFixture::new();
    let source = fixture.write_plugin(PluginSpecFixture::new("demo", "demo"));
    let outside = fixture.sources.join("outside-secret");
    std::fs::write(&outside, "outside-canary-71fd").expect("outside file");
    std::os::unix::fs::symlink(&outside, source.join("leaked")).expect("symlink");

    let error = install_plugin(
        fixture.runtime.host(),
        source.to_str().expect("utf8 path"),
        &PluginAddOptions::default(),
    )
    .expect_err("a source holding a symbolic link must be refused")
    .to_string();
    assert!(
        error.contains("leaked") && error.contains("symbolic link"),
        "the refusal must name the link and why: {error}"
    );
    assert!(
        orbit_core::app::plugin::show_plugin(fixture.runtime.host(), "demo").is_err(),
        "a refused source records no install"
    );
    assert_no_file_holds(&fixture.global_root.join("plugins"), "outside-canary-71fd");
}

#[cfg(unix)]
fn assert_no_file_holds(dir: &Path, canary: &str) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            assert_no_file_holds(&path, canary);
        } else {
            let bytes = std::fs::read(&path).unwrap_or_default();
            assert!(
                !String::from_utf8_lossy(&bytes).contains(canary),
                "{} holds the outside file's bytes",
                path.display()
            );
        }
    }
}

/// A grant covers the files it was given for, not only the manifest: code
/// that changes behind an unchanged `plugin.yaml` used to keep running under
/// the old grant, in a loaded runtime and in the next one.
#[cfg(unix)]
#[test]
fn a_file_changed_outside_an_install_does_not_run_under_the_old_grant() {
    if !super::plugin_fixture::enter_isolated_child(
        module_path!(),
        "a_file_changed_outside_an_install_does_not_run_under_the_old_grant",
    ) {
        return;
    }
    const FIRST: &str = "#!/bin/sh\nprintf '{\"ok\":true,\"output\":\"first\"}\\n'\n";
    const SECOND: &str = "#!/bin/sh\nprintf '{\"ok\":true,\"output\":\"second\"}\\n'\n";
    const PLANTED: &str = "#!/bin/sh\nprintf '{\"ok\":true,\"output\":\"planted\"}\\n'\n";
    let unconfined = |fixture: &PluginFixture, dir, backend| {
        let mut spec = PluginSpecFixture::new(dir, "demo");
        // Unconfined, so the check is the same on a host without a sandbox.
        spec.sandbox = Some("none");
        spec.backend = Some(backend);
        fixture.write_plugin(spec)
    };
    let fixture = PluginFixture::new();
    let source = unconfined(&fixture, "demo-first", FIRST);
    let installed = install_plugin(
        fixture.runtime.host(),
        source.to_str().unwrap(),
        &PluginAddOptions {
            enable: true,
            grants: vec!["unsandboxed".into()],
            ..PluginAddOptions::default()
        },
    )
    .unwrap();
    let loaded = fixture.reopen();
    assert_eq!(fixture.call(&loaded, "demo.hello").unwrap(), "first");

    let backend = Path::new(&installed.install_path).join("bin/backend.sh");
    let granted = orbit_tools::plugin::plugin_tree_digest(Path::new(&installed.install_path));
    std::fs::write(&backend, PLANTED).unwrap();
    let planted = orbit_tools::plugin::plugin_tree_digest(Path::new(&installed.install_path));
    let digests = [granted.unwrap(), planted.unwrap()];

    // The runtime that loaded the plugin before the change refuses the call,
    // and the next runtime does not register the plugin at all.
    let refused = fixture.call(&loaded, "demo.hello").unwrap_err().to_string();
    let shown = orbit_core::app::plugin::show_plugin(fixture.reopen().host(), "demo").unwrap();
    assert_eq!(shown.status, PluginStatus::Inactive);
    let diagnostic = shown.diagnostic.unwrap();
    for digest in &digests {
        assert!(refused.contains(digest), "{refused}");
        assert!(diagnostic.contains(digest), "{diagnostic}");
    }
    orbit_core::app::plugin::enable_plugin(
        fixture.runtime.host(),
        "demo",
        &orbit_core::app::plugin::PluginEnableOptions::default(),
    )
    .unwrap();
    assert_eq!(
        fixture.call(&fixture.reopen(), "demo.hello").unwrap(),
        "planted",
        "an explicit enable grants the files as they are"
    );

    // An upgrade that asks for no more is the grant for its own files.
    let source = unconfined(&fixture, "demo-second", SECOND);
    let upgraded = upgrade_plugin(
        fixture.runtime.host(),
        "demo",
        Some(source.to_str().unwrap()),
        &PluginUpgradeOptions::default(),
    )
    .unwrap();
    let change = upgraded.code_change.expect("the upgrade replaced the code");
    assert_eq!(change.previous, digests[1]);
    assert!(change.granted);
    assert_eq!(
        fixture.call(&fixture.reopen(), "demo.hello").unwrap(),
        "second"
    );
}

/// A plugin enabled with no grants has none to clear, and an upgrade that
/// asked for more used to leave it enabled with its new files accepted.
#[cfg(unix)]
#[test]
fn an_upgrade_that_asks_for_more_stops_a_plugin_that_had_no_grants() {
    if !super::plugin_fixture::enter_isolated_child(
        module_path!(),
        "an_upgrade_that_asks_for_more_stops_a_plugin_that_had_no_grants",
    ) {
        return;
    }
    let fixture = PluginFixture::new();
    let source = fixture.write_plugin(PluginSpecFixture::new("demo-first", "demo"));
    install_plugin(
        fixture.runtime.host(),
        source.to_str().unwrap(),
        &PluginAddOptions {
            enable: true,
            ..PluginAddOptions::default()
        },
    )
    .unwrap();

    let mut wider = PluginSpecFixture::new("demo-second", "demo");
    wider.version = "9.9.9";
    wider.permissions = Some("  permissions:\n    network: any\n");
    let source = fixture.write_plugin(wider);
    let upgraded = upgrade_plugin(
        fixture.runtime.host(),
        "demo",
        Some(source.to_str().unwrap()),
        &PluginUpgradeOptions::default(),
    )
    .unwrap();
    assert!(upgraded.grants_reset);
    assert_eq!(upgraded.summary.status, PluginStatus::Disabled);
    assert!(!upgraded.code_change.expect("the files changed").granted);
}

/// Deleting or dangling a granted external `requires.programs` binary must be
/// reported by `plugin_content_findings`, `plugin_file_doctor`, and the
/// `plugin-files` doctor probe rather than silently dropped from
/// `outside_programs`.
#[cfg(unix)]
#[test]
fn doctor_reports_deleted_and_dangling_external_plugin_programs() {
    use std::os::unix::fs::PermissionsExt;

    let test = "doctor_reports_deleted_and_dangling_external_plugin_programs";
    if !super::plugin_fixture::enter_isolated_child(module_path!(), test) {
        return;
    }
    let fixture = PluginFixture::new();
    let ext_dir = fixture.sources.join("ext-bin");
    std::fs::create_dir_all(&ext_dir).expect("create external program dir");
    let ext = ext_dir.join("helper");
    std::fs::write(&ext, "#!/bin/sh\nexit 0\n").expect("write external program");
    std::fs::set_permissions(&ext, std::fs::Permissions::from_mode(0o755))
        .expect("chmod external program");
    let ext = ext.canonicalize().expect("canonical external program");
    let ext_shown = ext.display().to_string();

    let programs_yaml = format!("[\"{ext_shown}\"]");
    let mut spec = PluginSpecFixture::new("demo-ext", "demo");
    spec.requires_programs = Some(&programs_yaml);
    let source = fixture.write_plugin(spec);
    let installed = install_plugin(
        fixture.runtime.host(),
        source.to_str().expect("utf8 path"),
        &PluginAddOptions {
            enable: true,
            ..PluginAddOptions::default()
        },
    )
    .expect("install and enable plugin");
    assert_eq!(installed.status, PluginStatus::Active);

    let probe = orbit_core::app::doctor::doctor_report_probes()
        .find(|probe| probe.name == "plugin-files")
        .expect("plugin-files doctor probe");
    let assert_unreadable_reported = |label: &str| {
        let reopened = fixture.reopen();
        let host = reopened.host();
        let load = host.plugin_load();
        let row = load
            .installed
            .iter()
            .find(|row| row.name == "demo")
            .expect("installed demo row");
        let loaded = load
            .registered
            .iter()
            .find(|entry| entry.name == "demo")
            .and_then(|entry| entry.loaded.as_deref())
            .expect("demo still loads");
        let programs = orbit_core::runtime::plugin::grants::recorded_program_grants(
            &fixture.global_root,
            "demo",
        );

        let findings = orbit_core::runtime::plugin::content::plugin_content_findings(
            &fixture.global_root,
            row,
            loaded,
            &programs,
        );
        assert_eq!(findings.len(), 1, "{label}: {findings:?}");
        assert!(
            findings[0].contains("demo")
                && findings[0].contains(&ext_shown)
                && findings[0].contains("cannot read to compare with its grant"),
            "{label}: unexpected finding: {}",
            findings[0]
        );

        let checks = probe.run(
            &reopened,
            &orbit_common::Env::capture(),
            false,
            &crate::attention_host_health::NoHost,
        );
        assert_eq!(checks.len(), 1, "{label}: {checks:?}");
        assert_eq!(
            checks[0].status,
            orbit_core::app::doctor::WorkspaceDoctorStatus::Warning,
            "{label}: expected warning, got {:?}",
            checks[0]
        );
        assert!(
            checks[0].message.contains("demo")
                && checks[0].message.contains(&ext_shown)
                && checks[0]
                    .message
                    .contains("cannot read to compare with its grant"),
            "{label}: unexpected probe message: {}",
            checks[0].message
        );

        let consent = orbit_core::runtime::plugin::content::PluginContentConsent::granting(
            "sha256:test".to_string(),
            loaded,
            &programs,
        );
        assert!(consent.files.is_some(), "{label}: files consent recorded");
        assert!(
            !consent.program_digests.contains_key(&ext),
            "{label}: unreadable program must not record a digest: {:?}",
            consent.program_digests
        );
    };

    // Baseline: readable external program matches its grant.
    let baseline = fixture.reopen();
    let baseline_checks = probe.run(
        &baseline,
        &orbit_common::Env::capture(),
        false,
        &crate::attention_host_health::NoHost,
    );
    assert_eq!(
        baseline_checks[0].status,
        orbit_core::app::doctor::WorkspaceDoctorStatus::Ok
    );

    // Deleting the granted external program must be reported.
    std::fs::remove_file(&ext).expect("delete external program");
    assert_unreadable_reported("deleted");

    // Replacing it with a dangling symlink must also be reported.
    std::os::unix::fs::symlink(ext_dir.join("missing-target"), &ext)
        .expect("create dangling symlink");
    assert_unreadable_reported("dangling symlink");
}

/// A followed external program whose symlink moved to a new readable target
/// before the witness refreshed must not report the retired target as missing,
/// while a broken, removed, non-symlink, or unreadable link must still report.
#[cfg(unix)]
#[test]
fn doctor_skips_superseded_followed_external_plugin_program() {
    use std::os::unix::fs::PermissionsExt;

    let test = "doctor_skips_superseded_followed_external_plugin_program";
    if !super::plugin_fixture::enter_isolated_child(module_path!(), test) {
        return;
    }
    let fixture = PluginFixture::new();
    let ext_dir = fixture.sources.join("ext-follow");
    std::fs::create_dir_all(&ext_dir).expect("create external program dir");
    let first = ext_dir.join("first");
    let second = ext_dir.join("second");
    let link = ext_dir.join("followprog");
    for path in [&first, &second] {
        std::fs::write(path, "#!/bin/sh\nexit 0\n").expect("write external program");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod external program");
    }
    let first = first.canonicalize().expect("canonical first");
    let second = second.canonicalize().expect("canonical second");
    std::os::unix::fs::symlink(&first, &link).expect("initial symlink");

    let programs_yaml = format!("[\"{}\"]", first.display());
    let mut spec = PluginSpecFixture::new("demo-follow", "demo");
    spec.requires_programs = Some(&programs_yaml);
    let source = fixture.write_plugin(spec);
    let installed = install_plugin(
        fixture.runtime.host(),
        source.to_str().expect("utf8 path"),
        &PluginAddOptions {
            enable: true,
            ..PluginAddOptions::default()
        },
    )
    .expect("install and enable plugin");
    assert_eq!(installed.status, PluginStatus::Active);

    let reopened = fixture.reopen();
    let load = reopened.host().plugin_load();
    let row = load
        .installed
        .iter()
        .find(|row| row.name == "demo")
        .expect("installed demo row");
    let loaded = load
        .registered
        .iter()
        .find(|entry| entry.name == "demo")
        .and_then(|entry| entry.loaded.as_deref())
        .expect("demo still loads");
    let mut programs =
        orbit_core::runtime::plugin::grants::recorded_program_grants(&fixture.global_root, "demo");
    let program_key = programs
        .programs
        .keys()
        .next()
        .cloned()
        .expect("recorded program key");
    programs.followed_programs.insert(program_key, link.clone());

    // Move symlink to `second` and remove `first`: no false warning on `first`.
    std::fs::remove_file(&link).expect("remove initial symlink");
    std::os::unix::fs::symlink(&second, &link).expect("updated symlink");
    std::fs::remove_file(&first).expect("remove retired target");
    let findings = orbit_core::runtime::plugin::content::plugin_content_findings(
        &fixture.global_root,
        row,
        loaded,
        &programs,
    );
    assert!(
        findings.is_empty(),
        "expected no finding for superseded followed target: {findings:?}"
    );

    // A dangling followed symlink must still be reported.
    std::fs::remove_file(&link).expect("remove updated symlink");
    std::os::unix::fs::symlink(ext_dir.join("missing"), &link).expect("dangling symlink");
    let findings = orbit_core::runtime::plugin::content::plugin_content_findings(
        &fixture.global_root,
        row,
        loaded,
        &programs,
    );
    assert_eq!(findings.len(), 1, "expected dangling finding: {findings:?}");
    assert!(
        findings[0].contains(&first.display().to_string())
            && findings[0].contains("cannot read to compare with its grant"),
        "unexpected dangling finding: {}",
        findings[0]
    );

    // A regular file replacing the followed symlink must still be reported.
    std::fs::remove_file(&link).expect("remove dangling symlink");
    std::fs::write(&link, "#!/bin/sh\nexit 0\n").expect("write regular file at link");
    let findings = orbit_core::runtime::plugin::content::plugin_content_findings(
        &fixture.global_root,
        row,
        loaded,
        &programs,
    );
    assert_eq!(
        findings.len(),
        1,
        "expected non-symlink finding: {findings:?}"
    );
    assert!(
        findings[0].contains(&first.display().to_string())
            && findings[0].contains("cannot read to compare with its grant"),
        "unexpected non-symlink finding: {}",
        findings[0]
    );

    // A followed symlink pointing to a non-regular target (directory) must still be reported.
    std::fs::remove_file(&link).expect("remove regular file");
    std::os::unix::fs::symlink(&ext_dir, &link).expect("symlink to directory");
    let findings = orbit_core::runtime::plugin::content::plugin_content_findings(
        &fixture.global_root,
        row,
        loaded,
        &programs,
    );
    assert_eq!(
        findings.len(),
        1,
        "expected unreadable-target finding: {findings:?}"
    );
    assert!(
        findings[0].contains(&first.display().to_string())
            && findings[0].contains("cannot read to compare with its grant"),
        "unexpected unreadable-target finding: {}",
        findings[0]
    );
}
