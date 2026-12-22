//! `resident.default_rights` widening rule and mandate grant scenarios.

use orbit_core::app::config::{self, ConfigScope, ConfigWriteInit};
use orbit_core::app::resident::{self, ResidentGrantCaller};
use orbit_core::app::task;
use orbit_types::workflow::ResidentRight;
use serde_json::json;

use super::support::{CONFIG, mandate, orchestrator, show};

pub(super) fn default_rights_enforces_widening_rule_and_grants_mandates() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let orbit = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&orbit).unwrap();
    std::fs::write(orbit.join("config.toml"), CONFIG).unwrap();

    // Native operator runtime (human at a terminal, no agent context).
    let operator_runtime = {
        let _guard = orbit_common::test_env::scoped([
            ("ORBIT_OPERATOR", Some("1")),
            ("ORBIT_ACTOR", Some("human:alice")),
            ("ORBIT_AGENT_NAME", None::<&str>),
            ("ORBIT_AGENT_CREW", None::<&str>),
            ("ORBIT_AGENT_MODEL", None::<&str>),
            ("ORBIT_RUN_ID", None::<&str>),
            ("ORBIT_JOB_ID", None::<&str>),
            ("ORBIT_IS_AGENT", None::<&str>),
            ("CLAUDECODE", None::<&str>),
            ("CODEX_THREAD_ID", None::<&str>),
            ("GEMINI_CLI", None::<&str>),
        ]);
        orbit_core::composition::from_roots(&global, &orbit).unwrap()
    };
    let operator_core = orbit_core::composition::core_for_command(operator_runtime.clone());

    // 1. Refuse unknown enum values and wrong value shapes.
    let invalid_right = config::set_key(
        &operator_runtime,
        "resident.default_rights",
        &json!(["invented_right"]),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .expect_err("unknown right must be refused");
    assert!(
        invalid_right
            .to_string()
            .contains("resident.default_rights"),
        "{invalid_right}"
    );
    let wrong_shape = config::set_key(
        &operator_runtime,
        "resident.default_rights",
        &json!("dispatch"),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .expect_err("scalar string must be refused");
    assert!(
        wrong_shape.to_string().contains("resident.default_rights"),
        "{wrong_shape}"
    );

    // 2. Empty key leaves a mandate granted from it observe-only.
    let (empty_mandate_id, _) = mandate(&operator_runtime, "2030-01-01T00:00:00Z");
    let empty_grant =
        resident::grant_resident_authority_from_default_rights(&operator_core, &empty_mandate_id)
            .unwrap();
    assert_eq!(empty_grant.outcome, "unchanged");
    assert!(empty_grant.authority.rights.is_empty());
    assert_eq!(
        show(&operator_runtime, &empty_mandate_id)["effective_authority"]["rights"],
        json!([])
    );

    // 3. Non-terminal caller adding a right raises a request and changes nothing.
    let mut non_terminal = ResidentGrantCaller {
        model: Some("claude".into()),
        orchestrator: Some("sol".into()),
        ..Default::default()
    };
    non_terminal.session = orchestrator();
    let requested = config::set_key_for_caller(
        &operator_core,
        &non_terminal,
        "resident.default_rights",
        &json!(["dispatch", "promote"]),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    let first_req = requested
        .request
        .as_deref()
        .cloned()
        .expect("widening from non-terminal caller raises a request");
    assert_eq!(first_req.gate.as_str(), "resident_authority");
    assert_eq!(requested.new_value, json!([]));
    assert!(!requested.deduplicated);

    // Identical ask deduplicates to the open request.
    let again = config::set_key_for_caller(
        &operator_core,
        &non_terminal,
        "resident.default_rights",
        &json!(["dispatch", "promote"]),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    assert!(again.deduplicated);
    assert_eq!(again.request.as_ref().unwrap().id, first_req.id);

    // Rejecting leaves the key unchanged.
    task::answer_decision_request_as_human(
        &operator_runtime,
        &first_req.id,
        "reject",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    let after_reject = config::set_key_for_caller(
        &operator_core,
        &non_terminal,
        "resident.default_rights",
        &json!(["dispatch"]),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    let second_req = after_reject.request.expect("new ask opens fresh request");
    assert_eq!(after_reject.new_value, json!([]));

    // Human answering grant applies the widened key and records the human setter.
    task::answer_decision_request_as_human(
        &operator_runtime,
        &second_req.id,
        "grant",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();

    let (granted_after_decision_id, _) = mandate(&operator_runtime, "2030-01-01T00:00:00Z");
    let granted_outcome = resident::grant_resident_authority_from_default_rights(
        &operator_core,
        &granted_after_decision_id,
    )
    .unwrap();
    assert_eq!(granted_outcome.outcome, "granted");
    assert_eq!(
        granted_outcome.authority.rights,
        vec![ResidentRight::Dispatch]
    );
    let decision_entry = &granted_outcome.authority.granted[0];
    assert_eq!(decision_entry.via, "default_rights");
    assert_eq!(decision_entry.config_revision, Some(1));
    assert_eq!(decision_entry.by, "human:daniel");

    // 4. Human at terminal widens immediately without a request.
    let operator_caller = ResidentGrantCaller::default();
    let widened = config::set_key_for_caller(
        &operator_core,
        &operator_caller,
        "resident.default_rights",
        &json!(["dispatch", "promote"]),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    assert!(widened.request.is_none());
    assert_eq!(widened.new_value, json!(["dispatch", "promote"]));

    let (operator_mandate_id, _) = mandate(&operator_runtime, "2030-01-01T00:00:00Z");
    let op_grant = resident::grant_resident_authority_from_default_rights(
        &operator_core,
        &operator_mandate_id,
    )
    .unwrap();
    assert_eq!(op_grant.outcome, "granted");
    assert_eq!(
        op_grant.authority.rights,
        vec![ResidentRight::Dispatch, ResidentRight::Promote]
    );
    let op_entry = &op_grant.authority.granted[0];
    assert_eq!(op_entry.via, "default_rights");
    assert_eq!(op_entry.config_revision, Some(2));
    assert_eq!(op_entry.by, "human:alice");
    let shown = show(&operator_runtime, &operator_mandate_id);
    assert_eq!(
        shown["authority"]["granted"][0]["via"],
        json!("default_rights")
    );
    assert_eq!(
        shown["authority"]["granted"][0]["config_revision"],
        json!(2)
    );
    assert_eq!(shown["authority"]["granted"][0]["by"], json!("human:alice"));

    // 5. Removing a right narrows immediately even for a non-terminal caller.
    let narrowed = config::set_key_for_caller(
        &operator_core,
        &non_terminal,
        "resident.default_rights",
        &json!(["promote"]),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    assert!(narrowed.request.is_none());
    assert_eq!(narrowed.new_value, json!(["promote"]));

    // Clearing the key is also narrowing when effective becomes empty.
    let cleared = config::unset_key_for_caller(
        &operator_core,
        &non_terminal,
        "resident.default_rights",
        ConfigScope::Workspace,
    )
    .unwrap();
    assert!(cleared.request.is_none());
    assert_eq!(cleared.new_value, json!([]));

    let (post_clear_id, _) = mandate(&operator_runtime, "2030-01-01T00:00:00Z");
    let post_clear =
        resident::grant_resident_authority_from_default_rights(&operator_core, &post_clear_id)
            .unwrap();
    assert_eq!(post_clear.outcome, "unchanged");
    assert!(post_clear.authority.rights.is_empty());

    // 6. Rights already effective from the global file cannot be pinned into
    // the workspace file by a non-terminal caller, even though the effective
    // value does not change.
    let both = json!(["dispatch", "merge"]);
    config::set_key_for_caller(
        &operator_core,
        &operator_caller,
        "resident.default_rights",
        &both,
        ConfigScope::Global,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    let workspace_config = orbit.join("config.toml");
    let workspace_witness = orbit.join("resident-default-rights.json");
    let config_before = std::fs::read(&workspace_config).unwrap();
    let witness_before = std::fs::read(&workspace_witness).ok();
    let pinned = config::set_key_for_caller(
        &operator_core,
        &non_terminal,
        "resident.default_rights",
        &both,
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    let pin_req = pinned
        .request
        .as_deref()
        .cloned()
        .expect("pinning inherited rights raises a request");
    assert_eq!(pin_req.gate.as_str(), "resident_authority");
    assert!(!pinned.deduplicated);
    assert_eq!(std::fs::read(&workspace_config).unwrap(), config_before);
    assert_eq!(std::fs::read(&workspace_witness).ok(), witness_before);
    let pinned_again = config::set_key_for_caller(
        &operator_core,
        &non_terminal,
        "resident.default_rights",
        &both,
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    assert!(pinned_again.deduplicated);
    assert_eq!(pinned_again.request.as_ref().unwrap().id, pin_req.id);
    assert_eq!(std::fs::read(&workspace_config).unwrap(), config_before);
    assert_eq!(std::fs::read(&workspace_witness).ok(), witness_before);

    // A non-terminal caller still removes rights from a workspace value that
    // is already set, and a later grant from the key receives the narrower one.
    config::set_key_for_caller(
        &operator_core,
        &operator_caller,
        "resident.default_rights",
        &both,
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    let trimmed = config::set_key_for_caller(
        &operator_core,
        &non_terminal,
        "resident.default_rights",
        &json!(["dispatch"]),
        ConfigScope::Workspace,
        ConfigWriteInit::RequireExisting,
    )
    .unwrap();
    assert!(trimmed.request.is_none());
    assert_eq!(trimmed.new_value, json!(["dispatch"]));
    let (trimmed_id, _) = mandate(&operator_runtime, "2030-01-01T00:00:00Z");
    let trimmed_grant =
        resident::grant_resident_authority_from_default_rights(&operator_core, &trimmed_id)
            .unwrap();
    assert_eq!(trimmed_grant.outcome, "granted");
    assert_eq!(
        trimmed_grant.authority.rights,
        vec![ResidentRight::Dispatch]
    );
}
