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
