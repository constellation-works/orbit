//! A `free_form` act over the real command line: what `orbit decision show`
//! tells the approver, and what an `orbit` command started by an approved
//! line may do. The line's shell gets a cleared environment with no
//! `ORBIT_*` name, no stdin and no terminal, so the command it starts is an
//! unidentified local caller, not the operator who pressed.

use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::context::ActorIdentity;
use orbit_types::task::TaskStatus;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

use crate::confined_answer::defer_confined_answer;
use crate::isolated_cli_fixture::Fixture;

/// Give the fixture a human crew and return a holder for each request, then
/// one task for an act to reject.
fn tasks(fixture: &Fixture, holders: usize) -> (Vec<String>, String) {
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let workspace_root = Path::new(shown["orbit_root"].as_str().unwrap());
    let config_path = workspace_root.join("config.toml");
    let mut config = std::fs::read_to_string(&config_path).unwrap_or_default();
    config.push_str("\n[crews.dk]\nkind = \"human\"\n");
    std::fs::write(&config_path, config).unwrap();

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
        (0..holders)
            .map(|index| add(&format!("Decide part {index}"), Some("dk")))
            .collect(),
        add("Design part one", None),
    )
}

/// An agent's raise of one option carrying `act`; returns the request id.
fn raise(fixture: &Fixture, holder: &str, act: Value) -> String {
    let input = json!({
        "action": "raise",
        "model": "codex",
        "task_id": holder,
        "question": "Run it?",
        "options": [
            {"label": "Run it", "consequence": "It runs once.", "recommended": true,
                "acts": [act]},
            {"label": "Leave it", "consequence": "Nothing runs."},
        ],
    })
    .to_string();
    let raised = fixture.json(&["tool", "run", "orbit.decision", "--input", &input]);
    assert_eq!(raised["gate"], "act_request", "{raised}");
    raised["id"].as_str().unwrap().to_string()
}

fn line(command: &str, cwd: &Path) -> Value {
    json!({"kind": "free_form", "command": command, "cwd": cwd,
        "reason": "Settle the design from the host."})
}

/// The operator's `orbit decision answer <id> 1`, then the act's row once
/// its run has recorded it.
fn approve_and_settle(fixture: &Fixture, request_id: &str) -> Value {
    fixture
        .command(&["decision", "answer", request_id, "1", "--json"])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success();
    wait_for_row(fixture, request_id)
}

/// The act's row once its run has recorded it.
fn wait_for_row(fixture: &Fixture, request_id: &str) -> Value {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        let request = fixture.json(&["decision", "show", request_id, "--json"]);
        let row = request["resolution"]["act_apply"]["rows"][0].clone();
        if row["state"] != "pending" {
            return row;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the act's run never recorded it: {request}"
        );
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

/// Write a `[[acts.allow]]` entry releasing `line` in `dir` to any caller,
/// in the host's global config, which the raise reads.
fn release_line(fixture: &Fixture, line: &str, dir: &Path) {
    let config = fixture.root.join("config.toml");
    let mut text = std::fs::read_to_string(&config).unwrap_or_default();
    text.push_str(&format!(
        "\n[[acts.allow]]\nline = {line:?}\ncwd = {:?}\nby = \"any\"\n",
        dir.display().to_string()
    ));
    std::fs::write(config, text).unwrap();
}

/// The plain `orbit decision show` card for `request_id`.
fn card_of(fixture: &Fixture, request_id: &str) -> String {
    String::from_utf8(
        fixture
            .command(&["decision", "show", request_id])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap()
}

fn evidence(fixture: &Fixture, name: &str) -> PathBuf {
    let dir = fixture.home.canonicalize().unwrap().join("line-evidence");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

#[test]
fn the_card_shows_the_line_whole_then_where_it_runs_then_the_raisers_words() {
    if crate::isolated_test::run_in_child(
        "free_form_act_cli::the_card_shows_the_line_whole_then_where_it_runs_then_the_raisers_words",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let (holders, _) = tasks(&fixture, 1);
    let cwd = fixture.repo.canonicalize().unwrap();
    let command = "git fetch origin && make install";
    let mut act = line(command, &cwd);
    act["timeout_seconds"] = json!(900);
    let request_id = raise(&fixture, &holders[0], act);

    let output = fixture
        .command(&["decision", "show", &request_id])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let card = String::from_utf8(output).unwrap();
    // The full `Where:` rendering, derived from the JSON summary the card
    // prints: the host/user line, then the workspace/branch line indented
    // under it. The fixture's `cwd` is the registered workspace checkout,
    // so the second line must be there and name the branch.
    let shown = fixture.json(&["decision", "show", &request_id, "--json"]);
    let location = shown["answers"][0]["acts"][0]["summary"]["command"]["where"]
        .as_str()
        .unwrap()
        .to_string();
    let expected_where = {
        let mut lines = location.split('\n');
        let first = lines.next().unwrap_or_default();
        let rest: Vec<&str> = lines.collect();
        assert!(
            rest.iter().any(|line| line.contains(", branch ")),
            "fixture `Where:` lost its workspace/branch line: {location:?}"
        );
        let mut rendered = format!("Where: {first}");
        for line in rest {
            rendered.push_str(&format!("\n  {line}"));
        }
        rendered
    };
    assert!(
        expected_where.starts_with("Where: audit-qa, as "),
        "{expected_where:?}"
    );
    let parts = [
        "Run this command?".to_string(),
        "Asked by codex, as claimed".to_string(),
        format!("line: {command}"),
        "What happens: Orbit can’t say what this command does. Read the line.".to_string(),
        expected_where,
        "Time limit: 15 min".to_string(),
        "Undo: Orbit cannot say whether this can be undone.".to_string(),
        "Why: “Settle the design from the host.”".to_string(),
        "Recorded as:".to_string(),
        "  Run command: “Run it” “It runs once.”".to_string(),
        "  Don’t run: “Leave it” “Nothing runs.”".to_string(),
        "  Quoted words are codex’s, as claimed, not checked by Orbit".to_string(),
        "Exact call and instructions".to_string(),
        "host: audit-qa · user: ".to_string(),
        format!("directory: {}", cwd.display()),
        "read now: workspace ".to_string(),
        "environment names: none".to_string(),
        "timeout: 900s".to_string(),
        "runs with: the `host` capability, for this one run".to_string(),
        "digest: sha256:v2:".to_string(),
        concat!(
            "The raiser's words (raised by codex, as claimed). ",
            "Orbit did not write or check these:",
        )
        .to_string(),
        "label: Run it".to_string(),
        "reason for call 1: Settle the design from the host.".to_string(),
    ];
    let mut from = 0;
    for part in &parts {
        let at = card[from..]
            .find(part.as_str())
            .unwrap_or_else(|| panic!("`{part}` is missing or out of order in:\n{card}"));
        from += at + part.len();
    }
    // No literal `\n` escape survives in the `Where:` block: the summary's
    // own line break renders as a real break, not as two characters.
    let where_block = &card[card.find("Where:").unwrap()..card.find("Time limit:").unwrap()];
    assert!(
        !where_block.contains("\\n"),
        "literal `\\n` in the `Where:` block:\n{where_block}"
    );
    // Orbit describes none of the line, and a first approval says nothing
    // of earlier ones.
    let heading = card.find("The raiser's words").unwrap();
    assert_eq!(card.matches(&format!("line: {command}")).count(), 1);
    for words in ["preview:", "dry run:", "approved before"] {
        assert!(!card[..heading].contains(words), "`{words}` in:\n{card}");
    }
}

#[test]
fn an_orbit_command_started_by_an_approved_line_is_not_the_operators() {
    if crate::isolated_test::run_in_child(
        "free_form_act_cli::an_orbit_command_started_by_an_approved_line_is_not_the_operators",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let (holders, target) = tasks(&fixture, 3);
    let cwd = fixture.repo.canonicalize().unwrap();
    // A request only the operator may approve: its option rejects `target`.
    let guarded = raise(
        &fixture,
        &holders[0],
        json!({"kind": "orbit", "tool": "orbit.task.update",
            "input": {"id": target, "status": "rejected", "note": "Withdrawn"},
            "reason": "The expectations proposal replaced it."}),
    );
    let orbit = format!(
        "{} --root {}",
        env!("CARGO_BIN_EXE_orbit"),
        fixture.root.display()
    );
    let attempt = |prefix: &str, name: &str| {
        format!(
            "{prefix}{orbit} decision answer {guarded} 1 --json > {out} 2>&1; echo $? > {out}.code",
            out = evidence(&fixture, name).display()
        )
    };
    let read = |name: &str| {
        (
            std::fs::read_to_string(evidence(&fixture, name)).unwrap(),
            std::fs::read_to_string(evidence(&fixture, &format!("{name}.code")))
                .unwrap()
                .trim()
                .to_string(),
        )
    };
    let status_of = |id: &str| fixture.json(&["task", "show", id, "--json"])["status"].clone();

    if defer_confined_answer(
        "free_form_act_cli::an_orbit_command_started_by_an_approved_line_is_not_the_operators",
    ) {
        return;
    }
    // The operator approves a line that tries the operator's own command.
    let request_id = raise(&fixture, &holders[1], line(&attempt("", "plain"), &cwd));
    let row = approve_and_settle(&fixture, &request_id);
    assert_eq!(row["state"], "applied", "{row}");
    let (output, code) = read("plain");
    assert_ne!(code, "0", "{output}");
    assert!(output.contains("operator"), "{output}");
    let request = fixture.json(&["decision", "show", &guarded, "--json"]);
    assert_eq!(request["state"], "open", "{request}");
    assert_eq!(status_of(&target), "backlog");

    // The operator override is the line's to spell out, where the card
    // shows it whole. Nothing in the environment marks the command as an
    // agent's, so Orbit honours it as it does in the operator's own shell.
    let overridden = attempt("ORBIT_OPERATOR=1 ", "override");
    let request_id = raise(&fixture, &holders[2], line(&overridden, &cwd));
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
    assert!(card.contains(&format!("line: {overridden}")), "{card}");
    let row = approve_and_settle(&fixture, &request_id);
    assert_eq!(row["state"], "applied", "{row}");
    let (output, code) = read("override");
    assert_eq!(code, "0", "{output}");
    assert_eq!(status_of(&target), "rejected");
}

#[test]
fn a_pre_approved_line_that_ran_says_so_and_keeps_its_citation() {
    if crate::isolated_test::run_in_child(
        "free_form_act_cli::a_pre_approved_line_that_ran_says_so_and_keeps_its_citation",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let (holders, _) = tasks(&fixture, 1);
    let cwd = fixture.repo.canonicalize().unwrap();
    release_line(&fixture, "mkdir *", &cwd);
    let request_id = raise(&fixture, &holders[0], line("mkdir released", &cwd));

    let row = wait_for_row(&fixture, &request_id);
    assert_eq!(row["state"], "applied", "{row}");
    assert!(cwd.join("released").is_dir(), "the approved words ran");
    let card = card_of(&fixture, &request_id);
    assert!(
        card.contains(
            "pre-approved: acts.allow[1] (`mkdir *`), ran with no shell: `mkdir` `released`"
        ),
        "{card}"
    );
    let shown = fixture.json(&["decision", "show", &request_id, "--json"]);
    assert_eq!(
        shown["resolution"]["allowed"]["entry"], "acts.allow[1]",
        "{shown}"
    );
    assert_eq!(
        shown["resolution"]["allowed"]["words"],
        json!(["mkdir", "released"]),
        "{shown}"
    );
}

#[test]
fn a_pre_approved_line_refused_before_it_starts_claims_no_run() {
    if crate::isolated_test::run_in_child(
        "free_form_act_cli::a_pre_approved_line_refused_before_it_starts_claims_no_run",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let (holders, _) = tasks(&fixture, 1);
    let cwd = fixture.repo.canonicalize().unwrap();
    // The entry releases the words, but the program does not exist, so the
    // line never starts: its row is a refusal with no output.
    release_line(&fixture, "orbit-no-such-program-for-acts *", &cwd);
    let request_id = raise(
        &fixture,
        &holders[0],
        line("orbit-no-such-program-for-acts made", &cwd),
    );

    let row = wait_for_row(&fixture, &request_id);
    assert_eq!(row["state"], "failed", "{row}");
    assert_eq!(row["code"], "script_line_start_failed", "{row}");
    assert!(row["output"].is_null(), "{row}");
    let card = card_of(&fixture, &request_id);
    assert!(
        card.contains(
            "pre-approved: acts.allow[1] (`orbit-no-such-program-for-acts *`), approved words: `orbit-no-such-program-for-acts` `made`"
        ),
        "{card}"
    );
    assert!(!card.contains("ran with no shell"), "{card}");
    assert!(
        card.contains("call 1 `free_form`: failed (script_line_start_failed)"),
        "{card}"
    );
    assert!(!cwd.join("made").exists(), "nothing was created");
}

#[test]
fn a_moved_head_warns_press_refusal_and_keeps_request_open() {
    if crate::isolated_test::run_in_child(
        "free_form_act_cli::a_moved_head_warns_press_refusal_and_keeps_request_open",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let (holders, _) = tasks(&fixture, 1);
    let cwd = fixture.repo.canonicalize().unwrap();
    let git = |args: &[&str]| {
        let output = crate::git_repo::command()
            .args(args)
            .current_dir(&cwd)
            .env("HOME", &fixture.home)
            .env("GIT_AUTHOR_NAME", "Orbit Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@orbit.local")
            .env("GIT_COMMITTER_NAME", "Orbit Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@orbit.local")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    std::fs::write(cwd.join("file.txt"), "first\n").unwrap();
    git(&["add", "file.txt"]);
    git(&["commit", "-m", "initial"]);
    let head = git(&["rev-parse", "HEAD"]);

    let mut act = line("true", &cwd);
    act["at_head"] = json!(head);
    let request_id = raise(&fixture, &holders[0], act);

    std::fs::write(cwd.join("file.txt"), "second\n").unwrap();
    git(&["add", "file.txt"]);
    git(&["commit", "-m", "advance head"]);

    let card = card_of(&fixture, &request_id);
    assert!(
        card.contains(concat!(
            "The directory is not at that commit now. ",
            "Approving is refused: nothing runs and the request stays open."
        )),
        "expected immediate refusal warning: {card}"
    );
    assert!(!card.contains("script_act_head_moved"), "{card}");

    if defer_confined_answer(
        "free_form_act_cli::a_moved_head_warns_press_refusal_and_keeps_request_open",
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
    let payload: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(payload["code"], "request_superseded", "{payload}");
    let shown = fixture.json(&["decision", "show", &request_id, "--json"]);
    assert_eq!(shown["state"], "open", "{shown}");
}
