//! A resident cycle never sets a configuration key itself: it raises the
//! write as an `orbit` act. A direct `orbit.config.set` is refused naming
//! that route whatever the cycle's rights, and the retired `config` right
//! grants nothing. The approved act's write keeps its old value as a binding.

use super::*;

#[cfg(unix)]
#[test]
fn a_direct_config_set_is_refused_naming_the_act_route() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::config_right::a_direct_config_set_is_refused_naming_the_act_route",
    ) {
        return;
    }
    let fx = fixture();
    let watched = fx.task("Config subject");
    let workspace = fx.runtime.base().workspace_id().unwrap();
    let requests = || {
        task::list_decision_requests(&fx.runtime, None, None, true)
            .unwrap()
            .len()
    };
    let before = requests();
    for rights in [&["promote"][..], &["config"][..]] {
        let mandate = fx.mandate(&watched);
        fx.grant(&mandate, rights);
        let run = fx.cycle_run(&mandate, &format!("resident-config-{}", rights[0]));
        fx.begin_cycle(&run, Utc::now());
        fx.as_brokered_cycle(&mandate, &run, || {
            for key in ["workflow.default_crew", "resident.seats"] {
                let error = fx
                    .agent_call(
                        "orbit.config.set",
                        json!({
                            "key": key, "value": "\"other\"", "old_value": "\"sol\"",
                            "workspace": workspace, "model": "codex",
                        }),
                    )
                    .unwrap_err();
                assert!(
                    error.contains("resident_act_route"),
                    "{rights:?} {key}: {error}"
                );
                assert!(error.contains("orbit.decision"), "{error}");
            }
        });
        resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
    }
    assert_eq!(requests(), before, "a refused call raises no request");
    let written = std::fs::read_to_string(fx.repo.join(".orbit/config.toml")).unwrap();
    assert!(written.contains("default_crew = \"sol\""), "{written}");
}

#[test]
fn config_set_rechecks_binding_after_a_competing_write() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::config_right::config_set_rechecks_binding_after_a_competing_write",
    ) {
        return;
    }
    use orbit_core::app::config::{self, Command, ConfigScope, ConfigWriteInit, Outcome};

    let fx = fixture();
    let gate = fx.repo.join("config-gate");
    std::fs::create_dir_all(&gate).unwrap();
    std::fs::write(gate.join("resident-after-validation.armed"), b"armed").unwrap();
    let env = orbit_common::EnvSnapshot::capture();
    let env = orbit_common::EnvSnapshot::from_vars(env.vars().chain([(
        std::ffi::OsStr::new("ORBIT_TEST_CONFIG_WRITE_GATE"),
        gate.as_os_str(),
    )]));
    let runtime = orbit_core::test_support::with_runtime_env(fx.runtime.clone(), env);
    let core = orbit_core::composition::core_for_command(runtime);
    let input = json!({"key":"workflow.default_crew", "value":"\"sol\"", "old_value":"\"sol\""});
    std::thread::scope(|scope| {
        let resident = scope.spawn(|| {
            config::exec(&core, Command::ResidentSet(input)).map_err(|error| error.to_string())
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !gate.join("resident-after-validation.reached").exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "resident did not reach the gate"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let competing = config::exec(
            &core,
            Command::SetLiteral {
                key: "workflow.default_crew".into(),
                value: "\"other\"".into(),
                scope: ConfigScope::Workspace,
                init: ConfigWriteInit::RequireExisting,
            },
        );
        std::fs::write(gate.join("resident-after-validation.release"), b"release").unwrap();
        assert!(competing.is_ok());
        let error = match resident.join().unwrap() {
            Err(error) => error,
            Ok(_) => panic!("resident write must lapse"),
        };
        assert!(error.contains("config_lapsed"), "{error}");
    });
    let content = std::fs::read_to_string(fx.repo.join(".orbit/config.toml")).unwrap();
    assert!(content.contains("default_crew = \"other\""), "{content}");
    let current =
        json!({"key":"workflow.default_crew", "value":"\"sol\"", "old_value":"\"other\""});
    match config::exec(&core, Command::ResidentSet(current)).unwrap() {
        Outcome::ResidentSet(value) => {
            assert_eq!(value["old_value"], "other");
            assert_eq!(value["new_value"], "sol");
        }
        _ => panic!("unexpected config outcome"),
    }
}

#[test]
fn config_set_omits_empty_warnings_and_preserves_env_parity() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::config_right::config_set_omits_empty_warnings_and_preserves_env_parity",
    ) {
        return;
    }
    use orbit_core::app::config::{self, Command, Outcome};

    let fx = fixture();
    // Omit workflow.default_crew from both config files so effective_value
    // resolves it from CONSTELLATION_DEFAULT_PROVIDER through the ConfigReader
    // that with_runtime_env rebinds to this test environment.
    let crews_only = concat!(
        "[crews.sol]\nprovider = \"codex\"\nmodel = \"fixture-sol\"\n",
        "[crews.opus]\nprovider = \"claude\"\nmodel = \"fixture-opus\"\n",
    );
    std::fs::write(fx.global.join("config.toml"), crews_only).unwrap();
    std::fs::write(fx.repo.join(".orbit/config.toml"), "# workspace\n").unwrap();

    let env =
        orbit_common::EnvSnapshot::from_vars(orbit_common::EnvSnapshot::capture().vars().chain([
            (
                std::ffi::OsStr::new("CONSTELLATION_DEFAULT_PROVIDER"),
                std::ffi::OsStr::new("claude"),
            ),
        ]));
    let runtime = orbit_core::test_support::with_runtime_env(fx.runtime.clone(), env);
    let core = orbit_core::composition::core_for_command(runtime);

    // Pre-validation and the locked write both resolve through the
    // BaseEnvironment ConfigReader, so old_value="sol" lapses while
    // old_value="opus" succeeds.
    let stale = json!({
        "key": "workflow.default_crew",
        "value": "\"sol\"",
        "old_value": "\"sol\""
    });
    let error = match config::exec(&core, Command::ResidentSet(stale)) {
        Err(error) => error.to_string(),
        Ok(_) => panic!("mismatched env-resolved old_value must lapse"),
    };
    assert!(error.contains("config_lapsed"), "{error}");

    let matching = json!({
        "key": "workflow.default_crew",
        "value": "\"sol\"",
        "old_value": "\"opus\""
    });
    match config::exec(&core, Command::ResidentSet(matching)).unwrap() {
        Outcome::ResidentSet(value) => {
            assert_eq!(value["key"], "workflow.default_crew");
            assert_eq!(value["scope"], "workspace");
            assert_eq!(value["old_value"], "opus");
            assert_eq!(value["new_value"], "sol");
            assert!(value.get("warnings").is_none(), "{value}");
        }
        _ => panic!("unexpected config outcome"),
    }

    // `crews.<name>.env` remains global-only and is still rejected on workspace scope.
    let crew_env = json!({
        "key": "crews.sol.env",
        "value": "[\"OPENAI_API_KEY=FIXTURE_CREW_ENV_MISSING\"]",
        "old_value": "null"
    });
    let error = match config::exec(&core, Command::ResidentSet(crew_env)) {
        Err(error) => error.to_string(),
        Ok(_) => panic!("workspace crews.<name>.env write must stay refused"),
    };
    assert!(error.contains("global config only"), "{error}");
}
