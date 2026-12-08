//! Caller capability resolution from the signals a chokepoint observed.

use orbit_common::governance::authorization::{
    CallerCapabilities, CallerEnvelope, CallerProvenance, ToolGrantability, authorize,
    classify_agent_tool_grant, governed_command, governed_tool,
};
use orbit_types::tool::McpCapability;
use std::collections::BTreeSet;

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
