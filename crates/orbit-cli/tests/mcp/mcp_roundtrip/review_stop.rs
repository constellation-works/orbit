//! Only an operator switches off a review automation Orbit ships or waives a
//! failed batch, and the CLI, `orbit tool run` and MCP routes answer alike.

use serde_json::{Value, json};

use super::{McpWorkspace, stderr, stdout_json};
use crate::confined_answer::defer_confined_answer;

const SHIPPED_REVIEWS: [&str; 4] = [
    "code-review",
    "delivery-code-review",
    "full-code-review",
    "security-review",
];

/// What identifies the caller of one command: an agent, or nobody.
const AGENT: &[(&str, &str)] = &[("ORBIT_AGENT_MODEL", "codex")];

const NOBODY: &[(&str, &str)] = &[];

const OPERATOR: &[(&str, &str)] = &[("ORBIT_OPERATOR", "1")];

fn run_as(workspace: &McpWorkspace, env: &[(&str, &str)], args: &[&str]) -> std::process::Output {
    let mut command = workspace.cmd();
    for (name, value) in env {
        command.env(name, value);
    }
    command.args(args).output().expect("run orbit")
}

fn ok_as(workspace: &McpWorkspace, env: &[(&str, &str)], args: &[&str]) {
    let output = run_as(workspace, env, args);
    assert!(output.status.success(), "{args:?}: {}", stderr(&output));
}

fn shown(workspace: &McpWorkspace, name: &str) -> Value {
    let mut shown = stdout_json(&workspace.run_ok(&["auto-task", "show", name, "--json"]));
    // The evaluation time moves between reads; the definition must not.
    shown.as_object_mut().unwrap().remove("next_evaluation");
    shown
}

fn assert_refused(route: &str, text: &str, command: &str) {
    assert!(
        text.contains("orbit.auto_task.stop_review") && text.contains(command),
        "{route}: the refusal must name `{command}`: {text}"
    );
}

#[test]
fn only_an_operator_switches_off_a_shipped_review_or_waives_a_batch() {
    let workspace = McpWorkspace::init();
    let mut agent = workspace.serve_with_args(&["--toolset", "automation"]);
    let waiver = json!({"batch_id": "batch-1", "reason": "Not needed"});

    // The local body no longer looks like a review; the shipped one decides.
    ok_as(
        &workspace,
        AGENT,
        &[
            "auto-task",
            "update",
            "code-review",
            "--title",
            "Edited",
            "--tag",
            "chores",
        ],
    );

    for name in SHIPPED_REVIEWS {
        ok_as(&workspace, AGENT, &["auto-task", "enable", name]);
        let before = shown(&workspace, name);
        assert_eq!(before["enabled"], true, "{before}");
        let off = format!("orbit auto-task disable {name}");
        let disable = json!({"action": "update", "name": name, "enabled": false});
        let mixed = json!({
            "action": "update", "name": name, "enabled": false, "description": "Edited",
        });
        // The compared form is a route of its own, governed as routine control.
        let compared = json!({
            "action": "update", "name": name, "enabled": false, "expected_enabled": true,
            "workspace": workspace.work,
        });
        for env in [AGENT, NOBODY] {
            for switch_off in [
                &["auto-task", "disable", name][..],
                &["auto-task", "toggle", name, "off"],
            ] {
                let output = run_as(&workspace, env, switch_off);
                assert!(!output.status.success(), "{switch_off:?} {env:?}");
                assert_refused(switch_off[1], &stderr(&output), &off);
            }
            for verb in ["remove", "delete"] {
                let output = run_as(&workspace, env, &["auto-task", verb, name]);
                assert!(!output.status.success(), "{verb} {name} {env:?}");
                assert!(
                    stderr(&output).contains("orbit.auto_task.delete"),
                    "{verb} {name} {env:?}: {}",
                    stderr(&output)
                );
            }
            for input in [&disable, &mixed] {
                let updated = run_as(
                    &workspace,
                    env,
                    &[
                        "tool",
                        "run",
                        "orbit.auto_task",
                        "--input",
                        &input.to_string(),
                    ],
                );
                assert!(!updated.status.success(), "{name} {env:?}");
                assert_refused("tool run", &stderr(&updated), &off);
            }
        }
        // Naming an agent or model gives up the operator's authority.
        for identity in [["--model", "codex"], ["--agent", "codex"]] {
            for input in [&disable, &compared] {
                let named = run_as(
                    &workspace,
                    OPERATOR,
                    &[
                        "tool",
                        "run",
                        identity[0],
                        identity[1],
                        "orbit.auto_task",
                        "--input",
                        &input.to_string(),
                    ],
                );
                assert!(!named.status.success(), "{name} {identity:?}");
                assert_refused("named operator", &stderr(&named), &off);
            }
        }
        let refused = agent.assert_tool_error("orbit_auto_task", disable, "capability_denied");
        assert_refused("MCP", &refused.to_string(), &off);
        agent.assert_tool_error("orbit_auto_task", compared, "capability_denied");

        let waive = format!("orbit auto-task update {name} --waive-batch batch-1");
        let waived = run_as(
            &workspace,
            AGENT,
            &[
                "auto-task",
                "update",
                name,
                "--waive-batch",
                "batch-1",
                "--waiver-reason",
                "Not needed",
            ],
        );
        assert!(!waived.status.success(), "{name}");
        assert_refused("CLI waiver", &stderr(&waived), &waive);
        let refused = agent.assert_tool_error(
            "orbit_auto_task",
            json!({"action": "update", "name": name, "waive_batch": waiver}),
            "capability_denied",
        );
        assert_refused("MCP waiver", &refused.to_string(), &waive);
        assert_eq!(shown(&workspace, name), before, "{name}: nothing changed");
    }

    // Everything else stays an agent's: adding a definition, the other fields
    // of a review, and switching off a definition that is no review.
    agent.call_tool_ok(
        "orbit_auto_task",
        json!({
            "action": "add", "name": "house-code-review",
            "schedule": {"every_minutes": 60},
            "template": {"title": "House review", "tags": ["code-review"]},
        }),
    );
    agent.call_tool_ok(
        "orbit_auto_task",
        json!({"action": "update", "name": "security-review", "schedule": {"every_minutes": 90}}),
    );
    assert_eq!(
        shown(&workspace, "security-review")["schedule"]["every_minutes"],
        90
    );
    for name in ["house-code-review", "path-risk-review", "qa-sweep"] {
        ok_as(&workspace, AGENT, &["auto-task", "enable", name]);
        agent.call_tool_ok(
            "orbit_auto_task",
            json!({"action": "update", "name": name, "enabled": false}),
        );
        assert_eq!(shown(&workspace, name)["enabled"], false, "{name}");
    }

    // An operator does both, from a command and from an operator session. A
    // waiver of no settled batch passes the authority check and is then
    // refused for its batch.
    if defer_confined_answer(
        "mcp_roundtrip::review_stop::only_an_operator_switches_off_a_shipped_review_or_waives_a_batch",
    ) {
        return;
    }
    let mut operator = workspace.serve_with_args(&["--operator", "--toolset", "automation"]);
    ok_as(
        &workspace,
        OPERATOR,
        &["auto-task", "disable", "code-review"],
    );
    operator.call_tool_ok(
        "orbit_auto_task",
        json!({"action": "update", "name": "security-review", "enabled": false}),
    );
    operator.call_tool_ok(
        "orbit_auto_task",
        json!({
            "action": "update", "name": "full-code-review", "enabled": false,
            "expected_enabled": true, "workspace": workspace.work,
        }),
    );
    ok_as(
        &workspace,
        OPERATOR,
        &["auto-task", "toggle", "delivery-code-review", "off"],
    );
    for name in SHIPPED_REVIEWS {
        assert_eq!(shown(&workspace, name)["enabled"], false, "{name}");
    }
    let unmatched = run_as(
        &workspace,
        OPERATOR,
        &[
            "auto-task",
            "update",
            "delivery-code-review",
            "--waive-batch",
            "batch-1",
            "--waiver-reason",
            "Not needed",
        ],
    );
    assert!(!unmatched.status.success());
    assert!(
        !stderr(&unmatched).contains("orbit.auto_task.stop_review"),
        "{}",
        stderr(&unmatched)
    );
}
