//! Beside a run's broker the server opens a workspace afresh for every call.
//! A failed open must reach its own call: never an earlier call's runtime or
//! result kept in place of it.

use orbit_cmd::registry_runtime::ResolvedWorkspaceSelection;
use orbit_common::{EnvSnapshot, OrbitError};
use orbit_types::workspace::WorkspaceCheckout;
use serde_json::json;
use std::sync::Arc;

use crate::command::mcp::server::runtime_cache::WorkspaceRuntimeCache;

/// Each call's open beside a broker stands alone: the first succeeds, the
/// second's failure is that call's error, and the third opens anew.
#[test]
fn an_open_that_fails_beside_a_broker_fails_its_own_call_only() {
    let root = tempfile::tempdir().expect("tempdir");
    let cache = WorkspaceRuntimeCache::for_host(
        &EnvSnapshot::from_vars([(
            "ORBIT_PLUGIN_BROKER",
            root.path().join("broker.sock").as_os_str(),
        )]),
        root.path(),
    );
    let selected = ResolvedWorkspaceSelection {
        workspace: serde_json::from_value(json!({
            "id": "ws_cached",
            "name": "cached",
            "git_remote": null,
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
        }))
        .expect("workspace"),
        checkout: WorkspaceCheckout::owner(
            "ws_cached".into(),
            root.path().to_path_buf(),
            root.path().join(".orbit"),
        ),
        local_root: root.path().join(".orbit"),
        forwarded_from: None,
    };
    let open =
        || orbit_core::composition::in_memory().map(orbit_core::composition::core_for_command);

    let first = cache
        .resolve(root.path(), &selected, Vec::new(), open)
        .expect("the first open succeeds");
    let second = cache.resolve(root.path(), &selected, Vec::new(), || {
        Err(OrbitError::Store("the second open fails".into()))
    });
    let third = cache
        .resolve(root.path(), &selected, Vec::new(), open)
        .expect("the third open succeeds");

    match second {
        Err(error) => assert!(
            error.to_string().contains("the second open fails"),
            "{error}"
        ),
        Ok(_) => panic!("the failed open returned a runtime"),
    }
    assert!(
        !Arc::ptr_eq(&first, &third),
        "the third call opened its own runtime"
    );
}
