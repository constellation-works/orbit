//! The `config` right: a resident sets one key under a held request, never a
//! key on the floor, and the old value is a binding.

use orbit_types::task::DecisionGate;

use super::*;

#[cfg(unix)]
#[test]
fn config_set_refuses_floor_keys_and_a_changed_old_value() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::config_right::config_set_refuses_floor_keys_and_a_changed_old_value",
    ) {
        return;
    }
    let fx = fixture();
    let watched = fx.task("Config subject");
    let mandate = fx.mandate(&watched);
    let workspace = fx.runtime.workspace_id().unwrap();
    let set = |key: &str, value: &str, old: &str| {
        fx.agent_call(
            "orbit.config.set",
            json!({
                "key": key, "value": value, "old_value": old,
                "workspace": workspace, "model": "codex",
                "consensus": {"reason": "tune", "undo": "set it back"}
            }),
        )
    };
    let held_requests = || {
        task::list_decision_requests(&fx.runtime, Some(DecisionGate::ConsensusCall), None, true)
            .unwrap()
            .len()
    };

    fx.grant(&mandate, &["config"]);
    let run = fx.cycle_run(&mandate, "resident-config-granted");
    fx.begin_cycle(&run, Utc::now());
    fx.as_brokered_cycle(&mandate, &run, || {
        // The floor holds whatever the rights and the lists say.
        for key in [
            "consensus.quorum",
            "resident.seats",
            "resident.default_rights",
            "resident.keeper.enabled",
        ] {
            let error = set(key, "true", "null").unwrap_err();
            assert!(error.contains("resident_config_floor"), "{key}: {error}");
        }
        assert_eq!(held_requests(), 0, "a floor key is refused, never held");

        // The old value is a binding: a key that is not what the request
        // names is lapsed, not held and not written.
        let error = set("workflow.default_crew", "\"other\"", "\"stale\"").unwrap_err();
        assert!(error.contains("consensus_lapsed"), "{error}");
        assert_eq!(held_requests(), 0, "a lapsed call raises no request");

        // A current old value is held under the shipped leader list.
        let error = set("workflow.default_crew", "\"other\"", "\"sol\"").unwrap_err();
        assert!(error.contains("consensus_held"), "{error}");
        assert_eq!(held_requests(), 1);
    });
    let written = std::fs::read_to_string(fx.repo.join(".orbit/config.toml")).unwrap();
    assert!(
        written.contains("default_crew = \"sol\""),
        "a held call writes nothing: {written}"
    );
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
    let env = orbit_common::Env::capture();
    let env = orbit_common::Env::from_vars(env.vars().chain([(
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
        assert!(error.contains("consensus_lapsed"), "{error}");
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

#[cfg(unix)]
#[test]
fn auto_task_writes_require_the_right_and_ship_held() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::config_right::auto_task_writes_require_the_right_and_ship_held",
    ) {
        return;
    }
    let fx = fixture();
    let watched = fx.task("Auto-task subject");
    let mandate = fx.mandate(&watched);
    let call = |tool: &str| {
        fx.agent_call(
            tool,
            json!({
                "name": "resident-example",
                "schedule": {"every_minutes": 60},
                "template": {"title": "Recurring work"},
                "description": "Updated by the resident",
                "workspace": fx.runtime.workspace_id().unwrap(),
                "consensus": {"reason": "maintain work", "undo": "restore definition"}
            }),
        )
    };
    let run = fx.cycle_run(&mandate, "auto-task-without-right");
    fx.begin_cycle(&run, Utc::now());
    fx.as_brokered_cycle(&mandate, &run, || {
        for tool in ["orbit.auto_task.add", "orbit.auto_task.update"] {
            let error = call(tool).unwrap_err();
            assert!(error.contains("resident_right_refused"), "{tool}: {error}");
        }
    });
    resident::finish_resident_cycle(&fx.runtime, &run).unwrap();
    let mandate = fx.mandate(&watched);
    fx.grant(&mandate, &["auto_task"]);
    let run = fx.cycle_run(&mandate, "auto-task-with-right");
    fx.begin_cycle(&run, Utc::now());
    fx.as_brokered_cycle(&mandate, &run, || {
        for tool in ["orbit.auto_task.add", "orbit.auto_task.update"] {
            let outside = fx
                .agent_call(
                    tool,
                    json!({"workspace": "outside-the-mandate", "name": "resident-example"}),
                )
                .unwrap_err();
            assert!(
                outside.contains("resident_scope_refused"),
                "{tool}: {outside}"
            );
            let error = call(tool).unwrap_err();
            assert!(error.contains("consensus_held"), "{tool}: {error}");
            let start = error.find("dr-").unwrap();
            let id: String = error[start..]
                .chars()
                .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '-')
                .collect();
            task::answer_decision_request_as_human(
                &fx.runtime,
                &id,
                orbit_types::task::CONSENSUS_CALL_APPROVE,
                Some("Approved".into()),
                "human:daniel".into(),
                Some("cli".into()),
            )
            .unwrap();
            let result = call(tool);
            assert!(result.is_ok(), "{tool}: {result:?}");
        }
    });
}
