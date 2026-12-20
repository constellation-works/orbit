//! Sibling tests for `grants.rs`: the integrity value states which
//! grants were authorized and for which plugin, and a row it does not cover is
//! never verified into authority [ORB-12778].

use orbit_types::plugin::InstalledPlugin;

use crate::host::plugin::grants::{
    plugin_grant_witness_path, record_authorized_grants, verify_install_path,
    verify_recorded_grants,
};

fn record(name: &str, enabled: bool, grants: &[&str]) -> InstalledPlugin {
    InstalledPlugin {
        name: name.to_string(),
        version: "1.0.0".to_string(),
        source: "fixture".to_string(),
        install_path: format!("/nowhere/{name}"),
        archive_digest: None,
        manifest_digest: "0".repeat(64),
        enabled,
        grants: grants.iter().map(|grant| (*grant).to_string()).collect(),
        first_party: false,
        certified_orbit_version: None,
        build: None,
        page_digests: Default::default(),
        installed_at: String::new(),
        updated_at: String::new(),
    }
}

#[test]
fn an_invalid_namespace_cannot_select_or_read_a_grant_witness_path() {
    let temp = tempfile::tempdir().expect("tempdir");
    let global_root = temp.path();
    let witness_dir = global_root.join("plugins/.grants");

    for name in ["../../../escape", "/absolute", "nested/name", "orbit"] {
        let path = plugin_grant_witness_path(global_root, name);
        assert_eq!(
            path.parent(),
            Some(witness_dir.as_path()),
            "invalid namespace '{name}' must stay in the witness directory"
        );
        assert_eq!(
            path.file_name().and_then(|file| file.to_str()),
            Some(".invalid.json"),
            "invalid namespace '{name}' must not select a host file"
        );
        let message = verify_recorded_grants(global_root, &record(name, true, &["fs"]))
            .expect_err("an invalid namespace cannot authorize grants");
        assert!(message.contains("plugin namespace is invalid"), "{message}");
        assert!(
            record_authorized_grants(global_root, name, true, &["fs".to_string()]).is_err(),
            "an invalid namespace cannot create a witness"
        );
    }
    assert!(
        !global_root.join("escape.json").exists(),
        "invalid namespace input must not create a file outside the witness directory"
    );
}

fn record_at(name: &str, install_path: &std::path::Path) -> InstalledPlugin {
    let mut installed = record(name, true, &[]);
    installed.install_path = install_path.to_string_lossy().into_owned();
    installed
}

#[test]
fn verify_install_path_rejects_invalid_namespaces_even_under_attacker_dir() {
    let temp = tempfile::tempdir().expect("tempdir");
    let global_root = temp.path().join("global");
    let plugins_root = global_root.join("plugins");
    std::fs::create_dir_all(&plugins_root).expect("create plugins root");

    let attacker_dir = temp.path().join("attacker");
    let attacker_install = attacker_dir.join("1.0.0");
    std::fs::create_dir_all(&attacker_install).expect("create attacker install");

    let relative_traversal = plugins_root.join("../../tmp/attacker/1.0.0");
    let nested_install = plugins_root.join("a/b/1.0.0");
    let cases = [
        (
            "/tmp/attacker".to_string(),
            std::path::PathBuf::from("/tmp/attacker/1.0.0"),
        ),
        (
            attacker_dir.to_string_lossy().into_owned(),
            attacker_install.clone(),
        ),
        (
            "../../tmp/attacker".to_string(),
            std::path::PathBuf::from("/tmp/attacker/1.0.0"),
        ),
        ("../../tmp/attacker".to_string(), relative_traversal),
        ("a/b".to_string(), nested_install),
        ("orbit".to_string(), plugins_root.join("orbit/1.0.0")),
    ];

    for (name, install_path) in cases {
        let message = verify_install_path(&global_root, &record_at(&name, &install_path))
            .expect_err("invalid namespace must be refused");
        assert!(
            message.contains("plugin namespace is invalid"),
            "name={name} install_path={} message={message}",
            install_path.display()
        );
    }

    // A valid namespace whose path sits strictly beneath `<global_root>/plugins/<name>`
    // is still accepted both before creation (vanished tail) and once present.
    let valid_install = plugins_root.join("demo/1.0.0");
    verify_install_path(&global_root, &record_at("demo", &valid_install))
        .expect("missing tail beneath valid namespace remains allowed");
    std::fs::create_dir_all(&valid_install).expect("create valid install");
    verify_install_path(&global_root, &record_at("demo", &valid_install))
        .expect("existing dir beneath valid namespace is allowed");
}

#[cfg(unix)]
#[test]
fn verify_install_path_rejects_symlinked_namespace_escaping_plugins_root() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().expect("tempdir");
    let global_root = temp.path().join("global");
    let plugins_root = global_root.join("plugins");
    std::fs::create_dir_all(&plugins_root).expect("create plugins root");

    let outside = temp.path().join("outside");
    let outside_install = outside.join("1.0.0");
    std::fs::create_dir_all(&outside_install).expect("create outside install");

    symlink(&outside, plugins_root.join("demo")).expect("symlink namespace outside plugins root");

    let escaped_recorded = plugins_root.join("demo/1.0.0");
    let message = verify_install_path(&global_root, &record_at("demo", &escaped_recorded))
        .expect_err("symlinked namespace escaping plugins root must be refused");
    assert!(
        message.contains("does not resolve beneath"),
        "unexpected message: {message}"
    );
}

#[cfg(unix)]
#[test]
fn witness_rewrite_restores_private_mode_and_refuses_linked_parents() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let root = tempfile::tempdir().unwrap();
    let plugin = record("demo", true, &[]);
    let authorize = || record_authorized_grants(root.path(), "demo", true, &[]);
    authorize().unwrap();
    let path = plugin_grant_witness_path(root.path(), "demo");
    let dir = path.parent().unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(verify_recorded_grants(root.path(), &plugin).is_err());
    authorize().unwrap();
    verify_recorded_grants(root.path(), &plugin).unwrap();
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let relocated = root.path().join("relocated");
    std::fs::rename(dir, &relocated).unwrap();
    symlink(&relocated, dir).unwrap();
    assert!(verify_recorded_grants(root.path(), &plugin).is_err());
    assert!(authorize().is_err());
}

#[cfg(unix)]
#[test]
fn forgetting_plugin_witnesses_unlinks_dangling_leaves() {
    use crate::host::plugin::build_witness::{forget_build_witness, plugin_build_witness_path};
    use crate::host::plugin::grants::forget_authorized_grants;
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    record_authorized_grants(root.path(), "demo", true, &[]).unwrap();
    let grant = plugin_grant_witness_path(root.path(), "other");
    let build = plugin_build_witness_path(root.path(), "other");
    for path in [&grant, &build] {
        symlink(root.path().join("absent"), path).unwrap();
    }
    forget_authorized_grants(root.path(), "other");
    forget_build_witness(root.path(), "other");
    for path in [grant, build] {
        assert_eq!(
            path.symlink_metadata().unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
    }
}
