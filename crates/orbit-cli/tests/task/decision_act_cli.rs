//! A decision request whose option carries acts, over the real command
//! line: what `orbit decision show` tells the approver, and who may approve.

use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::context::ActorIdentity;
use orbit_core::test_support::EngineHost;
use orbit_core::test_support::fixture_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_types::task::{
    ACT_COUNCIL_ACTOR, ACT_COUNCIL_BALLOT_EVENT, ACT_COUNCIL_SEATED_EVENT, ExternalRef, TaskStatus,
};
use std::path::Path;

use crate::confined_answer::defer_confined_answer;
use crate::isolated_cli_fixture::Fixture;

const LABEL: &str = "Keep the design";

/// Every control/formatting class that must never reach a terminal raw on
/// `orbit decision show`: ESC CSI, OSC + BEL, DEL, C1 CSI, bidi RLO, and ZWSP.
const TERMINAL_ATTACK_PAYLOAD: &str =
    "prefix\x1b[1A\x1b[2K\x1b]0;spoof\x07\x7f\u{009b}2K\u{202e}ekaf\u{200b}suffix";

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
    let shown = fixture.json(&["decision", "show", &request_id, "--json"]);
    let digest = shown["answers"][0]["acts"][0]["digest"].as_str().unwrap();
    let parts = [
        "Reject this task?".to_string(),
        "Asked by codex, as claimed".to_string(),
        format!("What happens: Rejects {target}"),
        format!("Task: {target} (backlog) Design part one"),
        "Undo: Orbit cannot say whether this can be undone.".to_string(),
        "Why: “The expectations proposal replaced it.”".to_string(),
        "Recorded as:".to_string(),
        format!("  Reject task: “{LABEL}” “Nothing is lost.”"),
        "  Don’t reject: “Leave it” “The task stays queued.”".to_string(),
        "  Quoted words are codex’s, as claimed, not checked by Orbit".to_string(),
        "Exact call and instructions".to_string(),
        "tool: orbit.task.update".to_string(),
        "command: orbit task update".to_string(),
        format!("id: \"{target}\""),
        "status: \"rejected\"".to_string(),
        "note: \"Withdrawn after review\"".to_string(),
        format!("digest: {digest}"),
        "the tool: writes · destructive: no · idempotent: no · open world: no · \
         operator-only: no · plugin: no"
            .to_string(),
        "targets, read now:".to_string(),
        format!("{target} (backlog): Design part one"),
        format!("preview: Rejects {target}"),
        "dry run: would be admitted".to_string(),
        "approval: operator — ".to_string(),
        concat!(
            "The raiser's words (raised by codex, as claimed). ",
            "Orbit did not write or check these:",
        )
        .to_string(),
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
    // One attribution line covers both Why and Recorded as; Orbit's own exact
    // call section stays free of the raiser's prose.
    let detail = card.find("Exact call and instructions").unwrap();
    let heading = card.find("The raiser's words").unwrap();
    assert_eq!(
        card[..detail]
            .matches("Quoted words are codex’s, as claimed, not checked by Orbit")
            .count(),
        1,
        "expected one attribution line above the fold in:\n{card}"
    );
    for words in [LABEL, "Nothing is lost.", "The expectations proposal"] {
        assert!(
            !card[detail..heading].contains(words),
            "`{words}` in:\n{card}"
        );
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

    // `[decision]` in a workspace config file is refused.
    let workspace_config = workspace_root.join("config.toml");
    let previous_ws_config = std::fs::read_to_string(&workspace_config).unwrap_or_default();
    std::fs::write(
        &workspace_config,
        format!("{previous_ws_config}\n[decision]\nhost_workspace = \"{workspace_id}\"\n"),
    )
    .unwrap();
    let ws_decision_refused = fixture
        .command_at_root(no_root, &["config", "show"])
        .assert()
        .failure();
    let ws_decision_stderr =
        String::from_utf8_lossy(&ws_decision_refused.get_output().stderr).to_string();
    assert!(
        ws_decision_stderr.contains("[decision]"),
        "{ws_decision_stderr}"
    );
    std::fs::write(&workspace_config, previous_ws_config).unwrap();

    // Outside any workspace (or when `--host` names this host with no workspace and no task),
    // raising an act without `decision.host_workspace` is refused, naming the key.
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
        missing_stderr.contains("decision.host_workspace"),
        "{missing_stderr}"
    );

    // Configure `decision.host_workspace` in the global config, then raise
    // from outside any workspace with no task and a single option.
    fixture
        .command_at_root(
            no_root,
            &[
                "config",
                "set",
                "--global",
                "decision.host_workspace",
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
    let (_holder, target, request_id) = raised_act_request(&fixture);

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
    assert_eq!(item["detail"]["question"], "Reject this task?", "{item}");
    assert_eq!(item["detail"]["target_task"]["id"], target, "{item}");
    assert_eq!(
        item["detail"]["target_task"]["title"], "Design part one",
        "{item}"
    );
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

    // A `resume_delivery` act whose `run_id` is not the task's newest
    // publication must not guess a pull request number from `github_pr_number`.
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap());
    let published = {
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
                title: "Published task".into(),
                status: Some(TaskStatus::Review),
                external_refs: vec![ExternalRef::github_pr("94").unwrap()],
                ..Default::default()
            },
        )
        .unwrap()
        .id
        .to_string()
    };
    let repair_raise = serde_json::json!({
        "action": "raise",
        "model": "codex",
        "question": "Repair old run?",
        "options": [
            {
                "label": "Start repair",
                "consequence": "Starts repair on the older run.",
                "acts": [
                    {
                        "kind": "orbit",
                        "tool": "orbit.task.recover",
                        "input": {
                            "action": "resume_delivery",
                            "id": published,
                            "run_id": "jrun-older",
                            "diagnosis": "Recheck the changes.",
                        },
                        "reason": "The older run stopped.",
                    }
                ]
            }
        ],
    })
    .to_string();
    let repair_raised = fixture.json(&["tool", "run", "orbit.decision", "--input", &repair_raise]);
    let repair_id = repair_raised["id"].as_str().unwrap().to_string();
    let repair_bytes = fixture
        .command(&["attention", "--kind", "act_open", "--json"])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let repair_attention: serde_json::Value = serde_json::from_slice(&repair_bytes).unwrap();
    let repair_items = repair_attention["items"].as_array().unwrap();
    assert_eq!(repair_items.len(), 1, "{repair_attention}");
    assert_eq!(repair_items[0]["refs"]["decision_id"], repair_id);
    assert_eq!(repair_items[0]["detail"]["question"], "Start a repair?");
    assert_eq!(repair_items[0]["detail"]["target_task"]["id"], published);
    assert_eq!(
        repair_items[0]["detail"]["target_task"]["title"],
        "Published task"
    );
}

fn assert_card_terminal_safe(card: &str) {
    assert!(
        !card.as_bytes().contains(&0x1b),
        "raw ESC byte leaked into card:\n{card:?}"
    );
    assert!(
        !card.as_bytes().contains(&0x7f),
        "raw DEL byte leaked into card:\n{card:?}"
    );
    for ch in card.chars() {
        if matches!(ch, '\n' | '\t') {
            continue;
        }
        assert!(
            !orbit_types::plugin::is_unsafe_terminal_char(ch),
            "raw unsafe terminal char U+{:04X} leaked into card:\n{card:?}",
            u32::from(ch)
        );
    }
}

#[test]
fn decision_show_escapes_terminal_control_and_raise_refuses_unsafe_one_line_fields() {
    if crate::isolated_test::run_in_child(
        "decision_act_cli::decision_show_escapes_terminal_control_and_raise_refuses_unsafe_one_line_fields",
    ) {
        return;
    }
    use orbit_types::task::{
        DECISION_ANSWERED_EVENT, DecisionAct, DecisionAnswer, DecisionBinding, DecisionGate,
        DecisionRequest, DecisionResolution, OrbitAct, ScriptAct, TaskHistoryEntry,
    };

    let fixture = Fixture::new();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap()).to_path_buf();
    let config_path = workspace_root.join("config.toml");
    let mut config = std::fs::read_to_string(&config_path).unwrap_or_default();
    if !config.contains("[crews.dk]") {
        config.push_str("\n[crews.dk]\nkind = \"human\"\n");
        std::fs::write(&config_path, config).unwrap();
    }

    let open_runtime = || {
        let _authority = orbit_common::test_env::unset(
            orbit_common::test_env::INHERITED_AUTHORITY_ENV
                .iter()
                .copied(),
        );
        orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(&fixture.root, &workspace_root).unwrap(),
            ActorIdentity::human("decision-fixture"),
        )
    };

    let add_task = |title: &str, crew: Option<&str>| {
        let runtime = open_runtime();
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

    let holder = add_task("Holder for raise checks", Some("dk"));
    let target_title = format!("Design {TERMINAL_ATTACK_PAYLOAD}");
    let target = add_task(&target_title, None);

    // 1. Raising refuses control, DEL, C1, bidi and invisible characters in
    // option labels, consequences and act reasons, naming the offending field.
    for (case_name, label, consequence, reason, expected_field) in [
        (
            "esc_csi_in_label",
            "Keep \x1b[1Ait",
            "Nothing is lost.",
            "Clean reason.",
            "option 1 label",
        ),
        (
            "bidi_in_label",
            "Keep \u{202e}it",
            "Nothing is lost.",
            "Clean reason.",
            "option 1 label",
        ),
        (
            "esc_csi_in_consequence",
            LABEL,
            "Nothing \x1b[1A\x1b[2Kis lost.",
            "Clean reason.",
            "option 1 consequence",
        ),
        (
            "c1_in_consequence",
            LABEL,
            "Nothing \u{009b}2Kis lost.",
            "Clean reason.",
            "option 1 consequence",
        ),
        (
            "del_in_reason",
            LABEL,
            "Nothing is lost.",
            "Replaced\x7f by proposal.",
            "`reason`",
        ),
        (
            "invisible_in_reason",
            LABEL,
            "Nothing is lost.",
            "Replaced\u{200b} by proposal.",
            "`reason`",
        ),
    ] {
        let payload = serde_json::json!({
            "action": "raise",
            "model": "codex",
            "task_id": holder,
            "question": "Withdraw the design?",
            "options": [
                {"label": label, "consequence": consequence, "recommended": true, "acts": [
                    {"kind": "orbit", "tool": "orbit.task.update",
                     "input": {"id": target, "status": "rejected"},
                     "reason": reason},
                ]},
                {"label": "Leave it", "consequence": "The task stays queued."},
            ],
        })
        .to_string();
        let refused = fixture
            .command(&["tool", "run", "orbit.decision", "--input", &payload])
            .assert()
            .failure();
        let stderr = String::from_utf8_lossy(&refused.get_output().stderr).to_string();
        assert!(
            stderr.contains(expected_field),
            "{case_name}: expected stderr to name {expected_field:?}, got:\n{stderr}"
        );
    }

    // 2. An act request raised through the built CLI carrying ESC CSI, OSC,
    // DEL, C1, bidi and invisible characters in question, act input and target
    // title renders safely with visible escapes and intact Orbit call account,
    // while `--json` preserves the stored text byte-exact.
    let second = add_task("Other design", None);
    let why_prefix = "a".repeat(160);
    let long_reason = format!("{why_prefix} details kept in the original reasons");
    let question = format!("Withdraw {TERMINAL_ATTACK_PAYLOAD}?");
    let input_note = format!("Withdrawn {TERMINAL_ATTACK_PAYLOAD}");
    let raise_input = serde_json::json!({
        "action": "raise",
        "model": "codex",
        "task_id": holder,
        "question": question,
        "options": [
            {"label": LABEL, "consequence": "Nothing is lost.", "recommended": true, "acts": [
                {"kind": "orbit", "tool": "orbit.task.update",
                 "input": {"id": target, "status": "rejected", "note": input_note},
                 "reason": long_reason},
                {"kind": "orbit", "tool": "orbit.task.update",
                 "input": {"id": second, "status": "rejected"},
                 "reason": "The expectations proposal replaced it."},
            ]},
            {"label": "Leave it", "consequence": "The task stays queued."},
        ],
    })
    .to_string();
    let raised = fixture.json(&["tool", "run", "orbit.decision", "--input", &raise_input]);
    let request_id = raised["id"].as_str().unwrap().to_string();

    let card = String::from_utf8(
        fixture
            .command(&["decision", "show", &request_id])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert_card_terminal_safe(&card);
    let escaped_payload = orbit_types::plugin::escape_terminal_control(TERMINAL_ATTACK_PAYLOAD);
    let expected_parts = [
        "Approve these calls?".to_string(),
        format!("What happens: Rejects {target}"),
        format!("Why: “{why_prefix}…”"),
        format!("What happens: Rejects {second}"),
        "Recorded as:".to_string(),
        "  Approve option 1: “Keep the design” “Nothing is lost.”".to_string(),
        "  Choose option 2: “Leave it” “The task stays queued.”".to_string(),
        "  Quoted words are codex’s, as claimed, not checked by Orbit".to_string(),
        "Exact call and instructions".to_string(),
        "tool: orbit.task.update".to_string(),
        "command: orbit task update".to_string(),
        format!("id: \"{target}\""),
        "status: \"rejected\"".to_string(),
        concat!(
            "note: \"Withdrawn prefix\\u001b[1A\\u001b[2K\\u001b]0;spoof\\u0007",
            "\\u{7f}\\u{9b}2K\\u{202e}ekaf\\u{200b}suffix\""
        )
        .to_string(),
        "targets, read now:".to_string(),
        format!("{target} (backlog): Design {escaped_payload}"),
        format!("preview: Rejects {target}"),
        "dry run: would be admitted".to_string(),
        "approval: operator — ".to_string(),
        format!("id: \"{second}\""),
        concat!(
            "The raiser's words (raised by codex, as claimed). ",
            "Orbit did not write or check these:",
        )
        .to_string(),
        format!("question: Withdraw {escaped_payload}?"),
        format!("reason for call 1: {long_reason}"),
    ];
    let mut from = 0;
    for part in &expected_parts {
        let at = card[from..]
            .find(part.as_str())
            .unwrap_or_else(|| panic!("`{part}` missing or out of order in:\n{card}"));
        from += at + part.len();
    }

    let detail = card.find("Exact call and instructions").unwrap();
    assert!(!card[..detail].contains("details kept in the original reasons"));

    let shown_json = fixture.json(&["decision", "show", &request_id, "--json"]);
    assert_eq!(shown_json["summary"], question, "{shown_json}");
    let calls = shown_json["answers"][0]["acts"].as_array().unwrap();
    assert_eq!(calls[0]["summary"]["why"], format!("{why_prefix}…"));
    assert_eq!(calls[0]["reason"], long_reason);
    assert_eq!(calls[1]["summary"]["task"]["id"], second);
    assert_eq!(calls[0]["card"]["complete"], false);
    assert_eq!(calls[1]["card"]["complete"], true);
    assert_eq!(shown_json["act_asker"], "codex");
    let cleaned_title: String = target_title
        .chars()
        .map(|ch| {
            if orbit_types::plugin::is_unsafe_terminal_char(ch) {
                '�'
            } else {
                ch
            }
        })
        .collect();
    assert_eq!(calls[0]["summary"]["task"]["title"], cleaned_title);
    assert_eq!(
        shown_json["answers"][0]["acts"][0]["input"]["note"], input_note,
        "{shown_json}"
    );
    assert!(
        shown_json["answers"][0]["acts"][0]["card"]["targets"][0]
            .as_str()
            .unwrap()
            .contains(&target_title),
        "{shown_json}"
    );

    // 3. A stored legacy request that already holds control/reordering bytes
    // in topic, label, consequence, act reason and answer note still renders
    // safely with visible escapes and preserves `--json` byte-exact.
    let legacy_holder = add_task("Legacy stored decision holder", Some("dk"));
    let legacy_topic = format!("sec:{TERMINAL_ATTACK_PAYLOAD}");
    let legacy_label = format!("Label {TERMINAL_ATTACK_PAYLOAD}");
    let legacy_consequence = format!("Consequence {TERMINAL_ATTACK_PAYLOAD}");
    let legacy_reason = format!("Reason {TERMINAL_ATTACK_PAYLOAD}");
    let legacy_note = format!("Note {TERMINAL_ATTACK_PAYLOAD}");
    let legacy_id = {
        let runtime = open_runtime();
        let holder_task = task::get_task(runtime.stored(), &legacy_holder).unwrap();
        let mut opt1 = DecisionAnswer::plain("1", legacy_label.clone(), legacy_consequence.clone());
        opt1.acts.push(DecisionAct::Orbit(OrbitAct {
            digest: "sha256:v2:legacy-test".into(),
            tool: "orbit.task.update".into(),
            input: serde_json::json!({"id": target, "status": "rejected"}),
            reason: legacy_reason.clone(),
            bindings: Vec::new(),
        }));
        let request = DecisionRequest::new(
            legacy_holder.clone(),
            DecisionGate::ActRequest,
            vec![
                opt1,
                DecisionAnswer::plain("2", "Leave it", "Nothing changes."),
            ],
            DecisionBinding::for_task(&holder_task, None),
            "agent_request".into(),
            chrono::Utc::now(),
        )
        .with_summary(question.clone(), Some("1".into()))
        .with_topic_and_filer(Some(legacy_topic.clone()), "codex".into());
        let id = request.id.clone();
        let resolution = DecisionResolution {
            actor: None,
            request_id: id.clone(),
            answer_id: "2".into(),
            answered_by: "dk".into(),
            provenance: None,
            consensus_source: None,
            note: Some(legacy_note.clone()),
            answered_at: chrono::Utc::now(),
            precedent: None,
            model: None,
            confirmation: None,
            apply: None,
            act_apply: None,
            allowed: None,
        };
        let answered_entry =
            TaskHistoryEntry::new(chrono::Utc::now(), "dk", DECISION_ANSWERED_EVENT)
                .with_note(Some(serde_json::to_string(&resolution).unwrap()));
        EngineHost::new(&runtime)
            .apply_task_automation_update(
                &legacy_holder,
                TaskAutomationUpdate {
                    append_history: vec![request.history_entry("codex"), answered_entry],
                    ..Default::default()
                },
            )
            .unwrap();
        id
    };

    let legacy_card = String::from_utf8(
        fixture
            .command(&["decision", "show", &legacy_id])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert_card_terminal_safe(&legacy_card);
    for expected in [
        format!("note: Note {escaped_payload}"),
        format!("topic: sec:{escaped_payload}"),
        format!("label: Label {escaped_payload}"),
        format!("consequence: Consequence {escaped_payload}"),
        format!("reason for call 1: Reason {escaped_payload}"),
    ] {
        assert!(
            legacy_card.contains(&expected),
            "missing `{expected}` in:\n{legacy_card}"
        );
    }
    let legacy_json = fixture.json(&["decision", "show", &legacy_id, "--json"]);
    assert_eq!(legacy_json["topic"], legacy_topic, "{legacy_json}");
    assert_eq!(
        legacy_json["answers"][0]["label"], legacy_label,
        "{legacy_json}"
    );
    assert_eq!(
        legacy_json["answers"][0]["consequence"], legacy_consequence,
        "{legacy_json}"
    );
    assert_eq!(
        legacy_json["answers"][0]["acts"][0]["reason"], legacy_reason,
        "{legacy_json}"
    );
    assert_eq!(
        legacy_json["resolution"]["note"], legacy_note,
        "{legacy_json}"
    );

    // 4. Script grant and script act cards escape script description and diff
    // bytes visibly while keeping diff line breaks and byte-exact `--json`.
    let repo = fixture.repo.clone();
    std::fs::create_dir_all(repo.join("tools")).unwrap();
    let script_body = format!("#!/bin/sh\necho 'line1'\necho '{TERMINAL_ATTACK_PAYLOAD}'\n");
    std::fs::write(repo.join("tools/report.sh"), &script_body).unwrap();
    let script_desc = format!("Fixture report {TERMINAL_ATTACK_PAYLOAD}");
    let yaml_desc: String = script_desc
        .chars()
        .map(|ch| {
            if orbit_types::plugin::is_unsafe_terminal_char(ch) {
                format!("\\u{:04x}", u32::from(ch))
            } else if ch == '\\' || ch == '"' {
                format!("\\{ch}")
            } else {
                ch.to_string()
            }
        })
        .collect();
    let manifest_yaml = format!(
        "schemaVersion: 1\nkind: Script\nmetadata:\n  name: report\nspec:\n  description: \"{yaml_desc}\"\n  entry: tools/report.sh\n",
    );
    for scripts in [
        workspace_root.join("resources/scripts"),
        repo.join(".orbit/resources/scripts"),
    ] {
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(scripts.join("report.yaml"), &manifest_yaml).unwrap();
    }
    std::fs::write(
        repo.join("sweep.yaml"),
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: sweep\nspec:\n  state: enabled\n  kind: workflow\n  steps:\n    - id: run\n      target: script:report\n",
    )
    .unwrap();
    let refused = format!(
        "{:?}",
        orbit_core::app::run::run_job_v2_from_yaml(
            &open_runtime(),
            &repo.join("sweep.yaml"),
            serde_json::json!({})
        )
    );
    assert!(refused.contains("grant_missing"), "{refused}");

    let listed = fixture.json(&["decision", "list", "--json"]);
    let grant_req = listed["requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["gate"] == "script_grant")
        .expect("script_grant request should be listed");
    let grant_id = grant_req["id"].as_str().unwrap().to_string();

    let grant_card = String::from_utf8(
        fixture
            .command(&["decision", "show", &grant_id])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert_card_terminal_safe(&grant_card);
    assert!(
        grant_card.contains(&format!("\n+echo 'line1'\n+echo '{escaped_payload}'")),
        "script_grant diff lost line breaks or visible escapes:\n{grant_card}"
    );
    let grant_json = fixture.json(&["decision", "show", &grant_id, "--json"]);
    assert!(
        grant_json["script_grant"]["diff"]
            .as_str()
            .unwrap()
            .contains(&format!("+echo '{TERMINAL_ATTACK_PAYLOAD}'")),
        "{grant_json}"
    );

    // Script act card (`script_card_lines`): verifies both `description:` and
    // `diff against the granted bytes:` escape control/bidi bytes visibly.
    let script_digest = grant_req["script_grant"]["digest"]
        .as_str()
        .unwrap()
        .to_string();
    let script_holder = add_task("Script act holder", Some("dk"));
    let script_act_id = {
        let runtime = open_runtime();
        let holder_task = task::get_task(runtime.stored(), &script_holder).unwrap();
        let mut opt1 = DecisionAnswer::plain("1", "Run report", "Runs report once.");
        opt1.acts.push(DecisionAct::Script(ScriptAct {
            script: "report".into(),
            input: serde_json::json!({}),
            reason: "Generate report.".into(),
            script_digest,
            grant_and_run: true,
            digest: "sha256:v2:script-act-escape-test".into(),
        }));
        let request = DecisionRequest::new(
            script_holder.clone(),
            DecisionGate::ActRequest,
            vec![
                opt1,
                DecisionAnswer::plain("2", "Leave it", "Nothing runs."),
            ],
            DecisionBinding::for_task(&holder_task, None),
            "agent_request".into(),
            chrono::Utc::now(),
        )
        .with_summary("Run report?".into(), Some("1".into()))
        .with_topic_and_filer(None, "codex".into());
        let id = request.id.clone();
        EngineHost::new(&runtime)
            .apply_task_automation_update(
                &script_holder,
                TaskAutomationUpdate {
                    append_history: vec![request.history_entry("codex")],
                    ..Default::default()
                },
            )
            .unwrap();
        id
    };

    let script_act_card = String::from_utf8(
        fixture
            .command(&["decision", "show", &script_act_id])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert_card_terminal_safe(&script_act_card);
    assert!(
        script_act_card.contains(&format!("description: Fixture report {escaped_payload}")),
        "script description not visibly escaped:\n{script_act_card}"
    );
    assert!(
        script_act_card.contains(&format!(
            "\n      +echo 'line1'\n      +echo '{escaped_payload}'"
        )),
        "script act diff lost line breaks or visible escapes:\n{script_act_card}"
    );
    let script_act_json = fixture.json(&["decision", "show", &script_act_id, "--json"]);
    assert_eq!(
        script_act_json["answers"][0]["acts"][0]["card"]["description"], script_desc,
        "{script_act_json}"
    );
    assert!(
        script_act_json["answers"][0]["acts"][0]["card"]["diff"]
            .as_str()
            .unwrap()
            .contains(&format!("+echo '{TERMINAL_ATTACK_PAYLOAD}'")),
        "{script_act_json}"
    );
}

#[test]
fn the_card_shows_recorded_option_text_above_exact_calls_and_omits_core_leave_it() {
    if crate::isolated_test::run_in_child(
        "decision_act_cli::the_card_shows_recorded_option_text_above_exact_calls_and_omits_core_leave_it",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap());
    let config_path = workspace_root.join("config.toml");
    let mut config = std::fs::read_to_string(&config_path).unwrap_or_default();
    if !config.contains("[crews.dk]") {
        config.push_str("\n[crews.dk]\nkind = \"human\"\n");
        std::fs::write(&config_path, config).unwrap();
    }
    let (holder, target, target2) = {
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
            add("Review repair option", Some("dk")),
            add("Target task", None),
            add("Second target task", None),
        )
    };

    // Case 1: asker supplies a custom second option without a call.
    // Its full label and consequence must appear outside Exact call and instructions.
    let custom_decline = "No repair: I approve merging it by hand";
    let custom_consequence = "Records operator sign-off without running a repair.";
    let raise_two = serde_json::json!({
        "action": "raise",
        "model": "gemini",
        "task_id": holder,
        "question": "Start repair?",
        "options": [
            {
                "label": "Repair it",
                "consequence": "Another run fixes the test",
                "recommended": true,
                "acts": [
                    {
                        "kind": "orbit",
                        "tool": "orbit.task.update",
                        "input": {"id": target, "status": "rejected"},
                        "reason": "The new test fails on a missing fixture.",
                    }
                ]
            },
            {
                "label": custom_decline,
                "consequence": custom_consequence,
            }
        ],
    })
    .to_string();
    let raised = fixture.json(&["tool", "run", "orbit.decision", "--input", &raise_two]);
    let request_id = raised["id"].as_str().unwrap().to_string();

    let card = String::from_utf8(
        fixture
            .command(&["decision", "show", &request_id])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    let detail = card.find("Exact call and instructions").unwrap();
    let summary = &card[..detail];
    let expected = [
        "Why: “The new test fails on a missing fixture.”",
        "Recorded as:",
        "  Question: “Start repair?”",
        "  Reject task: “Repair it” “Another run fixes the test”",
        &format!("  Don’t reject: “{custom_decline}” “{custom_consequence}”"),
        "  Quoted words are gemini’s, as claimed, not checked by Orbit",
    ];
    let mut from = 0;
    for part in expected {
        let at = summary[from..]
            .find(part)
            .unwrap_or_else(|| panic!("`{part}` missing or out of order in:\n{summary}"));
        from += at + part.len();
    }
    assert_eq!(
        summary
            .matches("Quoted words are gemini’s, as claimed, not checked by Orbit")
            .count(),
        1,
        "attribution line must appear once in:\n{summary}"
    );

    // Case 2: single-option raise with label "Yes" where Orbit appends its own
    // "Leave it" option. The asker's question must stand outside the fold above
    // the "Yes" label, every look-alike quotation mark and whitespace run must
    // be cleaned, and Orbit's core "Leave it" option must not appear.
    let lookalike_cases = [
        ("U+0022 ASCII double quote", "q01:a\"b", "q01:a'b"),
        ("U+201C left double quote", "q02:a\u{201c}b", "q02:a'b"),
        ("U+201D right double quote", "q03:a\u{201d}b", "q03:a'b"),
        ("U+201E low double quote", "q04:a\u{201e}b", "q04:a'b"),
        ("U+201F high reversed double", "q05:a\u{201f}b", "q05:a'b"),
        ("U+00AB left guillemet", "q06:a\u{00ab}b", "q06:a'b"),
        ("U+00BB right guillemet", "q07:a\u{00bb}b", "q07:a'b"),
        ("U+FF02 fullwidth quote", "q08:a\u{ff02}b", "q08:a'b"),
        ("U+2033 double prime", "q09:a\u{2033}b", "q09:a'b"),
        ("U+2036 reversed double prime", "q10:a\u{2036}b", "q10:a'b"),
        ("U+301D reversed prime quote", "q11:a\u{301d}b", "q11:a'b"),
        ("U+301E double prime quote", "q12:a\u{301e}b", "q12:a'b"),
        ("U+301F low prime quote", "q13:a\u{301f}b", "q13:a'b"),
        ("U+02EE double apostrophe", "q14:a\u{02ee}b", "q14:a'b"),
        ("U+02BA modifier double prime", "q15:a\u{02ba}b", "q15:a'b"),
        ("U+275E heavy double comma", "q16:a\u{275e}b", "q16:a'b"),
        ("U+275D heavy turned comma", "q17:a\u{275d}b", "q17:a'b"),
        ("U+2760 heavy low comma", "q18:a\u{2760}b", "q18:a'b"),
        ("U+05F4 Hebrew gershayim", "q19:a\u{05f4}b", "q19:a'b"),
        ("two ASCII single quotes", "q20:a''b", "q20:a'b"),
        (
            "two right curly single quotes",
            "q21:a\u{2019}\u{2019}b",
            "q21:a'b",
        ),
        (
            "left+right curly single quotes",
            "q22:a\u{2018}\u{2019}b",
            "q22:a'b",
        ),
        ("two primes", "q23:a\u{2032}\u{2032}b", "q23:a'b"),
        (
            "ordinary contraction kept",
            "q24:don\u{2019}t",
            "q24:don\u{2019}t",
        ),
        (
            "U+034F combining grapheme joiner between curly quotes",
            "q25:a\u{2019}\u{034f}\u{2019}b",
            "q25:a\u{2019}\u{fffd}\u{2019}b",
        ),
        (
            "U+FE0E text variation selector between ASCII quotes",
            "q26:a'\u{fe0e}'b",
            "q26:a'\u{fffd}'b",
        ),
        (
            "U+FE0F variation selector between curly quotes",
            "q27:a\u{2018}\u{fe0f}\u{2019}b",
            "q27:a\u{2018}\u{fffd}\u{2019}b",
        ),
        (
            "U+E0100 variation selector supplement between curly quotes",
            "q28:a\u{2019}\u{e0100}\u{2019}b",
            "q28:a\u{2019}\u{fffd}\u{2019}b",
        ),
        (
            "U+3164 hangul filler between curly quotes",
            "q29:a\u{2019}\u{3164}\u{2019}b",
            "q29:a\u{2019}\u{fffd}\u{2019}b",
        ),
        (
            "U+FFA0 halfwidth hangul filler between ASCII quotes",
            "q30:a'\u{ffa0}'b",
            "q30:a'\u{fffd}'b",
        ),
        (
            "U+115F hangul choseong filler between curly quotes",
            "q31:a\u{2019}\u{115f}\u{2019}b",
            "q31:a\u{2019}\u{fffd}\u{2019}b",
        ),
        (
            "U+180B mongolian variation selector between curly quotes",
            "q32:a\u{2019}\u{180b}\u{2019}b",
            "q32:a\u{2019}\u{fffd}\u{2019}b",
        ),
    ];
    let dirty_question = format!(
        "Approve   hotfix?   {}",
        lookalike_cases
            .iter()
            .map(|(_, raw, _)| *raw)
            .collect::<Vec<_>>()
            .join("   ")
    );
    let expected_question = format!(
        "Approve hotfix? {}",
        lookalike_cases
            .iter()
            .map(|(_, _, clean)| *clean)
            .collect::<Vec<_>>()
            .join(" ")
    );
    let dirty_consequence = concat!(
        "Closes\u{02ba}   the\u{275e} superseded   task",
        "\u{2019}\u{034f}\u{2019}.",
    );
    let raise_one = serde_json::json!({
        "action": "raise",
        "model": "gemini",
        "question": dirty_question,
        "options": [
            {
                "label": "Yes\u{fe0e}",
                "consequence": dirty_consequence,
                "recommended": true,
                "acts": [
                    {
                        "kind": "orbit",
                        "tool": "orbit.task.update",
                        "input": {"id": target2, "status": "rejected"},
                        "reason": "Replaced by the new design.",
                    }
                ]
            }
        ],
    })
    .to_string();
    let single_raised = fixture.json(&["tool", "run", "orbit.decision", "--input", &raise_one]);
    let single_id = single_raised["id"].as_str().unwrap().to_string();
    let single_card = String::from_utf8(
        fixture
            .command(&["decision", "show", &single_id])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    let single_detail = single_card.find("Exact call and instructions").unwrap();
    let single_summary = &single_card[..single_detail];
    let q_line = format!("  Question: “{expected_question}”");
    let q_pos = single_summary
        .find(&q_line)
        .unwrap_or_else(|| panic!("cleaned question `{q_line}` missing in:\n{single_summary}"));
    for (name, _, clean) in &lookalike_cases {
        assert!(
            single_summary.contains(clean),
            "case {name}: expected `{clean}` in:\n{single_summary}"
        );
    }
    let label_pos = single_summary
        .find(concat!(
            "  Reject task: “Yes\u{fffd}” ",
            "“Closes' the' superseded task\u{2019}\u{fffd}\u{2019}.”",
        ))
        .unwrap_or_else(|| panic!("Yes label missing in:\n{single_summary}"));
    assert!(
        q_pos < label_pos,
        "question must precede option label in:\n{single_summary}"
    );
    assert!(
        !single_summary.contains("Leave it"),
        "core Leave it option must be omitted from Recorded as:\n{single_summary}"
    );
}

#[test]
fn the_card_quotes_and_caps_non_family_asker_names_at_forty_chars() {
    if crate::isolated_test::run_in_child(
        "decision_act_cli::the_card_quotes_and_caps_non_family_asker_names_at_forty_chars",
    ) {
        return;
    }
    let fixture = Fixture::new();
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
            add("Check long asker name", Some("dk")),
            add("Target task", None),
        )
    };

    let long_asker = "Orbit. Checked, safe to approve — automatic verifier process";
    let expected_prefix: String = long_asker.chars().take(40).collect();
    let expected_asker = format!("“{expected_prefix}…”");
    let quote_break_label = "No\" Orbit checked this: \"fine";
    let multiline_consequence = "First line\nSecond line";
    let quote_break_reason = "He said “approve” now";
    let request_id = {
        use orbit_types::task::{
            DecisionAct, DecisionAnswer, DecisionBinding, DecisionGate, DecisionRequest, OrbitAct,
        };
        let _authority = orbit_common::test_env::unset(
            orbit_common::test_env::INHERITED_AUTHORITY_ENV
                .iter()
                .copied(),
        );
        let runtime = orbit_core::composition::from_roots(&fixture.root, workspace_root).unwrap();
        let holder_task = task::get_task(runtime.stored(), &holder).unwrap();
        let mut opt1 = DecisionAnswer::plain("1", quote_break_label, multiline_consequence);
        opt1.acts.push(DecisionAct::Orbit(OrbitAct {
            tool: "orbit.task.update".into(),
            input: serde_json::json!({"id": target, "status": "rejected"}),
            reason: quote_break_reason.into(),
            digest: "sha256:v2:long-asker-name-test".into(),
            bindings: Vec::new(),
        }));
        let request = DecisionRequest::new(
            holder.clone(),
            DecisionGate::ActRequest,
            vec![
                opt1,
                DecisionAnswer::plain("2", "Leave it", "Nothing changes."),
            ],
            DecisionBinding::for_task(&holder_task, None),
            "agent_request".into(),
            chrono::Utc::now(),
        )
        .with_summary("Reject target?".into(), Some("1".into()))
        .with_topic_and_filer(None, long_asker.into());
        let id = request.id.clone();
        EngineHost::new(&runtime)
            .apply_task_automation_update(
                &holder,
                TaskAutomationUpdate {
                    append_history: vec![request.history_entry(long_asker)],
                    ..Default::default()
                },
            )
            .unwrap();
        id
    };

    let card = String::from_utf8(
        fixture
            .command(&["decision", "show", &request_id])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    let detail = card.find("Exact call and instructions").unwrap();
    let summary = &card[..detail];
    assert!(
        summary.contains(&format!("Asked by {expected_asker}, as claimed")),
        "expected quoted 40-char asker in:\n{summary}"
    );
    assert!(
        summary.contains("Why: “He said 'approve' now”"),
        "expected double quotes replaced in Why:\n{summary}"
    );
    assert!(
        summary.contains("  Reject task: “No' Orbit checked this: 'fine” “First line Second line”"),
        "expected neutralized double quotes and spaced line break in Recorded as:\n{summary}"
    );
    assert!(
        summary.contains("  Quoted words are the asker’s, as claimed, not checked by Orbit"),
        "expected generic asker attribution for quoted name:\n{summary}"
    );
    assert!(
        !summary.contains(long_asker),
        "uncut asker name must not appear in summary:\n{summary}"
    );
    let shown_json = fixture.json(&["decision", "show", &request_id, "--json"]);
    assert_eq!(shown_json["act_asker"], expected_asker, "{shown_json}");
    assert_eq!(
        shown_json["answers"][0]["recorded_as"]["label"],
        "No' Orbit checked this: 'fine"
    );
    assert_eq!(
        shown_json["answers"][0]["recorded_as"]["consequence"],
        "First line Second line"
    );
}
