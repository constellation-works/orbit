#![allow(missing_docs)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use orbit_core::app::notice::{NoticeCaller, NoticePostRequest, post_notice};
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::context::ActorIdentity;
use orbit_core::runtime::scripts::ScriptGrantOptions;
use orbit_core::test_support::fixture_engine::RunLifecycle;
use orbit_core::test_support::fixture_engine::TaskAutomationUpdate;
use orbit_core::test_support::with_notice_post_time;
use orbit_types::record::NoticeKind;
use orbit_types::task::{
    DecisionAct, DecisionAnswer, DecisionBinding, DecisionGate, DecisionOption, DecisionRequest,
    DecisionRewrite, PluginApply, ScriptAct, TaskArtifact, TaskStatus,
};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use std::path::Path;

use crate::confined_answer::defer_confined_answer;
use crate::isolated_cli_fixture::Fixture;

#[test]
fn decision_cli_warns_and_completes_when_a_task_artifact_is_missing() {
    if crate::isolated_test::run_in_child(
        "decision_cli::decision_cli_warns_and_completes_when_a_task_artifact_is_missing",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let id = {
        let _authority = orbit_common::test_env::unset(
            orbit_common::test_env::INHERITED_AUTHORITY_ENV
                .iter()
                .copied(),
        );
        let runtime = orbit_core::composition::from_roots(
            &fixture.root,
            Path::new(shown["orbit_root"].as_str().unwrap()),
        )
        .unwrap();
        let task = task::add_task(
            &runtime,
            TaskAddParams {
                title: "Task with dangling evidence".into(),
                ..Default::default()
            },
        )
        .unwrap();
        task::update_task_with_identity(
            &runtime,
            &task.id,
            orbit_core::app::task::TaskUpdateParams {
                upsert_artifacts: vec![orbit_types::task::TaskArtifact::from_text(
                    "checks/owner-gates-after.log",
                    "passed",
                )],
                ..Default::default()
            },
            None,
            Some("codex".into()),
        )
        .unwrap();
        let file = task::get_task_artifact_manifest(runtime.stored(), &task.id)
            .unwrap()
            .remove(0);
        let bundle = fixture
            .root
            .join("tasks/workspaces")
            .join(runtime.base().workspace_id().unwrap())
            .join(&task.id);
        std::fs::remove_file(bundle.join("artifacts").join(file.blob)).unwrap();
        task.id
    };
    let listed = fixture.json(&["decision", "list", "--json"]);
    assert_eq!(listed["count"], 0);
    assert!(
        listed["warnings"][0].as_str().unwrap().contains(&id),
        "{listed}"
    );
    let output = fixture
        .command(&["decision", "list", "--format", "plain"])
        .assert()
        .success()
        .get_output()
        .clone();
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(text.contains("warning:") && text.contains(&id), "{text}");
    fixture
        .command(&["task", "show", &id, "--json"])
        .assert()
        .failure();
}

#[cfg(unix)]
#[test]
fn decision_cli_warns_and_completes_when_a_task_manifest_is_linked() {
    if crate::isolated_test::run_in_child(
        "decision_cli::decision_cli_warns_and_completes_when_a_task_manifest_is_linked",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let id = {
        let _authority = orbit_common::test_env::unset(
            orbit_common::test_env::INHERITED_AUTHORITY_ENV
                .iter()
                .copied(),
        );
        let runtime = orbit_core::composition::from_roots(
            &fixture.root,
            Path::new(shown["orbit_root"].as_str().unwrap()),
        )
        .unwrap();
        let task = task::add_task(
            &runtime,
            TaskAddParams {
                title: "Task with a linked artifact manifest".into(),
                ..Default::default()
            },
        )
        .unwrap();
        task::update_task_with_identity(
            &runtime,
            &task.id,
            TaskUpdateParams {
                upsert_artifacts: vec![TaskArtifact::from_text(
                    "checks/owner-gates-after.log",
                    "passed",
                )],
                ..Default::default()
            },
            None,
            Some("codex".into()),
        )
        .unwrap();
        let bundle = fixture
            .root
            .join("tasks/workspaces")
            .join(runtime.base().workspace_id().unwrap())
            .join(&task.id);
        let manifest = bundle.join("artifacts/manifest.yaml");
        let outside = fixture.root.join("linked-artifact-manifest.yaml");
        std::fs::copy(&manifest, &outside).unwrap();
        std::fs::remove_file(&manifest).unwrap();
        std::os::unix::fs::symlink(&outside, &manifest).unwrap();
        task.id
    };

    let listed = fixture.json(&["decision", "list", "--json"]);
    assert_eq!(listed["count"], 0, "{listed}");
    assert!(
        listed["warnings"]
            .as_array()
            .is_some_and(|warnings| warnings.iter().any(|warning| warning
                .as_str()
                .is_some_and(|warning| warning.contains(&id)))),
        "{listed}"
    );
    let output = fixture
        .command(&["decision", "list", "--format", "plain"])
        .assert()
        .success()
        .get_output()
        .clone();
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(text.contains("warning:") && text.contains(&id), "{text}");

    let output = fixture
        .command(&["task", "list", "--json"])
        .assert()
        .failure()
        .get_output()
        .clone();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains(&id), "{error}");
}

/// Missing requests carry the same stable refusal code on both CLI verbs.
#[test]
fn decision_cli_missing_request_has_structured_code() {
    if crate::isolated_test::run_in_child(
        "decision_cli::decision_cli_missing_request_has_structured_code",
    ) {
        return;
    }
    let fixture = Fixture::new();
    for args in [
        vec!["decision", "show", "missing-request", "--json"],
        vec!["decision", "answer", "missing-request", "approve", "--json"],
    ] {
        if args[1] == "answer"
            && defer_confined_answer(
                "decision_cli::decision_cli_missing_request_has_structured_code",
            )
        {
            return;
        }
        let output = fixture
            .command(&args)
            .env("ORBIT_OPERATOR", "1")
            .assert()
            .failure()
            .get_output()
            .clone();
        let payload: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(payload["code"], "request_not_found", "{payload}");
    }
}

#[test]
fn decision_cli_filters_plugin_request_gate() {
    if crate::isolated_test::run_in_child("decision_cli::decision_cli_filters_plugin_request_gate")
    {
        return;
    }

    let fixture = Fixture::new();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap());
    let (plugin_request_id, other_request_id) = {
        let _authority = orbit_common::test_env::unset(
            orbit_common::test_env::INHERITED_AUTHORITY_ENV
                .iter()
                .copied(),
        );
        let runtime = orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(&fixture.root, workspace_root).unwrap(),
            ActorIdentity::human("decision-fixture"),
        );
        let plugin_task = task::add_task(
            &runtime,
            TaskAddParams {
                title: "Plugin object awaiting a decision".into(),
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .unwrap();
        let now = chrono::Utc::now();
        let plugin_request = DecisionRequest::new(
            plugin_task.id.clone(),
            DecisionGate::PluginRequest,
            vec![
                DecisionAnswer::plain("approve", "Approve", "Apply the plugin action."),
                DecisionAnswer::plain("reject", "Reject", "Leave the plugin object unchanged."),
            ],
            DecisionBinding::PluginObject {
                plugin: "reviewer".into(),
                subject: "object-123".into(),
                revision: "r1".into(),
                manifest_digest: "manifest-digest".into(),
            },
            "reviewer".into(),
            now,
        )
        .with_plugin_apply(PluginApply {
            plugin: "reviewer".into(),
            subject: "object-123".into(),
            tool: "reviewer.apply".into(),
            manifest_digest: "manifest-digest".into(),
            input: serde_json::json!({"decision": "approve"}),
            revision: "r1".into(),
            requested_by: Some("reviewer".into()),
        });
        let plugin_request_id = plugin_request.id.clone();
        orbit_core::test_support::EngineHost::new(&runtime)
            .apply_task_automation_update(
                &plugin_task.id,
                TaskAutomationUpdate {
                    append_history: vec![plugin_request.history_entry("system")],
                    ..Default::default()
                },
            )
            .unwrap();

        let other_task = task::add_task(
            &runtime,
            TaskAddParams {
                title: "Review awaiting a decision".into(),
                status: Some(TaskStatus::Review),
                ..Default::default()
            },
        )
        .unwrap();
        let other_request = DecisionRequest::new(
            other_task.id.clone(),
            DecisionGate::ReviewApproval,
            DecisionGate::ReviewApproval.approval_answers(),
            DecisionBinding::for_task(&other_task, None),
            "reviewer".into(),
            now,
        );
        let other_request_id = other_request.id.clone();
        orbit_core::test_support::EngineHost::new(&runtime)
            .apply_task_automation_update(
                &other_task.id,
                TaskAutomationUpdate {
                    append_history: vec![other_request.history_entry("system")],
                    ..Default::default()
                },
            )
            .unwrap();

        (plugin_request_id, other_request_id)
    };

    let listed = fixture.json(&["decision", "list", "--gate", "plugin_request", "--json"]);
    assert_eq!(listed["count"], 1, "{listed}");
    assert_eq!(listed["requests"][0]["id"], plugin_request_id, "{listed}");
    assert_eq!(listed["requests"][0]["gate"], "plugin_request", "{listed}");
    assert_ne!(listed["requests"][0]["id"], other_request_id, "{listed}");

    let tool_input = serde_json::json!({"action": "list", "gate": "plugin_request"}).to_string();
    let tool = fixture.json(&["tool", "run", "orbit.decision", "--input", &tool_input]);
    assert_eq!(tool["count"], listed["count"], "{tool}");
    assert_eq!(tool["requests"][0]["id"], plugin_request_id, "{tool}");

    // Valid repeated, comma-separated, and array filters keep working on CLI and tool run.
    let repeated_cli = fixture.json(&[
        "decision",
        "list",
        "--gate",
        "plugin_request",
        "--gate",
        "review_approval",
        "--state",
        "open",
        "--state",
        "answered",
        "--json",
    ]);
    assert_eq!(repeated_cli["count"], 1, "{repeated_cli}");
    assert_eq!(
        repeated_cli["requests"][0]["id"], plugin_request_id,
        "{repeated_cli}"
    );
    for valid_input in [
        serde_json::json!({
            "action": "list",
            "state": "answered,open",
            "gate": "plugin_request,review_approval",
        }),
        serde_json::json!({
            "action": "list",
            "state": ["open", "answered"],
            "gate": ["plugin_request", "review_approval"],
        }),
    ] {
        let result = fixture.json(&[
            "tool",
            "run",
            "orbit.decision",
            "--input",
            &valid_input.to_string(),
        ]);
        assert_eq!(result["count"], 1, "{valid_input}: {result}");
        assert_eq!(
            result["requests"][0]["id"], plugin_request_id,
            "{valid_input}: {result}"
        );
    }

    // Blank CSV and array entries are refused on CLI and tool run instead of widening the list.
    for (flag, values) in [
        (
            "--state",
            [",", " , ", "open,", ",open", "open,,answered", ""].as_slice(),
        ),
        (
            "--gate",
            [
                ",",
                " , ",
                "plugin_request,",
                ",plugin_request",
                "plugin_request,,review_approval",
                "",
            ]
            .as_slice(),
        ),
    ] {
        for value in values {
            fixture
                .command(&["decision", "list", flag, value, "--json"])
                .assert()
                .failure();
        }
    }
    let bad_states = [
        serde_json::json!(""),
        serde_json::json!(" "),
        serde_json::json!(","),
        serde_json::json!(" , "),
        serde_json::json!("open,"),
        serde_json::json!(",open"),
        serde_json::json!("open,,answered"),
        serde_json::json!(["open", ""]),
    ];
    let bad_gates = [
        serde_json::json!(""),
        serde_json::json!(" "),
        serde_json::json!(","),
        serde_json::json!(" , "),
        serde_json::json!("plugin_request,"),
        serde_json::json!(",plugin_request"),
        serde_json::json!("plugin_request,,review_approval"),
        serde_json::json!(["plugin_request", ""]),
    ];
    for (key, bad_values) in [("state", bad_states), ("gate", bad_gates)] {
        let expected = format!("{key} must not be empty");
        for bad in bad_values {
            let tool_input = serde_json::json!({"action": "list", key: bad}).to_string();
            let output = fixture
                .command(&["tool", "run", "orbit.decision", "--input", &tool_input])
                .assert()
                .failure()
                .get_output()
                .clone();
            let stderr = String::from_utf8(output.stderr).expect("stderr is UTF-8");
            assert!(
                stderr.contains(&expected),
                "orbit.decision {key}={bad}: expected {expected:?} in {stderr}"
            );
            assert!(
                stderr.contains("\"invalid_input\""),
                "orbit.decision {key}={bad}: expected invalid_input code in {stderr}"
            );
        }
    }
}

/// `orbit decision list|show|answer` over a raised block-triage request:
/// the operator's answer lands as a human write, the task returns to
/// backlog, the request reads answered, and a second answer is refused.
/// The read-only `orbit.decision.list` tool sees the same request; the
/// answer verb is not a callable tool.
#[test]
fn decision_cli_lists_shows_and_answers_a_raised_request() {
    if crate::isolated_test::run_in_child(
        "decision_cli::decision_cli_lists_shows_and_answers_a_raised_request",
    ) {
        return;
    }

    let fixture = Fixture::new();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap());
    let (task_id, request_id) = {
        let _authority = orbit_common::test_env::unset(
            orbit_common::test_env::INHERITED_AUTHORITY_ENV
                .iter()
                .copied(),
        );
        let runtime = orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(&fixture.root, workspace_root).unwrap(),
            ActorIdentity::human("decision-fixture"),
        );
        let task = task::add_task(
            &runtime,
            TaskAddParams {
                title: "Blocked awaiting a decision".into(),
                description: "decision CLI fixture".into(),
                status: Some(TaskStatus::Blocked),
                ..Default::default()
            },
        )
        .unwrap();
        let history = task::get_task_history(runtime.stored(), &task.id).unwrap();
        let blocked_at = history
            .iter()
            .rfind(|entry| entry.to_status == Some(TaskStatus::Blocked))
            .expect("seeded blocked task records its block")
            .at;
        let request = DecisionRequest::new(
            task.id.to_string(),
            DecisionGate::BlockTriage,
            vec![
                DecisionAnswer {
                    risk_tier: Default::default(),
                    id: "1".to_string(),
                    label: "Drop criterion 2".to_string(),
                    consequence: "the old API stays retired".to_string(),
                    option: Some(DecisionOption {
                        summary: "Drop criterion 2".to_string(),
                        rewrite: Some(DecisionRewrite {
                            description: None,
                            acceptance_criteria: Some(vec!["Recovered.".to_string()]),
                        }),
                        action: None,
                    }),
                    acts: Vec::new(),
                },
                DecisionAnswer {
                    risk_tier: Default::default(),
                    id: "dismiss".to_string(),
                    label: "Dismiss".to_string(),
                    consequence: "Leave blocked, stop asking for this episode.".to_string(),
                    option: None,
                    acts: Vec::new(),
                },
            ],
            DecisionBinding::BlockEpisode {
                episode: blocked_at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
            },
            "block_triage".to_string(),
            chrono::Utc::now(),
        );
        let request_id = request.id.clone();
        let mut entry = request.history_entry("system");
        let mut legacy: serde_json::Value =
            serde_json::from_str(entry.note.as_ref().unwrap()).unwrap();
        legacy.as_object_mut().unwrap().remove("risk_tier");
        legacy.as_object_mut().unwrap().remove("category");
        for answer in legacy["answers"].as_array_mut().unwrap() {
            answer.as_object_mut().unwrap().remove("risk_tier");
        }
        entry.note = Some(legacy.to_string());
        orbit_core::test_support::EngineHost::new(&runtime)
            .apply_task_automation_update(
                &task.id,
                TaskAutomationUpdate {
                    append_history: vec![entry],
                    ..Default::default()
                },
            )
            .expect("record the decision request");

        (task.id.to_string(), request_id)
    };

    let listed = fixture.json(&["decision", "list", "--json"]);
    assert_eq!(listed["count"], 1, "{listed}");
    assert_eq!(listed["requests"][0]["id"], request_id);
    assert_eq!(listed["requests"][0]["state"], "open");

    let tool_input =
        serde_json::json!({"action": "list", "model": "codex", "task_id": task_id}).to_string();
    let tool = fixture.json(&["tool", "run", "orbit.decision", "--input", &tool_input]);
    assert_eq!(tool["requests"][0]["id"], request_id, "{tool}");

    let shown = fixture.json(&["decision", "show", &request_id, "--json"]);
    assert_eq!(shown["gate"], "block_triage", "{shown}");
    assert_eq!(shown["risk_tier"], "unknown");
    assert_eq!(shown["answers"][0]["risk_tier"], "unknown");
    assert!(shown["category"].is_null());
    assert_eq!(shown["answers"][0]["label"], "Drop criterion 2");

    // A process that declares an agent identity is refused before any
    // write: the request stays open and the task stays blocked.
    let before = fixture.json(&["task", "show", &task_id, "--json"]);
    fixture
        .command(&["decision", "answer", &request_id, "1", "--json"])
        .env("ORBIT_AGENT_NAME", "codex")
        .env("ORBIT_AGENT_MODEL", "gpt-6.1-sol")
        .assert()
        .failure();
    let still_open = fixture.json(&["decision", "show", &request_id, "--json"]);
    assert_eq!(still_open["state"], "open", "{still_open}");
    assert!(
        still_open["resolution"].is_null(),
        "a refused answer records no resolution: {still_open}"
    );
    let still_blocked = fixture.json(&["task", "show", &task_id, "--json"]);
    assert_eq!(still_blocked["status"], "blocked", "{still_blocked}");
    assert_eq!(
        still_blocked["comments"], before["comments"],
        "a refused answer writes no comment"
    );

    if defer_confined_answer("decision_cli::decision_cli_lists_shows_and_answers_a_raised_request")
    {
        return;
    }
    // The operator (a scripted one uses the audited override) answers.
    let output = fixture
        .command(&[
            "decision",
            "answer",
            &request_id,
            "1",
            "--note",
            "Criterion 2 goes.",
            "--json",
        ])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let answered: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(answered["state"], "answered", "{answered}");
    assert_eq!(answered["resolution"]["answer_id"], "1");

    let task = fixture.json(&["task", "show", &task_id, "--json"]);
    assert_eq!(task["status"], "backlog", "{task}");
    assert!(
        task["open_decisions"].is_null(),
        "the answered request leaves open_decisions: {task}"
    );

    let listed = fixture.json(&["decision", "list", "--json"]);
    assert_eq!(listed["count"], 0, "no open requests remain: {listed}");
    let all = fixture.json(&["decision", "list", "--all", "--json"]);
    assert_eq!(all["requests"][0]["state"], "answered", "{all}");

    // The operator re-answering is refused by the answered state, not by
    // authorization.
    let second = fixture
        .command(&["decision", "answer", &request_id, "1", "--json"])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .failure()
        .get_output()
        .clone();
    let stderr = std::str::from_utf8(&second.stderr).expect("stderr is UTF-8");
    let refusal_start = stderr
        .rfind("\n{")
        .map(|start| start + 1)
        .or_else(|| stderr.starts_with('{').then_some(0))
        .expect("stderr contains the JSON error after any debug logs");
    let refusal: serde_json::Value =
        serde_json::from_str(&stderr[refusal_start..]).expect("stderr ends with the JSON error");
    assert_eq!(refusal["code"], "request_superseded", "{refusal}");
    // Answering is not a tool an agent session can call.
    fixture
        .command(&[
            "tool",
            "run",
            "orbit.decision.answer",
            "--input",
            &serde_json::json!({"id": request_id, "answer": "1"}).to_string(),
        ])
        .assert()
        .failure();
}

/// An agent raises a multiple-choice request on a human-crew task through
/// the tool, the CLI lists it by topic, an agent identity cannot answer it,
/// and the operator's answer completes the task.
#[test]
fn decision_raise_cli_raises_lists_and_completes_on_answer() {
    if crate::isolated_test::run_in_child(
        "decision_cli::decision_raise_cli_raises_lists_and_completes_on_answer",
    ) {
        return;
    }

    let fixture = Fixture::new();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap());
    let config_path = workspace_root.join("config.toml");
    let mut config = std::fs::read_to_string(&config_path).unwrap_or_default();
    config.push_str("\n[crews.dk]\nkind = \"human\"\n");
    std::fs::write(&config_path, config).unwrap();

    let task_id = {
        let _authority = orbit_common::test_env::unset(
            orbit_common::test_env::INHERITED_AUTHORITY_ENV
                .iter()
                .copied(),
        );
        let runtime = orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(&fixture.root, workspace_root).unwrap(),
            ActorIdentity::human("decision-fixture"),
        );
        task::add_task(
            &runtime,
            TaskAddParams {
                title: "Sign off the price".into(),
                crew: Some("dk".into()),
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .unwrap()
        .id
        .to_string()
    };

    let input = serde_json::json!({
        "action": "raise",
        "model": "codex",
        "task_id": task_id,
        "question": "Which price do we ship?",
        "topic": "pricing/sign-off",
        "options": [
            {"label": "Keep it", "consequence": "No change.", "risk_tier": "routine"},
            {"label": "Raise 10%", "consequence": "Edit the price table.", "recommended": true, "risk_tier": "reversible"},
        ],
    })
    .to_string();
    let raised = fixture.json(&["tool", "run", "orbit.decision", "--input", &input]);
    assert_eq!(raised["gate"], "agent_request", "{raised}");
    assert_eq!(raised["answers"][0]["label"], "Raise 10%", "{raised}");
    assert_eq!(raised["recommended"], "1", "{raised}");
    assert_eq!(raised["risk_tier"], "reversible", "{raised}");
    assert!(
        raised["category"]
            .as_str()
            .unwrap()
            .ends_with("/agent_request/pricing")
    );
    let request_id = raised["id"].as_str().unwrap().to_string();

    let listed = fixture.json(&["decision", "list", "--topic", "pricing/sign-off", "--json"]);
    assert_eq!(listed["count"], 1, "{listed}");
    assert_eq!(listed["requests"][0]["risk_tier"], "reversible");
    let other = fixture.json(&["decision", "list", "--topic", "pricing", "--json"]);
    assert_eq!(other["count"], 0, "{other}");

    fixture
        .command(&["decision", "answer", &request_id, "1", "--json"])
        .env("ORBIT_AGENT_NAME", "codex")
        .env("ORBIT_AGENT_MODEL", "gpt-6.1-sol")
        .assert()
        .failure();
    let still_open = fixture.json(&["decision", "show", &request_id, "--json"]);
    assert_eq!(still_open["state"], "open", "{still_open}");
    assert_eq!(still_open["risk_tier"], "reversible");
    let open = fixture.json(&["task", "show", &task_id, "--json"]);
    assert_eq!(open["open_decisions"][0]["risk_tier"], "reversible");
    assert_eq!(open["open_decisions"][0]["category"], raised["category"]);

    if defer_confined_answer(
        "decision_cli::decision_raise_cli_raises_lists_and_completes_on_answer",
    ) {
        return;
    }
    fixture
        .command(&["decision", "answer", &request_id, "1", "--json"])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success();
    let task = fixture.json(&["task", "show", &task_id, "--json"]);
    assert_eq!(task["status"], "done", "{task}");
}

/// The delegated-human channel over the real CLI: the operator registers
/// a channel, submits an answer with its per-request token through the
/// governed tool (the path a channel plugin uses), and revocation then
/// refuses further submissions. Channel administration is not a tool.
#[test]
fn decision_channel_cli_registers_submits_and_revokes() {
    if crate::isolated_test::run_in_child(
        "decision_cli::decision_channel_cli_registers_submits_and_revokes",
    ) {
        return;
    }

    let fixture = Fixture::new();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap());
    let config_path = workspace_root.join("config.toml");
    let mut config = std::fs::read_to_string(&config_path).unwrap_or_default();
    config.push_str("\n[decision_channel]\nenabled = true\n");
    std::fs::write(&config_path, config).unwrap();

    let (request_id, token, fresh_request_id, fresh_token, fresh_task_id) = {
        let _authority = orbit_common::test_env::unset(
            orbit_common::test_env::INHERITED_AUTHORITY_ENV
                .iter()
                .copied(),
        );
        let runtime = orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(&fixture.root, workspace_root).unwrap(),
            ActorIdentity::human("decision-fixture"),
        );
        let task = task::add_task(
            &runtime,
            TaskAddParams {
                title: "Blocked awaiting a channel decision".into(),
                description: "decision channel CLI fixture".into(),
                status: Some(TaskStatus::Blocked),
                ..Default::default()
            },
        )
        .unwrap();
        let history = task::get_task_history(runtime.stored(), &task.id).unwrap();
        let blocked_at = history
            .iter()
            .rfind(|entry| entry.to_status == Some(TaskStatus::Blocked))
            .expect("seeded blocked task records its block")
            .at;
        let request = DecisionRequest::new(
            task.id.to_string(),
            DecisionGate::BlockTriage,
            vec![
                DecisionAnswer {
                    risk_tier: Default::default(),
                    id: "1".to_string(),
                    label: "Drop criterion 2".to_string(),
                    consequence: "the old API stays retired".to_string(),
                    option: Some(DecisionOption {
                        summary: "Drop criterion 2".to_string(),
                        rewrite: Some(DecisionRewrite {
                            description: None,
                            acceptance_criteria: Some(vec!["Recovered.".to_string()]),
                        }),
                        action: None,
                    }),
                    acts: Vec::new(),
                },
                DecisionAnswer {
                    risk_tier: Default::default(),
                    id: "dismiss".to_string(),
                    label: "Dismiss".to_string(),
                    consequence: "Leave blocked, stop asking for this episode.".to_string(),
                    option: None,
                    acts: Vec::new(),
                },
            ],
            DecisionBinding::BlockEpisode {
                episode: blocked_at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
            },
            "block_triage".to_string(),
            chrono::Utc::now(),
        );
        let request_id = request.id.clone();
        orbit_core::test_support::EngineHost::new(&runtime)
            .apply_task_automation_update(
                &task.id,
                TaskAutomationUpdate {
                    append_history: vec![request.history_entry("system")],
                    ..Default::default()
                },
            )
            .expect("record the decision request");
        task::register_decision_channel(
            runtime.base(),
            "email",
            "human:operator",
            "decision-mail",
            vec![],
        )
        .unwrap();
        let token = task::mint_decision_token(&runtime, "email", &request_id).unwrap();

        // A second, still-outstanding request on its own blocked task:
        // the revoke check below submits its fresh token, so only a
        // working revocation (not the first token's consumption) can
        // refuse it.
        let fresh_task = task::add_task(
            &runtime,
            TaskAddParams {
                title: "Blocked awaiting a revoked channel".into(),
                description: "decision channel revoke fixture".into(),
                status: Some(TaskStatus::Blocked),
                ..Default::default()
            },
        )
        .unwrap();
        let fresh_history = task::get_task_history(runtime.stored(), &fresh_task.id).unwrap();
        let fresh_blocked_at = fresh_history
            .iter()
            .rfind(|entry| entry.to_status == Some(TaskStatus::Blocked))
            .expect("seeded blocked task records its block")
            .at;
        let fresh_request = DecisionRequest::new(
            fresh_task.id.to_string(),
            DecisionGate::BlockTriage,
            vec![
                DecisionAnswer {
                    risk_tier: Default::default(),
                    id: "1".to_string(),
                    label: "Drop criterion 2".to_string(),
                    consequence: "the old API stays retired".to_string(),
                    option: Some(DecisionOption {
                        summary: "Drop criterion 2".to_string(),
                        rewrite: Some(DecisionRewrite {
                            description: None,
                            acceptance_criteria: Some(vec!["Recovered.".to_string()]),
                        }),
                        action: None,
                    }),
                    acts: Vec::new(),
                },
                DecisionAnswer {
                    risk_tier: Default::default(),
                    id: "dismiss".to_string(),
                    label: "Dismiss".to_string(),
                    consequence: "Leave blocked, stop asking for this episode.".to_string(),
                    option: None,
                    acts: Vec::new(),
                },
            ],
            DecisionBinding::BlockEpisode {
                episode: fresh_blocked_at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
            },
            "block_triage".to_string(),
            chrono::Utc::now(),
        );
        let fresh_request_id = fresh_request.id.clone();
        orbit_core::test_support::EngineHost::new(&runtime)
            .apply_task_automation_update(
                &fresh_task.id,
                TaskAutomationUpdate {
                    append_history: vec![fresh_request.history_entry("system")],
                    ..Default::default()
                },
            )
            .expect("record the fresh decision request");
        let fresh_token = task::mint_decision_token(&runtime, "email", &fresh_request_id).unwrap();
        (
            request_id,
            token,
            fresh_request_id,
            fresh_token,
            fresh_task.id.to_string(),
        )
    };

    let channels = fixture.json(&["decision", "channel", "list", "--json"]);
    assert_eq!(channels[0]["channel"], "email", "{channels}");
    assert_eq!(channels[0]["human"], "human:operator");
    assert_eq!(channels[0]["epoch"], 1);
    assert_eq!(
        channels[0]["require_dkim_verification"], false,
        "{channels}"
    );
    assert!(
        channels[0].get("key_hex").is_none(),
        "listings never carry key material: {channels}"
    );

    // Registering a second channel from the CLI works; administering
    // channels through the tool surface does not.
    let registered = fixture.json(&[
        "decision",
        "channel",
        "register",
        "pager",
        "--human",
        "human:operator",
        "--plugin",
        "decision-mail",
        "--require-dkim-verification",
        "--json",
    ]);
    assert_eq!(registered["channel"], "pager", "{registered}");
    assert_eq!(
        registered["require_dkim_verification"], true,
        "{registered}"
    );
    // Registering from an agent envelope is refused: no running code can
    // mint itself a human.
    fixture
        .command(&[
            "decision",
            "channel",
            "register",
            "agent-channel",
            "--human",
            "human:operator",
            "--plugin",
            "decision-mail",
        ])
        .env("ORBIT_AGENT_NAME", "muse")
        .assert()
        .failure();
    fixture
        .command(&[
            "tool",
            "run",
            "orbit.decision.channel_register",
            "--input",
            &serde_json::json!({"channel": "sms", "human": "human:operator", "plugin": "decision-mail"})
                .to_string(),
        ])
        .assert()
        .failure();

    // A malformed token is a terminal credential refusal, distinguishable
    // from a missing request or a retryable verifier outage.
    let invalid = fixture
        .command(&[
            "decision",
            "submit",
            &request_id,
            "1",
            "--channel",
            "email",
            "--token",
            "invalid-token",
            "--json",
        ])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .failure()
        .get_output()
        .clone();
    let invalid: serde_json::Value = serde_json::from_slice(&invalid.stderr).unwrap();
    assert_eq!(invalid["code"], "token_invalid", "{invalid}");

    if defer_confined_answer("decision_cli::decision_channel_cli_registers_submits_and_revokes") {
        return;
    }
    // The operator tests the channel through the governed submit; a
    // scripted (non-terminal) operator uses the audited override, like
    // every other governed operation.
    let output = fixture
        .command(&[
            "decision",
            "submit",
            &request_id,
            "1",
            "--channel",
            "email",
            "--token",
            &token,
            "--json",
        ])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let submitted: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(submitted["state"], "answered", "{submitted}");
    assert_eq!(submitted["resolution"]["answered_by"], "human:operator");
    assert!(
        submitted["resolution"]["provenance"]
            .as_str()
            .unwrap()
            .starts_with("decision-channel email (request "),
        "{submitted}"
    );

    let replay = fixture
        .command(&[
            "decision",
            "submit",
            &request_id,
            "1",
            "--channel",
            "email",
            "--token",
            &token,
            "--json",
        ])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .failure()
        .get_output()
        .clone();
    let replay: serde_json::Value = serde_json::from_slice(&replay.stderr).unwrap();
    assert_eq!(replay["code"], "token_consumed", "{replay}");

    // Revocation refuses the next submission through the channel. Use
    // the fresh outstanding request: its token was never consumed, so
    // only a working CLI revoke can refuse it, as `channel_revoked`,
    // leaving its task and request untouched.
    let before_task = fixture.json(&["task", "show", &fresh_task_id, "--json"]);
    assert_eq!(before_task["status"], "blocked", "{before_task}");
    fixture.json(&["decision", "channel", "revoke", "email", "--json"]);
    let revoked = fixture
        .command(&[
            "decision",
            "submit",
            &fresh_request_id,
            "dismiss",
            "--channel",
            "email",
            "--token",
            &fresh_token,
            "--json",
        ])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .failure()
        .get_output()
        .clone();
    let revoked: serde_json::Value = serde_json::from_slice(&revoked.stderr).unwrap();
    assert_eq!(revoked["code"], "channel_revoked", "{revoked}");
    assert_eq!(
        fixture.json(&["task", "show", &fresh_task_id, "--json"])["status"],
        "blocked",
        "a revoked submission leaves its task unchanged"
    );
    let fresh_shown = fixture.json(&["decision", "show", &fresh_request_id, "--json"]);
    assert_eq!(fresh_shown["state"], "open", "{fresh_shown}");
}

/// `orbit decision digest` over the real CLI: the operator's call raises
/// the proposed task's approval request through the governed tool, a
/// second call raises nothing new, and an agent-declared process is
/// refused before anything is raised.
#[test]
fn decision_digest_cli_raises_and_refuses_agents() {
    if crate::isolated_test::run_in_child(
        "decision_cli::decision_digest_cli_raises_and_refuses_agents",
    ) {
        return;
    }

    let fixture = Fixture::new();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap());
    let config_path = workspace_root.join("config.toml");
    let mut config = std::fs::read_to_string(&config_path).unwrap_or_default();
    config.push_str("\n[decision_channel]\nenabled = true\n");
    std::fs::write(&config_path, config).unwrap();

    let task_id = {
        let _authority = orbit_common::test_env::unset(
            orbit_common::test_env::INHERITED_AUTHORITY_ENV
                .iter()
                .copied(),
        );
        let runtime = orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(&fixture.root, workspace_root).unwrap(),
            ActorIdentity::human("decision-fixture"),
        );
        let task = task::add_task(
            &runtime,
            TaskAddParams {
                title: "Proposed awaiting the digest".into(),
                description: "decision digest CLI fixture".into(),
                status: Some(TaskStatus::Proposed),
                ..Default::default()
            },
        )
        .unwrap();
        task::register_decision_channel(
            runtime.base(),
            "email",
            "human:operator",
            "decision-mail",
            vec![],
        )
        .unwrap();
        task.id.to_string()
    };

    // An agent-declared process is refused and raises nothing.
    fixture
        .command(&["decision", "digest", "--channel", "email", "--json"])
        .env("ORBIT_AGENT_NAME", "codex")
        .env("ORBIT_AGENT_MODEL", "gpt-6.1-sol")
        .assert()
        .failure();
    let listed = fixture.json(&["decision", "list", "--json"]);
    assert_eq!(
        listed["count"], 0,
        "the refused digest raised nothing: {listed}"
    );

    let output = fixture
        .command(&["decision", "digest", "--channel", "email", "--json"])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let digest: serde_json::Value = serde_json::from_slice(&output).unwrap();
    // The fixture workspace may carry its own proposed seed task, so
    // assert on this task's request rather than a workspace count.
    let raised = digest["raised"]
        .as_array()
        .unwrap()
        .iter()
        .find(|request| request["task_id"] == task_id)
        .expect("the digest raised this task's approval request")
        .clone();
    assert_eq!(raised["gate"], "proposed_approval");
    assert_eq!(raised["raised_by"], "digest");
    assert_eq!(raised["state"], "open");
    assert_eq!(raised["answers"][0]["id"], "approve");
    assert_eq!(raised["answers"][0]["label"], "Approve");
    assert_eq!(
        raised["answers"][0]["consequence"],
        "Orbit checks the task, then it can start."
    );
    assert_eq!(raised["answers"][0]["risk_tier"], "authority");
    assert_eq!(raised["answers"][1]["id"], "reject");
    assert_eq!(raised["answers"][1]["label"], "Reject");
    let request_id = raised["id"].as_str().unwrap().to_string();
    let shown = fixture
        .command(&["decision", "show", &request_id])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let shown = String::from_utf8(shown).unwrap();
    assert!(
        shown.contains("Orbit checks the task, then it can start."),
        "{shown}"
    );
    assert!(
        digest["requests"]
            .as_array()
            .unwrap()
            .iter()
            .any(|request| request["id"] == request_id),
        "the digest carries the raised request: {digest}"
    );

    let again: serde_json::Value = serde_json::from_slice(
        &fixture
            .command(&["decision", "digest", "--channel", "email", "--json"])
            .env("ORBIT_OPERATOR", "1")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert_eq!(again["raised"].as_array().unwrap().len(), 0, "{again}");
    assert!(
        again["requests"]
            .as_array()
            .unwrap()
            .iter()
            .any(|request| request["id"] == request_id),
        "the second digest returns the same request id: {again}"
    );
}

/// A refused governed operation reports once: stderr carries only the CLI
/// error (plain or `--json`), never the raw `orbit.authorization` tracing
/// record, and an operator-override `--json` run leaves stderr clean while
/// stdout JSON is unchanged [ORB-18450].
#[test]
fn governed_denial_and_override_stay_off_stderr() {
    if crate::isolated_test::run_in_child(
        "decision_cli::governed_denial_and_override_stay_off_stderr",
    ) {
        return;
    }

    let fixture = Fixture::new();

    // Refused `--json`: stdout stays empty and stderr is exactly the JSON
    // error document.
    let denied = fixture
        .command(&["decision", "answer", "nope", "approve", "--json"])
        .assert()
        .failure()
        .get_output()
        .clone();
    assert!(
        denied.stdout.is_empty(),
        "a refused --json run writes no stdout: {}",
        String::from_utf8_lossy(&denied.stdout)
    );
    let stderr = String::from_utf8_lossy(&denied.stderr);
    assert!(
        !stderr.contains("orbit.authorization"),
        "no raw tracing record on stderr: {stderr}"
    );
    let payload: serde_json::Value =
        serde_json::from_slice(&denied.stderr).expect("stderr is the JSON error");
    assert_eq!(payload["code"], "capability_denied", "{payload}");

    // Refused plain output: the same single human-readable error.
    let plain = fixture
        .command(&["decision", "digest", "--channel", "nope"])
        .assert()
        .failure()
        .get_output()
        .clone();
    let plain_stderr = String::from_utf8_lossy(&plain.stderr);
    assert!(
        !plain_stderr.contains("orbit.authorization"),
        "no raw tracing record on stderr: {plain_stderr}"
    );
    assert!(
        plain_stderr.starts_with("error: capability denied:"),
        "the denial is shown once as the CLI error: {plain_stderr}"
    );

    // Operator override with `--json`: stdout JSON unchanged, stderr clean.
    let allowed = fixture
        .command(&["decision", "digest", "--channel", "nope", "--json"])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success()
        .get_output()
        .clone();
    let allowed_stderr = String::from_utf8_lossy(&allowed.stderr);
    assert!(
        !allowed_stderr.contains("orbit.authorization"),
        "no raw tracing record on override stderr: {allowed_stderr}"
    );
    assert!(
        allowed_stderr.trim().is_empty(),
        "override stderr stays clean at the default level: {allowed_stderr}"
    );
    let digest: serde_json::Value = serde_json::from_slice(&allowed.stdout).unwrap();
    assert_eq!(digest["count"], 0, "{digest}");
}

/// `orbit decision show` on a `script_grant` request prints what an answer
/// consents to (script, digests, refusal, capabilities and the diff), and
/// `orbit decision answer <id> grant` writes the grant bound to that digest.
#[test]
fn decision_cli_shows_and_answers_a_script_grant_request() {
    if crate::isolated_test::run_in_child(
        "decision_cli::decision_cli_shows_and_answers_a_script_grant_request",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap()).to_path_buf();
    let repo = fixture.repo.clone();
    std::fs::create_dir_all(repo.join("tools")).unwrap();
    std::fs::write(repo.join("tools/report.sh"), "#!/bin/sh\necho '{}'\n").unwrap();
    // This fixture's orbit root sits outside the repo: the catalog reads the
    // root's manifests and a step snapshot the checkout's, so write both.
    for scripts in [
        workspace_root.join("resources/scripts"),
        repo.join(".orbit/resources/scripts"),
    ] {
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(
            scripts.join("report.yaml"),
            "schemaVersion: 1\nkind: Script\nmetadata:\n  name: report\nspec:\n  description: Fixture report.\n  entry: tools/report.sh\n",
        )
        .unwrap();
    }
    std::fs::write(
        repo.join("sweep.yaml"),
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: sweep\nspec:\n  state: enabled\n  kind: workflow\n  steps:\n    - id: run\n      target: script:report\n",
    )
    .unwrap();
    let runtime = || {
        let _authority = orbit_common::test_env::unset(
            orbit_common::test_env::INHERITED_AUTHORITY_ENV
                .iter()
                .copied(),
        );
        orbit_core::composition::from_roots(&fixture.root, &workspace_root).unwrap()
    };
    let refused = format!(
        "{:?}",
        orbit_core::app::run::run_job_v2_from_yaml(
            &runtime(),
            &repo.join("sweep.yaml"),
            serde_json::json!({})
        )
    );
    assert!(refused.contains("grant_missing"), "{refused}");

    let listed = fixture.json(&["decision", "list", "--json"]);
    let request = &listed["requests"][0];
    assert_eq!(request["gate"], "script_grant", "{listed}");
    let request_id = request["id"].as_str().unwrap().to_string();
    let digest = request["script_grant"]["digest"]
        .as_str()
        .unwrap()
        .to_string();

    let output = fixture
        .command(&["decision", "show", &request_id])
        .assert()
        .success();
    let plain = String::from_utf8_lossy(&output.get_output().stdout).to_string();
    for expected in [
        "script: report (entry tools/report.sh)".to_string(),
        format!("digest: {digest} (granted: none)"),
        "refusal: grant_missing".to_string(),
        "+echo '{}'".to_string(),
    ] {
        assert!(plain.contains(&expected), "want {expected:?}: {plain}");
    }

    if defer_confined_answer("decision_cli::decision_cli_shows_and_answers_a_script_grant_request")
    {
        return;
    }
    fixture
        .command(&["decision", "answer", &request_id, "grant", "--json"])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success();
    let grant = runtime()
        .stored()
        .verified_script_grant("report")
        .unwrap()
        .expect("the answer wrote the grant");
    assert_eq!(grant.digest, digest);
    assert_eq!(grant.provenance, "cli");
}

/// An envelope has no description/criteria. Checking a review request against
/// that envelope incorrectly supersedes its full-spec revision binding.
#[test]
fn attention_preserves_review_decisions_bound_to_nonempty_requirements() {
    if crate::isolated_test::run_in_child(
        "decision_cli::attention_preserves_review_decisions_bound_to_nonempty_requirements",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap());
    let (task_id, request_id) = {
        let _authority = orbit_common::test_env::unset(
            orbit_common::test_env::INHERITED_AUTHORITY_ENV
                .iter()
                .copied(),
        );
        let runtime = orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(&fixture.root, workspace_root).unwrap(),
            ActorIdentity::human("decision-fixture"),
        );
        let task = task::add_task(
            &runtime,
            TaskAddParams {
                title: "Review with requirements".into(),
                description: "The completed candidate still needs a human decision.".into(),
                acceptance_criteria: vec!["Keep the recorded requirements in the binding".into()],
                status: Some(TaskStatus::Review),
                ..Default::default()
            },
        )
        .unwrap();
        let request = DecisionRequest::new(
            task.id.clone(),
            DecisionGate::ReviewApproval,
            DecisionGate::ReviewApproval.approval_answers(),
            DecisionBinding::for_task(&task, None),
            "digest".into(),
            chrono::Utc::now(),
        );
        orbit_core::test_support::EngineHost::new(&runtime)
            .apply_task_automation_update(
                &task.id,
                TaskAutomationUpdate {
                    append_history: vec![request.history_entry("system")],
                    ..Default::default()
                },
            )
            .unwrap();
        (task.id, request.id)
    };
    let listed = fixture.json(&["decision", "list", "--json"]);
    assert!(
        listed["requests"]
            .as_array()
            .unwrap()
            .iter()
            .any(|request| request["id"] == request_id)
    );
    let output = fixture
        .command(&[
            "attention",
            "--kind",
            "decision_open",
            "--task",
            &task_id,
            "--json",
        ])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let attention: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(
        attention["counts"]["returned"], 1,
        "attention must check effective review decisions against the full requirements, as decision list does: {attention}"
    );
    assert_eq!(attention["items"][0]["refs"]["decision_id"], request_id);
    assert_eq!(attention["items"][0]["next"]["tool"], "orbit.decision");
    assert_eq!(attention["items"][0]["next"]["input"]["action"], "show");
}

/// A resident mandate task in `fixture`'s workspace, with no authority yet.
fn resident_mandate_fixture(fixture: &Fixture) -> String {
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap());
    let _authority = orbit_common::test_env::unset(
        orbit_common::test_env::INHERITED_AUTHORITY_ENV
            .iter()
            .copied(),
    );
    let runtime = orbit_core::runtime::with_actor(
        orbit_core::composition::from_roots(&fixture.root, workspace_root).unwrap(),
        ActorIdentity::human("decision-fixture"),
    );
    let id = task::add_task(
        &runtime,
        TaskAddParams {
            title: "[orchestration]: resident grant fixture".into(),
            tags: vec!["resident".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let mandate = serde_json::json!({
        "schema": "resident.mandate/v1",
        "goal": "Exercise the grant request path",
        "exit_criteria": ["The request is answered"],
        "deadline": "2099-01-01T00:00:00Z",
        "workspaces": [runtime.base().workspace_id().unwrap()],
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    task::update_task_as_human(
        &runtime,
        &id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                mandate.to_string(),
            )],
            ..Default::default()
        },
        "human:decision-fixture".into(),
    )
    .unwrap();
    id
}

/// The retired `config` and `auto_task` rights stay in the grant history,
/// leave the effective rights, and `orbit resident show` warns for each in
/// plain and JSON output.
#[test]
fn resident_show_warns_for_retired_rights_and_leaves_them_out_of_effect() {
    if crate::isolated_test::run_in_child(
        "decision_cli::resident_show_warns_for_retired_rights_and_leaves_them_out_of_effect",
    ) {
        return;
    }

    let fixture = Fixture::new();
    let task_id = resident_mandate_fixture(&fixture);
    fixture
        .command(&[
            "resident",
            "grant",
            &task_id,
            "--add",
            "merge",
            "--add",
            "config",
            "--add",
            "auto_task",
            "--json",
        ])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success();

    let shown = fixture.json(&["resident", "show", &task_id, "--json"]);
    assert_eq!(
        shown["effective_authority"]["rights"],
        serde_json::json!(["merge"]),
        "{shown}"
    );
    let held = shown["authority"]["rights"].to_string();
    assert!(
        held.contains("config") && held.contains("auto_task"),
        "{shown}"
    );
    let warnings = shown["warnings"].as_array().expect("warnings");
    assert_eq!(warnings.len(), 2, "{shown}");

    let plain = fixture
        .command(&["resident", "show", &task_id])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let plain = String::from_utf8(plain).unwrap();
    assert!(
        plain.contains("Effective authority: rights merge;"),
        "{plain}"
    );
    for right in ["config", "auto_task"] {
        assert!(
            plain.contains(&format!("Warning: the `{right}` right grants nothing")),
            "{plain}"
        );
    }
}

/// An unidentified CLI caller (no TTY, no agent declaration, no override) is
/// not refused on `orbit resident grant`: its widening raises the
/// `resident_authority` request the reference documents and changes no
/// authority, and the operator override still applies a widening at once.
#[test]
fn resident_grant_from_an_unidentified_cli_caller_raises_a_request() {
    if crate::isolated_test::run_in_child(
        "decision_cli::resident_grant_from_an_unidentified_cli_caller_raises_a_request",
    ) {
        return;
    }

    let fixture = Fixture::new();
    let task_id = resident_mandate_fixture(&fixture);

    let requested = fixture.json(&[
        "resident",
        "grant",
        &task_id,
        "--add",
        "merge",
        "--quote",
        "Merge reviewed release pull requests.",
        "--json",
    ]);
    assert_eq!(requested["outcome"], "requested", "{requested}");
    let held = |value: &serde_json::Value| value["authority"]["rights"].clone();
    assert_eq!(
        held(&requested),
        serde_json::json!([]),
        "a request grants nothing: {requested}"
    );
    let listed = fixture.json(&["decision", "list", "--gate", "resident_authority", "--json"]);
    assert!(
        listed.to_string().contains(&task_id),
        "the request is open for the human: {listed}"
    );

    // The operator override still widens at once.
    let granted = fixture
        .command(&["resident", "grant", &task_id, "--add", "merge", "--json"])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let granted: serde_json::Value = serde_json::from_slice(&granted).unwrap();
    assert_eq!(granted["outcome"], "granted", "{granted}");

    let recovered = fixture
        .command(&["resident", "grant", &task_id, "--add", "recover", "--json"])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let recovered: serde_json::Value = serde_json::from_slice(&recovered).unwrap();
    assert_eq!(held(&recovered), serde_json::json!(["merge", "recover"]));
    let narrowed = fixture.json(&[
        "resident", "grant", &task_id, "--remove", "recover", "--json",
    ]);
    assert_eq!(held(&narrowed), serde_json::json!(["merge"]));
}

/// A digest whose only content is a standing notice lists the notice with
/// its age in terminal output, and a disabled notice selection adds no
/// section: the human renderer keeps every record `--json` carries.
#[test]
fn decision_digest_cli_lists_standing_notices_in_terminal_output() {
    if crate::isolated_test::run_in_child(
        "decision_cli::decision_digest_cli_lists_standing_notices_in_terminal_output",
    ) {
        return;
    }

    let fixture = Fixture::new();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap());
    let config_path = workspace_root.join("config.toml");
    let base_config = std::fs::read_to_string(&config_path).unwrap_or_default();
    std::fs::write(
        &config_path,
        format!("{base_config}\n[decision_channel]\nenabled = true\n"),
    )
    .unwrap();

    let title = "Standing notice awaiting the operator";
    {
        let _authority = orbit_common::test_env::unset(
            orbit_common::test_env::INHERITED_AUTHORITY_ENV
                .iter()
                .copied(),
        );
        let runtime = orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(&fixture.root, workspace_root).unwrap(),
            ActorIdentity::human("decision-fixture"),
        );
        task::register_decision_channel(
            runtime.base(),
            "email",
            "human:operator",
            "decision-mail",
            vec![],
        )
        .unwrap();
        let caller = NoticeCaller {
            session: ToolSessionContext {
                effective_capabilities: [McpCapability::Agent].into(),
                ..Default::default()
            },
            orchestrator: Some("sol".into()),
            model: Some("codex".into()),
            ..Default::default()
        };
        let opened = chrono::Utc::now() - chrono::Duration::hours(3);
        with_notice_post_time(opened, || {
            post_notice(
                runtime.host(),
                &caller,
                NoticePostRequest {
                    kind: NoticeKind::Warn,
                    title: title.into(),
                    body: None,
                    scope: None,
                    dedupe_key: Some("digest-cli-standing".into()),
                    linked_task: None,
                    close_on_linked_done: Some(false),
                    evidence: Vec::new(),
                    hosts: Vec::new(),
                    expires_in_hours: None,
                    expires_at: None,
                },
            )
            .unwrap();
        });
    }

    let digest_json: serde_json::Value = serde_json::from_slice(
        &fixture
            .command(&["decision", "digest", "--channel", "email", "--json"])
            .env("ORBIT_OPERATOR", "1")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    let notices = digest_json["notices"].as_array().unwrap();
    assert_eq!(notices.len(), 1, "{digest_json}");
    let notice_id = notices[0]["id"].as_str().unwrap().to_string();

    let human = String::from_utf8(
        fixture
            .command(&["decision", "digest", "--channel", "email"])
            .env("ORBIT_OPERATOR", "1")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(human.contains("Standing notices (1)"), "{human}");
    assert!(human.contains(&notice_id), "{human}");
    assert!(human.contains(title), "{human}");
    assert!(human.contains("3h"), "the notice's age shows: {human}");

    std::fs::write(
        &config_path,
        format!("{base_config}\n[decision_channel]\nenabled = false\n"),
    )
    .unwrap();
    let human = String::from_utf8(
        fixture
            .command(&["decision", "digest", "--channel", "email"])
            .env("ORBIT_OPERATOR", "1")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(
        !human.contains("Standing notices"),
        "a disabled channel shows no notice section: {human}"
    );
}

/// `orbit decision show` on a `script` act renders the output file caps the
/// operator is asked to grant: the `requested:` line of a missing grant and
/// the `capabilities:` line once granted both name `output_max_files` and
/// `output_max_file_bytes` [ORB-35672].
#[test]
fn decision_cli_shows_script_act_output_caps() {
    if crate::isolated_test::run_in_child("decision_cli::decision_cli_shows_script_act_output_caps")
    {
        return;
    }
    let fixture = Fixture::new();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap()).to_path_buf();
    let repo = fixture.repo.clone();
    std::fs::create_dir_all(repo.join("tools")).unwrap();
    std::fs::write(repo.join("tools/report.sh"), "#!/bin/sh\necho '{}'\n").unwrap();
    // This fixture's orbit root sits outside the repo: the catalog reads the
    // root's manifests and a step snapshot the checkout's, so write both.
    for scripts in [
        workspace_root.join("resources/scripts"),
        repo.join(".orbit/resources/scripts"),
    ] {
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(
            scripts.join("report.yaml"),
            "schemaVersion: 1\nkind: Script\nmetadata:\n  name: report\nspec:\n  description: Fixture report.\n  entry: tools/report.sh\n  files:\n    outputs:\n      max_files: 3\n      max_file_bytes: 2048\n",
        )
        .unwrap();
    }
    let store_request = |grant_and_run| {
        let _authority = orbit_common::test_env::unset(
            orbit_common::test_env::INHERITED_AUTHORITY_ENV
                .iter()
                .copied(),
        );
        let runtime = orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(&fixture.root, &workspace_root).unwrap(),
            ActorIdentity::human("decision-fixture"),
        );
        let holder = task::add_task(
            &runtime,
            TaskAddParams {
                title: "Run the capped report".into(),
                description: "script act output caps fixture".into(),
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .unwrap();
        let digest = runtime
            .stored()
            .script_status("report")
            .unwrap()
            .unwrap()
            .asset
            .unwrap()
            .digest;
        let task_record = task::get_task(runtime.stored(), &holder.id).unwrap();
        let mut approve = DecisionAnswer::plain("1", "Run it", "The script runs once.");
        approve.acts.push(DecisionAct::Script(ScriptAct {
            script: "report".into(),
            input: serde_json::json!({}),
            reason: "Check the capped outputs.".into(),
            script_digest: digest,
            grant_and_run,
            digest: "script-act-output-caps".into(),
        }));
        let request = DecisionRequest::new(
            holder.id.to_string(),
            DecisionGate::ActRequest,
            vec![
                approve,
                DecisionAnswer::plain("2", "Leave it", "Nothing runs."),
            ],
            DecisionBinding::for_task(&task_record, None),
            "agent_request".into(),
            chrono::Utc::now(),
        )
        .with_summary("Run the capped report?".into(), Some("1".into()))
        .with_topic_and_filer(None, "codex".into());
        let request_id = request.id.clone();
        orbit_core::test_support::EngineHost::new(&runtime)
            .apply_task_automation_update(
                &holder.id,
                TaskAutomationUpdate {
                    append_history: vec![request.history_entry("codex")],
                    ..Default::default()
                },
            )
            .unwrap();
        request_id
    };

    // A missing grant offers "Grant and run": the requested caps show.
    let request_id = store_request(true);
    let output = fixture
        .command(&["decision", "show", &request_id])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let plain = String::from_utf8(output).unwrap();
    for expected in ["requested:", "≤3 outputs", "≤2048 B/output"] {
        assert!(plain.contains(expected), "want {expected:?}: {plain}");
    }

    // A fresh request after the grant shows the granted capabilities.
    {
        let _authority = orbit_common::test_env::unset(
            orbit_common::test_env::INHERITED_AUTHORITY_ENV
                .iter()
                .copied(),
        );
        let runtime = orbit_core::composition::from_roots(&fixture.root, &workspace_root).unwrap();
        runtime
            .stored()
            .grant_script(
                "report",
                &ScriptGrantOptions {
                    output_max_files: Some(3),
                    output_max_file_bytes: Some(2048),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    let granted_request = store_request(false);
    let output = fixture
        .command(&["decision", "show", &granted_request])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let plain = String::from_utf8(output).unwrap();
    for expected in ["capabilities:", "≤3 outputs", "≤2048 B/output"] {
        assert!(plain.contains(expected), "want {expected:?}: {plain}");
    }
}

/// A stale script warns before the press and leaves the request open.
#[test]
fn decision_cli_warns_stale_script_refuses_press_and_keeps_request_open() {
    if crate::isolated_test::run_in_child(
        "decision_cli::decision_cli_warns_stale_script_refuses_press_and_keeps_request_open",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap()).to_path_buf();
    // The holder must pass human-crew admission before the script is checked.
    let config_path = workspace_root.join("config.toml");
    let mut config = std::fs::read_to_string(&config_path).unwrap_or_default();
    config.push_str("\n[crews.dk]\nkind = \"human\"\n");
    std::fs::write(config_path, config).unwrap();
    let repo = fixture.repo.clone();
    std::fs::create_dir_all(repo.join("tools")).unwrap();
    std::fs::write(repo.join("tools/report.sh"), "#!/bin/sh\necho '{}'\n").unwrap();
    for scripts in [
        workspace_root.join("resources/scripts"),
        repo.join(".orbit/resources/scripts"),
    ] {
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(
            scripts.join("report.yaml"),
            "schemaVersion: 1\nkind: Script\nmetadata:\n  name: report\nspec:\n  description: Fixture report.\n  entry: tools/report.sh\n",
        )
        .unwrap();
    }
    let request_id = {
        let _authority = orbit_common::test_env::unset(
            orbit_common::test_env::INHERITED_AUTHORITY_ENV
                .iter()
                .copied(),
        );
        let runtime = orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(&fixture.root, &workspace_root).unwrap(),
            ActorIdentity::human("decision-fixture"),
        );
        runtime
            .stored()
            .grant_script("report", &ScriptGrantOptions::default())
            .unwrap();
        let holder = task::add_task(
            &runtime,
            TaskAddParams {
                title: "Run the stale script".into(),
                crew: Some("dk".into()),
                description: "stale script warning fixture".into(),
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .unwrap();
        let digest = runtime
            .stored()
            .script_status("report")
            .unwrap()
            .unwrap()
            .asset
            .unwrap()
            .digest;
        let task_record = task::get_task(runtime.stored(), &holder.id).unwrap();
        let mut approve = DecisionAnswer::plain("1", "Run it", "The script runs once.");
        approve.acts.push(DecisionAct::Script(ScriptAct {
            script: "report".into(),
            input: serde_json::json!({}),
            reason: "Check stale script warning.".into(),
            script_digest: digest,
            grant_and_run: false,
            digest: "stale-script-warning".into(),
        }));
        let request = DecisionRequest::new(
            holder.id.to_string(),
            DecisionGate::ActRequest,
            vec![
                approve,
                DecisionAnswer::plain("2", "Leave it", "Nothing runs."),
            ],
            DecisionBinding::for_task(&task_record, None),
            "agent_request".into(),
            chrono::Utc::now(),
        )
        .with_summary("Run the stale script?".into(), Some("1".into()))
        .with_topic_and_filer(None, "codex".into());
        let request_id = request.id.clone();
        orbit_core::test_support::EngineHost::new(&runtime)
            .apply_task_automation_update(
                &holder.id,
                TaskAutomationUpdate {
                    append_history: vec![request.history_entry("codex")],
                    ..Default::default()
                },
            )
            .unwrap();
        request_id
    };

    std::fs::write(
        repo.join("tools/report.sh"),
        "#!/bin/sh\necho '{\"v\":2}'\n",
    )
    .unwrap();
    let plain = String::from_utf8(
        fixture
            .command(&["decision", "show", &request_id])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(
        plain.contains(concat!(
            "Changed since the act was raised. ",
            "Approving is refused: nothing runs and the request stays open."
        )),
        "expected immediate refusal warning: {plain}"
    );
    assert!(!plain.contains("grant_stale"), "{plain}");

    if defer_confined_answer(
        "decision_cli::decision_cli_warns_stale_script_refuses_press_and_keeps_request_open",
    ) {
        return;
    }
    let output = fixture
        .command(&["decision", "answer", &request_id, "1", "--json"])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .failure()
        .get_output()
        .clone();
    let stderr = std::str::from_utf8(&output.stderr).expect("stderr is UTF-8");
    let refusal_start = stderr
        .rfind("\n{")
        .map(|start| start + 1)
        .or_else(|| stderr.starts_with('{').then_some(0))
        .expect("stderr contains the JSON error after any debug logs");
    let payload: serde_json::Value =
        serde_json::from_str(&stderr[refusal_start..]).expect("stderr ends with the JSON error");
    assert_eq!(payload["code"], "request_superseded", "{payload}");
    assert!(
        payload["error"]
            .as_str()
            .unwrap()
            .contains("the script changed since it was asked"),
        "{payload}"
    );
    let shown = fixture.json(&["decision", "show", &request_id, "--json"]);
    assert_eq!(shown["state"], "open", "{shown}");
}
