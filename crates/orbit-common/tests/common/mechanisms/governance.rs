//! Caller capability resolution from the signals a chokepoint observed.

use orbit_common::Env;
use orbit_common::governance::authorization::{
    CallerCapabilities, CallerEnvelope, CallerProvenance, OPERATOR_OVERRIDE_ENV, ToolGrantability,
    authorize, classify_agent_tool_grant, governed_command, governed_tool,
    operator_override_active,
};
use orbit_types::tool::McpCapability;
use std::collections::BTreeSet;

/// `resident-mandates.md` says a headless CLI process with no agent declaration
/// and no session grants gets no capability when `ORBIT_OPERATOR` is unset or
/// set to a non-truthy value, so `resident control` refuses it either way.
#[test]
fn headless_cli_gets_no_capability_without_a_truthy_override() {
    let control =
        governed_tool("orbit.resident.control").expect("resident control has a governed row");
    let truthy = Env::from_vars([(OPERATOR_OVERRIDE_ENV, "1")]);
    assert!(operator_override_active(&truthy), "guard: 1 is truthy");
    let non_truthy = ["0", "false", "no", "off", ""]
        .map(|value| Env::from_vars([(OPERATOR_OVERRIDE_ENV, value)]));
    for env in std::iter::once(Env::default()).chain(non_truthy) {
        let envelope = CallerEnvelope {
            operator_override: operator_override_active(&env),
            local_cli: true,
            ..CallerEnvelope::default()
        };
        assert!(!envelope.operator_override);
        let caller = CallerCapabilities::resolve(&envelope);
        assert_eq!(caller.provenance(), CallerProvenance::LocalCli);
        assert!(caller.grants().is_empty());
        assert!(
            authorize(control, &caller).is_err(),
            "a headless CLI without a truthy override must be refused control"
        );
    }
}

/// On a terminal, a truthy override is the audited provenance of the `operator`
/// capability. Asserted session grants and agent declarations still outrank it.
#[test]
fn truthy_override_on_a_terminal_is_audited_and_below_session_and_agent() {
    let env = Env::from_vars([(OPERATOR_OVERRIDE_ENV, "1")]);
    let terminal = CallerEnvelope {
        operator_override: operator_override_active(&env),
        interactive_terminal: true,
        local_cli: true,
        ..CallerEnvelope::default()
    };
    let caller = CallerCapabilities::resolve(&terminal);
    assert_eq!(caller.provenance(), CallerProvenance::OperatorOverride);
    assert!(caller.is_override());
    assert_eq!(caller.grants(), &BTreeSet::from([McpCapability::Operator]));

    let plain = CallerEnvelope {
        operator_override: false,
        ..terminal.clone()
    };
    assert_eq!(
        CallerCapabilities::resolve(&plain).provenance(),
        CallerProvenance::InteractiveTerminal
    );

    let session = CallerEnvelope {
        session_capabilities: BTreeSet::from([McpCapability::Agent]),
        ..terminal.clone()
    };
    let caller = CallerCapabilities::resolve(&session);
    assert_eq!(caller.provenance(), CallerProvenance::Session);
    assert_eq!(caller.grants(), &BTreeSet::from([McpCapability::Agent]));

    let agent = CallerEnvelope {
        agent_declared: true,
        ..terminal
    };
    let caller = CallerCapabilities::resolve(&agent);
    assert_eq!(caller.provenance(), CallerProvenance::AgentEnvelope);
    assert_eq!(caller.grants(), &BTreeSet::from([McpCapability::Agent]));
}

#[test]
fn agent_envelope_outranks_a_terminal() {
    let caller = CallerCapabilities::resolve(&CallerEnvelope {
        agent_declared: true,
        interactive_terminal: true,
        local_cli: true,
        ..CallerEnvelope::default()
    });
    assert_eq!(caller.provenance(), CallerProvenance::AgentEnvelope);
    assert_eq!(caller.grants(), &BTreeSet::from([McpCapability::Agent]));
}

/// A managed run (or any declared agent) that exports the operator override
/// keeps agent authority: the override is a person's act, not one an agent can
/// take for itself.
#[test]
fn agent_envelope_outranks_the_operator_override() {
    let agent = CallerEnvelope {
        operator_override: true,
        agent_declared: true,
        interactive_terminal: true,
        local_cli: true,
        ..CallerEnvelope::default()
    };
    let caller = CallerCapabilities::resolve(&agent);
    assert_eq!(caller.provenance(), CallerProvenance::AgentEnvelope);
    assert_eq!(caller.grants(), &BTreeSet::from([McpCapability::Agent]));
    assert!(!caller.is_override());

    for row in [
        governed_tool("orbit.task.repilot").expect("task repilot has a governed row"),
        governed_tool("orbit.task.requeue").expect("task requeue has a governed row"),
    ] {
        let caller = CallerCapabilities::resolve_for_operation(&agent, row);
        let denial = authorize(row, &caller)
            .expect_err("an agent envelope with the override must still be denied");
        let message = denial.to_string();
        assert!(message.contains("agent-envelope"), "{message}");
        assert!(
            !message.contains("re-run it with ORBIT_OPERATOR=1"),
            "an agent must not be told to use the override: {message}"
        );
    }

    // The same override from a plain operator shell still grants operator.
    let operator = CallerCapabilities::resolve(&CallerEnvelope {
        operator_override: true,
        local_cli: true,
        ..CallerEnvelope::default()
    });
    assert_eq!(operator.provenance(), CallerProvenance::OperatorOverride);
    assert!(operator.grants().contains(&McpCapability::Operator));
}

#[test]
fn script_grant_and_revoke_are_operator_only_for_agents_and_the_cli() {
    // The trust boundary the script-steps design rests on: no agent
    // session (capability `agent`) and no plugin callback (no
    // capability) satisfies either row, so neither can grant the code
    // an agent can edit. Without these rows the classifier would
    // default both tools to grantable mutations.
    for tool in ["orbit.script.grant", "orbit.script.revoke"] {
        assert_eq!(
            classify_agent_tool_grant(tool).grantability,
            ToolGrantability::AlwaysOperatorOnly,
            "{tool} must classify operator-only"
        );
        let row = governed_tool(tool).unwrap_or_else(|| panic!("{tool} has a governed row"));
        assert_eq!(row.allowed, &[McpCapability::Operator]);
    }
    for subcommand in ["grant", "revoke"] {
        let row = governed_command("script", subcommand)
            .unwrap_or_else(|| panic!("script {subcommand} has a governed row"));
        assert_eq!(row.allowed, &[McpCapability::Operator]);
    }
}
