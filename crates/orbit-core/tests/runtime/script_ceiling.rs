//! A script step's time limit at the runtime's script-step boundary: a step
//! that asks for longer than its grant records still stops at the grant's limit.
#![cfg(unix)]

use orbit_core::runtime::scripts::ScriptGrantOptions;
use orbit_engine::Dispatch;
use orbit_engine::ScriptStepEnd;
use orbit_engine::ScriptStepRequest;
use orbit_engine::ScriptStepRun;
use orbit_types::workflow::activity_job::script_refusal;
use serde_json::json;

#[test]
fn a_grants_timeout_caps_a_longer_step_request() {
    if !super::dispatch_admission::isolated(
        "script_ceiling::a_grants_timeout_caps_a_longer_step_request",
    ) {
        return;
    }
    crate::scenarios::require_isolated_mutable_fixture("script_ceiling::fixture");
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let repo = root.path().join("repo");
    let scripts = repo.join(".orbit/resources/scripts");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&scripts).unwrap();

    std::fs::write(repo.join("slow.sh"), "sleep 20\n").unwrap();
    std::fs::write(
        scripts.join("slow.yaml"),
        "schemaVersion: 1\nkind: Script\nmetadata:\n  name: slow\nspec:\n  \
         entry: slow.sh\n  interpreter: [sh]\n",
    )
    .unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &repo.join(".orbit")).unwrap();

    runtime
        .stored()
        .grant_script(
            "slow",
            &ScriptGrantOptions {
                timeout_seconds: Some(2),
                ..Default::default()
            },
        )
        .expect("grant the fixture script");
    let run = Dispatch::run_script_step(
        &orbit_core::test_support::EngineHost::new(&runtime),
        &ScriptStepRequest {
            run_id: "run-timeout".to_string(),
            step_id: "slow".to_string(),
            script: "slow".to_string(),
            input: json!({}),
            workspace_path: None,
            timeout_seconds: Some(15),
        },
        orbit_common::process::Launch::plain(),
    );
    let ran = match run {
        ScriptStepRun::Refused { code, message, .. }
            if code == script_refusal::SANDBOX_UNAVAILABLE =>
        {
            orbit_exec::report_bwrap_deferral(
                "a_grants_timeout_caps_a_longer_step_request",
                &message,
            );
            return;
        }
        ScriptStepRun::Refused { code, message, .. } => {
            panic!("unexpected refusal {code}: {message}")
        }
        ScriptStepRun::Ran(ran) => ran,
    };
    assert_eq!(
        ran.end,
        ScriptStepEnd::TimedOut,
        "{}",
        String::from_utf8_lossy(&ran.log)
    );
}
