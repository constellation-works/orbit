//! The repository's own `workflow.regression_layers` table keeps historical
//! fixes in the layer they were fixed in.

use orbit_config::ConfigRoots;
use orbit_config::RegressionLayerDefinition;
use orbit_config::ResolvedConfig;
use std::fs;

/// The layer of `path` under the first matching row, as regression analytics
/// read it.
fn repository_layer(layers: &[RegressionLayerDefinition], path: &str) -> String {
    layers
        .iter()
        .find(|layer| layer.matches(path))
        .map_or("other", |layer| layer.name.as_str())
        .to_string()
}

#[test]
fn repository_table_keeps_review_fixes_in_vcs_delivery_across_the_module_move() {
    let global = tempfile::tempdir().expect("global tempdir");
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    fs::write(
        workspace.path().join("config.toml"),
        include_str!("../../../../config/orbit-workspace.toml"),
    )
    .expect("write repository config");
    let config = ResolvedConfig::load(
        &orbit_common::EnvSnapshot::capture(),
        &ConfigRoots::new(global.path(), workspace.path()),
    )
    .expect("repository workspace config loads");
    let layers = config.snapshot.regression_layers();
    for path in [
        "crates/orbit-core/src/application/review/gate/mod.rs",
        "crates/orbit-core/src/app/review/gate/mod.rs",
    ] {
        assert_eq!(repository_layer(layers, path), "vcs_delivery", "{path}");
    }
    // Supporting layers keep their precedence over the delivery rows.
    for (path, layer) in [
        (
            "crates/orbit-core/src/application/review/tests/gate.rs",
            "ci_tests",
        ),
        ("crates/orbit-core/src/app/review/README.md", "docs_skills"),
        ("crates/orbit-core/src/app/task/mod.rs", "runtime_lifecycle"),
    ] {
        assert_eq!(repository_layer(layers, path), layer, "{path}");
    }
}
