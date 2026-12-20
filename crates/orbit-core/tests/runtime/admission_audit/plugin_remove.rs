//! `orbit plugin remove --purge` stays inside the plugin's own state, and a
//! failed delete of the install tree leaves the row for a retry.

use orbit_common::OrbitError;
use orbit_core::app::plugin::{
    PluginAddOptions, PluginRemoveOptions, install_plugin, list_plugins, remove_plugin,
};
use orbit_core::runtime::plugin::grants::plugin_grant_witness_path;
use orbit_types::plugin::InstalledPlugin;
use std::path::Path;

use super::plugin_fixture::{PluginFixture, PluginSpecFixture};

fn invalid_namespace_row(name: &str, install_path: &Path, enabled: bool) -> InstalledPlugin {
    InstalledPlugin {
        name: name.to_string(),
        version: "1.0.0".to_string(),
        source: "fixture".to_string(),
        install_path: install_path.to_string_lossy().into_owned(),
        manifest_digest: "0".repeat(64),
        archive_digest: None,
        enabled,
        grants: Vec::new(),
        first_party: false,
        certified_orbit_version: None,
        build: None,
        page_digests: Default::default(),
        installed_at: String::new(),
        updated_at: String::new(),
    }
}

#[cfg(unix)]
#[test]
fn record_only_removes_invalid_namespace_rows_without_touching_files_or_skill_links() {
    if !super::plugin_fixture::enter_isolated_child(
        module_path!(),
        "record_only_removes_invalid_namespace_rows_without_touching_files_or_skill_links",
    ) {
        return;
    }
    use std::os::unix::fs::symlink;

    let fixture = PluginFixture::new();
    let skills_root = fixture
        .global_root
        .parent()
        .expect("global root parent")
        .join(".agents/skills");
    std::fs::create_dir_all(&skills_root).expect("create skill discovery root");

    // Place sentinel files and provider-discovery skill links at every path an
    // unguarded `plugin_namespace_dir(&global_root, name)` would resolve to for
    // the invalid names below.
    let sentinel_dirs = [
        (
            "keep-traversal",
            fixture.global_root.join("invalid-ns"),
            "traversal-keep",
        ),
        (
            "keep-grants",
            fixture.global_root.join("plugins/.grants"),
            "grants-keep",
        ),
        (
            "keep-orbit",
            fixture.global_root.join("plugins/orbit"),
            "orbit-keep",
        ),
        (
            "keep-demo",
            fixture.global_root.join("plugins/demo/1.0.0/skill"),
            "demo-keep",
        ),
    ];
    let mut skill_links = Vec::new();
    for (link_name, dir, content) in &sentinel_dirs {
        std::fs::create_dir_all(dir).expect("create sentinel dir");
        std::fs::write(dir.join("keep.txt"), content).expect("write sentinel file");
        let link = skills_root.join(link_name);
        symlink(dir, &link).expect("create skill discovery symlink");
        skill_links.push(link);
    }

    let witness_path = plugin_grant_witness_path(&fixture.global_root, "../invalid-ns");
    let record_only = PluginRemoveOptions {
        record_only: true,
        ..PluginRemoveOptions::default()
    };
    let host_store = fixture.runtime.stored().stores().host_store();
    let outside = fixture.global_root.join("invalid-ns");

    for name in ["../invalid-ns", ".grants", "orbit", ""] {
        for enabled in [true, false] {
            let row = invalid_namespace_row(name, &outside, enabled);
            host_store
                .write(|tx| tx.plugin().put(&row))
                .expect("insert invalid-namespace row");
            assert!(
                host_store
                    .read()
                    .and_then(|snapshot| snapshot.plugin().get(name))
                    .expect("read inserted row")
                    .is_some(),
                "fixture row for {name:?} (enabled={enabled}) must exist before removal"
            );

            remove_plugin(fixture.runtime.host(), name, &record_only)
                .expect("record-only remove must delete invalid-namespace row");

            assert!(
                host_store
                    .read()
                    .and_then(|snapshot| snapshot.plugin().get(name))
                    .expect("read removed row")
                    .is_none(),
                "row for {name:?} (enabled={enabled}) must be deleted"
            );
            assert!(
                !witness_path.exists(),
                "record-only remove for {name:?} (enabled={enabled}) must not write a grant witness"
            );
            for (_, dir, content) in &sentinel_dirs {
                assert_eq!(
                    std::fs::read_to_string(dir.join("keep.txt")).expect("sentinel survives"),
                    *content,
                    "sentinel in {} must survive removing {name:?} (enabled={enabled})",
                    dir.display()
                );
            }
            for link in &skill_links {
                assert!(
                    std::fs::symlink_metadata(link).is_ok(),
                    "skill link {} must survive removing {name:?} (enabled={enabled})",
                    link.display()
                );
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn purge_refuses_a_symlinked_state_prefix_before_changing_the_install() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "purge_refuses_a_symlinked_state_prefix_before_changing_the_install",
    ) {
        return;
    }

    if !super::plugin_fixture::enter_isolated_child(
        module_path!(),
        "purge_refuses_a_symlinked_state_prefix_before_changing_the_install",
    ) {
        return;
    }
    use std::os::unix::fs::symlink;

    for prefix in ["state/plugins", "state/plugins/demo"] {
        let fixture = PluginFixture::new();
        let source = fixture.write_plugin(PluginSpecFixture::new("demo", "demo"));
        let summary = install_plugin(
            fixture.runtime.host(),
            source.to_str().expect("utf8 path"),
            &PluginAddOptions::default(),
        )
        .expect("install");
        let outside = fixture.repo_root.join("operator-data");
        std::fs::create_dir_all(&outside).expect("outside tree");
        let keep = outside.join("keep.txt");
        std::fs::write(&keep, "keep").expect("outside sentinel");
        let link = fixture.global_root.join(prefix);
        std::fs::create_dir_all(link.parent().expect("state prefix parent"))
            .expect("state prefix parent");
        symlink(&outside, &link).expect("link state prefix outside");

        let error = remove_plugin(
            fixture.runtime.host(),
            "demo",
            &PluginRemoveOptions {
                purge_state: true,
                ..PluginRemoveOptions::default()
            },
        )
        .expect_err("symlinked state prefix must refuse removal");
        assert!(
            matches!(error, OrbitError::PolicyDenied(_))
                && error.to_string().contains(&link.display().to_string()),
            "{error}"
        );
        assert_eq!(std::fs::read_to_string(&keep).expect("sentinel"), "keep");
        assert!(Path::new(&summary.install_path).is_dir());
        assert_eq!(list_plugins(fixture.runtime.host()).expect("list").len(), 1);
    }
}
