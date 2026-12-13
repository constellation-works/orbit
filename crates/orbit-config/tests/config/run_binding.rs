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

fn resolve(raw: &str) -> Result<RunBindings, OrbitError> {
    let dir = tempfile::tempdir().unwrap();
    let roles = dir.path().join("protected/policy");
    std::fs::create_dir_all(&roles).unwrap();
    std::fs::write(
        roles.join("roles.toml"),
        raw.replace("plugins.policy.roles.", "roles."),
    )
    .unwrap();
    RunBindings::from_global_document(&document(raw), &dir.path().join("config.toml"))
}

#[test]
fn protected_role_paths_reject_symlinks_and_write_sharing() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("protected/policy");
        std::fs::create_dir_all(&dir).unwrap();
        let role = dir.join("roles.toml");
        std::fs::write(&role, "[roles.governor]\nmay = []").unwrap();
        let load = || {
            RunBindings::from_global_document(&document(GLOBAL), &root.path().join("config.toml"))
        };
        assert!(load().unwrap().resolve("governor").is_ok());
        std::fs::set_permissions(&role, std::fs::Permissions::from_mode(0o660)).unwrap();
        assert!(load().is_err());
        let target = root.path().join("other");
        std::fs::rename(&role, &target).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        symlink(target, role).unwrap();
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
    toml::from_str(raw).unwrap()
}

#[test]
fn global_entry_resolves_with_role_digest() {
    let bindings = resolve(GLOBAL).unwrap();
    let definition = bindings.resolve("governor").unwrap();
    assert_eq!(definition.declaration().ttl_seconds, 8 * 3600);
    assert!(definition.admits(&RunBindingDispatcher::Operator));
    assert!(definition.admits(&RunBindingDispatcher::Routine("policy-cycle".into())));
    assert!(!definition.admits(&RunBindingDispatcher::Job("policy-cycle".into())));
    assert!(bindings.names_plugin("policy"));

    let changed = GLOBAL.replace("\"convene\", \"vote\"", "\"vote\"");
    let changed = resolve(&changed).unwrap();
    assert_ne!(
        changed.resolve("governor").unwrap().revision(),
        definition.revision()
    );
}

#[test]
fn unknown_and_role_missing_bindings_are_typed_refusals() {
    let bindings = resolve(GLOBAL).unwrap();
    let unknown = bindings.resolve("chair").unwrap_err();
    assert!(matches!(
        unknown,
        OrbitError::RunBindingRefused {
            code: RunBindingRefusalCode::Unknown,
            ..
        }
    ));
    let without_role = GLOBAL.replace("[plugins.policy.roles.governor]", "[plugins.policy]");
    let bindings = resolve(&without_role).unwrap();
    assert!(bindings.current("governor").is_none());
    assert!(matches!(
        bindings.resolve("governor").unwrap_err(),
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
    let global = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(global.path().join("config.toml"), GLOBAL).unwrap();
    let roots = ConfigRoots::new(global.path(), workspace.path());
    let load = |raw: &str| {
        std::fs::write(workspace.path().join("config.toml"), raw).unwrap();
        ResolvedConfig::load(&orbit_common::Env::capture(), &roots)
    };
    assert!(load("[run_bindings.governor]").is_err());
    assert!(load("[plugins.policy.roles.governor]\nmay=['all']").is_err());
    assert!(load("[plugins.graph.roles.a]\nx=1").is_ok());
}
