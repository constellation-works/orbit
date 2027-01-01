//! Pilot receipt and resident record presentation through the built CLI with an
//! isolated child store.

use serde_json::json;
use std::path::{Path, PathBuf};

use crate::isolated_cli_fixture::Fixture;

fn approval_prints_latest_pilot_blocker_warnings_in_text_and_json() {
    let fixture = Fixture::new();
    for json_output in [false, true] {
        let task = fixture.json(&[
            "task",
            "add",
            "--title",
            "Blocked proposal",
            "--complexity",
            "low",
            "--json",
        ]);
        let id = task["id"].as_str().unwrap();
        let warning = "Await operator credentials before executing the repair";
        let receipt = |blocked_by: serde_json::Value| {
            format!(
                "operation_id={}\n{}",
                "a".repeat(64),
                json!({"assessment": {"blocked_by": blocked_by}})
            )
        };
        let old = receipt(json!(["Superseded prerequisite"]));
        let current = receipt(json!([warning]));
        for comment in [&old, &current] {
            fixture
                .command(&["task", "update", id, "--comment", comment, "--json"])
                .env("ORBIT_ACTOR", "task-pilot")
                .assert()
                .success();
        }
        // Ordinary comments, even receipt-shaped ones, do not clear findings.
        let clean = receipt(json!([]));
        fixture.json(&["task", "update", id, "--comment", &clean, "--json"]);
        let mut args = vec!["task", "update", id, "--approve"];
        if json_output {
            args.push("--json");
        }
        let output = fixture
            .command(&args)
            .assert()
            .success()
            .get_output()
            .clone();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains(warning), "{stderr}");
        assert!(!stderr.contains("Superseded prerequisite"), "{stderr}");
        if json_output {
            let document: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert!(
                document["warnings"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|value| value.as_str().unwrap().contains(warning))
            );
            assert_eq!(document["status"], "backlog");
        }
    }
}

fn task_show_summarizes_pilot_comments_without_changing_json_or_fallback() {
    let fixture = Fixture::new();
    let id = fixture.json(&["task", "list", "--json"])[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let assessment = json!({
        "disposition": "selectors", "confidence": "high", "recommended_crew": "fixture-crew",
        "recommended_complexity": "medium",
        "assessment_rationale": format!("Readable rationale\n{}", "évidence ".repeat(100)),
    });
    let valid = format!(
        "operation_id={}\n{}",
        "a".repeat(64),
        json!({"assessment": assessment, "complexity_before": "low"})
    );
    let malformed = format!("operation_id={}\n{{\"assessment\":broken", "b".repeat(64));
    let invalid_receipt = format!(
        "operation_id=invalid\n{}",
        json!({"assessment": assessment})
    );
    for message in [&valid, &malformed, &invalid_receipt] {
        fixture
            .command(&["task", "update", &id, "--comment", message, "--json"])
            .env("ORBIT_ACTOR", "task-pilot")
            .assert()
            .success();
    }
    fixture.json(&["task", "update", &id, "--comment", &valid, "--json"]);
    let before = fixture.json(&["task", "show", &id, "--json"]);
    let output = fixture
        .command(&["task", "show", &id])
        .env("NO_COLOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let output = String::from_utf8(output).unwrap();
    let comments = output.split_once("Comments:\n").unwrap().1;
    let summary = comments.lines().next().unwrap();
    assert!(summary.chars().count() <= 200, "{summary}");
    for value in [
        "selectors",
        "high",
        "fixture-crew",
        "low → medium",
        "Readable rationale",
    ] {
        assert!(
            summary.contains(value),
            "missing fixture value {value}: {summary}"
        );
    }
    assert!(!summary.contains("operation_id=") && !summary.contains("{\""));
    assert!(
        summary.ends_with('…'),
        "long UTF-8 rationale is bounded: {summary}"
    );
    assert!(
        comments.contains(&malformed),
        "malformed JSON keeps its original rendering"
    );
    assert!(comments.contains(&invalid_receipt));
    assert!(
        comments.contains(&valid),
        "another author's JSON is ordinary comment text"
    );
    assert_eq!(before["comments"][0]["message"], valid);
    assert_eq!(before["comments"][1]["message"], malformed);
    assert_eq!(fixture.json(&["task", "show", &id, "--json"]), before);
    let projected = fixture
        .command(&["task", "show", &id, "--fields", "comments"])
        .env("NO_COLOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert!(
        String::from_utf8(projected)
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .contains("Readable rationale")
    );
    assert_eq!(
        fixture.json(&["task", "show", &id, "--fields", "comments", "--json"]),
        before["comments"]
    );
}

fn task_show_prints_pilot_notes_under_the_pilot_summary() {
    let fixture = Fixture::new();
    let id = fixture.json(&["task", "list", "--json"])[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let assessment = json!({
        "disposition": "selectors", "confidence": "high", "recommended_crew": "fixture-crew",
        "recommended_complexity": "medium", "assessment_rationale": "Readable rationale",
        "notes": [{
            "label": "review_focus",
            "text": "Read the retry loop first.\nThen the lock order.\u{1b}[31m",
            "instruction": {"path": "docs/focus.md", "revision": "r", "sha256": "ab".repeat(32)},
        }],
    });
    let receipt = format!(
        "operation_id={}\n{}",
        "c".repeat(64),
        json!({"assessment": assessment, "complexity_before": "low"})
    );
    let before = fixture.json(&["task", "show", &id, "--json"]);
    assert!(before.get("pilot_notes").is_none(), "{before}");
    fixture
        .command(&["task", "update", &id, "--comment", &receipt, "--json"])
        .env("ORBIT_ACTOR", "task-pilot")
        .assert()
        .success();
    let output = fixture
        .command(&["task", "show", &id])
        .env("NO_COLOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let output = String::from_utf8(output).unwrap();
    let block = output.split_once("Pilot notes:\n").unwrap().1;
    assert!(
        block.starts_with(
            "  - review_focus: Read the retry loop first.\n    Then the lock order.\\u{1b}[31m\n"
        ),
        "{block}"
    );
    assert!(!output.contains('\u{1b}'), "{output}");
    assert!(
        output.find("Comments:") < output.find("Pilot notes:"),
        "{output}"
    );
    let shown = fixture.json(&["task", "show", &id, "--json"]);
    assert_eq!(shown["pilot_notes"][0]["label"], "review_focus", "{shown}");
    assert_eq!(
        shown["pilot_notes"][0]["instruction_sha256"],
        "ab".repeat(32)
    );
}

fn task_show_summarizes_resident_comments_without_changing_json_or_fallback() {
    let fixture = Fixture::new();
    let id = fixture.json(&["task", "list", "--json"])[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let digest = format!("sha256:{}", "ab".repeat(32));
    let checkpoint = json!({
        "kind": "resident.checkpoint",
        "schema": 1,
        "mandate": id,
        "cycle": "rcy-1",
        "run_id": "jrun-1",
        "crew": "sol",
        "recovery_of": null,
        "wake": {"reasons": ["floor"], "digest": digest},
        "authority": {"rights": [], "observe_only": true, "narrowed_by": null},
        "actions": [
            {"key": format!("resident:{id}:rcy-1:1"),
             "kind": "observe", "subject": "watcher", "result": "ok", "ref": null}
        ],
        "decisions": [],
        "requests": [],
        "notes": "Rotated the logs and queued the next scan.",
        "next_wake": {"reason": "floor", "not_before": "2026-12-15T09:00:00Z"},
        "continuity": "resumed",
        "outcome": "progress",
        "probe": false,
        "error": null,
        "conversation_ref": null,
    })
    .to_string();
    let checkpoint_long = json!({
        "kind": "resident.checkpoint",
        "schema": 1,
        "mandate": id,
        "cycle": "rcy-2",
        "run_id": "jrun-2",
        "crew": "sol",
        "recovery_of": null,
        "wake": {"reasons": ["floor"], "digest": format!("sha256:{}", "ab".repeat(32))},
        "authority": {"rights": [], "observe_only": true, "narrowed_by": null},
        "actions": [],
        "decisions": [],
        "requests": [],
        "notes": format!("Cycle delta notes. {}", "évidence ".repeat(100)),
        "next_wake": {"reason": "floor", "not_before": "2026-12-15T09:00:00Z"},
        "continuity": "resumed",
        "outcome": "idle",
        "probe": false,
        "error": null,
        "conversation_ref": null,
    })
    .to_string();
    let request = json!({
        "kind": "resident.request",
        "schema": 1,
        "mandate": id,
        "cycle": "rcy-1",
        "id": "req-1",
        "decision_request": "DR-7",
        "task": id,
        "class": "security",
        "question": "May the cycle rotate the signing key?",
        "recommended": "Rotate at the next floor wake.",
        "blocking": true,
        "blocks": [],
    })
    .to_string();
    let answer = json!({
        "kind": "resident.answer",
        "schema": 1,
        "mandate": id,
        "request_id": "req-1",
        "reverses": null,
        "quote": "Rotate at the next floor wake.",
        "source": {
            "human": "Daniel",
            "via": "dashboard",
            "session": null,
            "said_at": "2026-12-15T08:00:00Z",
        },
        "relayed_by": null,
    })
    .to_string();
    // `task update --comment` refuses resident records without a live mandate,
    // so the fixtures are appended to the task's comment log directly. The
    // read and render path under test stays the real CLI.
    append_stored_comments(
        &fixture,
        &id,
        &[
            ("2026-12-15T08:50:00Z", "resident-test", checkpoint.as_str()),
            (
                "2026-12-15T08:51:00Z",
                "resident-test",
                checkpoint_long.as_str(),
            ),
            ("2026-12-15T08:52:00Z", "resident-test", request.as_str()),
            ("2026-12-15T08:53:00Z", "resident-test", answer.as_str()),
        ],
    );
    let plain = "Plain operator note.";
    let malformed = "{\"kind\":\"resident.checkpoint\",broken";
    for message in [plain, malformed] {
        fixture
            .command(&["task", "update", &id, "--comment", message, "--json"])
            .assert()
            .success();
    }
    let before = fixture.json(&["task", "show", &id, "--json"]);
    let stored: Vec<&str> = before["comments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|comment| comment["message"].as_str().unwrap())
        .collect();
    assert_eq!(
        stored,
        [
            checkpoint.as_str(),
            checkpoint_long.as_str(),
            request.as_str(),
            answer.as_str(),
            plain,
            malformed
        ]
    );
    let output = fixture
        .command(&["task", "show", &id])
        .env("NO_COLOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let comments = String::from_utf8(output)
        .unwrap()
        .split_once("Comments:\n")
        .unwrap()
        .1
        .to_owned();
    let line = |marker: &str| {
        comments
            .lines()
            .find(|line| line.contains(marker))
            .unwrap_or_else(|| panic!("no comment line with {marker}: {comments}"))
            .to_owned()
    };
    let checkpoint_line = line("rcy-1 · progress · next wake ");
    assert!(checkpoint_line.contains("1 action"), "{checkpoint_line}");
    for absent in ["decision", "request"] {
        assert!(
            !checkpoint_line.contains(absent),
            "zero counts print ({absent}): {checkpoint_line}"
        );
    }
    assert!(
        checkpoint_line.ends_with("notes: Rotated the logs and queued the next scan."),
        "{checkpoint_line}"
    );
    let long_line = line("rcy-2 · idle · next wake ");
    assert!(
        long_line.ends_with('…'),
        "long notes are bounded: {long_line}"
    );
    for absent in ["action", "decision", "request"] {
        assert!(
            !long_line.contains(absent),
            "zero counts print ({absent}): {long_line}"
        );
    }
    let request_line = line("request: ");
    assert!(
        request_line.ends_with(&format!(
            "request: May the cycle rotate the signing key? · recommended: Rotate at \
             the next floor wake. · DR-7 · {id}"
        )),
        "{request_line}"
    );
    let answer_line = line("answer: ");
    assert!(
        answer_line.ends_with("answer: Rotate at the next floor wake."),
        "{answer_line}"
    );
    for raw in [&checkpoint, &checkpoint_long, &request, &answer] {
        assert!(
            !comments.contains(raw.as_str()),
            "raw JSON leaks: {comments}"
        );
    }
    for forbidden in ["\"schema\"", "\"run_id\"", "sha256:"] {
        assert!(
            !comments.contains(forbidden),
            "bookkeeping leaks ({forbidden}): {comments}"
        );
    }
    assert!(comments.contains(plain), "plain comment keeps its text");
    assert!(
        comments.contains(malformed),
        "malformed JSON keeps its raw text"
    );
    assert_eq!(fixture.json(&["task", "show", &id, "--json"]), before);
    let projected = fixture
        .command(&["task", "show", &id, "--fields", "comments"])
        .env("NO_COLOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let projected = String::from_utf8(projected).unwrap();
    assert!(
        projected.contains("answer: Rotate at the next floor wake."),
        "{projected}"
    );
    assert!(!projected.contains(checkpoint.as_str()), "{projected}");
    assert_eq!(
        fixture.json(&["task", "show", &id, "--fields", "comments", "--json"]),
        before["comments"]
    );
}

fn task_show_neutralizes_terminal_controls_in_title_description_and_comments() {
    let fixture = Fixture::new();
    let id = fixture.json(&["task", "list", "--json"])[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let title = "Probe \u{1b}[31mred\u{1b}[0m \
        \u{1b}]8;;https://example.invalid\u{07}link\u{1b}]8;;\u{07} \u{9b}31m \u{85} end";
    let description = "Body \u{1b}[2Khidden \
        \u{1b}]52;c;YWJj\u{07}clipboard\nsecond\tline \u{7f}tail";
    let comment = "Note \u{1b}[0mprobe \u{9c} \u{07}done";
    fixture.json(&[
        "task",
        "update",
        &id,
        "--title",
        title,
        "--description",
        description,
        "--comment",
        comment,
        "--json",
    ]);
    // An imported or synced record can name a crew this host does not define;
    // `task update` refuses one, so the crafted name goes into the stored record.
    let crew = "remote\u{1b}]52;c;YWJj\u{07}-only\tnext";
    store_unresolved_crew(&fixture, &id, crew);
    let shown = fixture.json(&["task", "show", &id, "--json"]);
    assert_eq!(shown["title"], title, "{shown}");
    assert_eq!(shown["description"], description, "{shown}");
    assert_eq!(shown["comments"][0]["message"], comment, "{shown}");
    let assert_terminal_safe = |output: &str, surface: &str| {
        let leaked: Vec<char> = output
            .chars()
            .filter(|character| character.is_control() && !matches!(character, '\n' | '\t'))
            .collect();
        assert!(leaked.is_empty(), "{surface} leaked {leaked:?}: {output:?}");
    };
    let run = fixture
        .command(&["task", "show", &id])
        .env("NO_COLOR", "1")
        .assert()
        .success()
        .get_output()
        .clone();
    let output = String::from_utf8(run.stdout).unwrap();
    assert_terminal_safe(&output, "task show");
    // Only the unresolved-crew warning line is held here: the tracing record
    // of the same reason on stderr is a separate call site.
    let stderr = String::from_utf8(run.stderr).unwrap();
    let warning = stderr
        .lines()
        .find(|line| line.starts_with("warning: crew for task "))
        .unwrap_or_else(|| panic!("no unresolved-crew warning on stderr: {stderr}"));
    assert_terminal_safe(warning, "task show unresolved-crew warning");
    assert!(
        warning.starts_with(&format!(
            "warning: crew for task {id} could not be resolved"
        )),
        "{warning}"
    );
    assert!(
        warning.contains("remote\\u{1b}]52;c;YWJj\\u{7}-only\tnext"),
        "{warning}"
    );
    for expected in [
        r"Probe \u{1b}[31mred\u{1b}[0m",
        r"\u{1b}]8;;https://example.invalid\u{7}link\u{1b}]8;;\u{7}",
        r"Body \u{1b}[2Khidden",
        "\\u{1b}]52;c;YWJj\\u{7}clipboard\nsecond\tline \\u{7f}tail",
        r"Note \u{1b}[0mprobe \u{9c} \u{7}done",
    ] {
        assert!(output.contains(expected), "missing {expected:?}: {output}");
    }
    for field in ["title", "description", "comments"] {
        let projected = fixture
            .command(&["task", "show", &id, "--fields", field])
            .env("NO_COLOR", "1")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let projected = String::from_utf8(projected).unwrap();
        assert_terminal_safe(&projected, field);
    }
    assert_eq!(
        fixture.json(&["task", "show", &id, "--fields", "comments", "--json"])[0]["message"],
        comment
    );
}

/// Append raw comment rows to a task's comment log, below the admission that
/// refuses synthetic resident records without a live mandate.
fn append_stored_comments(fixture: &Fixture, task_id: &str, rows: &[(&str, &str, &str)]) {
    let path = find_bundle_file(&fixture.root, task_id, "comments.jsonl");
    let existing = std::fs::read_to_string(&path).unwrap();
    let start: usize = existing
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count()
        + 1;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    for (next, (at, by, body)) in (start..).zip(rows.iter()) {
        let row = json!({
            "actor": null,
            "schema_version": 1,
            "comment_id": format!("C-{next:04}"),
            "at": at,
            "by": by,
            "body": body,
            "operation_id": null,
        });
        use std::io::Write;
        writeln!(file, "{row}").unwrap();
    }
}

/// Point a stored task's crew at a name this host does not define, as an
/// imported or synced record can carry one.
fn store_unresolved_crew(fixture: &Fixture, task_id: &str, crew: &str) {
    let path = find_bundle_file(&fixture.root, task_id, "task.yaml");
    let existing = std::fs::read_to_string(&path).unwrap();
    let mut rewritten = String::with_capacity(existing.len());
    let mut replaced = false;
    for line in existing.lines() {
        if !replaced && line.starts_with("crew:") {
            // A JSON string is a valid double-quoted YAML scalar, so the
            // control characters reach the stored record escaped.
            rewritten.push_str(&format!("crew: {}\n", serde_json::to_string(crew).unwrap()));
            replaced = true;
        } else {
            rewritten.push_str(line);
            rewritten.push('\n');
        }
    }
    assert!(replaced, "no crew key in {}", path.display());
    std::fs::write(&path, rewritten).unwrap();
}

fn find_bundle_file(root: &Path, task_id: &str, file_name: &str) -> PathBuf {
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else if path.file_name().unwrap() == file_name
                && path.parent().unwrap().file_name().unwrap() == task_id
            {
                return path;
            }
        }
    }
    panic!("no {file_name} for {task_id} under {}", root.display());
}

fn task_show_serves_backlog_task_with_decision_and_unreadable_pilot_evidence() {
    use orbit_core::test_support::fixture_engine::{RunLifecycle, TaskAutomationUpdate};
    use orbit_types::task::{
        DecisionBinding, DecisionGate, DecisionRequest, PilotAdmissionVerdict,
    };

    let fixture = Fixture::new();
    let shown_ws = fixture.json(&["workspace", "show", "--format", "json"]);
    let _authority = orbit_common::test_env::unset(
        orbit_common::test_env::INHERITED_AUTHORITY_ENV
            .iter()
            .copied(),
    );
    let runtime = orbit_core::composition::from_roots(
        &fixture.root,
        Path::new(shown_ws["orbit_root"].as_str().unwrap()),
    )
    .unwrap();
    for variant in 0..3 {
        let created = fixture.json(&[
            "task",
            "add",
            "--title",
            &format!("Backlog unreadable pilot {variant}"),
            "--complexity",
            "low",
            "--status",
            "backlog",
            "--json",
        ]);
        let id = created["id"].as_str().unwrap().to_owned();
        let operation_id = format!("{:064x}", variant + 1);
        let decision = DecisionRequest::new(
            id.clone(),
            DecisionGate::PilotAdmission,
            PilotAdmissionVerdict::decision_answers(),
            DecisionBinding::PilotOperation {
                operation_id: operation_id.clone(),
            },
            "task_pilot".into(),
            chrono::Utc::now(),
        );
        orbit_core::test_support::EngineHost::new(&runtime)
            .apply_task_automation_update(
                &id,
                TaskAutomationUpdate {
                    append_history: vec![decision.history_entry("task-pilot")],
                    ..Default::default()
                },
            )
            .unwrap();
        let receipt_comment = match variant {
            0 => format!("operation_id={operation_id}\n{{\"assessment\":broken"),
            1 => format!(
                "operation_id={operation_id}\n{}",
                json!({
                    "summary": "missing artifact",
                    "assessment_artifact": format!("pilot/assessment-{operation_id}.json"),
                    "assessment_sha256": "0".repeat(64),
                    "operation_id": operation_id,
                })
            ),
            _ => {
                let path = "pilot/assessment.json";
                let rel = format!("assessment-{variant}.json");
                std::fs::write(
                    fixture.repo.join(&rel),
                    json!({"assessment": {"task_id": id}}).to_string(),
                )
                .unwrap();
                fixture
                    .command(&[
                        "tool",
                        "run",
                        "orbit.task.artifact",
                        "--input",
                        &json!({
                            "action": "put",
                            "id": id,
                            "path": path,
                            "source_path": rel,
                        })
                        .to_string(),
                    ])
                    .assert()
                    .success();
                format!(
                    "operation_id={operation_id}\n{}",
                    json!({
                        "summary": "digest mismatch",
                        "assessment_artifact": path,
                        "assessment_sha256": "f".repeat(64),
                        "operation_id": operation_id,
                    })
                )
            }
        };
        fixture
            .command(&[
                "task",
                "update",
                &id,
                "--comment",
                &receipt_comment,
                "--json",
            ])
            .env("ORBIT_ACTOR", "task-pilot")
            .assert()
            .success();

        let expected = match variant {
            0 => "decode pilot assessment:",
            1 => "not found",
            _ => "pilot assessment artifact digest mismatch",
        };
        let shown = fixture.json(&["task", "show", &id, "--json"]);
        assert_eq!(shown["id"], id);
        assert_eq!(shown["resolvable_pilot_admission_hold"], false, "{shown}");
        assert_eq!(
            shown.get("open_decisions"),
            Some(&serde_json::Value::Null),
            "{shown}"
        );
        assert!(
            shown["open_decisions_error"]
                .as_str()
                .is_some_and(|err| err.to_ascii_lowercase().contains(expected)),
            "variant {variant}: expected '{expected}' in open_decisions_error: {shown}"
        );

        let text = fixture
            .command(&["task", "show", &id])
            .env("NO_COLOR", "1")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let text = String::from_utf8(text).unwrap();
        assert!(text.contains(&id), "{text}");
        assert!(
            text.contains("Open Decisions: unknown — could not be determined ("),
            "variant {variant}: expected unknown open-decisions line in text show:\n{text}"
        );
        assert!(
            text.to_ascii_lowercase().contains(expected),
            "variant {variant}: expected '{expected}' in text show:\n{text}"
        );
    }

    // Contrast with a backlog task that has no decision request: neither JSON
    // nor text carries an open-decisions warning.
    let clean = fixture.json(&[
        "task",
        "add",
        "--title",
        "Backlog without decision",
        "--complexity",
        "low",
        "--status",
        "backlog",
        "--json",
    ]);
    let clean_id = clean["id"].as_str().unwrap().to_owned();
    let clean_shown = fixture.json(&["task", "show", &clean_id, "--json"]);
    assert!(clean_shown.get("open_decisions").is_none(), "{clean_shown}");
    assert!(
        clean_shown.get("open_decisions_error").is_none(),
        "{clean_shown}"
    );
    let clean_text = String::from_utf8(
        fixture
            .command(&["task", "show", &clean_id])
            .env("NO_COLOR", "1")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(!clean_text.contains("Open Decisions:"), "{clean_text}");
}

/// STD-11 §R29: the default `orbit.task.show` answer keeps the newest comments
/// and summarizes long JSON history notes, while projections and
/// `orbit task show --json` still read the stored record. Each shortening is
/// checked on a task of its own, so either one alone triggers the whole read.
fn task_show_tool_default_bounds_comments_and_long_json_notes() {
    use orbit_core::test_support::fixture_engine::{RunLifecycle, TaskAutomationUpdate};
    use orbit_types::task::{TaskComment, TaskHistoryEntry, history_note_summary};

    let fixture = Fixture::new();
    let workspace = fixture.json(&["workspace", "show", "--format", "json"]);
    let _authority = orbit_common::test_env::unset(
        orbit_common::test_env::INHERITED_AUTHORITY_ENV
            .iter()
            .copied(),
    );
    let runtime = orbit_core::composition::from_roots(
        &fixture.root,
        Path::new(workspace["orbit_root"].as_str().unwrap()),
    )
    .unwrap();
    let add = |title: &str| {
        let task = fixture.json(&[
            "task",
            "add",
            "--title",
            title,
            "--complexity",
            "low",
            "--json",
        ]);
        task["id"].as_str().unwrap().to_owned()
    };
    let append = |id: &str, update: TaskAutomationUpdate| {
        orbit_core::test_support::EngineHost::new(&runtime)
            .apply_task_automation_update(id, update)
            .unwrap();
    };
    let tool_show = |id: &str, fields: Option<&str>| {
        let mut input = json!({ "id": id });
        if let Some(field) = fields {
            input["fields"] = json!([field]);
        }
        let input = input.to_string();
        fixture.json(&["tool", "run", "orbit.task.show", "--input", &input])
    };
    let comments = |count: usize| {
        (0..count)
            .map(|index| TaskComment {
                actor: None,
                at: chrono::Utc::now(),
                by: "operator".into(),
                message: format!("comment {index}"),
                operation_id: None,
            })
            .collect()
    };
    let noted = |event: &str, note: &str| {
        let mut entry = TaskHistoryEntry::new(chrono::Utc::now(), "system", event);
        entry.note = Some(note.to_owned());
        entry
    };

    // At the comment bound, with only short or non-JSON notes, nothing changes.
    let whole = add("Within the bounds");
    append(
        &whole,
        TaskAutomationUpdate {
            append_comments: comments(20),
            append_history: vec![
                noted("short_json", r#"{"summary":"short"}"#),
                noted("long_text", &"plain words ".repeat(200)),
            ],
            ..Default::default()
        },
    );
    let shown = tool_show(&whole, None);
    for field in ["comments", "history"] {
        assert_eq!(shown[field], tool_show(&whole, Some(field))[field]);
    }
    assert!(shown.get("comments_omitted").is_none(), "{shown}");

    let chatty = add("Many comments");
    append(
        &chatty,
        TaskAutomationUpdate {
            append_comments: comments(30),
            ..Default::default()
        },
    );
    let stored = tool_show(&chatty, Some("comments"))["comments"].clone();
    let entries = stored.as_array().unwrap();
    assert_eq!(entries.len(), 30);
    for (index, comment) in entries.iter().enumerate() {
        assert_eq!(comment["message"], format!("comment {index}"));
    }
    let bounded = tool_show(&chatty, None);
    assert_eq!(bounded["comments"], json!(entries[10..]));
    assert_eq!(bounded["comments_omitted"], 10);
    let cli = fixture.json(&["task", "show", &chatty, "--json"]);
    assert_eq!(cli["comments"], stored);
    assert!(cli.get("comments_omitted").is_none(), "{cli}");

    let padding = "x".repeat(2_000);
    let intent = json!([{"summary": "merge intent", "record": padding}]).to_string();
    let landing = json!({"summary": "landed on the base", "record": padding}).to_string();
    let noisy = add("Long JSON notes");
    append(
        &noisy,
        TaskAutomationUpdate {
            append_history: vec![
                noted("claim_merge_intent", &intent),
                noted("landing_completed", &landing),
            ],
            ..Default::default()
        },
    );
    let history = tool_show(&noisy, Some("history"))["history"].clone();
    let bounded = tool_show(&noisy, None);
    for (event, note) in [
        ("claim_merge_intent", &intent),
        ("landing_completed", &landing),
    ] {
        let find = |rows: &serde_json::Value| {
            rows.as_array()
                .unwrap()
                .iter()
                .find(|row| row["event"] == event)
                .unwrap()
                .clone()
        };
        assert_eq!(find(&history)["note"], **note);
        let row = find(&bounded["history"]);
        assert_eq!(row["note"], history_note_summary(note));
        assert_eq!(row["note_summarized"], true);
    }
    assert!(bounded.get("history_omitted").is_none(), "{bounded}");
    assert!(bounded.get("comments_omitted").is_none(), "{bounded}");
    let cli = fixture.json(&["task", "show", &noisy, "--json"]);
    assert_eq!(cli["history"], history);
}

/// STD-11 §R29: the default `orbit.task.show` answer does not grow with a
/// task's history or repeat a pilot receipt, while every projection and
/// `orbit task show --json` still read the stored record.
fn task_show_tool_default_is_bounded_and_the_stored_record_stays_whole() {
    use orbit_core::test_support::fixture_engine::{RunLifecycle, TaskAutomationUpdate};
    use orbit_types::task::{TaskComment, TaskHistoryEntry};

    let fixture = Fixture::new();
    let id = fixture.json(&["task", "list", "--json"])[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let workspace = fixture.json(&["workspace", "show", "--format", "json"]);
    let _authority = orbit_common::test_env::unset(
        orbit_common::test_env::INHERITED_AUTHORITY_ENV
            .iter()
            .copied(),
    );
    let runtime = orbit_core::composition::from_roots(
        &fixture.root,
        Path::new(workspace["orbit_root"].as_str().unwrap()),
    )
    .unwrap();
    let tool_show = |projection: serde_json::Value| {
        let mut input = json!({ "id": id });
        input
            .as_object_mut()
            .unwrap()
            .extend(projection.as_object().unwrap().clone());
        let input = input.to_string();
        fixture.json(&["tool", "run", "orbit.task.show", "--input", &input])
    };

    let short = tool_show(json!({}));
    assert_eq!(
        short["history"],
        tool_show(json!({"fields": ["history"]}))["history"]
    );
    assert!(short.get("history_omitted").is_none(), "{short}");

    let receipt = |operation_id: &str| {
        json!({
            "summary": "selectors 1 → 2; crew fixture-crew",
            "assessment_artifact": format!("pilot/assessment-{operation_id}.json"),
            "assessment_sha256": "0".repeat(64),
            "operation_id": operation_id,
        })
        .to_string()
    };
    let typed = "a".repeat(64);
    let legacy = "b".repeat(64);
    let inline = json!({"assessment": {
        "disposition": "selectors", "confidence": "high", "recommended_crew": "fixture-crew",
        "recommended_complexity": "medium", "assessment_rationale": "Inline rationale",
    }});
    let comment = |by: &str, message: String, operation_id: Option<&str>| TaskComment {
        actor: None,
        at: chrono::Utc::now(),
        by: by.into(),
        message,
        operation_id: operation_id.map(str::to_owned),
    };
    let existing = short["history"].as_array().unwrap().len();
    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &id,
            TaskAutomationUpdate {
                append_history: (existing..60)
                    .map(|row| {
                        TaskHistoryEntry::new(chrono::Utc::now(), "system", format!("row_{row}"))
                    })
                    .collect(),
                append_comments: vec![
                    comment("task-pilot", receipt(&typed), Some(&typed)),
                    comment(
                        "task-pilot",
                        format!("operation_id={legacy}\n{}", receipt(&legacy)),
                        None,
                    ),
                    comment(
                        "task-pilot",
                        format!("operation_id={typed}\n{inline}"),
                        None,
                    ),
                    comment("operator", receipt(&typed), None),
                ],
                ..Default::default()
            },
        )
        .unwrap();

    let history = tool_show(json!({"fields": ["history"]}))["history"].clone();
    let rows = history.as_array().unwrap();
    assert!(rows.len() >= 60, "{}", rows.len());
    let stored = tool_show(json!({"fields": ["comments"]}))["comments"].clone();
    let bounded = tool_show(json!({}));
    assert_eq!(bounded["history"], json!(rows[rows.len() - 20..]));
    assert_eq!(bounded["history_omitted"], rows.len() - 20);

    let shown = bounded["comments"].as_array().unwrap();
    assert_eq!(shown.len(), 4, "no comment is left out: {bounded}");
    for (index, operation_id) in [(0, &typed), (1, &legacy)] {
        let comment = &shown[index];
        assert_eq!(comment["message"], "selectors 1 → 2; crew fixture-crew");
        assert_eq!(comment["operation_id"], **operation_id);
        assert_eq!(
            comment["pilot"],
            json!({
                "assessment_artifact": format!("pilot/assessment-{operation_id}.json"),
                "assessment_sha256": "0".repeat(64),
            })
        );
    }
    assert_eq!(stored[0]["message"], receipt(&typed));
    assert_eq!(shown[2], stored[2], "an inline assessment stays as stored");
    assert_eq!(shown[3], stored[3], "another author's comment is untouched");

    let cli = fixture.json(&["task", "show", &id, "--json"]);
    assert_eq!(cli["history"], history);
    assert_eq!(cli["comments"], stored);
    assert!(cli.get("history_omitted").is_none(), "{cli}");
}

#[test]
fn pilot_comment_rendering() {
    for (name, check) in [
        (
            "task_show_tool_default_bounds_comments_and_long_json_notes",
            task_show_tool_default_bounds_comments_and_long_json_notes as fn(),
        ),
        (
            "task_show_tool_default_is_bounded_and_the_stored_record_stays_whole",
            task_show_tool_default_is_bounded_and_the_stored_record_stays_whole as fn(),
        ),
        (
            "approval_prints_latest_pilot_blocker_warnings_in_text_and_json",
            approval_prints_latest_pilot_blocker_warnings_in_text_and_json as fn(),
        ),
        (
            "task_show_summarizes_pilot_comments_without_changing_json_or_fallback",
            task_show_summarizes_pilot_comments_without_changing_json_or_fallback as fn(),
        ),
        (
            "task_show_prints_pilot_notes_under_the_pilot_summary",
            task_show_prints_pilot_notes_under_the_pilot_summary as fn(),
        ),
        (
            "task_show_summarizes_resident_comments_without_changing_json_or_fallback",
            task_show_summarizes_resident_comments_without_changing_json_or_fallback as fn(),
        ),
        (
            "task_show_neutralizes_terminal_controls_in_title_description_and_comments",
            task_show_neutralizes_terminal_controls_in_title_description_and_comments as fn(),
        ),
        (
            "task_show_serves_backlog_task_with_decision_and_unreadable_pilot_evidence",
            task_show_serves_backlog_task_with_decision_and_unreadable_pilot_evidence as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
    }
}
