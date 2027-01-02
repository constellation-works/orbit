//! Caller capability resolution from the signals a chokepoint observed.

use orbit_common::Env;
use orbit_common::governance::authorization::{
    CallerCapabilities, CallerEnvelope, CallerProvenance, CapabilityResolution,
    DESKTOP_TASK_COMPLETE, GOVERNED_OPERATIONS, GovernedOperation, OPERATOR_OVERRIDE_ENV,
    PLUGIN_TOOL_AGENT_CALLABLE, PLUGIN_TOOL_MUTATING, PLUGIN_TOOL_READ_ONLY,
    RESIDENT_GRANT_OPERATION_ID, ToolGrantability, authorize, classify_agent_tool_grant,
    governed_command, governed_tool, operator_override_active,
};
use orbit_common::governance::consensus_policy::consensus_operation;
use orbit_common::governance::floor::{
    COUNCIL_RELEASES, act_call_floor_reason, act_floor_reason, floor_reason,
};
use orbit_types::tool::{McpCapability, McpTransport, ToolSessionContext};
use std::collections::{BTreeMap, BTreeSet};

/// The act floor's reason for an operation the council's list does not name.
const NOT_LISTED: &str = "an operation that is not on the council's list";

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

/// A call a host answers for a plugin backend is decided as the unmanaged
/// local CLI call the backend made: it carries no grant, is named an agent
/// at the three plugin tool rows and at no other governed operation, the
/// resident-grant request included, and is never told to use a signal the
/// host ignores. A session-only surface never becomes that caller, whatever
/// its transport or its envelope says.
#[test]
fn a_routed_plugin_callback_is_an_agent_at_the_plugin_tool_rows_alone() {
    let routed = CallerEnvelope::routed_plugin_callback(&ToolSessionContext::default());
    let agent = BTreeSet::from([McpCapability::Agent]);
    let plugin_rows = [
        PLUGIN_TOOL_READ_ONLY.id,
        PLUGIN_TOOL_MUTATING.id,
        PLUGIN_TOOL_AGENT_CALLABLE.id,
    ];

    let caller = CallerCapabilities::resolve(&routed);
    assert_eq!(caller.provenance(), CallerProvenance::LocalCli);
    assert!(caller.grants().is_empty());
    assert!(!caller.is_override());

    let mut named_agent = Vec::new();
    for row in GOVERNED_OPERATIONS {
        let caller = CallerCapabilities::resolve_for_operation(&routed, row);
        assert_eq!(
            caller.provenance(),
            CallerProvenance::LocalCli,
            "{}",
            row.id
        );
        if caller.grants().is_empty() {
            assert!(authorize(row, &caller).is_err(), "{} was admitted", row.id);
        } else {
            assert_eq!(caller.grants(), &agent, "{}", row.id);
            named_agent.push(row.id);
        }
    }
    named_agent.sort_unstable();
    let mut expected = plugin_rows.to_vec();
    expected.sort_unstable();
    assert_eq!(named_agent, expected);

    let admitted = |row: &'static GovernedOperation| {
        authorize(
            row,
            &CallerCapabilities::resolve_for_operation(&routed, row),
        )
    };
    assert!(admitted(&PLUGIN_TOOL_READ_ONLY).is_ok());
    assert!(admitted(&PLUGIN_TOOL_AGENT_CALLABLE).is_ok());
    let message = admitted(&PLUGIN_TOOL_MUTATING)
        .expect_err("a mutating tool without agent consent is the operator's")
        .to_string();
    assert!(message.contains("`local-cli` holding [agent]"), "{message}");
    assert!(
        !message.contains("re-run it with ORBIT_OPERATOR=1")
            && !message.contains("orbit mcp serve --operator"),
        "{message}"
    );

    // The resident-grant request is the process-envelope CLI's floor only.
    let grant = governed_tool(RESIDENT_GRANT_OPERATION_ID).expect("resident grant row");
    let local_cli = CallerEnvelope {
        local_cli: true,
        ..CallerEnvelope::default()
    };
    assert_eq!(
        CallerCapabilities::resolve_for_operation(&local_cli, grant).grants(),
        &agent,
        "guard: the local CLI raises the grant request"
    );
    assert!(admitted(grant).is_err());

    // The session-only surfaces are as they were: a local transport or a
    // claimed local CLI names nobody, and an asserted grant is the session's,
    // as it is on a session inside a routed call.
    let local_session = ToolSessionContext {
        transport: Some(McpTransport::Local),
        ..ToolSessionContext::default()
    };
    let agent_session = ToolSessionContext {
        effective_capabilities: agent.clone(),
        ..local_session.clone()
    };
    for session_only in [
        CallerEnvelope::mcp_session(&local_session),
        CallerEnvelope::dashboard_session(&local_session),
        CallerEnvelope {
            local_cli: true,
            ..CallerEnvelope::mcp_session(&local_session)
        },
        CallerEnvelope {
            local_cli: true,
            ..CallerEnvelope::dashboard_session(&local_session)
        },
    ] {
        for row in GOVERNED_OPERATIONS {
            let caller = CallerCapabilities::resolve_for_operation(&session_only, row);
            assert_eq!(caller.provenance(), CallerProvenance::Unknown, "{}", row.id);
            assert!(caller.grants().is_empty(), "{}", row.id);
        }
    }
    for (envelope, resolution) in [
        (
            CallerEnvelope::mcp_session(&agent_session),
            CapabilityResolution::SessionOnly,
        ),
        (
            CallerEnvelope::dashboard_session(&agent_session),
            CapabilityResolution::DashboardSession,
        ),
        (
            CallerEnvelope::routed_plugin_callback(&agent_session),
            CapabilityResolution::RoutedPluginCallback,
        ),
    ] {
        assert_eq!(envelope.resolution, resolution);
        let caller = CallerCapabilities::resolve(&envelope);
        assert_eq!(caller.provenance(), CallerProvenance::Session);
        assert_eq!(caller.grants(), &agent);
    }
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

/// What approves acts while nobody is there is the operator's to change: a
/// standing act, and the council that answers in the operator's place.
#[test]
fn standing_acts_and_the_council_switch_are_operator_only_commands() {
    for subcommand in [
        "act-add",
        "act-update",
        "act-on",
        "act-off",
        "act-remove",
        "council-on",
        "council-off",
    ] {
        let row = governed_command("decision", subcommand)
            .unwrap_or_else(|| panic!("decision {subcommand} has a governed row"));
        assert_eq!(row.allowed, &[McpCapability::Operator], "{subcommand}");
        assert!(
            floor_reason(&format!("decision {subcommand}"), &call(&[])).is_some(),
            "decision {subcommand} is on the floor"
        );
    }
}

/// Canonical call inputs from name and value pairs.
fn call(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

/// Operator acts §5 rule 1: calls that make authority are on the floor, by
/// the ids the governed catalogue gives them.
#[test]
fn authority_making_calls_are_on_the_floor_and_named_in_the_catalogue() {
    for operation in [
        "orbit.script.grant",
        "script grant",
        "script.grant",
        "orbit.decision.apply_tool_allow",
        "orbit.decision.apply_tool_revoke",
        "orbit.decision.channel_register",
        "plugin.enable",
    ] {
        assert!(
            consensus_operation(operation).is_some(),
            "{operation} is a catalogued operation"
        );
        assert!(
            floor_reason(operation, &call(&[])).is_some(),
            "{operation} is on the floor"
        );
    }
    // Revoking a script grant and disabling a plugin give no authority.
    assert!(floor_reason("orbit.script.revoke", &call(&[])).is_none());
    assert!(floor_reason("plugin.disable", &call(&[])).is_none());
}

/// An act that sets a key stays the operator's whatever the key; the reason
/// names an acts, resident or credential key.
#[test]
fn an_act_on_a_setting_is_on_the_floor_whatever_its_key() {
    for (key, reason) in [
        (
            "decision.council.crews",
            "changing the operator act configuration",
        ),
        (
            "decision.host_workspace",
            "changing the operator act configuration",
        ),
        ("acts.allow", "changing the operator act configuration"),
        (
            "resident.shift_start",
            "changing the resident configuration",
        ),
        ("resident.seats", "granting or widening resident rights"),
        ("execution.env.login_auth", "changing credentials"),
        ("github.api_key", "changing credentials"),
        ("review.timing", NOT_LISTED),
        ("no.such.key", NOT_LISTED),
        (
            "workflow.approval_hold_tags",
            "changing which proposals wait for a person",
        ),
    ] {
        for operation in ["orbit.config.set", "config.set"] {
            assert_eq!(
                act_floor_reason(operation, &call(&[("key", key)])),
                Some(reason),
                "{operation} key={key}"
            );
        }
    }
    assert_eq!(
        act_floor_reason("orbit.config.set", &call(&[])),
        Some(NOT_LISTED)
    );
    // The rule is the act's alone: the consensus floor reads its own keys.
    assert!(floor_reason("orbit.config.set", &call(&[("key", "review.timing")])).is_none());
    assert_eq!(
        act_floor_reason("orbit.task.update", &call(&[("key", "resident.seats")])),
        Some(NOT_LISTED)
    );
    assert_eq!(
        act_floor_reason("orbit.script.grant", &call(&[])),
        Some("granting a script")
    );
}

/// A council releases the listed operations alone, whatever another call
/// carries; a name nothing knows is not on the list.
#[test]
fn an_operation_outside_the_councils_list_is_on_the_act_floor() {
    use serde_json::json;

    assert_eq!(
        COUNCIL_RELEASES,
        ["orbit.auto_task.add", "orbit.auto_task.update"]
    );
    for listed in COUNCIL_RELEASES {
        assert!(act_call_floor_reason(listed, &json!({ "name": "chore" })).is_none());
    }
    for (operation, input) in [
        ("orbit.command.exec", json!({ "argv": ["true"] })),
        ("proc.spawn", json!({ "program": "true" })),
        ("orbit.pipeline.invoke", json!({})),
        ("orbit.task.add", json!({ "title": "Work" })),
        ("orbit.task.update", json!({ "id": "ORB-1" })),
        ("orbit.auto_task", json!({ "action": "add" })),
        ("example.tool", json!({})),
        ("", json!(null)),
    ] {
        assert_eq!(
            act_call_floor_reason(operation, &input),
            Some(NOT_LISTED),
            "{operation} {input}"
        );
        assert!(
            floor_reason(operation, &call(&[])).is_none(),
            "{operation}: the consensus floor does not read the list"
        );
    }
}

/// Tool grants on task and auto-task add/update and `expected_enabled` on
/// auto-task add/update stay on the act floor by key presence, whatever the
/// value shape (non-empty list, empty list, empty string, bool or null). A
/// listed operation without those fields is left to the table.
#[test]
fn tool_grants_and_expected_enabled_are_on_the_act_floor_by_presence() {
    use serde_json::json;

    let granted_values = [
        json!(["orbit.decision:list"]),
        json!([]),
        json!(""),
        json!(null),
    ];
    for operation in [
        "orbit.task.add",
        "orbit.task.update",
        "orbit.auto_task.add",
        "orbit.auto_task.update",
    ] {
        for value in &granted_values {
            let reason = act_call_floor_reason(operation, &json!({ "granted_tools": value }));
            assert_eq!(
                reason,
                Some("granting tools to a task or auto-task"),
                "{operation} granted_tools={value} must be on the act floor"
            );
        }
        assert!(
            act_floor_reason(operation, &call(&[("granted_tools", "")])).is_some(),
            "{operation} scalar granted_tools must be on the act floor"
        );
        let plain = act_call_floor_reason(operation, &json!({ "enabled": true }));
        assert_eq!(
            plain.is_none(),
            COUNCIL_RELEASES.contains(&operation),
            "{operation} without those fields: {plain:?}"
        );
        assert!(
            floor_reason(operation, &call(&[("granted_tools", "")])).is_none(),
            "{operation} consensus floor is unchanged by the act-only rule"
        );
    }

    for operation in ["orbit.auto_task.add", "orbit.auto_task.update"] {
        for value in [json!(true), json!(false), json!(null)] {
            let reason = act_call_floor_reason(operation, &json!({ "expected_enabled": value }));
            assert_eq!(
                reason,
                Some("toggling an auto-task with expected_enabled"),
                "{operation} expected_enabled={value} must be on the act floor"
            );
        }
        assert!(
            act_floor_reason(operation, &call(&[("expected_enabled", "false")])).is_some(),
            "{operation} scalar expected_enabled must be on the act floor"
        );
        assert!(
            floor_reason(operation, &call(&[("expected_enabled", "true")])).is_none(),
            "{operation} consensus floor is unchanged by the act-only rule"
        );
    }
}

#[test]
fn operator_only_governed_refusals_name_the_act_raise_in_one_line() {
    let agent_cli = CallerEnvelope {
        agent_declared: true,
        local_cli: true,
        ..CallerEnvelope::default()
    };
    let agent_mcp = CallerEnvelope {
        resolution: orbit_common::governance::authorization::CapabilityResolution::SessionOnly,
        session_capabilities: BTreeSet::from([McpCapability::Agent]),
        ..CallerEnvelope::default()
    };

    let actable_cases = [
        (
            governed_tool("orbit.task.requeue").unwrap(),
            "`orbit.task.recover` (`action: \"requeue\"`)",
            "`orbit` act",
        ),
        (
            governed_tool("orbit.config.set").unwrap(),
            "`orbit.config.set`",
            "`orbit` act",
        ),
        (
            governed_tool("orbit.workflow.ship").unwrap(),
            "`orbit.workflow` (`action: \"ship\"`)",
            "`orbit` act",
        ),
        (
            governed_tool("orbit.experiment.create").unwrap(),
            "`orbit.experiment.create`",
            "`orbit` act",
        ),
        (
            governed_tool("orbit.task.reject").unwrap(),
            "`orbit.task.update` (with `status: \"rejected\"`)",
            "`orbit` act",
        ),
        (
            governed_tool(orbit_common::governance::authorization::TASK_GRANT_TOOLS_OPERATION_ID)
                .unwrap(),
            "`orbit.task.update`",
            "`orbit` act",
        ),
        (
            &orbit_common::governance::authorization::PLUGIN_TOOL_MUTATING,
            "refused plugin tool",
            "`orbit` act",
        ),
        (
            governed_command("routine", "enable").unwrap(),
            "`orbit.routine.control`",
            "`orbit` act",
        ),
        (
            governed_command("script", "grant").unwrap(),
            "`script` act",
            "Grant and run",
        ),
    ];

    for (row, expected_tool, expected_kind) in actable_cases {
        for (label, envelope) in [("agent_cli", &agent_cli), ("agent_mcp", &agent_mcp)] {
            let caller = CallerCapabilities::resolve_for_operation(envelope, row);
            let denial = authorize(row, &caller)
                .expect_err(&format!("{label}: {} must refuse agent", row.id));
            let message = denial.to_string();
            assert!(
                !message.contains('\n'),
                "{label} refusal for {} must stay one line: {message}",
                row.id
            );
            assert!(
                message.contains("orbit.decision") && message.contains("`action: \"raise\"`"),
                "{label} refusal for {} must name `orbit.decision` raise: {message}",
                row.id
            );
            assert!(
                message.contains(expected_tool) && message.contains(expected_kind),
                "{label} refusal for {} must name {expected_tool} and {expected_kind}: {message}",
                row.id
            );
            assert!(
                !message.contains("re-run it with ORBIT_OPERATOR=1"),
                "{label} refusal for {} must not advise ORBIT_OPERATOR=1: {message}",
                row.id
            );
            if label == "agent_mcp" {
                assert!(
                    message.contains("orbit mcp serve --operator"),
                    "MCP refusal for {} keeps operator-server guidance: {message}",
                    row.id
                );
            }
        }
    }

    // Reads, `decision answer` and CLI-only commands without an active write tool never advise
    // an act raise.
    for row in [
        governed_tool("orbit.workflow.run.list").unwrap(),
        governed_tool("orbit.drain.claims").unwrap(),
        governed_command("decision", "answer").unwrap(),
        governed_command("workspace", "teardown").unwrap(),
    ] {
        for envelope in [&agent_cli, &agent_mcp] {
            let caller = CallerCapabilities::resolve_for_operation(envelope, row);
            let message = authorize(row, &caller).unwrap_err().to_string();
            assert!(!message.contains('\n'), "{message}");
            assert!(
                !message.contains("orbit.decision"),
                "non-actable operation {} must not advise raising an act: {message}",
                row.id
            );
        }
    }
}

/// Guarded completion of a reviewed task (`complete` on a review write)
/// stays operator-only for every non-operator caller shape: an agent
/// envelope, an unidentified caller, and a desktop (MCP-session) caller
/// whose session carries only agent authority or none. The refusal names
/// the missing operator authority without presuming a desktop UI, and
/// the agent/session remedies name the act route.
#[test]
fn desktop_task_complete_refuses_non_operators_and_names_the_act_route() {
    assert_eq!(DESKTOP_TASK_COMPLETE.id, "orbit.desktop.task.complete");
    assert_eq!(DESKTOP_TASK_COMPLETE.allowed, &[McpCapability::Operator]);

    let agent_cli = CallerEnvelope {
        agent_declared: true,
        local_cli: true,
        ..CallerEnvelope::default()
    };
    // The desktop completion check resolves the caller's MCP session, so
    // these two shapes are the session surface: agent authority only, and
    // no identity at all.
    let agent_session = CallerEnvelope::mcp_session(&ToolSessionContext {
        effective_capabilities: BTreeSet::from([McpCapability::Agent]),
        ..ToolSessionContext::default()
    });
    let anonymous_session = CallerEnvelope::mcp_session(&ToolSessionContext::default());
    let unidentified = CallerEnvelope::default();

    for (label, envelope, expect_act_raise) in [
        ("agent_cli", &agent_cli, true),
        ("agent_session", &agent_session, true),
        ("anonymous_session", &anonymous_session, true),
        ("unidentified", &unidentified, false),
    ] {
        let caller = CallerCapabilities::resolve_for_operation(envelope, &DESKTOP_TASK_COMPLETE);
        let denial = authorize(&DESKTOP_TASK_COMPLETE, &caller)
            .expect_err(&format!("{label}: non-operator completion must be refused"));
        assert_eq!(
            denial.operation.id, "orbit.desktop.task.complete",
            "{label}"
        );
        let message = denial.to_string();
        assert!(
            message.contains("completing a reviewed task needs an operator-authorized session"),
            "{label} refusal must explain the missing operator authority: {message}"
        );
        assert!(
            !message.contains("desktop acceptance") && !message.contains("opening the UI"),
            "{label} refusal must not presume a desktop UI: {message}"
        );
        if expect_act_raise {
            assert!(
                message.contains("`orbit.task.update` (with `status: \"done\"`)")
                    && message.contains("`orbit.decision` (`action: \"raise\"`)"),
                "{label} refusal must name the act route: {message}"
            );
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn kernel_confinement_is_observed_in_a_child() {
    const TEST: &str = "governance::kernel_confinement_is_observed_in_a_child";
    const CHILD: &str = "ORBIT_TEST_CONFINED_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = tempfile::tempdir().expect("child output");
        let mut command =
            std::process::Command::new(std::env::current_exe().expect("test executable"));
        command
            .args(["--exact", TEST, "--nocapture"])
            .env(CHILD, "1");
        let result = orbit_common::test_env::run_child_test(&mut command, TEST, output.path());
        orbit_common::test_env::assert_child_test_passed(
            TEST,
            result.status,
            &result.stdout,
            &result.stderr,
        );
        return;
    }
    // SAFETY: Restrict only this disposable test process, with no pointer arguments.
    let status = unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) };
    assert_eq!(status, 0);
    assert!(orbit_common::governance::authorization::process_is_confined());
}
