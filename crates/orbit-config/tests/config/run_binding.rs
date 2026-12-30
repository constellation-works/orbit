//! Owner-issued role and binding contracts through the public API.

use orbit_common::{OrbitError, RunBindingRefusalCode};
use orbit_config::{ConfigRoots, ResolvedConfig, RunBindings};
use orbit_types::workflow::RunBindingDispatcher;

const GLOBAL: &str = r#"
[run_bindings.governor]
workspace = "ws_orbit"
plugin = "policy"
subject = "ws_orbit/governor"
role = "governor"
mandate = "steward"
ttl = "8h"
dispatchers = ["operator", "routine:policy-cycle"]

[plugins.policy.roles.governor]
may = ["convene", "vote"]
"#;

// The issuing owner can have a group-writable default umask.
fn protect(root: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [
            root.to_owned(),
            root.join("protected"),
            root.join("protected/policy"),
            root.join("protected/policy/roles.toml"),
        ] {
            if path.exists() {
                let mode = if path.is_dir() { 0o700 } else { 0o600 };
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
                    .expect("protect fixture");
            }
        }
    }
}

fn resolve(raw: &str) -> Result<RunBindings, OrbitError> {
    let dir = tempfile::tempdir().expect("fixture root");
    let roles = dir.path().join("protected/policy");
    std::fs::create_dir_all(&roles).expect("role directory");
    std::fs::write(
        roles.join("roles.toml"),
        raw.replace("plugins.policy.roles.", "roles."),
    )
    .expect("write role definition");
    protect(dir.path());
    RunBindings::from_global_document(&document(raw), &dir.path().join("config.toml"))
}

#[test]
fn protected_role_paths_reject_symlinks_and_write_sharing() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = tempfile::tempdir().expect("owner root");
        let dir = root.path().join("protected/policy");
        std::fs::create_dir_all(&dir).expect("protected directory");
        let role = dir.join("roles.toml");
        std::fs::write(&role, "[roles.governor]\nmay = []").expect("write role");
        protect(root.path());
        let load = || {
            RunBindings::from_global_document(&document(GLOBAL), &root.path().join("config.toml"))
        };
        assert!(load().expect("initial role").resolve("governor").is_ok());
        std::fs::set_permissions(&role, std::fs::Permissions::from_mode(0o660))
            .expect("make role group writable");
        assert!(load().is_err());
        let target = root.path().join("other");
        std::fs::rename(&role, &target).expect("move role");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600))
            .expect("restore owner permissions");
        symlink(target, role).expect("link role");
        assert!(load().is_err());
    }
}

#[test]
fn unsupported_role_values_are_refused() {
    for value in ["nan", "inf", "2000-01-01"] {
        assert!(resolve(&format!("{GLOBAL}extra = [{value}]")).is_err());
    }
}

fn document(raw: &str) -> toml::Value {
    toml::from_str(raw).expect("fixture TOML")
}

#[test]
fn global_entry_resolves_with_role_digest() {
    let bindings = resolve(GLOBAL).expect("load bindings");
    let definition = bindings.resolve("governor").expect("resolve governor");
    assert_eq!(definition.declaration().ttl_seconds, 8 * 3600);
    assert!(definition.admits(&RunBindingDispatcher::Operator));
    assert!(definition.admits(&RunBindingDispatcher::Routine("policy-cycle".into())));
    assert!(!definition.admits(&RunBindingDispatcher::Job("policy-cycle".into())));
    assert_eq!(definition.declaration().plugin, "policy");

    let changed = GLOBAL.replace("\"convene\", \"vote\"", "\"vote\"");
    let changed = resolve(&changed).expect("load changed role");
    assert_ne!(
        changed
            .resolve("governor")
            .expect("resolve changed role")
            .revision(),
        definition.revision()
    );
}

#[test]
fn unknown_and_role_missing_bindings_are_typed_refusals() {
    let bindings = resolve(GLOBAL).expect("load bindings");
    let unknown = bindings.resolve("chair").expect_err("unknown role");
    assert!(matches!(
        unknown,
        OrbitError::RunBindingRefused {
            code: RunBindingRefusalCode::Unknown,
            ..
        }
    ));
    let without_role = GLOBAL.replace("[plugins.policy.roles.governor]", "[plugins.policy]");
    let bindings = resolve(&without_role).expect("load declarations");
    assert!(bindings.current("governor").is_none());
    assert!(matches!(
        bindings.resolve("governor").expect_err("missing role"),
        OrbitError::RunBindingRefused {
            code: RunBindingRefusalCode::Missing,
            ..
        }
    ));
}

#[test]
fn malformed_entries_fail_the_load() {
    for broken in [
        GLOBAL.replace("ttl = \"8h\"", "ttl = \"8\""),
        GLOBAL.replace("\"operator\", ", "\"agent\", "),
        GLOBAL.replace("mandate = \"steward\"", "mandate = \"\""),
        GLOBAL.replace(
            "mandate = \"steward\"",
            "mandate = \"steward\"\nscope = \"all\"",
        ),
        GLOBAL.replace("plugin = \"policy\"", "plugin = \"Policy\""),
    ] {
        assert!(resolve(&broken).is_err(), "{broken}");
    }
}

#[test]
fn workspace_cannot_supply_bindings_or_shadow_bound_roles() {
    let global = tempfile::tempdir().expect("global root");
    protect(global.path());
    let workspace = tempfile::tempdir().expect("workspace root");
    std::fs::write(global.path().join("config.toml"), GLOBAL).expect("write owner config");
    let roots = ConfigRoots::new(global.path(), workspace.path());
    let load = |raw: &str| {
        std::fs::write(workspace.path().join("config.toml"), raw).expect("write workspace config");
        ResolvedConfig::load(&orbit_common::Env::capture(), &roots)
    };
    assert!(load("[run_bindings.governor]").is_err());
    assert!(load("[plugins.policy.roles.governor]\nmay=['all']").is_err());
    assert!(load("[plugins.graph.roles.a]\nx=1").is_ok());
}
