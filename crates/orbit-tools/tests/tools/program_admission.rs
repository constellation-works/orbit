use orbit_common::OrbitError;
use orbit_tools::{ToolContext, ToolRegistry};

#[cfg(unix)]
#[test]
fn disallow_mode_checks_canonical_symlink_target() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("sudo");
    std::fs::write(&target, b"fixture").expect("target");
    let link = dir.path().join("alias");
    std::os::unix::fs::symlink(&target, &link).expect("symlink");
    let ctx = ToolContext {
        proc_disallowed_programs: Some(vec!["sudo".to_string()]),
        ..Default::default()
    };
    let error = registry()
        .execute(
            "proc.spawn",
            &ctx,
            serde_json::json!({"program": link.to_str().expect("utf8 path")}),
        )
        .expect_err("alias to listed executable must be denied");
    assert!(matches!(error, OrbitError::PolicyDenied(_)));
}

#[cfg(unix)]
#[test]
fn disallow_mode_checks_alias_behind_non_executable_shadow() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().expect("tempdir");
    let shadow_dir = root.path().join("shadow");
    let alias_dir = root.path().join("alias");
    std::fs::create_dir_all(&shadow_dir).expect("shadow dir");
    std::fs::create_dir_all(&alias_dir).expect("alias dir");
    // The first PATH entry holds a non-executable file of the same name, so
    // the launch skips it and runs the alias behind the second entry.
    std::fs::write(shadow_dir.join("helper"), b"not executable").expect("shadow");
    // The alias target must be executable, or the launch would skip it too.
    let target = root.path().join("sudo");
    std::fs::write(&target, "#!/bin/sh\nexit 0\n").expect("target");
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    std::os::unix::fs::symlink(&target, alias_dir.join("helper")).expect("symlink");
    let path = std::env::join_paths([&shadow_dir, &alias_dir]).expect("join PATH");
    let ctx = ToolContext {
        proc_disallowed_programs: Some(vec!["sudo".to_string()]),
        proc_spawn_environment: Some(vec![(
            "PATH".to_string(),
            path.into_string().expect("utf8 PATH"),
        )]),
        ..Default::default()
    };
    let error = registry()
        .execute("proc.spawn", &ctx, serde_json::json!({"program": "helper"}))
        .expect_err("alias behind a shadowing entry must be denied");
    assert!(matches!(error, OrbitError::PolicyDenied(_)));
}

fn registry() -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    registry
}
