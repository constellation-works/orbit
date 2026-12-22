//! Regression checks for installed plugin freshness and symlink refusal.

// Standalone binary: fixture setup uses expect to abort with context.
#![allow(clippy::expect_used)]

use orbit_runtime::host::plugin::cache::load_installed_plugin;
use orbit_tools::plugin::PluginLoadError;
use orbit_types::plugin::InstalledPlugin;

fn fixture() -> (tempfile::TempDir, InstalledPlugin) {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("backend"), "backend").expect("backend");
    std::fs::write(
        dir.path().join("schema.json"),
        r#"{"type":"object","properties":{"old":{"type":"string"}}}"#,
    )
    .expect("schema");
    std::fs::write(
        dir.path().join("plugin.yaml"),
        concat!(
            "schemaVersion: 2\nkind: Plugin\nmetadata:\n",
            "  name: cachetest\n  version: 1.0.0\nspec:\n",
            "  backend:\n    type: exec\n    command: backend\n",
            "  tools:\n    - name: hello\n      execution_kind: read_only\n",
            "      mcp_scope: workspace\n      input_schema:\n        $ref: schema.json\n",
        ),
    )
    .expect("manifest");
    let row = InstalledPlugin {
        name: "cachetest".into(),
        version: "1.0.0".into(),
        source: "fixture".into(),
        install_path: dir.path().to_string_lossy().into_owned(),
        manifest_digest: String::new(),
        archive_digest: None,
        enabled: true,
        grants: Vec::new(),
        first_party: false,
        certified_orbit_version: None,
        build: None,
        page_digests: Default::default(),
        installed_at: String::new(),
        updated_at: String::new(),
    };
    (dir, row)
}

#[test]
fn reloads_changed_schema() {
    let (dir, row) = fixture();
    let first = load_installed_plugin(&row).expect("first load");
    std::fs::write(
        dir.path().join("schema.json"),
        r#"{"type":"object","properties":{"new":{"type":"string"}}}"#,
    )
    .expect("edit schema");
    let second = load_installed_plugin(&row).expect("second load");
    assert!(
        first.tools[0].input_schema["properties"]
            .get("old")
            .is_some()
    );
    assert!(
        second.tools[0].input_schema["properties"]
            .get("new")
            .is_some()
    );
}

#[cfg(unix)]
#[test]
fn refuses_manifest_replaced_by_symlink() {
    let (dir, row) = fixture();
    load_installed_plugin(&row).expect("first load");
    let manifest = dir.path().join("plugin.yaml");
    std::fs::rename(&manifest, dir.path().join("original.yaml")).expect("move manifest");
    std::os::unix::fs::symlink("original.yaml", &manifest).expect("symlink");
    assert!(matches!(
        load_installed_plugin(&row),
        Err(PluginLoadError::SymlinkRefused(_))
    ));
}
