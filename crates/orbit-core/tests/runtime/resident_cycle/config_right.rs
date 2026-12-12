//! The `config` right: a resident sets one key under a held request, never a
//! key on the floor, and the old value is a binding.

use orbit_types::task::DecisionGate;

use super::*;

#[cfg(unix)]
#[test]
fn config_binding_tracks_the_target_workspace() {
    use orbit_types::task::CONSENSUS_CALL_APPROVE;
    use orbit_types::workflow::ConsensusCallState;

    if !crate::dispatch_admission::isolated(
        "resident_cycle::config_right::config_binding_tracks_the_target_workspace",
    ) {
        return;
    }
    let mut fx = fixture();
    let (other_id, _other, other_root) = super::friction_update::add_host_workspace(&mut fx);
    let other_config = other_root.path().join("other/.orbit/config.toml");
    std::fs::write(
        &other_config,
        CONFIG.replace("default_crew = \"sol\"", "default_crew = \"other\""),
    )
    .unwrap();
    let home_id = fx.runtime.workspace_id().unwrap();
    let watched = fx.task("Config subject");
    let mandate = super::friction_update::multi_workspace_mandate(
        &fx,
        &watched,
        &[&home_id, &other_id],
        &["config"],
    );
    let run = fx.cycle_run(&mandate, "resident-cross-config");
    fx.begin_cycle(&run, Utc::now());
    fx.as_brokered_cycle(&mandate, &run, || {
        let error = fx
            .agent_call(
                "orbit.config.set",
                json!({
                    "key": "workflow.default_crew", "value": "\"new\"", "old_value": "\"other\"",
                    "workspace": other_id, "model": "codex",
                    "consensus": {"reason": "tune", "undo": "restore"}
                }),
            )
            .unwrap_err();
        assert!(error.contains("consensus_held"), "{error}");
    });
    let requests = task::list_decision_requests(
        fx.runtime.run(),
        Some(DecisionGate::ConsensusCall),
        None,
        true,
    )
    .unwrap();
    let request = &requests[0];
    let setting = request
        .consensus_call
        .as_deref()
        .unwrap()
        .bindings
        .setting
        .as_ref()
        .unwrap();
    assert_eq!(setting.old_value, Some(json!("other")));
    assert_eq!(setting.workspace.as_deref(), Some(other_id.as_str()));
    let id = request.id.clone();

    std::fs::write(
        fx.repo.join(".orbit/config.toml"),
        CONFIG.replace("default_crew = \"sol\"", "default_crew = \"other\""),
    )
    .unwrap();
    let current = task::get_decision_request(fx.runtime.run(), &id)
        .unwrap()
        .unwrap();
    assert_ne!(
        current.consensus_call.as_deref().unwrap().state,
        ConsensusCallState::Lapsed
    );
    task::answer_decision_request_as_human(
        fx.runtime.run(),
        &id,
        CONSENSUS_CALL_APPROVE,
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    fx.as_brokered_cycle(&mandate, &run, || {
        let error = fx
            .agent_call(
                "orbit.config.set",
                json!({
                    "key": "workflow.default_crew", "value": "\"sol\"", "old_value": "\"other\"",
                    "workspace": other_id, "model": "codex",
                    "consensus": {"reason": "tune again", "undo": "restore"}
                }),
            )
            .unwrap_err();
        assert!(error.contains("consensus_held"), "{error}");
    });
    let requests = task::list_decision_requests(
        fx.runtime.run(),
        Some(DecisionGate::ConsensusCall),
        None,
        true,
    )
    .unwrap();
    let open_id = requests
        .iter()
        .find(|request| request.id != id)
        .unwrap()
        .id
        .clone();
    std::fs::write(&other_config, CONFIG).unwrap();
    let current = task::get_decision_request(fx.runtime.run(), &id)
        .unwrap()
        .unwrap();
    assert_eq!(
        current.consensus_call.as_deref().unwrap().state,
        ConsensusCallState::Lapsed
    );
    assert!(
        task::answer_decision_request_as_human(
            fx.runtime.run(),
            &open_id,
            CONSENSUS_CALL_APPROVE,
            None,
            "human:daniel".into(),
            Some("cli".into()),
        )
        .is_err()
    );
}

#[cfg(unix)]
#[test]
fn config_binding_lapses_when_the_target_workspace_is_unregistered() {
    use orbit_common::OrbitError;
    use orbit_core::runtime::workspace::catalog::{
        FederatedWorkspaceTarget, WorkspaceCatalog, WorkspaceScope,
    };
    use orbit_types::task::CONSENSUS_CALL_APPROVE;
    use orbit_types::workflow::ConsensusCallState;
    use std::sync::Arc;

    /// Resolves no workspace: the bound target was unregistered after its
    /// request was raised.
    struct Unregistered;

    impl WorkspaceCatalog for Unregistered {
        fn resolve_scope(
            &self,
            scope: &WorkspaceScope,
        ) -> Result<Vec<FederatedWorkspaceTarget>, OrbitError> {
            match scope {
                WorkspaceScope::Selectors(selectors) => Err(OrbitError::Execution(format!(
                    "unknown workspace {selectors:?}"
                ))),
                _ => Ok(Vec::new()),
            }
        }

        fn open(
            &self,
            _target: &FederatedWorkspaceTarget,
        ) -> Result<orbit_runtime::RuntimeKernel, OrbitError> {
            Err(OrbitError::Execution("no registered workspace".into()))
        }
    }

    if !crate::dispatch_admission::isolated(
        "resident_cycle::config_right::config_binding_lapses_when_the_target_workspace_is_unregistered",
    ) {
        return;
    }
    let mut fx = fixture();
    let (other_id, _other, _other_root) = super::friction_update::add_host_workspace(&mut fx);
    let home_id = fx.runtime.workspace_id().unwrap();
    let watched = fx.task("Config subject");
    let mandate = super::friction_update::multi_workspace_mandate(
        &fx,
        &watched,
        &[&home_id, &other_id],
        &["config"],
    );
    let run = fx.cycle_run(&mandate, "resident-unregistered-config");
    fx.begin_cycle(&run, Utc::now());
    let other_call = json!({
        "key": "workflow.default_crew", "value": "\"new\"", "old_value": "\"sol\"",
        "workspace": other_id, "model": "codex",
        "consensus": {"reason": "tune", "undo": "restore"}
    });
    fx.as_brokered_cycle(&mandate, &run, || {
        let error = fx
            .agent_call("orbit.config.set", other_call.clone())
            .unwrap_err();
        assert!(error.contains("consensus_held"), "{error}");
    });
    let listed = task::list_decision_requests(
        fx.runtime.run(),
        Some(DecisionGate::ConsensusCall),
        None,
        true,
    )
    .unwrap();
    let id = listed[0].id.clone();
    let before = task::get_decision_request(fx.runtime.run(), &id)
        .unwrap()
        .unwrap();
    assert_ne!(
        before.consensus_call.as_deref().unwrap().state,
        ConsensusCallState::Lapsed
    );

    // The target workspace is unregistered after the request is raised.
    fx.runtime =
        orbit_core::runtime::with_workspace_catalog(fx.runtime.clone(), Arc::new(Unregistered));

    // The listing lapses the request with a reason instead of failing.
    let listed = task::list_decision_requests(
        fx.runtime.run(),
        Some(DecisionGate::ConsensusCall),
        None,
        true,
    )
    .unwrap();
    let call = listed
        .iter()
        .find(|request| request.id == id)
        .and_then(|request| request.consensus_call.as_deref())
        .unwrap();
    assert_eq!(call.state, ConsensusCallState::Lapsed);
    assert_eq!(
        call.lapse_reason.as_deref(),
        Some("setting workspace unavailable")
    );

    // An answer to the lapsed request is a refusal, never an execution error.
    let error = match task::answer_decision_request_as_human(
        fx.runtime.run(),
        &id,
        CONSENSUS_CALL_APPROVE,
        None,
        "human:daniel".into(),
        Some("cli".into()),
    ) {
        Err(error) => error,
        Ok(_) => panic!("a lapsed request takes no answer"),
    };
    assert!(
        matches!(error, OrbitError::DecisionRefused { .. }),
        "{error}"
    );

    // A held call on the home workspace is still held, not failed by the
    // lapsed binding.
    fx.as_brokered_cycle(&mandate, &run, || {
        let error = fx
            .agent_call(
                "orbit.config.set",
                json!({
                    "key": "workflow.default_crew", "value": "\"new\"", "old_value": "\"sol\"",
                    "workspace": home_id, "model": "codex",
                    "consensus": {"reason": "tune home", "undo": "restore"}
                }),
            )
            .unwrap_err();
        assert!(error.contains("consensus_held"), "{error}");
    });

    // The unregistered target cannot be requested again.
    fx.as_brokered_cycle(&mandate, &run, || {
        let error = fx
            .agent_call("orbit.config.set", other_call.clone())
            .unwrap_err();
        assert!(error.contains("resident_scope_refused"), "{error}");
    });
}

#[cfg(unix)]
#[test]
fn config_binding_lapses_when_the_target_config_is_unreadable() {
    use orbit_common::OrbitError;
    use orbit_types::task::CONSENSUS_CALL_APPROVE;
    use orbit_types::workflow::ConsensusCallState;

    if !crate::dispatch_admission::isolated(
        "resident_cycle::config_right::config_binding_lapses_when_the_target_config_is_unreadable",
    ) {
        return;
    }
    let mut fx = fixture();
    let (other_id, _other, other_root) = super::friction_update::add_host_workspace(&mut fx);
    let other_config = other_root.path().join("other/.orbit/config.toml");
    let home_id = fx.runtime.workspace_id().unwrap();
    let watched = fx.task("Config subject");
    let mandate = super::friction_update::multi_workspace_mandate(
        &fx,
        &watched,
        &[&home_id, &other_id],
        &["config"],
    );
    let run = fx.cycle_run(&mandate, "resident-unreadable-config");
    fx.begin_cycle(&run, Utc::now());
    let other_call = json!({
        "key": "workflow.default_crew", "value": "\"new\"", "old_value": "\"sol\"",
        "workspace": other_id, "model": "codex",
        "consensus": {"reason": "tune", "undo": "restore"}
    });
    fx.as_brokered_cycle(&mandate, &run, || {
        let error = fx
            .agent_call("orbit.config.set", other_call.clone())
            .unwrap_err();
        assert!(error.contains("consensus_held"), "{error}");
    });
    let listed = task::list_decision_requests(
        fx.runtime.run(),
        Some(DecisionGate::ConsensusCall),
        None,
        true,
    )
    .unwrap();
    let id = listed[0].id.clone();

    // The target workspace still opens (the catalog returns the same runtime),
    // but its live config no longer parses.
    std::fs::write(&other_config, "[workflow\n").unwrap();

    // Listing lapses the request with a reason instead of failing.
    let listed = task::list_decision_requests(
        fx.runtime.run(),
        Some(DecisionGate::ConsensusCall),
        None,
        true,
    )
    .unwrap();
    let call = listed
        .iter()
        .find(|request| request.id == id)
        .and_then(|request| request.consensus_call.as_deref())
        .unwrap();
    assert_eq!(call.state, ConsensusCallState::Lapsed);
    assert_eq!(
        call.lapse_reason.as_deref(),
        Some("setting workspace unavailable")
    );

    // An answer to the lapsed request is a refusal, never an execution error.
    let error = match task::answer_decision_request_as_human(
        fx.runtime.run(),
        &id,
        CONSENSUS_CALL_APPROVE,
        None,
        "human:daniel".into(),
        Some("cli".into()),
    ) {
        Err(error) => error,
        Ok(_) => panic!("a lapsed request takes no answer"),
    };
    assert!(
        matches!(error, OrbitError::DecisionRefused { .. }),
        "{error}"
    );

    // A held call on the home workspace is still held, and its request stays
    // open beside the lapsed one.
    fx.as_brokered_cycle(&mandate, &run, || {
        let error = fx
            .agent_call(
                "orbit.config.set",
                json!({
                    "key": "workflow.default_crew", "value": "\"new\"", "old_value": "\"sol\"",
                    "workspace": home_id, "model": "codex",
                    "consensus": {"reason": "tune home", "undo": "restore"}
                }),
            )
            .unwrap_err();
        assert!(error.contains("consensus_held"), "{error}");
    });
    let listed = task::list_decision_requests(
        fx.runtime.run(),
        Some(DecisionGate::ConsensusCall),
        None,
        true,
    )
    .unwrap();
    let home = listed
        .iter()
        .find(|request| request.id != id)
        .and_then(|request| request.consensus_call.as_deref())
        .unwrap();
    assert_ne!(home.state, ConsensusCallState::Lapsed);
}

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
        task::list_decision_requests(
            fx.runtime.run(),
            Some(DecisionGate::ConsensusCall),
            None,
            true,
        )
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
    // resolves it from CONSTELLATION_DEFAULT_PROVIDER on execution_env_policy().process_env().
    let crews_only = concat!(
        "[crews.sol]\nprovider = \"codex\"\nmodel = \"fixture-sol\"\n",
        "[crews.opus]\nprovider = \"claude\"\nmodel = \"fixture-opus\"\n",
    );
    std::fs::write(fx.global.join("config.toml"), crews_only).unwrap();
    std::fs::write(fx.repo.join(".orbit/config.toml"), "# workspace\n").unwrap();

    let env = orbit_common::Env::from_vars(orbit_common::Env::capture().vars().chain([(
        std::ffi::OsStr::new("CONSTELLATION_DEFAULT_PROVIDER"),
        std::ffi::OsStr::new("claude"),
    )]));
    let runtime = orbit_core::test_support::with_runtime_env(fx.runtime.clone(), env);
    let core = orbit_core::composition::core_for_command(runtime);

    // Pre-validation and locked write both read execution_env_policy().process_env(),
    // so old_value="sol" lapses while old_value="opus" succeeds.
    let stale = json!({
        "key": "workflow.default_crew",
        "value": "\"sol\"",
        "old_value": "\"sol\""
    });
    let error = match config::exec(&core, Command::ResidentSet(stale)) {
        Err(error) => error.to_string(),
        Ok(_) => panic!("mismatched env-resolved old_value must lapse"),
    };
    assert!(error.contains("consensus_lapsed"), "{error}");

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
