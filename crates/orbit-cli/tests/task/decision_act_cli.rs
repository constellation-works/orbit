//! A decision request whose option carries acts, over the real command
//! line: what `orbit decision show` tells the approver, and who may approve.

use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::context::ActorIdentity;
use orbit_types::task::TaskStatus;
use std::path::Path;

use crate::isolated_cli_fixture::Fixture;

const LABEL: &str = "Keep the design";

/// A fixture with a human crew, one task to act on, and an open request
/// whose recommended option rejects that task. Returns the target and the
/// request.
fn raised_act_request(fixture: &Fixture) -> (String, String) {
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap());
    let config_path = workspace_root.join("config.toml");
    let mut config = std::fs::read_to_string(&config_path).unwrap_or_default();
    config.push_str("\n[crews.dk]\nkind = \"human\"\n");
    std::fs::write(&config_path, config).unwrap();

    let (holder, target) = {
        let _authority = orbit_common::test_env::unset(
            orbit_common::test_env::INHERITED_AUTHORITY_ENV
                .iter()
                .copied(),
        );
        let runtime = orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(&fixture.root, workspace_root).unwrap(),
            ActorIdentity::human("decision-fixture"),
        );
        let add = |title: &str, crew: Option<&str>| {
            task::add_task(
                &runtime,
                TaskAddParams {
                    title: title.into(),
                    crew: crew.map(str::to_string),
                    status: Some(TaskStatus::Backlog),
                    ..Default::default()
                },
            )
            .unwrap()
            .id
            .to_string()
        };
        (
            add("Withdraw the design", Some("dk")),
            add("Design part one", None),
        )
    };
    let input = serde_json::json!({
        "action": "raise",
        "model": "codex",
        "task_id": holder,
        "question": "Withdraw the design?",
        "options": [
            {"label": LABEL, "consequence": "Nothing is lost.", "recommended": true, "acts": [
                {"kind": "orbit", "tool": "orbit.task.update",
                 "input": {"id": target, "status": "rejected", "note": "Withdrawn after review"},
                 "reason": "The expectations proposal replaced it."},
            ]},
            {"label": "Leave it", "consequence": "The task stays queued."},
        ],
    })
    .to_string();
    let raised = fixture.json(&["tool", "run", "orbit.decision", "--input", &input]);
    assert_eq!(raised["gate"], "act_request", "{raised}");
    (target, raised["id"].as_str().unwrap().to_string())
}

#[test]
fn an_agent_caller_cannot_approve_an_act_request() {
    if crate::isolated_test::run_in_child(
        "decision_act_cli::an_agent_caller_cannot_approve_an_act_request",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let (target, request_id) = raised_act_request(&fixture);

    let refused = fixture
        .command(&["decision", "answer", &request_id, "1", "--json"])
        .env("ORBIT_AGENT_NAME", "codex")
        .env("ORBIT_AGENT_MODEL", "gpt-6.1-sol")
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr).to_string();
    assert!(stderr.contains("operator"), "{stderr}");
    let request = fixture.json(&["decision", "show", &request_id, "--json"]);
    assert_eq!(request["state"], "open", "{request}");
    assert!(request["resolution"].is_null(), "{request}");
    let task = fixture.json(&["task", "show", &target, "--json"]);
    assert_eq!(task["status"], "backlog", "{task}");
}

#[test]
fn the_card_shows_orbits_account_of_the_call_before_the_raisers_words() {
    if crate::isolated_test::run_in_child(
        "decision_act_cli::the_card_shows_orbits_account_of_the_call_before_the_raisers_words",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let (target, request_id) = raised_act_request(&fixture);

    let output = fixture
        .command(&["decision", "show", &request_id])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let card = String::from_utf8(output).unwrap();
    // Orbit's account, in the order the approver reads it, then the raiser's.
    let parts = [
        "tool: orbit.task.update".to_string(),
        "command: orbit task update".to_string(),
        format!("id: \"{target}\""),
        "status: \"rejected\"".to_string(),
        "note: \"Withdrawn after review\"".to_string(),
        "the tool: writes · destructive: no · idempotent: no · open world: no · \
         operator-only: no · plugin: no"
            .to_string(),
        "targets, read now:".to_string(),
        format!("{target} (backlog): Design part one"),
        format!("preview: Rejects {target}"),
        "dry run: would be admitted".to_string(),
        "The raiser's words (raised by codex). Orbit did not write or check these:".to_string(),
        format!("label: {LABEL}"),
        "consequence: Nothing is lost.".to_string(),
        "reason for call 1: The expectations proposal replaced it.".to_string(),
    ];
    let mut from = 0;
    for part in &parts {
        let at = card[from..]
            .find(part.as_str())
            .unwrap_or_else(|| panic!("`{part}` is missing or out of order in:\n{card}"));
        from += at + part.len();
    }
    // The raiser's words appear nowhere above their heading.
    let heading = card.find("The raiser's words").unwrap();
    for words in [LABEL, "Nothing is lost.", "The expectations proposal"] {
        assert!(!card[..heading].contains(words), "`{words}` in:\n{card}");
    }
}
