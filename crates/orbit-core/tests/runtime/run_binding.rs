//! A foreground run cannot issue a run binding: input naming `binding` is
//! refused with `run_binding_dispatch_unauthorized` before anything runs.

use orbit_common::{OrbitError, RunBindingRefusalCode};
use serde_json::json;

#[test]
fn foreground_run_naming_a_binding_is_refused_with_single_spaced_message() {
    let root = tempfile::tempdir().expect("create tempdir");
    let global = root.path().join("global");
    let workspace = root.path().join("repo").join(".orbit");
    std::fs::create_dir_all(&global).expect("create global root");
    std::fs::create_dir_all(&workspace).expect("create workspace root");
    let job_path = root.path().join("foreground_binding.yaml");
    std::fs::write(
        &job_path,
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: foreground_binding\nspec:\n  state: enabled\n  steps: []\n",
    )
    .expect("write job yaml");

    let runtime =
        orbit_core::composition::from_roots(&global, &workspace).expect("build test runtime");
    let error = orbit_core::app::run::run_job_v2_from_yaml(
        runtime.run(),
        &job_path,
        json!({"binding": "fixture-binding"}),
    )
    .expect_err("a foreground run naming a binding is refused");

    let (code, message) = match &error {
        OrbitError::RunBindingRefused { code, message } => (*code, message.clone()),
        other => panic!("foreground binding input must be a run-binding refusal, got {other:?}"),
    };
    assert_eq!(code, RunBindingRefusalCode::DispatchUnauthorized);
    assert_eq!(code.as_str(), "run_binding_dispatch_unauthorized");
    assert!(
        message.contains("runs in the foreground"),
        "refusal names the foreground path: {message}"
    );
    assert!(
        message.contains("run binding; submit it with"),
        "refusal joins the guidance with one space: {message}"
    );
    assert!(
        !message.contains(";  "),
        "refusal carries no embedded run of spaces: {message}"
    );
    assert!(
        error
            .to_string()
            .contains("run_binding_dispatch_unauthorized"),
        "{error}"
    );
}
