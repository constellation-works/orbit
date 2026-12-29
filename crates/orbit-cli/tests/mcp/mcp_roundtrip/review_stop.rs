//! Anyone may tighten a review automation Orbit ships; only an operator
//! switches one off, loosens it or waives a failed batch. The CLI, `orbit tool
//! run` and MCP routes answer alike.

use serde_json::{Value, json};

use super::{McpWorkspace, stderr, stdout_json};
use crate::confined_answer::defer_confined_answer;

/// The one refusal every loosening edit gets.
const LOOSENED: &str = "may only be switched on, run more often";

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
    if defer_confined_answer(
        "mcp_roundtrip::review_stop::only_an_operator_switches_off_a_shipped_review_or_waives_a_batch",
    ) {
        return;
    }
    ok_as(
        &workspace,
        OPERATOR,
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

    // A definition that is no shipped review stays anyone's to edit.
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
        json!({
            "action": "update", "name": "house-code-review",
            "schedule": {"every_minutes": 90}, "description": "Edited",
        }),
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

#[test]
fn an_agent_only_tightens_a_shipped_review() {
    let workspace = McpWorkspace::init();
    let mut agent = workspace.serve_with_args(&["--toolset", "automation"]);
    let refused = |args: &[&str]| {
        let before = shown(&workspace, args[2]);
        for env in [AGENT, NOBODY] {
            let output = run_as(&workspace, env, args);
            assert!(!output.status.success(), "{args:?} {env:?}");
            assert_refused("CLI", &stderr(&output), "orbit auto-task update");
            assert!(stderr(&output).contains(LOOSENED), "{}", stderr(&output));
        }
        assert_eq!(shown(&workspace, args[2]), before, "{args:?}");
    };
    fn update<'a>(name: &'a str, flag: &'a str, value: &'a str) -> [&'a str; 5] {
        ["auto-task", "update", name, flag, value]
    }

    // More often: a calendar that keeps every time, and a lower threshold.
    ok_as(
        &workspace,
        AGENT,
        &update("security-review", "--cron", "0 8 * * *"),
    );
    let landed = |threshold: usize, max_wait: usize| {
        let mut trigger =
            shown(&workspace, "delivery-code-review")["schedule"]["deliveries_landed"].clone();
        trigger["threshold"] = json!(threshold);
        trigger["max_wait_minutes"] = json!(max_wait);
        trigger.to_string()
    };
    for trigger in [landed(4, 360), landed(3, 720)] {
        refused(&update(
            "delivery-code-review",
            "--deliveries-landed",
            &trigger,
        ));
    }
    ok_as(
        &workspace,
        AGENT,
        &update(
            "delivery-code-review",
            "--deliveries-landed",
            &landed(2, 360),
        ),
    );

    for (flag, value) in [
        ("--cron", "0 8 * * 1"),
        ("--cron", "0 9 * * *"),
        ("--cron", "0 8,20 * * *"),
        ("--every-minutes", "1"),
        ("--title", "Edited"),
        ("--body", "Skim the diff."),
        ("--description", "Edited"),
        ("--tag", "chores"),
        ("--priority", "low"),
        ("--dedupe", "always"),
    ] {
        refused(&update("security-review", flag, value));
    }
    let tool = agent.assert_tool_error(
        "orbit_auto_task",
        json!({
            "action": "update", "name": "security-review",
            "schedule": {"every_minutes": 1},
        }),
        "capability_denied",
    );
    assert!(tool.to_string().contains(LOOSENED), "{tool}");

    // A body an operator cut short takes back what it omits, and nothing else.
    let bundled = shown(&workspace, "security-review")["template"]["description"]
        .as_str()
        .expect("body")
        .to_string();
    let (kept, omitted) = bundled.split_once("\n\n").expect("two paragraphs");
    if defer_confined_answer("mcp_roundtrip::review_stop::an_agent_only_tightens_a_shipped_review")
    {
        return;
    }
    // An append that restores nothing leaves the shipped body managed.
    let mut padded = shown(&workspace, "security-review")["template"].clone();
    padded["description"] = json!(format!("{bundled}\n\n"));
    let answer = agent.assert_tool_error(
        "orbit_auto_task",
        json!({"action": "update", "name": "security-review", "template": padded}),
        "capability_denied",
    );
    assert!(answer.to_string().contains(LOOSENED), "{answer}");
    assert_eq!(
        shown(&workspace, "security-review")["layering"]["body"],
        "managed"
    );
    ok_as(
        &workspace,
        OPERATOR,
        &update("security-review", "--body", kept),
    );
    let invented = format!("{kept}\n\nOnly read the files that changed.");
    refused(&update("security-review", "--body", &invented));
    let (first_omitted, _) = omitted.split_once("\n\n").expect("two omitted");
    let partial = format!("{kept}\n\n{first_omitted}");
    refused(&update("security-review", "--body", &partial));
    let spaced = format!("{kept}\n\n\n\n{omitted}");
    refused(&update("security-review", "--body", &spaced));
    let rejoined = format!("{kept} {omitted}");
    refused(&update("security-review", "--body", &rejoined));
    ok_as(
        &workspace,
        AGENT,
        &update("security-review", "--body", &bundled),
    );
    assert_eq!(
        shown(&workspace, "security-review")["template"]["description"],
        json!(bundled)
    );

    // The desktop's checked toggle is judged alike, even from an operator
    // session once the call names a model.
    let mut operator = workspace.serve_with_args(&["--operator", "--toolset", "automation"]);
    ok_as(&workspace, AGENT, &["auto-task", "enable", "code-review"]);
    let toggle = json!({
        "action": "update", "name": "code-review",
        "enabled": false, "expected_enabled": true,
        "workspace": workspace.work.to_str().unwrap(),
    });
    let mut named_toggle = toggle.clone();
    named_toggle["model"] = json!("codex");
    agent.assert_tool_error("orbit_auto_task", toggle, "capability_denied");
    let named = operator.assert_tool_error("orbit_auto_task", named_toggle, "capability_denied");
    assert_refused(
        "desktop toggle",
        &named.to_string(),
        "orbit auto-task disable",
    );
    assert_eq!(shown(&workspace, "code-review")["enabled"], true);

    // Removing a review takes operator authority whether or not the call
    // names a model.
    let remove = ["auto-task", "remove", "code-review"];
    for env in [AGENT, NOBODY] {
        let output = run_as(&workspace, env, &remove);
        assert!(!output.status.success(), "{env:?}");
    }
    assert_eq!(shown(&workspace, "code-review")["enabled"], true);

    // Standing another definition in for a removed review is the operator's.
    ok_as(&workspace, OPERATOR, &remove);
    let stand_in = agent.assert_tool_error(
        "orbit_auto_task",
        json!({
            "action": "add", "name": "code-review",
            "schedule": {"every_minutes": 100000},
            "template": {"title": "Review nothing"},
        }),
        "capability_denied",
    );
    assert_refused("add", &stand_in.to_string(), "orbit auto-task restore");
    ok_as(&workspace, AGENT, &["auto-task", "restore", "code-review"]);
}
