//! The host's `machine.script_*` ceilings at the runtime's script-step
//! boundary: a grant that records more than the host allows still runs under
//! the host's timeout and scratch cap.
#![cfg(unix)]

use orbit_engine::Dispatch;
use orbit_engine::ScriptStepEnd;
use orbit_engine::ScriptStepRequest;
use orbit_engine::ScriptStepRun;
use orbit_types::workflow::activity_job::script_refusal;
use serde_json::json;

#[test]
fn host_ceilings_cap_a_granted_scripts_timeout_and_scratch() {
    if !super::dispatch_admission::isolated(
        "script_ceiling::host_ceilings_cap_a_granted_scripts_timeout_and_scratch",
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
    std::fs::write(
        global.join("config.toml"),
        "[machine]\nscript_timeout_max_seconds = 2\nscript_scratch_max_bytes = 1048576\n",
    )
    .unwrap();
    // Both outlast the host ceilings and stay well inside the grant's own
    // defaults, so without the ceilings each exits 0.
    let cases = [
        ("slow", "sleep 20\n", ScriptStepEnd::TimedOut),
        (
            "big",
            "dd if=/dev/zero of=\"$TMPDIR/big\" bs=1048576 count=4 2>/dev/null\n",
            ScriptStepEnd::ScratchCapExceeded,
        ),
    ];
    for (name, body, _) in &cases {
        std::fs::write(repo.join(format!("{name}.sh")), body).unwrap();
        std::fs::write(
            scripts.join(format!("{name}.yaml")),
            format!(
                "schemaVersion: 1\nkind: Script\nmetadata:\n  name: {name}\nspec:\n  \
                 entry: {name}.sh\n  interpreter: [sh]\n"
            ),
        )
        .unwrap();
    }
    let runtime = orbit_core::composition::from_roots(&global, &repo.join(".orbit")).unwrap();

    for (name, _, expected) in cases {
        runtime
            .stored()
            .grant_script(name, &Default::default())
            .expect("grant the fixture script");
        let run = Dispatch::run_script_step(
            &orbit_core::test_support::EngineHost::new(&runtime),
            &ScriptStepRequest {
                run_id: "run-ceilings".to_string(),
                step_id: name.to_string(),
                script: name.to_string(),
                input: json!({}),
                workspace_path: None,
                timeout_seconds: None,
            },
            orbit_common::process::Launch::plain(),
        );
        let ran = match run {
            ScriptStepRun::Refused { code, message, .. }
                if code == script_refusal::SANDBOX_UNAVAILABLE =>
            {
                orbit_exec::report_bwrap_deferral(
                    "host_ceilings_cap_a_granted_scripts_timeout_and_scratch",
                    &message,
                );
                return;
            }
            ScriptStepRun::Refused { code, message, .. } => {
                panic!("unexpected refusal {code}: {message}")
            }
            ScriptStepRun::Ran(ran) => ran,
        };
        assert_eq!(ran.end, expected, "{}", String::from_utf8_lossy(&ran.log));
    }
}
