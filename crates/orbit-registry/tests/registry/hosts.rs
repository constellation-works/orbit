//! Host-registry loading and selector resolution at the public boundary.

use orbit_registry::hosts::load_host_registry;

#[cfg(unix)]
#[test]
fn symlinked_hosts_file_is_refused() {
    let root = tempfile::tempdir().expect("root");
    let outside = tempfile::tempdir().expect("outside");
    std::fs::write(outside.path().join("hosts.toml"), "schema_version = 1\n").expect("write");
    std::os::unix::fs::symlink(
        outside.path().join("hosts.toml"),
        root.path().join("hosts.toml"),
    )
    .expect("symlink");

    assert!(
        load_host_registry(root.path()).is_err(),
        "a symlinked hosts.toml must be refused rather than read outside the root"
    );
}

#[test]
fn plain_hosts_file_loads() {
    let root = tempfile::tempdir().expect("root");
    std::fs::write(root.path().join("hosts.toml"), "schema_version = 1\n").expect("write");

    let registry = load_host_registry(root.path()).expect("load");
    assert!(registry.hosts().entries().is_empty());
}

#[test]
fn a_name_and_id_selecting_different_hosts_are_ambiguous() {
    let root = tempfile::tempdir().expect("root");
    std::fs::write(
        root.path().join("hosts.toml"),
        r#"schema_version = 1

[[hosts]]
name = "HM_b"
machine_id = "hm_a"
ssh = "alpha"
task_prefix = "AL"

[[hosts]]
name = "zulu"
machine_id = "hm_b"
ssh = "zulu"
task_prefix = "BE"
"#,
    )
    .expect("write");
    let registry = load_host_registry(root.path()).expect("the existing file remains readable");

    let error = registry.resolve("hm_b").expect_err("cross-key collision");
    assert_eq!(error.wire_code(), "ambiguous_destination");
    assert_eq!(
        registry.resolve("HM_B").expect("name only").machine_id(),
        "hm_a"
    );
    assert_eq!(
        registry
            .resolve_machine_id("hm_b")
            .expect("exact ID")
            .machine_id(),
        "hm_b"
    );
    assert!(registry.resolve_machine_id("HM_b").is_none());
    assert!(registry.resolve_machine_id("zulu").is_none());
}
