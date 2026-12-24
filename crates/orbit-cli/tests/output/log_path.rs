//! Log path resolution reads the caller's injected environment, not the
//! ambient process environment, when no explicit log path is given.

use orbit_cmd::log_format::resolve_log_path;
use orbit_common::EnvSnapshot;

#[test]
fn resolve_log_path_falls_back_to_injected_home() {
    let home = tempfile::tempdir().unwrap();
    let env = EnvSnapshot::from_vars([("HOME", home.path().as_os_str())]);

    let resolved = resolve_log_path(None, &env).unwrap();

    assert_eq!(
        resolved,
        home.path().join(".orbit/state/logs/orbit.jsonl"),
        "the fallback log path must come from the injected HOME, not the ambient environment"
    );
}
