//! Owner-issued role and binding contracts through the public API.

use chrono::{DateTime, Duration};
use orbit_types::workflow::*;
use serde_json::{Value, json};

#[test]
fn role_bytes_and_digests_match_shared_vectors() {
    let role =
        definition(json!({"limits":{"notes":3,"archive":false},"capabilities":["read","append"]}));
    assert_eq!(
        role.snapshot().role_json.as_bytes(),
        include_bytes!("../../../../docs/design/plugins/fixtures/role.json")
    );
    assert_eq!(
        role.snapshot().role_revision,
        "520b0ee7767811bf81fa87cae9405d2918f1206a5a1cacf695a90817f7f7f861"
    );
    let bytes = include_bytes!("../../../../docs/design/plugins/fixtures/advisory.json");
    let advisory = definition(serde_json::from_slice(bytes).unwrap());
    assert_eq!(advisory.snapshot().role_json.as_bytes(), bytes);
    assert_eq!(
        advisory.snapshot().role_revision,
        "ab0ef915eb8e0268fd7e69ed2a8d2de38553cc4851a481dac06b5cf479586110"
    );
    let mut reordered: Value = serde_json::from_slice(bytes).unwrap();
    reordered["grants"].as_array_mut().unwrap().reverse();
    assert_ne!(definition(reordered).snapshot(), advisory.snapshot());
}

fn declaration() -> RunBindingDeclaration {
    RunBindingDeclaration {
        id: "governor".into(),
        workspace: "ws_orbit".into(),
        plugin: "policy".into(),
        subject: "ws_orbit/governor".into(),
        role: "governor".into(),
        mandate: "steward".into(),
        ttl_seconds: 3600,
        tools: None,
        dispatchers: vec![
            RunBindingDispatcher::Routine("policy-cycle".into()),
            RunBindingDispatcher::Operator,
        ],
    }
}

fn definition(role: Value) -> RunBindingDefinition {
    RunBindingDefinition::new(declaration(), &role).unwrap()
}

#[test]
fn revision_ignores_key_and_dispatcher_order_but_not_role_content() {
    let first = definition(json!({"may": ["vote"], "seats": 1}));
    let mut reordered = declaration();
    reordered.dispatchers.reverse();
    let second =
        RunBindingDefinition::new(reordered, &json!({"seats": 1, "may": ["vote"]})).unwrap();
    assert_eq!(first.revision(), second.revision());
    assert!(first.revision().starts_with("sha256:"));
    let changed = definition(json!({"may": ["vote", "veto"], "seats": 1}));
    assert_ne!(first.revision(), changed.revision());
    let mut mandate = declaration();
    mandate.mandate = "caretaker".into();
    assert_ne!(
        first.revision(),
        RunBindingDefinition::new(mandate, &json!({"may": ["vote"], "seats": 1}))
            .unwrap()
            .revision()
    );
}

#[test]
fn state_refuses_expired_changed_missing_and_ended() {
    let issued_at = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let current = definition(json!({"seats": 1}));
    let binding = current.issue(issued_at);
    assert_eq!(binding.expires_at - binding.issued_at, Duration::hours(1));
    let before = issued_at + Duration::minutes(59);
    assert_eq!(
        binding.state(Some(&current), true, before),
        RunBindingState::Active
    );
    assert_eq!(
        binding.state(Some(&current), true, binding.expires_at),
        RunBindingState::Expired
    );
    let changed = definition(json!({"seats": 2}));
    assert_eq!(
        binding.state(Some(&changed), true, before),
        RunBindingState::RevisionChanged
    );
    assert_eq!(binding.state(None, true, before), RunBindingState::Missing);
    assert_eq!(
        binding.state(Some(&current), false, before),
        RunBindingState::RunEnded
    );
}

#[test]
fn declarations_and_dispatchers_are_validated() {
    let mut bad = declaration();
    bad.subject = " padded".into();
    assert!(RunBindingDefinition::new(bad, &Value::Null).is_err());
    let mut bad = declaration();
    bad.plugin = "Not_A_Namespace".into();
    assert!(RunBindingDefinition::new(bad, &Value::Null).is_err());
    let mut bad = declaration();
    bad.dispatchers.clear();
    assert!(RunBindingDefinition::new(bad, &Value::Null).is_err());
    let mut bad = declaration();
    bad.ttl_seconds = 0;
    assert!(RunBindingDefinition::new(bad, &Value::Null).is_err());
    assert!(validate_run_binding_id("governor.v2").is_ok());
    assert!(validate_run_binding_id("-lead").is_err());
    assert_eq!(
        RunBindingDispatcher::parse("routine:policy-cycle").unwrap(),
        RunBindingDispatcher::Routine("policy-cycle".into())
    );
    assert_eq!(
        RunBindingDispatcher::parse("operator").unwrap(),
        RunBindingDispatcher::Operator
    );
    assert!(RunBindingDispatcher::parse("agent").is_err());
    assert!(RunBindingDispatcher::parse("job:").is_err());
}

#[test]
fn scoped_binding_requires_exact_verbs_and_rechecks_each_effect() {
    let scoped = |tools: &[&str]| {
        let mut entry = declaration();
        entry.tools = Some(tools.iter().map(|name| (*name).to_owned()).collect());
        RunBindingDefinition::new(entry, &json!({}))
    };
    for refused in [
        "policy.memory.show",
        "policy.*",
        "other.memory-show",
        "orbit.run",
        "orbit.decision.raise",
    ] {
        assert!(scoped(&[refused]).is_err(), "{refused}");
    }
    let policy = scoped(&["orbit.decision:raise", "orbit.task.show"]).unwrap();
    let allowed = policy.declaration().tools.as_ref().unwrap();
    assert!(tool_allowed("orbit.decision.raise", allowed));
    assert!(tool_allowed("orbit.task.show", allowed));
    assert!(!tool_allowed("orbit.decision.list", allowed));
    let current = scoped(&["policy.memory-show", "policy.memory-note"]).unwrap();
    let reordered = scoped(&["policy.memory-note", "policy.memory-show"]).unwrap();
    assert_eq!(current.revision(), reordered.revision());
    let issued_at = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let binding = current.issue(issued_at);
    let reduced = scoped(&["policy.memory-show"]).unwrap();
    assert_eq!(
        binding.state(Some(&reduced), true, issued_at),
        RunBindingState::RevisionChanged
    );
    assert_eq!(
        binding.state(Some(&current), true, binding.expires_at),
        RunBindingState::Expired
    );
    assert_ne!(
        scoped(&[]).unwrap().revision(),
        definition(json!({})).revision()
    );
}

#[test]
fn audit_json_includes_plugin_binding_only_when_present() {
    use orbit_types::telemetry::{AuditEvent, audit_event_base_json};

    let event: AuditEvent = serde_json::from_value(json!({
        "id": 1,
        "execution_id": "execution-1",
        "timestamp": "2026-08-15T06:34:00Z",
        "command": "tool",
        "subcommand": "run",
        "tool_name": "policy.memory-show",
        "target_type": null,
        "target_id": null,
        "role": "governor",
        "status": "success",
        "exit_code": 0,
        "duration_ms": 1,
        "working_directory": ".",
        "arguments_json": null,
        "stdout_truncated": null,
        "stderr_truncated": null,
        "error_message": null,
        "host": null,
        "pid": 1,
        "session_id": null
    }))
    .unwrap();
    let absent = audit_event_base_json(&event);
    assert!(absent.get("plugin_binding").is_none());
    assert!(absent.get("decision").is_none());
    assert!(absent.get("owner_resolution").is_none());

    let mut present = event;
    present.plugin_binding = Some(PluginCallBinding {
        id: "governor".into(),
        revision: "sha256:abc".into(),
    });
    let value = audit_event_base_json(&present);
    assert_eq!(
        value["plugin_binding"],
        json!({"id": "governor", "revision": "sha256:abc"})
    );
    assert!(value.get("decision").is_none());
    assert!(value.get("owner_resolution").is_none());
}
