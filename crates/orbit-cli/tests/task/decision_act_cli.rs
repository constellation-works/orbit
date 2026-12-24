//! A decision request whose option carries acts, over the real command
//! line: what `orbit decision show` tells the approver, and who may approve.

use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::context::ActorIdentity;
use orbit_core::test_support::EngineHost;
use orbit_core::test_support::fixture_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_types::task::TaskStatus;
use orbit_types::task::{ACT_COUNCIL_ACTOR, ACT_COUNCIL_BALLOT_EVENT, ACT_COUNCIL_SEATED_EVENT};
use std::path::Path;

use crate::confined_answer::defer_confined_answer;
use crate::isolated_cli_fixture::Fixture;

const LABEL: &str = "Keep the design";

/// A fixture with a human crew, one task to act on, and an open request
/// whose recommended option rejects that task. Returns the holder, target and
/// request.
fn raised_act_request(fixture: &Fixture) -> (String, String, String) {
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap());
    let config_path = workspace_root.join("config.toml");
    let mut config = std::fs::read_to_string(&config_path).unwrap_or_default();
    if !config.contains("[crews.dk]") {
        config.push_str("\n[crews.dk]\nkind = \"human\"\n");
        std::fs::write(&config_path, config).unwrap();
    }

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
    (holder, target, raised["id"].as_str().unwrap().to_string())
}

/// Append council history so `decision show` reads it through the public card
/// path used after the council workflow runs.
fn record_council(fixture: &Fixture, holder: &str, request_id: &str, shadow: bool, handoff: bool) {
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap());
    let _authority = orbit_common::test_env::unset(
        orbit_common::test_env::INHERITED_AUTHORITY_ENV
            .iter()
            .copied(),
    );
    let runtime = orbit_core::composition::from_roots(&fixture.root, workspace_root).unwrap();
    let opened_at = chrono::Utc::now();
    let run_id = "decision-act-cli-test-council";
    let record = serde_json::json!({
        "request_id": request_id,
        "run_id": run_id,
        "answer_id": "1",
        "approval": "single",
        "shadow": shadow,
        "table_revision": "decision-act-cli-test",
        "members": [{
            "member": "member-1",
            "crew": "gem",
            "provider": "gemini",
            "model": "gemini-test",
            "same_family": false,
        }],
        "sat_out": [],
        "panel": {
            "seats": ["member-1"],
            "required": 1,
            "opened_at": opened_at,
            "ballots": [],
            "tally": {},
        },
        "state": "open",
        "to_operator": null,
    });
    let mut history = vec![
        orbit_types::task::TaskHistoryEntry::new(
            opened_at,
            ACT_COUNCIL_ACTOR,
            ACT_COUNCIL_SEATED_EVENT,
        )
        .with_note(Some(record.to_string()))
        .with_operation_id(Some(request_id.to_string())),
    ];
    if handoff {
        let ballot = serde_json::json!({
            "run_id": run_id,
            "request_id": request_id,
            "reader": "member-1",
            "answer_id": "pass_up",
            "checked": [],
            "at": opened_at,
        });
        history.push(
            orbit_types::task::TaskHistoryEntry::new(
                opened_at + chrono::Duration::seconds(1),
                ACT_COUNCIL_ACTOR,
                ACT_COUNCIL_BALLOT_EVENT,
            )
            .with_note(Some(ballot.to_string())),
        );
    }
    EngineHost::new(&runtime)
        .apply_task_automation_update(
            holder,
            TaskAutomationUpdate {
                append_history: history,
                ..Default::default()
            },
        )
        .unwrap();
}

#[test]
fn an_agent_caller_cannot_approve_an_act_request() {
    if crate::isolated_test::run_in_child(
        "decision_act_cli::an_agent_caller_cannot_approve_an_act_request",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let (_holder, target, request_id) = raised_act_request(&fixture);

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
    let (_holder, target, request_id) = raised_act_request(&fixture);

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
        "approval: operator — ".to_string(),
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

#[test]
fn decision_show_uses_shadow_copy_and_only_exposes_on_mode_tallies_after_handoff() {
    if crate::isolated_test::run_in_child(
        "decision_act_cli::decision_show_uses_shadow_copy_and_only_exposes_on_mode_tallies_after_handoff",
    ) {
        return;
    }
    let fixture = Fixture::new();

    let (shadow_holder, _shadow_target, shadow_request) = raised_act_request(&fixture);
    record_council(&fixture, &shadow_holder, &shadow_request, true, true);
    let shadow_card = String::from_utf8(
        fixture
            .command(&["decision", "show", &shadow_request])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(shadow_card.contains("handed to the operator: a member passed it up"));
    assert!(shadow_card.contains("tally: sealed until the operator answers"));
    assert!(!shadow_card.contains("hands the request to you"));

    let (open_holder, _open_target, open_request) = raised_act_request(&fixture);
    record_council(&fixture, &open_holder, &open_request, false, false);
    let open_card = String::from_utf8(
        fixture
            .command(&["decision", "show", &open_request])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(
        open_card
            .contains("tally: sealed until the council hands the request to you or you answer")
    );

    let (on_holder, _on_target, on_request) = raised_act_request(&fixture);
    record_council(&fixture, &on_holder, &on_request, false, true);
    let on_card = String::from_utf8(
        fixture
            .command(&["decision", "show", &on_request])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(on_card.contains("tally: pass_up 1"));
    assert!(!on_card.contains("tally: sealed"));
}

#[test]
fn host_raise_requires_acts_host_workspace_and_one_press_runs_act_and_completes_holder() {
    if crate::isolated_test::run_in_child(
        "decision_act_cli::host_raise_requires_acts_host_workspace_and_one_press_runs_act_and_completes_holder",
    ) {
        return;
    }
    let fixture = Fixture::new_with_workspace_args(&[], false);
    let no_root = Path::new("");
    fixture
        .command_at_root(
            no_root,
            &[
                "init",
                "--non-interactive",
                "--machine-name",
                "act-host",
                "--task-prefix",
                "ACT",
            ],
        )
        .assert()
        .success();
    fixture
        .command_at_root(
            no_root,
            &["workspace", "init", "--name", "host-ws", "--force"],
        )
        .assert()
        .success();

    let shown_bytes = fixture
        .command_at_root(no_root, &["workspace", "show", "--format", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let shown: serde_json::Value = serde_json::from_slice(&shown_bytes).unwrap();
    let workspace_id = shown["workspace"]["id"].as_str().unwrap().to_string();
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap()).to_path_buf();

    let global_orbit = fixture.home.join(".orbit");
    crate::fixture_crew::configure_sol(&global_orbit);
    let global_config = global_orbit.join("config.toml");
    let mut global_body = std::fs::read_to_string(&global_config).unwrap_or_default();
    global_body.push_str("\n[crews.dk]\nkind = \"human\"\n");
    std::fs::write(&global_config, global_body).unwrap();

    // `[acts]` in a workspace config file is refused.
    let workspace_config = workspace_root.join("config.toml");
    let previous_ws_config = std::fs::read_to_string(&workspace_config).unwrap_or_default();
    std::fs::write(
        &workspace_config,
        format!("{previous_ws_config}\n[acts]\nhost_workspace = \"{workspace_id}\"\n"),
    )
    .unwrap();
    let ws_acts_refused = fixture
        .command_at_root(no_root, &["config", "show"])
        .assert()
        .failure();
    let ws_acts_stderr = String::from_utf8_lossy(&ws_acts_refused.get_output().stderr).to_string();
    assert!(ws_acts_stderr.contains("[acts]"), "{ws_acts_stderr}");
    std::fs::write(&workspace_config, previous_ws_config).unwrap();

    // Outside any workspace (or when `--host` names this host with no workspace and no task),
    // raising an act without `acts.host_workspace` is refused, naming the key.
    let outside_dir = tempfile::tempdir_in(orbit_common::test_env::unenclosed_temp_dir()).unwrap();
    let raise_payload = serde_json::json!({
        "action": "raise",
        "model": "claude",
        "question": "Post a host maintenance notice?",
        "options": [{
            "label": "Post the notice",
            "consequence": "An info notice is posted.",
            "acts": [{
                "kind": "orbit",
                "tool": "orbit.notice.post",
                "input": {
                    "kind": "info",
                    "title": "Scheduled host maintenance",
                    "expires_in_hours": 1
                },
                "reason": "Inform agents on this host."
            }]
        }]
    })
    .to_string();

    let missing_key = fixture
        .command_at_root(
            no_root,
            &["tool", "run", "orbit.decision", "--input", &raise_payload],
        )
        .current_dir(outside_dir.path())
        .assert()
        .failure();
    let missing_stderr = String::from_utf8_lossy(&missing_key.get_output().stderr).to_string();
    assert!(
        missing_stderr.contains("acts.host_workspace"),
        "{missing_stderr}"
    );

    // Configure `acts.host_workspace` in the global config, then raise from outside any workspace
    // with no task and a single option.
    fixture
        .command_at_root(
            no_root,
            &[
                "config",
                "set",
                "--global",
                "acts.host_workspace",
                &workspace_id,
            ],
        )
        .assert()
        .success();

    let raised_out = fixture
        .command_at_root(
            no_root,
            &[
                "tool",
                "run",
                "orbit.decision",
                "--input",
                &raise_payload,
                "--json",
            ],
        )
        .current_dir(outside_dir.path())
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let raised: serde_json::Value = serde_json::from_slice(&raised_out).unwrap();
    let result = if raised.get("result").is_some() {
        &raised["result"]
    } else {
        &raised
    };
    assert_eq!(result["gate"], "act_request", "{raised}");
    assert_eq!(result["answers"].as_array().unwrap().len(), 2, "{raised}");
    assert_eq!(result["answers"][1]["label"], "Leave it", "{raised}");
    let request_id = result["id"].as_str().unwrap().to_string();
    let holder_id = result["task_id"].as_str().unwrap().to_string();

    let holder_bytes = fixture
        .command_at_root(no_root, &["task", "show", &holder_id, "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let holder: serde_json::Value = serde_json::from_slice(&holder_bytes).unwrap();
    assert_eq!(holder["status"], "backlog", "{holder}");
    assert!(
        holder["tags"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tag| tag == "act-request"),
        "{holder}"
    );

    if defer_confined_answer(
        "decision_act_cli::host_raise_requires_acts_host_workspace_and_one_press_runs_act_and_completes_holder",
    ) {
        return;
    }
    // One operator press runs the act and completes the auto-filed holder.
    fixture
        .command_at_root(no_root, &["decision", "answer", &request_id, "1", "--json"])
        .env_remove("ORBIT_AGENT_NAME")
        .env_remove("ORBIT_AGENT_MODEL")
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success();

    let completed_bytes = fixture
        .command_at_root(no_root, &["task", "show", &holder_id, "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let completed_holder: serde_json::Value = serde_json::from_slice(&completed_bytes).unwrap();
    assert_eq!(completed_holder["status"], "done", "{completed_holder}");
    let notices_bytes = fixture
        .command_at_root(no_root, &["notice", "list", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let notices: serde_json::Value = serde_json::from_slice(&notices_bytes).unwrap();
    assert!(
        notices.to_string().contains("Scheduled host maintenance"),
        "{notices}"
    );
}

#[test]
fn orbit_attention_lists_open_act_requests_as_act_open_and_drops_them_once_answered() {
    if crate::isolated_test::run_in_child(
        "decision_act_cli::orbit_attention_lists_open_act_requests_as_act_open_and_drops_them_once_answered",
    ) {
        return;
    }

    let fixture = Fixture::new();
    let (_holder, _target, request_id) = raised_act_request(&fixture);

    // Default `orbit attention` lists the open act request as `act_open` with its request id.
    let attention_bytes = fixture
        .command(&["attention", "--json"])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let attention: serde_json::Value = serde_json::from_slice(&attention_bytes).unwrap();
    let act_items: Vec<&serde_json::Value> = attention["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "act_open")
        .collect();
    assert_eq!(act_items.len(), 1, "{attention}");
    let item = act_items[0];
    assert_eq!(item["refs"]["decision_id"], request_id, "{item}");
    assert_eq!(item["detail"]["gate"], "act_request", "{item}");
    assert_eq!(item["detail"]["act_count"], 1, "{item}");
    assert_eq!(item["severity"], "high", "{item}");
    assert_eq!(item["next"]["tool"], "orbit.decision", "{item}");
    assert_eq!(item["next"]["input"]["action"], "show", "{item}");
    assert_eq!(item["next"]["input"]["id"], request_id, "{item}");
    assert!(
        item["next"]["command"]
            .as_str()
            .unwrap()
            .contains(&format!("decision show {request_id}")),
        "{item}"
    );

    // Never duplicated as `decision_open`.
    let decisions_bytes = fixture
        .command(&["attention", "--kind", "decision_open", "--json"])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let decisions: serde_json::Value = serde_json::from_slice(&decisions_bytes).unwrap();
    assert_eq!(decisions["counts"]["returned"], 0, "{decisions}");

    // Human table output surfaces `act_open` and the request id directly.
    let human = String::from_utf8(
        fixture
            .command(&["attention", "--kind", "act_open"])
            .env("ORBIT_OPERATOR", "1")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(human.contains("act_open"), "{human}");
    assert!(human.contains(&request_id), "{human}");

    if defer_confined_answer(
        "decision_act_cli::orbit_attention_lists_open_act_requests_as_act_open_and_drops_them_once_answered",
    ) {
        return;
    }
    // Answering drops the `act_open` item at once.
    fixture
        .command(&["decision", "answer", &request_id, "1", "--json"])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success();

    let after_bytes = fixture
        .command(&["attention", "--kind", "act_open", "--json"])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let after: serde_json::Value = serde_json::from_slice(&after_bytes).unwrap();
    assert_eq!(after["counts"]["returned"], 0, "{after}");
}
