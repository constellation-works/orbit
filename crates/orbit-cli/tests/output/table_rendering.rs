#![allow(missing_docs)]
// Tests use unwrap/expect to keep fixture setup readable.
#![allow(clippy::expect_used, clippy::unwrap_used)]

//! End-to-end coverage for the borderless list contract (ADR-0307,
//! `docs/design/terminal-interface/specs/table-rendering.md`): a rendered list
//! is exactly one line per record, carries no box-drawing glyphs, and puts its
//! empty state on stderr.
//!
//! The task-list case carries titles far longer than a terminal line, which
//! is what used to wrap a single record across three or four lines. Tool and
//! skill lists share that renderer; their plain and JSON bytes stay pinned by
//! the output goldens.
//!
//! `assert_cmd` captures stdout through a pipe, so the default form these
//! subprocesses produce is the *plain* one: `auto` resolving against a
//! non-terminal sink, which suppresses the header (`specs/output-modes.md` §2).
//! Since [ORB-10586] each case asserts both that form and the header-bearing
//! `--format table`, which is the only way to reach the table rendering from a
//! pipe — and the one-line-per-record invariant is the same in both.

use assert_cmd::cargo::cargo_bin_cmd;
use chrono::{Duration, Utc};
use orbit_common::test_env;
use orbit_types::task::{TaskHistoryEntry, TaskStatus};
use serde_json::{Value, json};
use std::io::Write as _;
use std::process::Output;

use crate::output::attention;
use crate::output::common::color;
use crate::output::common::render;
use crate::output::common::timestamp::{short_utc_str, short_utc_str_at};
use crate::output::sink::{FormatArg, OutputSink, SinkEnv};
use crate::task_workspace::{TaskSeed, TestWorkspace};

const BOX_GLYPHS: &[char] = &['─', '│', '┌', '┐', '└', '┘', '├', '┤', '┬', '┴', '┼'];

const LONG_TITLE: &str = "Terminal tables are borderless with a one-line row invariant, and this title is deliberately far longer than any terminal is wide so that it has to be truncated rather than wrapped";

const SHORTENING_HINT: &str =
    "Table details shortened. Use --format plain or --json for full output.";

/// What one list shows in each output format.
struct ListFormats {
    command: &'static str,
    /// The only key of the `--json` document holding the rows; `None` is a bare array.
    envelope: Option<&'static str>,
    /// Exact record count; `None` is whatever the non-empty JSON document holds.
    count: Option<usize>,
    /// Tab-separated fields a plain row may have, at least and at most.
    fields: (usize, usize),
    /// First column label, which plain output shows only under `--header`.
    first_column: &'static str,
    header: Option<&'static str>,
    present: &'static [&'static str],
    absent: &'static [&'static str],
}

/// Whitespace-separated words: a command line's arguments, or a list of needles.
fn words(line: &str) -> Vec<&str> {
    line.split_whitespace().collect()
}

/// Run `orbit <line>` through the fixture; a failure names the command.
fn run(workspace: &TestWorkspace, line: &str) -> Output {
    workspace.run(&words(line), line)
}

#[cfg(unix)]
fn operator(workspace: &TestWorkspace, line: &str) -> Output {
    workspace.run_as_operator(&words(line), line)
}

fn utf8(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).expect("utf-8 output")
}

fn stdout_of(workspace: &TestWorkspace, line: &str) -> String {
    utf8(run(workspace, line).stdout)
}

fn document(workspace: &TestWorkspace, line: &str) -> Value {
    serde_json::from_slice(&run(workspace, line).stdout).expect(line)
}

/// Every line of an NDJSON stream, parsed.
fn records(stdout: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(stdout)
        .lines()
        .map(|line| serde_json::from_str(line).expect("valid NDJSON record"))
        .collect()
}

fn tabbed(line: &str) -> Vec<&str> {
    line.split('\t').collect()
}

fn collapsed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[track_caller]
fn assert_has(case: &str, text: &str, needles: &[&str]) {
    for needle in needles {
        assert!(
            text.contains(needle),
            "{case}: missing {needle:?} in {text:?}"
        );
    }
}

#[track_caller]
fn assert_lacks(case: &str, text: &str, needles: &[&str]) {
    for needle in needles {
        assert!(
            !text.contains(needle),
            "{case}: unwanted {needle:?} in {text:?}"
        );
    }
}

/// An `orbit` command in the fixture checkout, free of inherited authority.
fn orbit_command(workspace: &TestWorkspace) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(&workspace.work)
        .env("HOME", &workspace.home)
        .env("USERPROFILE", &workspace.home);
    command
}

#[test]
fn task_list_renders_one_line_per_task() {
    let workspace = workspace();
    workspace.seed_tasks(
        &(0..3)
            .map(|i| workspace.task_seed(&format!("{LONG_TITLE} ({i})")))
            .collect::<Vec<_>>(),
    );

    // Plain carries no header; `--format table` carries one.
    for (line, header) in [("task list", false), ("task list --format table", true)] {
        assert_record_lines(&run(&workspace, line), 3, header, line);
    }
}

/// Terminal tables identify when their cells or columns are shortened, while
/// pipe and machine-readable output keep their existing full-text forms.
#[cfg(unix)]
#[test]
fn shortened_cli_tables_print_a_hint_only_in_terminal_table_mode() {
    let workspace = workspace();
    workspace.seed_tasks(&[workspace.task_seed(LONG_TITLE)]);
    let lists = ["task list", "tool list", "tool show github.run.logs"];

    for (line, width) in lists
        .map(|line| (line, "80"))
        .into_iter()
        .chain([("doctor --all", "20")])
    {
        let (stdout, mut stderr) = terminal(&workspace, line, width);
        // At 20 columns the hint itself wraps.
        if width == "20" {
            stderr = collapsed(&stderr);
        }
        assert_eq!(
            stderr.matches(SHORTENING_HINT).count(),
            1,
            "{line} reports one shortening hint on stderr at {width} columns: {stderr:?}"
        );
        assert_lacks(line, &stdout, &[SHORTENING_HINT]);
        assert!(
            !stdout.trim().is_empty(),
            "{line} keeps its table payload on stdout: {stdout:?}"
        );
    }

    // A table that fits, and one with no rows, shorten nothing.
    for (line, width) in [("task list", "500"), ("task list --status done", "80")] {
        let (stdout, stderr) = terminal(&workspace, line, width);
        assert_lacks(line, &stdout, &[SHORTENING_HINT]);
        assert_lacks(line, &stderr, &[SHORTENING_HINT]);
    }

    for line in lists {
        let piped = run(&workspace, line);
        let explicit_plain = run(&workspace, &format!("{line} --format plain"));
        assert_eq!(piped.stdout, explicit_plain.stdout, "{line} plain bytes");
        assert_lacks(line, &utf8(piped.stdout), &[SHORTENING_HINT]);

        let json = run(&workspace, &format!("{line} --json"));
        serde_json::from_slice::<Value>(&json.stdout).expect("valid JSON output");
        assert_lacks(line, &utf8(json.stdout), &[SHORTENING_HINT]);
    }

    // The hint is advisory: a stderr pipe whose reader is gone must not turn a
    // table that already reached stdout into a panic (exit 101).
    let (reader, writer) = std::io::pipe().expect("stderr pipe");
    drop(reader);
    let closed = run_cli_on_terminal_at_width_with_operator(
        &workspace,
        &words("task list"),
        "120",
        false,
        writer.into(),
    );
    let stdout = String::from_utf8_lossy(&closed.stdout);
    assert_has(
        "closed stderr keeps the table",
        &stdout,
        &["Terminal tables"],
    );

    // With a writable stderr, the hint is all it receives and stays off stdout.
    let (stdout, stderr) = terminal(&workspace, "task list", "120");
    assert_eq!(
        stderr.trim(),
        SHORTENING_HINT,
        "a writable stderr receives only the one shortening hint: {stderr:?}"
    );
    assert_has("writable stderr", &stdout, &["Terminal tables"]);
    assert_lacks("writable stderr", &stdout, &[SHORTENING_HINT]);
}

#[cfg(unix)]
#[test]
fn ci_failure_table_keeps_recorded_at_and_json_keeps_the_full_stamp() {
    let workspace = workspace();
    let recorded_at = Utc::now() - Duration::days(400);
    let task_id = "TASK-FIXTURE-TIMESTAMP";
    let check = "CI / Test (shard 1)";
    let signature = concat!(
        "the integration test failed while collecting ",
        "a long diagnostic record"
    );
    let mut seed = workspace.task_seed("CI failure timestamp fixture");
    seed.history.push(TaskHistoryEntry {
        actor: None,
        at: recorded_at,
        by: "fixture".into(),
        event: "ci_failure_recorded".into(),
        note: Some(
            json!({
                "schema_version": 1,
                "task_id": task_id,
                "head_sha": "a".repeat(40),
                "pr_number": null,
                "producing_run_id": null,
                "check": check,
                "signature": signature,
                "class": "unknown",
                "landing_class": "unknown",
                "evidence": "the rerun passed"
            })
            .to_string(),
        ),
        from_status: None,
        to_status: None,
        operation_id: None,
        decision: None,
        surface: None,
        caller: None,
    });
    seed.history.push(TaskHistoryEntry {
        actor: None,
        at: recorded_at + Duration::minutes(1),
        by: "fixture".into(),
        event: "ci_failure_reclassified".into(),
        note: Some(
            json!({
                "schema_version": 1,
                "head_sha": "a".repeat(40),
                "check": check,
                "from": "unknown",
                "to": "infrastructure",
                "evidence": "the base branch failed the same check"
            })
            .to_string(),
        ),
        from_status: None,
        to_status: None,
        operation_id: None,
        decision: None,
        surface: None,
        caller: None,
    });
    workspace.seed_tasks(&[seed]);

    let json = document(&workspace, "agent ci-failures --window 500d --json");
    let raw = recorded_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    assert_eq!(json["records"][0]["recorded_at"], raw);
    assert_eq!(json["records"][0]["class"], "infrastructure");

    let (table, _) = terminal(
        &workspace,
        "agent ci-failures --window 500d --format table",
        "80",
    );
    let row = table
        .lines()
        .find(|line| line.contains(task_id))
        .expect("CI failure row");
    let short = short_utc_str(&raw);
    assert!(row.trim_start().starts_with(&short), "{row:?}");
    assert!(
        row.contains('…'),
        "wide flexible columns were not squeezed: {row:?}"
    );
    assert!(
        !row.contains(&raw),
        "raw timestamp leaked into table: {row:?}"
    );
}

/// Attention keeps its repair command beside the reason at narrow terminal
/// widths, and gives pipe consumers a separate final TSV field.
#[cfg(unix)]
#[test]
fn attention_items_keep_the_reason_and_next_command_together() {
    let workspace = workspace();
    let task_id = workspace.add_task("Attention output regression");
    let warning =
        json!({"text": "A reproduced warning needs an operator action.", "holds_promotion": true});
    let receipt = format!(
        "operation_id={}\n{}",
        "a".repeat(64),
        json!({"assessment": {"utility_warnings": [warning]}})
    );
    orbit_command(&workspace)
        .env("ORBIT_ACTOR", "task-pilot")
        .args(["task", "update", &task_id, "--comment", &receipt, "--json"])
        .assert()
        .success();

    let attention = "attention --kind pilot_warning";
    let json = operator(&workspace, &format!("{attention} --json"));
    let document: Value = serde_json::from_slice(&json.stdout).expect("attention JSON");
    assert_eq!(document["counts"]["returned"], 1, "{document}");
    assert_eq!(document["items"][0]["refs"]["task_id"], task_id);
    let item = &document["items"][0];
    let reason = item["reason"].as_str().expect("attention reason");
    let next = item["next"]["command"].as_str().expect("next command");
    assert!(!next.is_empty(), "the fixture has a suggested next command");
    assert_eq!(document["message"], "1 item needs attention");

    for width in ["60", "80", "120"] {
        let stdout = normalize_pty_newlines(&operator_terminal(&workspace, attention, width));
        assert!(stdout.starts_with("1 item needs attention\n"), "{stdout:?}");
        assert_has(width, &stdout, &["Reason:", "Next:", reason]);
        assert!(
            collapsed(&stdout).contains(&collapsed(next)),
            "the complete suggested command is visible at {width} columns: {stdout:?}"
        );
    }

    for suffix in ["", " --format plain"] {
        let stdout = utf8(operator(&workspace, &format!("{attention}{suffix}")).stdout);
        assert!(
            !stdout.contains("\\n"),
            "plain output has no escaped newline: {stdout:?}"
        );
        let records = stdout.lines().collect::<Vec<_>>();
        assert_eq!(records.len(), 2, "one summary plus one item: {stdout:?}");
        assert_eq!(records[0], "1 item needs attention");
        let fields = tabbed(records[1]);
        assert!(
            fields.contains(&reason),
            "reason has its own field: {fields:?}"
        );
        assert_eq!(
            fields.last(),
            Some(&next),
            "next command is a separate final field"
        );
    }

    let header = operator(&workspace, &format!("{attention} --format plain --header"));
    let stdout = utf8(header.stdout);
    let records = stdout.lines().collect::<Vec<_>>();
    assert_eq!(records.len(), 3, "summary, header and one item: {stdout:?}");
    assert_eq!(records[0], "1 item needs attention");
    assert_eq!(
        records[1], "SEVERITY\tKIND\tWORKSPACE\tREF\tAGE\tREASON\tNEXT",
        "the global --header labels the plain fields: {stdout:?}"
    );
    assert_eq!(
        tabbed(records[2]).len(),
        tabbed(records[1]).len(),
        "the item record has one field per header label: {stdout:?}"
    );
}

/// The CLI exposes a crew-only OS limit in human and projected readouts.
#[test]
fn task_effective_os_readout_and_filter_use_the_assigned_executor() {
    let workspace = workspace();
    let tasks = workspace.seed_tasks(&[workspace.task_seed("Crew constrained readout")]);
    let id = tasks[0]["id"].as_str().unwrap();
    let config_path = workspace.work.join(".orbit/config.toml");
    let config = std::fs::read_to_string(&config_path).unwrap_or_default();
    std::fs::write(
        config_path,
        format!("{config}\n[crews.readout]\nmodel = \"fixture\"\nprovider = \"readout\"\n"),
    )
    .unwrap();
    let executors = workspace.home.join(".orbit/resources/executors");
    std::fs::create_dir_all(&executors).unwrap();
    std::fs::write(
        executors.join("readout.yaml"),
        "schemaVersion: 2\nkind: Executor\nmetadata:\n  name: readout\nspec:\n  \
         executor_type: direct_agent\n  command: readout\n  host_os: [macos]\n",
    )
    .unwrap();
    let assign = json!({"id": id, "crew": "readout", "model": "codex"}).to_string();
    workspace.run(
        &["tool", "run", "orbit.task.update", "--input", &assign],
        "assign constrained crew",
    );
    let shown = stdout_of(&workspace, &format!("task show {id}"));
    assert_has(
        "human task show",
        &shown,
        &["Runs on: macOS hosts (crew readout)"],
    );
    let task = document(&workspace, &format!("task show {id} --json"));
    assert_eq!(task["os_requirement"]["any_of"], json!(["macos"]));
    let field = document(
        &workspace,
        &format!("task show {id} --fields os_requirement --json"),
    );
    assert_eq!(field, task["os_requirement"]);
    for (os, count) in [("macos", 1), ("linux", 0)] {
        let listed = document(&workspace, &format!("task list --runs-on {os} --json"));
        assert_eq!(listed.as_array().unwrap().len(), count, "--runs-on {os}");
    }
    let listed = stdout_of(&workspace, "task list --format table");
    assert_has("task OS column", &listed, &["macOS hosts (crew readout)"]);
}

/// A stored title may carry a line feed, carriage return, or tab. The plain form
/// escapes them so the record stays one line with a stable field count, while
/// JSON and NDJSON carry the value exactly as stored (spec §1).
#[test]
fn task_list_plain_escapes_embedded_separators_and_json_keeps_them() {
    const RAW_TITLE: &str = "first line\nsecond\tfield\r\nthird";
    const ESCAPED_TITLE: &str = "first line\\nsecond\\tfield\\r\\nthird";
    const ORDINARY_TITLE: &str = "An ordinary single-line title";
    let workspace = workspace();
    workspace.seed_tasks(&[
        workspace.task_seed(RAW_TITLE),
        workspace.task_seed(ORDINARY_TITLE),
    ]);

    let stdout = stdout_of(&workspace, "task list");
    assert!(
        !stdout.contains('\r'),
        "a raw carriage return reached the pipe: {stdout:?}"
    );
    let fields = stdout.lines().map(tabbed).collect::<Vec<_>>();
    assert_eq!(fields.len(), 2, "one physical line per task: {stdout:?}");
    assert_eq!(
        fields[0].len(),
        fields[1].len(),
        "every row carries the same field count: {stdout:?}"
    );
    let cells = fields.concat();
    assert!(
        cells.contains(&ESCAPED_TITLE),
        "the embedded separators are escaped within one field: {stdout:?}"
    );
    assert!(
        cells.contains(&ORDINARY_TITLE),
        "an ordinary title renders unchanged: {stdout:?}"
    );

    let json = document(&workspace, "task list --format json");
    let ndjson = records(&run(&workspace, "task list --format ndjson").stdout);
    assert_eq!(ndjson.len(), 2, "one NDJSON record per task");
    for (form, tasks) in [
        ("JSON", json.as_array().expect("task array")),
        ("NDJSON", &ndjson),
    ] {
        let titles = tasks
            .iter()
            .map(|task| task["title"].as_str().expect("title"))
            .collect::<Vec<_>>();
        assert!(
            titles.contains(&RAW_TITLE),
            "{form} keeps the stored title: {titles:?}"
        );
    }
}

/// Plain output is read positionally (`cut -f`), so the `task list --full`
/// header must not gain SCHEDULED or tool columns when a listed task gains a
/// scheduled start or tool grants: only `--full` selects columns.
#[test]
fn plain_task_list_full_header_ignores_scheduled_and_tool_data() {
    let workspace = workspace();
    workspace.seed_tasks(&[workspace.task_seed("Plain header stability")]);

    let line = "--format plain --header task list --full";
    let before = first_line(&workspace, line);
    run(
        &workspace,
        "task add --title Scheduled --complexity low --not-before 2027-01-01T00:00:00Z \
         --required-tools orbit.search --json",
    );
    assert_eq!(before, first_line(&workspace, line));
    assert_eq!(
        before,
        "ID\tTITLE\tSTATUS\tPRIORITY\tTYPE\tRUNS ON\tSCHEDULED\tREQUIRED TOOLS\t\
         GRANTED TOOLS\tIMPLEMENTED_BY\tCREATED_AT\tUPDATED_AT"
    );
}

fn first_line(workspace: &TestWorkspace, line: &str) -> String {
    let stdout = stdout_of(workspace, line);
    stdout.lines().next().expect("plain header row").to_string()
}

/// A `-j` filter names the job every row carries, but plain `run history`
/// must keep JOB_ID in its field position; STATE and FINISHED_AT follow it.
#[test]
fn plain_run_history_header_keeps_job_id_under_a_job_filter() {
    let workspace = workspace();
    // The same dispatch fixture `output_goldens` uses to persist a run row
    // without fanning out to a provider.
    std::fs::write(
        workspace.work.join(".orbit/config.toml"),
        "[workflow]\ndefault_crew = \"isolation\"\n\n\
         [crews.isolation]\nprovider = \"codex\"\nmodel = \"fixture\"\nenabled = true\n",
    )
    .expect("write fixture dispatch config");
    run(&workspace, "run task-pilot --max-tasks 0 --json");

    // Wait until the fixture worker settles. A run still `pending` or `running`
    // has no error yet, so the ERROR column would appear between the two header
    // reads below; `wait_for_runs` in output_goldens.rs waits the same way.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let job_id = loop {
        let history = document(&workspace, "run history --no-reconcile --json");
        let settled = history["runs"]
            .as_array()
            .and_then(|runs| runs.first())
            .filter(|run| !matches!(run["state"].as_str(), Some("pending" | "running")))
            .and_then(|run| run["job_id"].as_str());
        if let Some(job_id) = settled {
            break job_id.to_string();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "fixture run did not settle: {history}"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    };

    let line = "--format plain --header run history --no-reconcile";
    let unfiltered = first_line(&workspace, line);
    assert_eq!(
        unfiltered,
        first_line(&workspace, &format!("{line} -j {job_id}"))
    );
    assert!(
        tabbed(&unfiltered).contains(&"JOB_ID"),
        "JOB_ID keeps its own field: {unfiltered:?}"
    );
}

/// Filtering a semantic value keeps its column visible and removes only that
/// column's role styling; the other semantic column remains styled. The PTY
/// makes the built CLI resolve its real terminal color path deterministically.
#[cfg(unix)]
#[test]
fn task_list_filtered_status_and_priority_are_neutral_only_in_terminal_tables() {
    let workspace = workspace();
    let proposed_low = workspace.task_seed("Filtered status low priority");
    let mut done_high = workspace.task_seed("Filtered priority completed task");
    done_high.status = TaskStatus::Done;
    let tasks = workspace.seed_tasks(&[
        proposed_low,
        workspace.task_seed("Filtered status high priority"),
        done_high,
    ]);
    for (task, priority) in tasks.iter().zip(["low", "high", "high"]) {
        let id = task["id"].as_str().expect("task id");
        run(
            &workspace,
            &format!("task update {id} --priority {priority} --json"),
        );
    }

    // The filtered value stays visible but unstyled; the other column keeps its role.
    for (filter, has, lacks) in [
        (
            "--status proposed",
            ["STATUS", "proposed", "\x1b[91mhigh", "\x1b[2mlow"].as_slice(),
            ["\x1b[93mproposed", "\x1b[2mproposed"],
        ),
        (
            "--priority high",
            &["PRIORITY", "high", "\x1b[93mproposed", "\x1b[92mdone"],
            ["\x1b[91mhigh", "\x1b[2mhigh"],
        ),
        (
            "--priority low",
            &["PRIORITY", "low", "\x1b[93mproposed"],
            ["\x1b[2mlow", "\x1b[91mlow"],
        ),
    ] {
        let line = format!("task list {filter} --format table");
        let stdout = normalize_pty_newlines(&terminal(&workspace, &line, "120").0);
        assert_has(filter, &stdout, has);
        assert_lacks(filter, &stdout, &lacks);
    }

    let plain = stdout_of(&workspace, "task list --status proposed --format plain");
    assert!(!plain.contains('\x1b'), "unstyled plain: {plain:?}");
    let rows = plain.lines().map(tabbed).collect::<Vec<_>>();
    assert_eq!(rows.len(), 2, "plain keeps both records: {plain:?}");
    assert!(rows.iter().all(|row| row.get(2) == Some(&"proposed")));

    let json = document(&workspace, "task list --status proposed --format json");
    let records = json.as_array().expect("task list remains a JSON array");
    assert_eq!(records.len(), 2, "JSON keeps both records");
    assert!(records.iter().all(|record| {
        record.is_object()
            && record["status"] == "proposed"
            && matches!(record["priority"].as_str(), Some("low" | "high"))
    }));
}

#[test]
fn job_show_json_contains_no_human_step_rows() {
    let workspace = workspace();

    let json = stdout_of(&workspace, "job show task_pr_pipeline --format json");
    let document: Value = serde_json::from_str(&json).expect("job show JSON");
    assert!(document.is_object(), "job show returned {document}");
    assert_lacks("JSON output has no human step rows", &json, &["ID:"]);

    let human = stdout_of(&workspace, "job show task_pr_pipeline");
    assert_has("job show human output", &human, &["Steps:", "ID:"]);
}

#[test]
fn a_list_with_no_matches_leaves_stdout_empty_and_explains_itself_on_stderr() {
    let workspace = workspace();
    workspace.add_task(LONG_TITLE);

    // Every task starts in `proposed`, so a `done` filter matches nothing.
    let empty = run(&workspace, "task list --status done");

    assert!(
        empty.stdout.is_empty(),
        "a consumer piping the command receives an empty stream, not prose: {}",
        String::from_utf8_lossy(&empty.stdout)
    );
    assert!(
        !String::from_utf8_lossy(&empty.stderr).trim().is_empty(),
        "the empty state names what was searched, on stderr"
    );
}

/// Assert the one-record-per-line invariant plus the absence of borders.
fn assert_record_lines(output: &Output, records: usize, header: bool, label: &str) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines = stdout.lines().collect::<Vec<_>>();

    assert!(
        !stdout.chars().any(|c| BOX_GLYPHS.contains(&c)),
        "{label} must not draw box rules:\n{stdout}"
    );
    let expected = records + usize::from(header);
    assert_eq!(
        lines.len(),
        expected,
        "{label} renders {records} records as {expected} lines:\n{stdout}"
    );
    assert!(
        lines.iter().all(|line| !line.starts_with(' ')),
        "{label} indents no line:\n{stdout}"
    );
    if !header {
        assert!(
            lines.iter().all(|line| line.contains('\t')) || records == 0,
            "{label} is the plain form, so fields are tab-separated:\n{stdout}"
        );
    }
}

fn workspace_template() -> TaskSeed {
    let mut template = TaskSeed::new("");
    template.description = "A record whose rendered row must stay on one line.".into();
    template
}

fn workspace() -> TestWorkspace {
    TestWorkspace::new("table-rendering-test", workspace_template())
}

fn unenclosed_workspace() -> TestWorkspace {
    TestWorkspace::new_unenclosed("table-rendering-test", workspace_template())
}

/// Collapses one or more carriage returns directly before a line feed into `\n`,
/// leaving carriage returns anywhere else intact so unexpected raw `\r` bytes
/// still fail assertions.
///
/// On macOS, the PTY `ONLCR` output path can deliver `\r\r\n` when its
/// 1024-byte output buffer fills between `\r` and `\n`.
pub(super) fn normalize_pty_newlines(output: &str) -> String {
    let mut normalized = String::with_capacity(output.len());
    let mut pending_cr = 0usize;
    for ch in output.chars() {
        match ch {
            '\r' => pending_cr += 1,
            '\n' => {
                pending_cr = 0;
                normalized.push('\n');
            }
            _ => {
                for _ in 0..pending_cr {
                    normalized.push('\r');
                }
                pending_cr = 0;
                normalized.push(ch);
            }
        }
    }
    for _ in 0..pending_cr {
        normalized.push('\r');
    }
    normalized
}

#[test]
fn normalize_pty_newlines_collapses_only_crlf_runs() {
    assert_eq!(normalize_pty_newlines("a\r\nb\n"), "a\nb\n");
    assert_eq!(normalize_pty_newlines("a\r\r\nb\n"), "a\nb\n");
    assert_eq!(normalize_pty_newlines("a\r\r\r\nb"), "a\nb");
    assert_eq!(normalize_pty_newlines("a\rb\n"), "a\rb\n");
    assert_eq!(normalize_pty_newlines("a\r\rb\n"), "a\r\rb\n");
    assert_eq!(normalize_pty_newlines("a\r"), "a\r");
    assert_eq!(normalize_pty_newlines("\r"), "\r");
    assert_eq!(normalize_pty_newlines("\r\r\n"), "\n");
    assert_eq!(
        normalize_pty_newlines("a\r b\r\nc\r\r\nd\r"),
        "a\r b\nc\nd\r"
    );
    assert_eq!(normalize_pty_newlines(""), "");
    assert_eq!(normalize_pty_newlines("plain\nline"), "plain\nline");
    assert_eq!(
        normalize_pty_newlines("日本語\r\r\nテスト\r"),
        "日本語\nテスト\r"
    );
}

/// [`run_cli_on_terminal_at_width`] for a command line, with decoded streams.
#[cfg(unix)]
fn terminal(workspace: &TestWorkspace, line: &str, width: &str) -> (String, String) {
    let output = run_cli_on_terminal_at_width(workspace, &words(line), width);
    let decode = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (decode(&output.stdout), decode(&output.stderr))
}

#[cfg(unix)]
pub(super) fn run_cli_on_terminal_at_width(
    workspace: &TestWorkspace,
    args: &[&str],
    width: &str,
) -> Output {
    run_cli_on_terminal_at_width_with_operator(
        workspace,
        args,
        width,
        false,
        std::process::Stdio::piped(),
    )
}

#[cfg(unix)]
fn operator_terminal(workspace: &TestWorkspace, line: &str, width: &str) -> String {
    let (args, stderr) = (words(line), std::process::Stdio::piped());
    utf8(run_cli_on_terminal_at_width_with_operator(workspace, &args, width, true, stderr).stdout)
}

/// `child_stderr` is the child's fd 2. A pipe whose reader is already gone is
/// the stream an early consumer leaves behind; the returned stderr is then empty.
#[cfg(unix)]
fn run_cli_on_terminal_at_width_with_operator(
    workspace: &TestWorkspace,
    args: &[&str],
    width: &str,
    operator: bool,
    child_stderr: std::process::Stdio,
) -> Output {
    use std::io::Read;
    use std::os::fd::FromRawFd;
    use std::process::Stdio;

    let mut master = -1;
    let mut slave = -1;
    let mut dimensions = libc::winsize {
        ws_row: 24,
        ws_col: width.parse().expect("terminal width"),
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: openpty initializes both descriptors on success; pointers are valid.
    // macOS declares the winsize parameter as *mut, Linux as *const. A raw *mut
    // satisfies both (coercing to *const on Linux) and avoids
    // clippy::unnecessary_mut_passed, which fires on `&mut` where *const suffices.
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::addr_of_mut!(dimensions),
        )
    };
    assert_eq!(rc, 0, "openpty: {}", std::io::Error::last_os_error());
    let mut actual = dimensions;
    // SAFETY: `slave` is the live pty descriptor openpty returned above, and `actual`
    // is a writable winsize that TIOCGWINSZ fills in for the duration of the call.
    let read_size = unsafe { libc::ioctl(slave, libc::TIOCGWINSZ, &mut actual) };
    assert_eq!(read_size, 0, "read PTY window size");
    assert_eq!(actual.ws_col, dimensions.ws_col, "PTY width readback");
    // SAFETY: successful openpty returned owned, distinct file descriptors.
    let mut master = unsafe { std::fs::File::from_raw_fd(master) };
    // SAFETY: slave is the other owned end of the same openpty pair.
    let slave = unsafe { std::fs::File::from_raw_fd(slave) };
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_orbit"));
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    if operator {
        command.env("ORBIT_OPERATOR", "1");
    }
    if let Some(filter) = workspace.child_log_filter {
        command.env("RUST_LOG", filter);
    }
    let mut child = command
        .current_dir(&workspace.work)
        .env("HOME", &workspace.home)
        .env("USERPROFILE", &workspace.home)
        .env("TERM", "xterm-256color")
        .env_remove("COLUMNS")
        .env_remove("NO_COLOR")
        .env_remove("ORBIT_FORMAT")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(slave))
        .stderr(child_stderr)
        .spawn()
        .expect("run CLI on terminal");
    drop(command);
    let mut stdout = Vec::new();
    if let Err(error) = master.read_to_end(&mut stdout) {
        // Linux PTY masters signal closure with EIO; other Unix systems return EOF.
        assert_eq!(error.raw_os_error(), Some(libc::EIO), "read pty: {error}");
    }
    let status = child.wait().expect("wait for CLI");
    let mut stderr = Vec::new();
    if let Some(mut pipe) = child.stderr.take() {
        pipe.read_to_end(&mut stderr).expect("read CLI stderr");
    }
    assert!(
        status.success(),
        "CLI command failed with {status}\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&stdout),
        String::from_utf8_lossy(&stderr)
    );
    Output {
        status,
        stdout,
        stderr,
    }
}

#[test]
fn non_tty_sink_has_zero_width_and_no_color_however_loudly_the_env_claims_otherwise() {
    let workspace = workspace();
    workspace.add_task(LONG_TITLE);
    let output = orbit_command(&workspace)
        .env("COLUMNS", "200")
        .env("CLICOLOR_FORCE", "1")
        .env_remove("ORBIT_FORMAT")
        .args(words("task list --format table"))
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains('\x1b'),
        "a redirected stream is never styled, even with CLICOLOR_FORCE set"
    );
    assert!(
        stdout.contains(LONG_TITLE),
        "a redirected stream is never width-adapted, even with COLUMNS set: {stdout}"
    );
    assert_record_lines(&output, 1, true, "non-TTY table");
}

/// An all-fixed table wider than the terminal warns instead of overflowing
/// silently [ORB-20485]: `orbit run history` builds only fixed columns, so the
/// shared fitter's shrink-and-drop path never engages and no "columns hidden"
/// notice fires. The renderer must still say the table does not fit and where
/// the full row lives, while leaving identifier cells whole. Pinned sink
/// widths stand in for a PTY, the way the doctor render fixtures do.
#[test]
fn all_fixed_overflow_warns_and_keeps_identifiers_whole() {
    const RUN_ID: &str = "jrun-20261031-0843-c3";
    const OVERFLOW: &str = "wider than the terminal";
    for width in [60, 80, 120] {
        let (stdout, stderr) = render_overflow_fixture(&format!("fixed-{width}"));
        assert!(
            stderr.lines().all(|line| line.chars().count() <= width),
            "fit notice must word-wrap at {width}: {stderr}"
        );
        assert_eq!(stdout.lines().count(), 2, "table rows stay whole");
    }
    // It says the table does not fit and where the full row lives; no column was
    // hidden, so none may be named, and the identifier cell stays whole.
    let (stdout, stderr) = render_overflow_fixture("narrow-fixed");
    assert_has(
        "narrow-fixed",
        &stderr,
        &[OVERFLOW, "--format plain", "--json"],
    );
    assert_lacks("narrow-fixed", &stderr, &["columns hidden"]);
    assert_has("narrow-fixed", &stdout, &[RUN_ID]);
    assert_eq!(
        stdout.lines().count(),
        2,
        "one header plus one record: {stdout}"
    );

    // A fitting table warns about nothing.
    let (_, stderr) = render_overflow_fixture("wide-fixed");
    assert_lacks("wide-fixed", &stderr, &[OVERFLOW, "columns hidden"]);

    // A dropped flexible column is still named, and then no overflow remains.
    let (_, stderr) = render_overflow_fixture("narrow-flex");
    let dropped = "columns hidden to fit the terminal: TITLE";
    assert_has("narrow-flex", &collapsed(&stderr), &[dropped]);
    assert_lacks("narrow-flex", &collapsed(&stderr), &[OVERFLOW]);

    // Piped plain output carries no notice and stays tab-separated and untruncated.
    let (stdout, stderr) = render_overflow_fixture("plain");
    assert_lacks("plain", &stderr, &["terminal"]);
    assert_has("plain", &stdout, &["\t", RUN_ID]);
}

#[test]
fn optional_fixed_columns_fit_or_leave_required_cells_whole() {
    let values = words("required-identifier first-value second-value third-value");

    let (stdout, stderr) = render_overflow_fixture("optional-fit");
    let notice = collapsed(&stderr);
    assert_has("optional-fit", &stdout, &values[..2]);
    assert_lacks("optional-fit", &stdout, &values[2..]);
    assert_has(
        "optional-fit",
        &notice,
        &["columns hidden to fit the terminal: THIRD, SECOND"],
    );
    assert_lacks("optional-fit", &notice, &["wider than the terminal"]);

    let (stdout, stderr) = render_overflow_fixture("optional-overflow");
    assert_has("optional-overflow", &stdout, &values[..1]);
    assert_lacks("optional-overflow", &stdout, &["first-value"]);
    let notice = [
        "THIRD, SECOND, FIRST",
        "wider than the terminal",
        "--format plain",
        "--json",
    ];
    assert_has("optional-overflow", &collapsed(&stderr), &notice);

    for case in ["optional-unbounded", "optional-plain"] {
        let (stdout, stderr) = render_overflow_fixture(case);
        assert_has(case, &stdout, &values);
        assert_lacks(case, &stderr, &["columns hidden"]);
    }
}

/// `orbit config keys` on an 80-column terminal: the widest KEY and TYPE in
/// the catalog overflow 80 together, so the flexible DESCRIPTION/ALLOWED
/// and the optional TYPE/SECTION hide by name while every KEY stays whole.
#[cfg(unix)]
#[test]
fn config_keys_fit_an_80_column_terminal() {
    fn strip_ansi(line: &str) -> String {
        let mut out = String::new();
        let mut chars = line.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for next in chars.by_ref() {
                    if next == 'm' {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    let workspace = workspace();
    let plain = stdout_of(&workspace, "config keys --format plain --header");
    let longest_key = plain
        .lines()
        .map(|line| tabbed(line)[0])
        .max_by_key(|key| key.chars().count())
        .expect("config keys plain output has a header row")
        .to_string();

    let (stdout, stderr) = terminal(&workspace, "config keys", "80");
    for line in stdout.lines() {
        let visible = strip_ansi(line);
        assert!(
            visible.chars().count() <= 80,
            "config keys:80: line wider than the terminal: {visible:?}"
        );
    }
    assert_has("config keys:80", &stdout, &[&longest_key]);
    let notice = collapsed(&stderr);
    assert_has(
        "config keys:80",
        &notice,
        &[
            "columns hidden to fit the terminal:",
            "ALLOWED",
            "DESCRIPTION",
            "SECTION",
            "TYPE",
        ],
    );
    assert_lacks("config keys:80", &notice, &["wider than the terminal"]);
}

/// `orbit decision list` at 80 columns: EXPIRES takes the short UTC form, so
/// ANSWERS stays visible instead of hiding behind a 30-character RFC 3339
/// stamp. `--json` keeps the full RFC 3339 value.
#[cfg(unix)]
#[test]
fn decision_list_shows_answers_at_80_columns() {
    if crate::isolated_test::run_in_child(
        "table_rendering::decision_list_shows_answers_at_80_columns",
    ) {
        return;
    }

    use orbit_core::app::task;
    use orbit_core::runtime::context::ActorIdentity;
    use orbit_core::test_support::EngineHost;
    use orbit_core::test_support::fixture_engine::{RunLifecycle, TaskAutomationUpdate};
    use orbit_types::task::{DecisionAnswer, DecisionBinding, DecisionGate, DecisionRequest};

    fn strip_ansi(line: &str) -> String {
        let mut out = String::new();
        let mut chars = line.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for next in chars.by_ref() {
                    if next == 'm' {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    let workspace = workspace();
    init_machine(&workspace, "decision-list-80-host");
    {
        let _authority = orbit_common::test_env::unset(
            orbit_common::test_env::INHERITED_AUTHORITY_ENV
                .iter()
                .copied(),
        );
        let runtime = orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(
                &workspace.home.join(".orbit"),
                &workspace.work.join(".orbit"),
            )
            .expect("open decision fixture runtime"),
            ActorIdentity::human("decision-list-fixture"),
        );
        let task = task::add_task(
            &runtime,
            task::TaskAddParams {
                title: "Blocked awaiting a decision".into(),
                description: "decision list fixture".into(),
                status: Some(TaskStatus::Blocked),
                ..Default::default()
            },
        )
        .expect("seed blocked task");
        let history =
            task::get_task_history(runtime.stored(), &task.id).expect("seeded task history");
        let blocked_at = history
            .iter()
            .rfind(|entry| entry.to_status == Some(TaskStatus::Blocked))
            .expect("seeded blocked task records its block")
            .at;
        let answer = |id: &str, label: &str| DecisionAnswer {
            risk_tier: Default::default(),
            id: id.to_string(),
            label: label.to_string(),
            consequence: "the recorded consequence".to_string(),
            option: None,
            acts: Vec::new(),
        };
        let request = DecisionRequest::new(
            task.id.to_string(),
            DecisionGate::BlockTriage,
            vec![
                answer("keep-it", "Keep the criterion"),
                answer("drop-it", "Drop the criterion"),
            ],
            DecisionBinding::BlockEpisode {
                episode: blocked_at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
            },
            "block_triage".to_string(),
            Utc::now(),
        );
        EngineHost::new(&runtime)
            .apply_task_automation_update(
                &task.id,
                TaskAutomationUpdate {
                    append_history: vec![request.history_entry("system")],
                    ..Default::default()
                },
            )
            .expect("record the decision request");
    }

    let doc = document(&workspace, "decision list --json");
    let raw_expires = doc["requests"][0]["expires_at"]
        .as_str()
        .expect("JSON keeps the full expires_at")
        .to_string();
    assert!(
        raw_expires.contains('T'),
        "JSON expiry is full RFC 3339: {raw_expires}"
    );

    let visible_at = |width: &str| {
        let before = Utc::now();
        let (stdout, _stderr) = terminal(&workspace, "decision list", width);
        let after = Utc::now();
        let visible = stdout
            .lines()
            .map(strip_ansi)
            .collect::<Vec<_>>()
            .join("\n");
        let short_forms = [before, after]
            .iter()
            .map(|now| short_utc_str_at(&raw_expires, *now))
            .collect::<Vec<_>>();
        (visible, short_forms)
    };

    // At 80 columns the chosen/offered answers stay whole; the optional
    // EXPIRES column yields before they do.
    let (visible, _short) = visible_at("80");
    for line in visible.lines() {
        assert!(
            line.chars().count() <= 80,
            "decision list:80: line wider than the terminal: {line:?}"
        );
    }
    assert_has(
        "decision list:80",
        &visible,
        &["ANSWERS", "keep-it", "drop-it"],
    );
    assert_lacks("decision list:80", &visible, &[&raw_expires]);

    // Where EXPIRES shows, it is the short UTC form, whole — never the raw
    // RFC 3339 value the JSON document keeps.
    let (visible, short_forms) = visible_at("120");
    assert_has("decision list:120", &visible, &["EXPIRES"]);
    assert_lacks("decision list:120", &visible, &[&raw_expires]);
    assert!(
        short_forms.iter().any(|short| visible.contains(short)),
        "decision list:120: short expiry {short_forms:?} missing in {visible:?}"
    );
}

/// Narrow terminals drop per-term counts (then interval and crews) from
/// `orbit agent scorecard` while keeping every row's model and effort intact
/// and distinguishable; plain, JSON and NDJSON retain the full payload.
#[test]
fn agents_scorecard_keeps_row_names_visible_at_narrow_terminal_widths() {
    let implementer_rows = [
        "gpt-6.2-sol @ high",
        "claude-sonnet-5-6 @ high",
        "claude-sonnet-5-5 @ high",
        "claude-opus-5-6 @ medium",
        "claude-opus-5-5 @ medium",
        "claude-opus-5-6 @ high",
        "gemini-4-neon-high @ high",
        "gemini-4-neon-high @ provider default",
    ];
    let reviewer_rows = [
        "gpt-6.2-sol @ high",
        "claude-opus-5-6 @ high",
        "claude-opus-5-5 @ high",
        "claude-opus-5-5 @ medium",
        "gemini-4-neon-high @ provider default",
    ];
    let pilot_rows = [
        "claude-haiku-5-5 @ high",
        "gpt-6-luna @ high",
        "muse-spark-1.3-contributor @ high",
        "muse-spark-1.3-contributor @ xhigh",
    ];

    for (role, rows, dropped_at_120, dropped_at_60) in [
        (
            "implementers",
            implementer_rows.as_slice(),
            [
                "ESCAPED REGRESSIONS",
                "CREW-CAUSED REWORK",
                "REVIEWER REPAIRS",
                "REVIEW REJECTS",
                "FIRST-PASS ACCEPTS",
            ]
            .as_slice(),
            [
                "ESCAPED REGRESSIONS",
                "CREW-CAUSED REWORK",
                "REVIEWER REPAIRS",
                "REVIEW REJECTS",
                "FIRST-PASS ACCEPTS",
                "LANDED",
                "INTERVAL",
                "CREWS",
            ]
            .as_slice(),
        ),
        (
            "reviewers",
            reviewer_rows.as_slice(),
            [
                "INCOMPLETE REVIEWS",
                "MISSED REGRESSIONS",
                "FAILED FIXES",
                "FALSE REJECTS",
                "REJECTED FINDINGS",
                "FIXES THAT HELD",
            ]
            .as_slice(),
            [
                "INCOMPLETE REVIEWS",
                "MISSED REGRESSIONS",
                "FAILED FIXES",
                "FALSE REJECTS",
                "REJECTED FINDINGS",
                "FIXES THAT HELD",
                "FINDINGS THAT HELD",
                "INTERVAL",
                "CREWS",
            ]
            .as_slice(),
        ),
        (
            "pilots",
            pilot_rows.as_slice(),
            [
                "COSTLY MISSES",
                "MISSED SCOPE BLOCKS",
                "DISMISSED WARNINGS",
                "CONFIRMED WARNINGS",
            ]
            .as_slice(),
            [
                "COSTLY MISSES",
                "MISSED SCOPE BLOCKS",
                "DISMISSED WARNINGS",
                "CONFIRMED WARNINGS",
                "TIER CALIBRATION",
                "F1 LIFT",
                "INTERVAL",
                "CREWS",
            ]
            .as_slice(),
        ),
    ] {
        for width in ["60", "80", "120"] {
            let case = format!("{role}:{width}");
            let (stdout, stderr) = render_scorecard_fixture(&case);
            let notice = collapsed(&stderr);
            assert_has(&case, &stdout, &["RANK", "ROW", "UNITS", "SCORE"]);
            assert_has(&case, &stdout, rows);
            assert_eq!(
                stdout.lines().count(),
                rows.len() + 1,
                "{case}: header plus one line per row:\n{stdout}"
            );
            assert_has(&case, &notice, &["columns hidden to fit the terminal:"]);
            let hidden = if width == "60" {
                dropped_at_60
            } else {
                dropped_at_120
            };
            assert_has(&case, &notice, hidden);
            let hidden_line = notice
                .split("columns hidden to fit the terminal:")
                .nth(1)
                .expect("hidden columns notice");
            assert_lacks(&case, hidden_line, &["ROW"]);
            assert_lacks(&case, &notice, &["wider than the terminal"]);
        }
    }

    // Plain, JSON and NDJSON remain unchanged and carry every column.
    let (plain_header, plain_header_err) = render_scorecard_fixture("implementers:plain-header");
    let lines: Vec<&str> = plain_header.lines().collect();
    assert_eq!(lines.len(), implementer_rows.len() + 1, "{plain_header}");
    assert_eq!(
        lines[0],
        "RANK\tROW\tCREWS\tUNITS\tSCORE\tINTERVAL\tLANDED\tFIRST-PASS ACCEPTS\tREVIEW REJECTS\tREVIEWER REPAIRS\tCREW-CAUSED REWORK\tESCAPED REGRESSIONS"
    );
    assert!(
        lines.iter().all(|line| tabbed(line).len() == 12),
        "{plain_header}"
    );
    assert_has("plain-header", &plain_header, &implementer_rows);
    assert_lacks("plain-header", &plain_header_err, &["columns hidden"]);

    let (plain, plain_err) = render_scorecard_fixture("implementers:plain");
    let plain_lines: Vec<&str> = plain.lines().collect();
    assert_eq!(plain_lines.len(), implementer_rows.len(), "{plain}");
    assert!(
        plain_lines.iter().all(|line| tabbed(line).len() == 12),
        "{plain}"
    );
    assert_has("plain", &plain, &implementer_rows);
    assert_lacks("plain", &plain_err, &["columns hidden"]);

    let expected_doc = scorecard_fixture_payload("implementers");
    let (json_out, json_err) = render_scorecard_fixture("implementers:json");
    let parsed_json: Value = serde_json::from_str(&json_out).expect("valid scorecard JSON");
    assert_eq!(parsed_json, expected_doc);
    assert_lacks("json", &json_err, &["columns hidden"]);

    let (ndjson_out, ndjson_err) = render_scorecard_fixture("implementers:ndjson");
    let parsed_ndjson = records(ndjson_out.as_bytes());
    assert_eq!(parsed_ndjson, vec![expected_doc]);
    assert_lacks("ndjson", &ndjson_err, &["columns hidden"]);

    // By-type keeps ROW, TIER, TYPE, N and SCORE whole while hiding optional columns.
    let (by_type, by_type_err) = render_scorecard_fixture("by-type:80");
    let by_type_notice = collapsed(&by_type_err);
    assert_has(
        "by-type:80",
        &by_type,
        &[
            "ROW",
            "TIER",
            "TYPE",
            "SCORE",
            "claude-opus-5-6 @ medium",
            "claude-opus-5-5 @ medium",
        ],
    );
    assert_has(
        "by-type:80",
        &by_type_notice,
        &["columns hidden to fit the terminal: CREW MEAN, RAW, CREWS"],
    );
    assert_lacks("by-type:80", &by_type_notice, &["wider than the terminal"]);

    let (by_type_plain, by_type_plain_err) = render_scorecard_fixture("by-type:plain-header");
    let by_type_lines: Vec<&str> = by_type_plain.lines().collect();
    assert_eq!(
        by_type_lines[0],
        "CREWS\tROW\tTIER\tTYPE\tN\tRAW\tCREW MEAN\tSCORE"
    );
    assert_lacks(
        "by-type:plain-header",
        &by_type_plain_err,
        &["columns hidden"],
    );

    // Per-task keeps ROW, TIER and TYPE whole while dropping flexible/optional columns.
    let (per_task, per_task_err) = render_scorecard_fixture("per-task:80");
    let per_task_notice = collapsed(&per_task_err);
    assert_has(
        "per-task:80",
        &per_task,
        &[
            "ROW",
            "TIER",
            "TYPE",
            "claude-opus-5-6 @ medium",
            "claude-opus-5-5 @ medium",
        ],
    );
    assert_has(
        "per-task:80",
        &per_task_notice,
        &[
            "columns hidden to fit the terminal:",
            "PATHS",
            "TAGS",
            "ESCAPED REGRESSIONS",
        ],
    );
    let per_task_hidden = per_task_notice
        .split("columns hidden to fit the terminal:")
        .nth(1)
        .expect("per-task hidden notice");
    assert_lacks("per-task:80", per_task_hidden, &["ROW", "TIER", "TYPE"]);
    assert_lacks(
        "per-task:80",
        &per_task_notice,
        &["wider than the terminal"],
    );
}

#[test]
fn lists_obey_format_plain_header_table_ndjson_and_json() {
    let workspace = workspace();
    let lists = [
        ListFormats {
            command: "workspace list",
            envelope: None,
            count: Some(1),
            fields: (7, usize::MAX),
            first_column: "NAME",
            header: None,
            present: &["id", "name", "status"],
            absent: &[],
        },
        ListFormats {
            command: "config keys",
            envelope: Some("keys"),
            count: None,
            fields: (5, 5),
            first_column: "KEY",
            header: Some("KEY\tTYPE\tSECTION\tDESCRIPTION\tALLOWED"),
            present: &["key", "type", "section", "description", "detail", "allowed"],
            absent: &["value_type", "options", "section_title", "settable"],
        },
    ];

    for list in lists {
        let command = list.command;
        let check_record = |record: &Value| {
            assert!(record.is_object(), "{command}: {record}");
            for (keys, wanted) in [(list.present, true), (list.absent, false)] {
                for key in keys {
                    assert_eq!(
                        record.get(key).is_some(),
                        wanted,
                        "{command} {key}: {record}"
                    );
                }
            }
            if command == "config keys" {
                let tier = record["tier"].as_str();
                assert!(
                    matches!(tier, Some("standard" | "advanced")),
                    "{command}: {record}"
                );
            }
        };

        let json = document(&workspace, &format!("{command} --format json"));
        let rows = match list.envelope {
            Some(envelope) => {
                let object = json.as_object().expect("JSON object");
                assert_eq!(object.keys().collect::<Vec<_>>(), [envelope], "{command}");
                &json[envelope]
            }
            None => &json,
        };
        let rows = rows.as_array().expect("row array");
        assert!(!rows.is_empty(), "{command} has records");
        let count = list.count.unwrap_or(rows.len());
        assert_eq!(rows.len(), count, "{command}: {json}");
        check_record(&rows[0]);

        // Plain has no header row unless `--header` asks for one.
        for (flags, header) in [("", 0), (" --header", 1)] {
            let line = format!("{command} --format plain{flags}");
            let stdout = stdout_of(&workspace, &line);
            let lines = stdout.lines().collect::<Vec<_>>();
            assert_eq!(lines.len(), count + header, "{line}: {stdout:?}");
            for row in &lines {
                let fields = tabbed(row).len();
                assert!(
                    (list.fields.0..=list.fields.1).contains(&fields),
                    "{line}: {fields} fields in {row:?}"
                );
                assert_eq!(fields, tabbed(lines[0]).len(), "{line}: {stdout:?}");
            }
            let labelled = lines[0].starts_with(&format!("{}\t", list.first_column));
            if header == 0 {
                assert!(!labelled, "{line} has no header: {stdout:?}");
            } else if let Some(expected) = list.header {
                assert_eq!(lines[0], expected, "{line}");
            }
        }

        let table = stdout_of(&workspace, &format!("{command} --format table"));
        let lines = table.lines().collect::<Vec<_>>();
        assert_eq!(
            lines.len(),
            count + 1,
            "{command} table is header plus rows: {table:?}"
        );
        assert_has(
            command,
            lines[0],
            &list.header.map(tabbed).unwrap_or_default(),
        );
        assert!(
            !table.contains(BOX_GLYPHS),
            "{command} table draws no box rules: {table}"
        );

        let ndjson = records(&run(&workspace, &format!("{command} --format ndjson")).stdout);
        assert_eq!(ndjson.len(), count, "{command}: one NDJSON line per record");
        ndjson.iter().for_each(check_record);

        if command == "config keys" {
            let entry = rows
                .iter()
                .find(|key| key["key"] == "experiments.config_keys")
                .expect("experiments.config_keys registry entry");
            assert_eq!(
                entry["description"],
                "Listed keys arms may store for compatibility; they have no per-run effect."
            );
        }
    }
}

fn init_machine(workspace: &TestWorkspace, name: &str) {
    run(
        workspace,
        &format!(
            "init --non-interactive --skip-host-prerequisites --machine-name {name} \
             --task-prefix TST"
        ),
    );
}

fn post_notice_as_operator(workspace: &TestWorkspace, kind: &str, title: &str) {
    let mut args = words("notice post --scope workspace --json");
    args.extend(["--kind", kind, "--title", title]);
    workspace.run_as_operator(&args, title);
}

/// A notice's row says where its linked task stands, so a repair waiting for
/// review does not read like one nobody has started.
#[cfg(unix)]
#[test]
fn notice_list_shows_the_linked_task_state() {
    let workspace = workspace();
    init_machine(&workspace, "notice-state-host");
    let seeds = [TaskStatus::InProgress, TaskStatus::Review].map(|status| TaskSeed {
        status,
        ..workspace.task_seed("Repair the build")
    });
    let tasks = workspace.seed_tasks(&seeds);
    let ids: Vec<&str> = tasks
        .iter()
        .filter_map(|task| task["id"].as_str())
        .collect();
    post_notice_as_operator(&workspace, "info", "Unlinked");
    let unlinked = stdout_of(&workspace, "notice list --format table");
    assert_lacks("no linked task", &unlinked, &["TASK"]);

    for (id, title) in ids.iter().zip(["Being-repaired", "Awaiting-review"]) {
        let line = format!("notice post --kind incident --title {title} --link {id}");
        operator(&workspace, &line);
    }
    let listed = stdout_of(&workspace, "notice list --format plain");
    for (title, state) in [
        ("Being-repaired", format!("\twork under way {}", ids[0])),
        ("Awaiting-review", format!("\trepair in review {}", ids[1])),
        ("Unlinked", "\t-".to_string()),
    ] {
        let row = listed.lines().find(|line| line.contains(title));
        assert!(
            row.is_some_and(|row| row.ends_with(&state)),
            "{title} should end with {state:?}: {listed}"
        );
    }
}

#[test]
fn enveloped_lists_format_ndjson_streams_one_record_per_row() {
    let workspace = workspace();
    // `routine list` needs a machine identity.
    init_machine(&workspace, "ndjson-test-host");
    // Each list with the `--json` keys that hold its rows.
    let lists: [(&str, &[&str]); 12] = [
        ("routine list", &["routines", "retired", "owner_only"]),
        ("task eligible", &["tasks"]),
        ("search NDJSON", &["results"]),
        ("run settlements", &["settlements"]),
        ("run profiles", &["profiles"]),
        ("decision list", &["requests"]),
        ("experiment list", &["experiments"]),
        ("agent ci-failures", &["records"]),
        ("resident list", &["mandates", "seats"]),
        ("task locks list", &["by_task", "by_reservation"]),
        ("tool list --role agent", &["tools"]),
        ("notice list", &["notices"]),
    ];
    let check = || {
        for (command, keys) in lists {
            let doc = document(&workspace, &format!("{command} --json"));
            let rows: Vec<&Value> = keys
                .iter()
                .flat_map(|key| doc[*key].as_array().expect("row array"))
                .collect();
            let ndjson = records(&run(&workspace, &format!("{command} --format ndjson")).stdout);
            assert_eq!(ndjson.len(), rows.len(), "{command}: {ndjson:?}");
            for (record, row) in ndjson.iter().zip(rows) {
                let keys = |value: &Value| Some(value.as_object()?.keys().cloned().collect());
                let (record_keys, row_keys): (Option<Vec<String>>, _) = (keys(record), keys(row));
                assert_eq!(record_keys, row_keys, "{command}: {record}");
            }
        }
    };

    check();
    workspace.add_tasks(["First NDJSON task", "Second NDJSON task"]);
    post_notice_as_operator(&workspace, "info", "First NDJSON notice");
    post_notice_as_operator(&workspace, "warn", "Second NDJSON notice");
    check();

    // A note only the dropped document carried still reaches the reader.
    let noted = workspace.run(
        &["search", "qzxv wjkq", "--format", "ndjson"],
        "search note ndjson",
    );
    assert!(noted.stdout.is_empty());
    assert_has("search note", &utf8(noted.stderr), &["note: "]);

    // Notices stream without their envelope and report truncation on stderr.
    let all = records(&run(&workspace, "notice list --format ndjson").stdout);
    assert_eq!(all.len(), 2, "one ndjson record per notice: {all:?}");
    for record in &all {
        assert!(
            record.get("notices").is_none() && record.get("id").is_some(),
            "ndjson must emit notice records, not the envelope: {record}"
        );
    }
    let doc = document(&workspace, "notice list --json");
    assert_eq!(doc["notices"].as_array().map(Vec::len), Some(2), "{doc}");
    assert!(doc["degraded"].is_array(), "{doc}");
    for (filter, total, truncated) in [("--limit 1", 2, true), ("--kind info --limit 1", 1, false)]
    {
        let ndjson = run(&workspace, &format!("notice list {filter} --format ndjson"));
        let streamed = records(&ndjson.stdout);
        assert_eq!(streamed.len(), 1, "{filter}: {streamed:?}");
        let stderr = utf8(ndjson.stderr);
        if truncated {
            assert_eq!(streamed, all[..1], "{filter}");
            assert_has(
                filter,
                &stderr,
                &["notices truncated", "showing 1 of 2", "--limit"],
            );
        } else {
            assert_lacks(filter, &stderr, &["truncated"]);
        }
        let doc = document(&workspace, &format!("notice list {filter} --json"));
        assert_eq!(doc["total"], total, "{filter}");
        assert_eq!(doc["truncated"], truncated, "{filter}");
    }
}

/// Run `notice list <args>` with a registered owner whose SSH fails, and return
/// the decoded streams of the successful, degraded read.
#[cfg(unix)]
fn list_notices_beside_unreadable_owner(workspace: &TestWorkspace, args: &str) -> (String, String) {
    use std::os::unix::fs::PermissionsExt;

    std::fs::write(
        workspace.home.join(".orbit/hosts.toml"),
        "schema_version = 1\n\n[[hosts]]\nname = \"remote\"\nmachine_id = \"hm_remote\"\n\
         ssh = \"orbit-missing-host\"\ntask_prefix = \"RM\"\n",
    )
    .expect("register remote owner");
    let bin = workspace.home.join("bin");
    std::fs::create_dir(&bin).expect("create stub directory");
    let ssh = bin.join("ssh");
    std::fs::write(&ssh, "#!/bin/sh\nexit 1\n").expect("write failing SSH stub");
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755))
        .expect("make SSH stub executable");
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .expect("fixture PATH");
    let output = orbit_command(workspace)
        .current_dir(&workspace.home)
        .env("PATH", path)
        .args(words(&format!("notice list {args}")))
        .output()
        .expect("run federated notice list");
    let (stdout, stderr) = (utf8(output.stdout), utf8(output.stderr));
    assert!(output.status.success(), "{stdout}\n{stderr}");
    (stdout, stderr)
}

#[cfg(unix)]
#[test]
fn notice_list_ndjson_reports_unreadable_federated_owner() {
    let workspace = unenclosed_workspace();
    init_machine(&workspace, "notice-test-host");
    post_notice_as_operator(&workspace, "info", "Readable owner notice");
    let (stdout, stderr) = list_notices_beside_unreadable_owner(&workspace, "--format ndjson");
    let records = records(stdout.as_bytes());
    assert_eq!(records.len(), 1, "{stdout}");
    assert_eq!(records[0]["title"], "Readable owner notice");
    assert!(records[0]["id"].is_string() && records[0].get("notices").is_none());
    assert_has(
        "degraded read",
        &stderr,
        &["not read: orbit-missing-host (hm_remote)"],
    );
}

#[test]
fn notice_list_truncation_at_max_limit_guides_filtering() {
    if crate::isolated_test::run_in_child(
        "table_rendering::notice_list_truncation_at_max_limit_guides_filtering",
    ) {
        return;
    }

    use orbit_common::governance::notice::NOTICE_LIST_MAX_LIMIT;
    use orbit_core::app::notice::{
        NoticeCaller, NoticePostRequest, NoticeSelector, close_notice, post_notice,
    };
    use orbit_core::runtime::context::ActorIdentity;
    use orbit_types::record::NoticeKind;
    use orbit_types::tool::{McpCapability, ToolSessionContext};

    let workspace = unenclosed_workspace();
    init_machine(&workspace, "notice-max-limit-host");
    {
        let _authority = orbit_common::test_env::unset(
            orbit_common::test_env::INHERITED_AUTHORITY_ENV
                .iter()
                .copied(),
        );
        let runtime = orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(
                &workspace.home.join(".orbit"),
                &workspace.work.join(".orbit"),
            )
            .expect("open notice fixture runtime"),
            ActorIdentity::human("notice-fixture"),
        );
        let caller = NoticeCaller {
            session: ToolSessionContext {
                effective_capabilities: [McpCapability::Operator].into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let post = |kind, title: String, key: String| {
            let request = NoticePostRequest {
                kind,
                title,
                body: None,
                scope: None,
                dedupe_key: Some(key),
                linked_task: None,
                close_on_linked_done: Some(false),
                evidence: Vec::new(),
                hosts: Vec::new(),
                expires_in_hours: None,
                expires_at: None,
            };
            post_notice(runtime.host(), &caller, request).expect("seed notice")
        };
        for index in 0..NOTICE_LIST_MAX_LIMIT {
            let posted = post(
                NoticeKind::Info,
                format!("Closed notice {index:03}"),
                format!("max-limit-closed-{index:03}"),
            );
            close_notice(
                &runtime,
                &caller,
                NoticeSelector::Id(posted.notice.id),
                "resolved in fixture",
            )
            .expect("close seeded notice");
        }
        post(
            NoticeKind::Warn,
            "Open warn notice".into(),
            "max-limit-open-warn".into(),
        );
    }

    let max = NOTICE_LIST_MAX_LIMIT;
    let total_expected = max + 1;
    let all = format!("notice list --status all --limit {max}");
    let assert_max_limit_stderr = |stderr: &str, mode: &str| {
        let shown = format!("showing {max} of {total_expected}");
        assert_has(mode, stderr, &["notices truncated", &shown]);
        assert_lacks(mode, stderr, &["--limit"]);
        // At the maximum, only filters can narrow the list further.
        let filters = words("--status --kind --scope --link --author-class --host");
        assert_has(mode, stderr, &filters);
    };

    for (mode, lines) in [("table", max + 1), ("plain", max), ("ndjson", max)] {
        let output = run(&workspace, &format!("{all} --format {mode}"));
        if mode == "ndjson" {
            assert_eq!(records(&output.stdout).len(), lines, "{mode}");
        } else {
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert_eq!(stdout.lines().count(), lines, "{mode}");
        }
        assert_max_limit_stderr(&String::from_utf8_lossy(&output.stderr), mode);
    }

    let json = run(&workspace, &format!("{all} --json"));
    let doc: Value = serde_json::from_slice(&json.stdout).expect("valid json");
    assert_eq!(doc["notices"].as_array().map(Vec::len), Some(max));
    assert_eq!(doc["total"], total_expected);
    assert_eq!(doc["truncated"], true);
    assert_max_limit_stderr(&utf8(json.stderr), "json");

    let over_limit = workspace.run_raw(&words(&format!(
        "notice list --status all --limit {total_expected} --json"
    )));
    assert!(!over_limit.status.success(), "limit above max must fail");
    let bounds = format!("between 1 and {max}");
    assert_has("over limit", &utf8(over_limit.stderr), &[&bounds]);

    let filtered = document(&workspace, &format!("{all} --kind warn --json"));
    assert_eq!(filtered["total"], 1);
    assert_eq!(filtered["truncated"], false);
    assert_eq!(filtered["notices"][0]["title"], "Open warn notice");

    #[cfg(unix)]
    {
        // A degraded federated read reports truncation without a total.
        let args = format!("--status all --limit {max} --format ndjson");
        let (stdout, stderr) = list_notices_beside_unreadable_owner(&workspace, &args);
        assert_eq!(stdout.lines().count(), max);
        let truncated = format!("notices truncated (showing {max}, max {max})");
        assert_has(
            "degraded federated max limit",
            &stderr,
            &["not read: orbit-missing-host (hm_remote)", &truncated],
        );
        assert_lacks("degraded federated max limit", &stderr, &["--limit"]);
    }
}

#[test]
fn config_show_handles_dotted_crews_and_empty_policy_workspace_execution_warning() {
    let workspace = workspace();

    run(
        &workspace,
        "config set --global execution.codex.approval_policy never",
    );

    let ws_config = workspace.work.join(".orbit/config.toml");
    let show = |case: &str, content: &str| {
        std::fs::write(&ws_config, content).expect("write workspace config");
        utf8(workspace.run(&["config", "show"], case).stdout)
    };
    let execution_heading = |text: &str| {
        let heading = text.lines().find(|line| line.starts_with("Execution"));
        heading.expect("Execution heading").to_string()
    };

    // Empty / comment-only / table-only policy-setting workspace configs have no
    // Workspace-sourced effective entries yet still block global execution.* inheritance.
    for (case, content) in [
        ("empty", ""),
        ("comment-only", "# policy workspace file\n"),
        ("empty-execution-table", "[execution]\n"),
        ("review-skip-tags-table", "[workflow.review_skip_tags]\n"),
    ] {
        let text = show(case, content);
        let banner = "⚠ security keys (execution.*) do not inherit from global once a \
                      workspace file exists";
        assert_has(case, &text, &[banner]);
        let warning = "⚠ workspace file present: global execution values are ignored";
        assert_has(case, &execution_heading(&text), &[warning]);
    }

    // A `[plugin_enablement]`-only workspace file is not a policy layer.
    let case = "plugin_enablement only";
    let text = show(case, "[plugin_enablement]\n");
    assert_lacks(case, &text, &["⚠ security keys (execution.*)"]);
    assert_lacks(
        case,
        &execution_heading(&text),
        &["⚠ workspace file present"],
    );

    // Dotted crew names keep their full name and columns without colliding on
    // the prefix before `.`.
    let text = show(
        "dotted crews",
        "[workflow]\ndefault_crew = \"gpt-5.4\"\n\n\
         [crews.\"gpt-5.3\"]\nprovider = \"codex\"\nmodel = \"gpt-5.3\"\n\n\
         [crews.\"gpt-5.4\"]\nprovider = \"claude\"\nmodel = \"gpt-5.4\"\n",
    );
    let row = |crew: &str| {
        let prefix = format!("{crew} ");
        text.lines()
            .find(|line| line.trim_start().starts_with(&prefix))
    };
    for (crew, fields) in [
        ("gpt-5.3", ["codex", "gpt-5.3"].as_slice()),
        ("gpt-5.4", &["claude", "gpt-5.4", "workflow.default_crew"]),
    ] {
        let line = row(crew).unwrap_or_else(|| panic!("missing {crew} crew row:\n{text}"));
        assert_has(crew, line, fields);
    }
    assert!(
        row("gpt-5").is_none(),
        "dotted crews must not collapse into gpt-5:\n{text}"
    );
}

#[cfg(unix)]
#[test]
fn attention_human_and_plain_ref_covers_non_task_and_non_notice_identifiers() {
    let workspace = workspace();
    let friction_out = workspace.run(
        &[
            "tool",
            "run",
            "orbit.friction",
            "--input",
            r#"{"action":"add","title":"REF check friction","body":"Verify non-task REF","tags":["other"]}"#,
        ],
        "add friction",
    );
    let friction: Value = serde_json::from_slice(&friction_out.stdout).expect("friction JSON");
    let friction_id = friction["id"].as_str().expect("friction id");

    let attention = "attention --kind friction_untriaged";
    let plain = operator(&workspace, &format!("{attention} --format plain --header"));
    let plain_stdout = utf8(plain.stdout);
    let lines: Vec<&str> = plain_stdout.lines().collect();
    assert_eq!(lines.len(), 3, "{plain_stdout}");
    let (headers, fields) = (tabbed(lines[1]), tabbed(lines[2]));
    let column = headers.iter().position(|h| *h == "REF");
    assert_eq!(
        fields[column.expect("REF header")],
        friction_id,
        "{plain_stdout}"
    );

    let rendered = operator_terminal(&workspace, attention, "120");
    let shown = format!("({friction_id})");
    assert_has("terminal attention", &rendered, &[&shown]);

    // Also verify the full priority order across task_id, notice_id, friction_id,
    // run_id, claim_id, and routine through the attention output boundary.
    let output = run_child(
        "table_rendering::render_attention_ref_priority_child",
        ("ORBIT_ATTENTION_REF_CHILD", "1"),
    );
    let body = marked(&utf8(output.stdout), "ATTENTION_REF");
    let body_lines: Vec<&str> = body.lines().collect();
    assert_eq!(body_lines.len(), 8, "{body}");
    let refs: Vec<&str> = body_lines[2..]
        .iter()
        .map(|line| line.split('\t').nth(3).expect("REF column"))
        .collect();
    assert_eq!(
        refs,
        vec!["ORB-1", "NTC-1", "FR-1", "jrun-1", "CLM-1", "nightly-sweep"],
    );
}

#[test]
fn render_attention_ref_priority_child() {
    if std::env::var_os("ORBIT_ATTENTION_REF_CHILD").is_none() {
        return;
    }
    let sink = OutputSink::resolve(
        false,
        &SinkEnv::default(),
        None,
        Some(FormatArg::Plain),
        false,
    )
    .with_plain_header(true);
    let item = |refs: Value| {
        json!({
            "severity": "medium",
            "kind": "run_failed",
            "workspace": {"name": "ws"},
            "refs": refs,
            "age_seconds": 3600,
            "reason": "sample",
            "next": {"command": ""}
        })
    };
    let envelope = json!({
        "message": "6 items need attention",
        "items": [
            item(json!({"task_id": "ORB-1", "notice_id": "NTC-9", "run_id": "jrun-9"})),
            item(json!({"notice_id": "NTC-1", "friction_id": "FR-9"})),
            item(json!({"friction_id": "FR-1", "run_id": "jrun-9"})),
            item(json!({"run_id": "jrun-1", "claim_id": "CLM-9", "routine": "other"})),
            item(json!({"claim_id": "CLM-1", "routine": "other"})),
            item(json!({
                "routine": "nightly-sweep", "run_id": null, "seat": "seat-name"
            })),
        ],
        "counts": {"returned": 6},
        "cursor": {"next": "atc1.x"},
        "degraded": []
    });
    let output = attention::envelope_output(envelope).expect("envelope");
    writeln!(std::io::stdout(), "BEGIN_ATTENTION_REF").expect("start marker");
    render::emit(output, &sink, &mut || {}).expect("emit");
    writeln!(std::io::stdout(), "END_ATTENTION_REF").expect("end marker");
}

#[cfg(unix)]
#[test]
fn critical_priority_renders_with_error_styling_in_terminal_tables_and_show() {
    let workspace = workspace();
    let id = workspace.add_task("Critical priority styling check");
    run(
        &workspace,
        &format!("task update {id} --priority critical --json"),
    );
    operator(&workspace, &format!("task update {id} --approve --json"));

    for (command, styled) in [
        ("task list".to_string(), "\x1b[91mcritical"),
        ("task eligible".to_string(), "\x1b[91mcritical"),
        (format!("task show {id}"), "\x1b[31mcritical"),
    ] {
        let stdout = terminal(&workspace, &format!("{command} --format table"), "120").0;
        assert_has(&command, &stdout, &[styled]);
    }
}

/// Re-run one child entrypoint of this binary with `env` selecting its case.
fn run_child(test: &str, env: (&str, &str)) -> orbit_common::process::CapturedOutput {
    let logs = tempfile::tempdir_in(test_env::canonical_temp_dir()).expect("child logs");
    let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
    command
        .args(["--exact", test, "--nocapture"])
        .env(env.0, env.1);
    let output = test_env::run_child_test(&mut command, test, logs.path());
    test_env::assert_child_test_passed(test, output.status, &output.stdout, &output.stderr);
    output
}

/// The text a child wrote between its `BEGIN_<name>` and `END_<name>` lines.
fn marked(stdout: &str, name: &str) -> String {
    let (_, body) = stdout
        .split_once(&format!("BEGIN_{name}\n"))
        .expect("start marker");
    let (body, _) = body.split_once(&format!("END_{name}")).expect("end marker");
    body.to_string()
}

/// The fixture table's `(stdout, stderr)` as the named sink renders it.
fn render_overflow_fixture(case: &str) -> (String, String) {
    let output = run_child(
        "table_rendering::render_overflow_child",
        ("ORBIT_TABLE_OVERFLOW_CASE", case),
    );
    (marked(&utf8(output.stdout), "TABLE"), utf8(output.stderr))
}

#[test]
fn render_overflow_child() {
    use crate::output::payload::{Block, Payload};
    use crate::output::table::{Column, Table};
    let Ok(case) = std::env::var("ORBIT_TABLE_OVERFLOW_CASE") else {
        return;
    };
    // History-shaped: every column fixed, so the fitter can neither shrink
    // nor drop its way to the sink width.
    let columns = words("RUN_ID JOB_ID TASK STARTED_AT FINISHED_AT DURATION");
    let mut history = Table::new(
        columns
            .iter()
            .map(|name| Column::new(name).fixed())
            .collect(),
    );
    history.add_row(vec![
        "jrun-20261031-0843-c3",
        "task_pr_pipeline",
        "ORB-20463",
        "2026-10-31T08:43:04Z",
        "2026-10-31T08:44:46Z",
        "1m 42s",
    ]);
    // Task-list-shaped: one flexible column that must be dropped at a narrow
    // width, so the existing "columns hidden" notice still fires by name.
    let mut flexible = Table::new(vec![
        Column::new("ID").fixed(),
        Column::new("TITLE"),
        Column::new("STATUS").fixed(),
    ]);
    let title = "a title far longer than any narrow terminal line should ever hold";
    flexible.add_row(vec!["ORB-1", title, "proposed"]);
    let mut optional = Table::new(vec![
        Column::new("ID").fixed(),
        Column::new("FIRST").fixed().optional(),
        Column::new("SECOND").fixed().optional(),
        Column::new("THIRD").fixed().optional(),
    ]);
    optional.add_row(words(
        "required-identifier first-value second-value third-value",
    ));
    let doc = json!([]);
    let (table, width, mode, is_tty) = match case.as_str() {
        case if case.starts_with("fixed-") => (history, &case[6..], FormatArg::Table, true),
        "wide-fixed" => (history, "120", FormatArg::Table, true),
        "narrow-flex" => (flexible, "20", FormatArg::Table, true),
        "plain" => (history, "0", FormatArg::Plain, false),
        "optional-fit" => (optional, "32", FormatArg::Table, true),
        "optional-overflow" => (optional, "10", FormatArg::Table, true),
        "optional-unbounded" => (optional, "0", FormatArg::Table, false),
        "optional-plain" => (optional, "0", FormatArg::Plain, false),
        _ => (history, "80", FormatArg::Table, true),
    };
    let sink = OutputSink::resolve(
        is_tty,
        &SinkEnv {
            columns: Some(width.into()),
            no_color: Some("1".into()),
            ..SinkEnv::default()
        },
        None,
        Some(mode),
        false,
    );
    writeln!(std::io::stdout(), "BEGIN_TABLE").expect("start marker");
    render::emit(
        Payload::blocks(doc, vec![Block::table(table)]).into(),
        &sink,
        &mut || {},
    )
    .expect("emit");
    writeln!(std::io::stdout(), "END_TABLE").expect("end marker");
}

/// The scorecard fixture's `(stdout, stderr)` rendered through the production
/// `agent scorecard` table builder at the requested mode or width.
fn render_scorecard_fixture(case: &str) -> (String, String) {
    let output = run_child(
        "table_rendering::render_scorecard_child",
        ("ORBIT_SCORECARD_CASE", case),
    );
    (
        marked(&utf8(output.stdout), "SCORECARD"),
        utf8(output.stderr),
    )
}

fn scorecard_fixture_payload(role: &str) -> Value {
    let term =
        |key: &str, label: &str, weight: f64| json!({"key": key, "label": label, "weight": weight});
    let counts = |keys: &[&str], values: &[u64]| -> Value {
        Value::Object(
            keys.iter()
                .zip(values)
                .map(|(key, value)| ((*key).to_string(), json!(value)))
                .collect(),
        )
    };
    let row = |rank: Option<u64>,
               below: bool,
               label: &str,
               crews: &[&str],
               units: u64,
               score: f64,
               interval: Option<(f64, f64)>,
               counts: Value| {
        json!({
            "rank": rank,
            "below_support": below,
            "unjudged": false,
            "label": label,
            "crews": crews,
            "units": units,
            "score": score,
            "interval": interval.map(|(p10, p90)| json!({"p10": p10, "p90": p90})),
            "counts": counts,
        })
    };
    let impl_keys = [
        "landed",
        "first_pass_accepts",
        "review_rejects",
        "reviewer_repairs",
        "crew_caused_rework",
        "escaped_regressions",
    ];
    let rev_keys = [
        "findings_held",
        "fixes_held",
        "rejected_findings",
        "false_rejects",
        "failed_fixes",
        "missed_regressions",
        "incomplete_reviews",
    ];
    let pilot_keys = [
        "f1_lift",
        "tier_calibration",
        "confirmed_warnings",
        "dismissed_warnings",
        "missed_scope_blocks",
        "costly_misses",
    ];
    match role {
        "implementers" => json!({
            "role": "implementers",
            "window": "30d",
            "min_support": 10,
            "execution": "managed",
            "tasks_scanned": 500,
            "computed_at": "2026-12-25T00:00:00Z",
            "unit": "tasks",
            "fleet_average": 100.0,
            "terms": [
                term("landed", "Landed", 1.0),
                term("first_pass_accepts", "First-pass accepts", 1.0),
                term("review_rejects", "Review rejects", -2.0),
                term("reviewer_repairs", "Reviewer repairs", -1.0),
                term("crew_caused_rework", "Crew-caused rework", -3.0),
                term("escaped_regressions", "Escaped regressions", -4.0),
            ],
            "rows": [
                row(
                    Some(1), false, "gpt-6.2-sol @ high", &["sol", "sol@high"],
                    109, 111.7, Some((104.5, 118.9)),
                    counts(&impl_keys, &[108, 4, 2, 4, 3, 6]),
                ),
                row(
                    Some(2), false, "claude-sonnet-5-6 @ high", &["sonnet", "sonnet@high"],
                    129, 111.0, Some((108.1, 113.8)),
                    counts(&impl_keys, &[127, 9, 1, 2, 1, 3]),
                ),
                row(
                    Some(3), false, "claude-sonnet-5-5 @ high", &["sonnet", "sonnet@high"],
                    635, 92.7, Some((89.7, 95.9)),
                    counts(&impl_keys, &[600, 30, 12, 14, 9, 11]),
                ),
                row(
                    Some(4), false, "claude-opus-5-6 @ medium", &["opus", "opus@medium"],
                    20, 108.0, Some((102.9, 113.0)),
                    counts(&impl_keys, &[20, 3, 0, 1, 0, 0]),
                ),
                row(
                    Some(5), false, "claude-opus-5-5 @ medium", &["opus", "opus@medium"],
                    94, 60.1, Some((39.8, 78.7)),
                    counts(&impl_keys, &[82, 2, 8, 6, 5, 7]),
                ),
                row(
                    None, true, "claude-opus-5-6 @ high", &["opus", "opus@high"],
                    8, 109.3, None,
                    counts(&impl_keys, &[8, 2, 0, 0, 0, 0]),
                ),
                row(
                    Some(6), false, "gemini-4-neon-high @ high", &["neon@high"],
                    120, 108.5, Some((103.1, 113.5)),
                    counts(&impl_keys, &[118, 8, 2, 3, 1, 2]),
                ),
                row(
                    Some(7), false, "gemini-4-neon-high @ provider default", &["neon"],
                    55, 104.9, Some((99.9, 109.2)),
                    counts(&impl_keys, &[54, 4, 1, 1, 0, 1]),
                ),
            ],
        }),
        "reviewers" => json!({
            "role": "reviewers",
            "window": "30d",
            "min_support": 10,
            "tasks_scanned": 500,
            "computed_at": "2026-12-25T00:00:00Z",
            "unit": "reviews",
            "fleet_average": 140.0,
            "terms": [
                term("findings_held", "Findings that held", 3.0),
                term("fixes_held", "Fixes that held", 2.0),
                term("rejected_findings", "Rejected findings", -1.0),
                term("false_rejects", "False rejects", -2.0),
                term("failed_fixes", "Failed fixes", -2.0),
                term("missed_regressions", "Missed regressions", -3.0),
                term("incomplete_reviews", "Incomplete reviews", -4.0),
            ],
            "rows": [
                row(
                    Some(1), false, "gpt-6.2-sol @ high", &["sol", "sol@high"],
                    589, 266.1, Some((254.9, 277.9)),
                    counts(&rev_keys, &[90, 40, 4, 1, 2, 5, 0]),
                ),
                row(
                    Some(2), false, "claude-opus-5-6 @ high", &["opus@high"],
                    42, 197.5, Some((176.7, 205.4)),
                    counts(&rev_keys, &[18, 6, 1, 0, 0, 1, 0]),
                ),
                row(
                    Some(3), false, "claude-opus-5-5 @ high", &["opus@high"],
                    15, 197.1, Some((176.0, 204.0)),
                    counts(&rev_keys, &[7, 2, 1, 0, 0, 0, 0]),
                ),
                row(
                    Some(4), false, "claude-opus-5-5 @ medium", &["opus@medium"],
                    35, 117.1, Some((102.1, 132.9)),
                    counts(&rev_keys, &[11, 3, 2, 1, 0, 2, 0]),
                ),
                row(
                    None, true, "gemini-4-neon-high @ provider default", &["neon"],
                    1, 207.0, None,
                    counts(&rev_keys, &[1, 0, 0, 0, 0, 0, 0]),
                ),
            ],
        }),
        "pilots" => json!({
            "role": "pilots",
            "window": "30d",
            "min_support": 10,
            "tasks_scanned": 500,
            "computed_at": "2026-12-25T00:00:00Z",
            "unit": "assessments",
            "fleet_average": 29.0,
            "terms": [
                term("f1_lift", "F1 lift", 1.0),
                term("tier_calibration", "Tier calibration", 1.0),
                term("confirmed_warnings", "Confirmed warnings", 2.0),
                term("dismissed_warnings", "Dismissed warnings", -1.0),
                term("missed_scope_blocks", "Missed scope blocks", -3.0),
                term("costly_misses", "Costly misses", -4.0),
            ],
            "rows": [
                row(
                    Some(1), false, "claude-haiku-5-5 @ high", &["haiku@high"],
                    1399, 34.4, Some((32.2, 37.0)),
                    counts(&pilot_keys, &[30, 4, 12, 3, 1, 2]),
                ),
                row(
                    Some(2), false, "gpt-6-luna @ high", &["luna@high"],
                    1215, 33.4, Some((31.1, 35.8)),
                    counts(&pilot_keys, &[28, 5, 10, 4, 0, 1]),
                ),
                row(
                    Some(3), false, "muse-spark-1.3-contributor @ high", &["muse-spark@high"],
                    1012, 19.5, Some((17.7, 21.3)),
                    counts(&pilot_keys, &[18, 2, 8, 5, 2, 3]),
                ),
                row(
                    None, true, "muse-spark-1.3-contributor @ xhigh", &["muse-spark@xhigh"],
                    4, 30.1, None,
                    counts(&pilot_keys, &[1, 0, 1, 1, 0, 0]),
                ),
            ],
        }),
        "by-type" => json!({
            "role": "implementers",
            "by_type": true,
            "window": "30d",
            "min_support": 10,
            "execution": "managed",
            "tasks_scanned": 500,
            "computed_at": "2026-12-25T00:00:00Z",
            "types": [{"name": "review"}, {"name": "refactor"}],
            "cells": [
                {
                    "crews": ["opus", "opus@medium"],
                    "label": "claude-opus-5-6 @ medium",
                    "tier": "medium",
                    "type": "refactor",
                    "n": 18,
                    "raw": 109.1,
                    "crew_mean": 108.0,
                    "score": 108.4,
                },
                {
                    "crews": ["opus", "opus@medium"],
                    "label": "claude-opus-5-5 @ medium",
                    "tier": "medium",
                    "type": "refactor",
                    "n": 24,
                    "raw": 61.2,
                    "crew_mean": 60.1,
                    "score": 60.8,
                },
                {
                    "crews": ["neon", "neon@default"],
                    "label": "gemini-4-neon-high @ provider default",
                    "tier": "hard",
                    "type": "review",
                    "n": 15,
                    "raw": 105.0,
                    "crew_mean": 104.9,
                    "score": 104.9,
                },
            ],
        }),
        "per-task" => json!({
            "role": "implementers",
            "per_task": true,
            "window": "30d",
            "min_support": 10,
            "execution": "managed",
            "tasks_scanned": 500,
            "computed_at": "2026-12-25T00:00:00Z",
            "terms": [
                term("landed", "Landed", 1.0),
                term("first_pass_accepts", "First-pass accepts", 1.0),
                term("review_rejects", "Review rejects", -2.0),
                term("reviewer_repairs", "Reviewer repairs", -1.0),
                term("crew_caused_rework", "Crew-caused rework", -3.0),
                term("escaped_regressions", "Escaped regressions", -4.0),
            ],
            "tasks": [
                {
                    "crews": ["opus", "opus@medium"],
                    "label": "claude-opus-5-6 @ medium",
                    "tier": "medium",
                    "type": "refactor",
                    "tags": ["cli", "ux-review"],
                    "path_prefixes": ["crates/orbit-cli/src/command/agents"],
                    "counts": counts(&impl_keys, &[1, 1, 0, 0, 0, 0]),
                },
                {
                    "crews": ["opus", "opus@medium"],
                    "label": "claude-opus-5-5 @ medium",
                    "tier": "medium",
                    "type": "refactor",
                    "tags": ["cli"],
                    "path_prefixes": ["crates/orbit-cli/src/output/common"],
                    "counts": counts(&impl_keys, &[1, 0, 1, 0, 0, 0]),
                },
            ],
        }),
        other => panic!("unknown scorecard fixture role: {other}"),
    }
}

#[test]
fn render_scorecard_child() {
    use crate::output::agent::scorecard_blocks;
    use crate::output::payload::Payload;
    let Ok(case) = std::env::var("ORBIT_SCORECARD_CASE") else {
        return;
    };
    let (role, spec) = case.split_once(':').expect("role:spec");
    let doc = scorecard_fixture_payload(role);
    let blocks = scorecard_blocks(&doc);
    let (width, mode, is_tty, plain_header) = match spec {
        "plain" => ("0", FormatArg::Plain, false, false),
        "plain-header" => ("0", FormatArg::Plain, false, true),
        "json" => ("0", FormatArg::Json, false, false),
        "ndjson" => ("0", FormatArg::Ndjson, false, false),
        width => (width, FormatArg::Table, true, false),
    };
    let sink = OutputSink::resolve(
        is_tty,
        &SinkEnv {
            columns: Some(width.into()),
            no_color: Some("1".into()),
            ..SinkEnv::default()
        },
        None,
        Some(mode),
        false,
    )
    .with_plain_header(plain_header);
    writeln!(std::io::stdout(), "BEGIN_SCORECARD").expect("start marker");
    render::emit(Payload::blocks(doc, blocks).into(), &sink, &mut || {}).expect("emit");
    writeln!(std::io::stdout(), "END_SCORECARD").expect("end marker");
}

/// Remove only valid ANSI SGR sequences (`ESC [ <digits/;>* m`) that Orbit's
/// own terminal styling emits, leaving any non-SGR escape sequence or other
/// control/formatting character exposed for assertion.
#[cfg(unix)]
fn strip_ansi_sgr(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            let mut lookahead = chars.clone();
            lookahead.next(); // consume '['
            let mut sgr = false;
            for next in lookahead.by_ref() {
                if next == 'm' {
                    sgr = true;
                    break;
                }
                if !(next.is_ascii_digit() || next == ';') {
                    break;
                }
            }
            if sgr {
                chars = lookahead;
                continue;
            }
        }
        out.push(ch);
    }
    out
}

#[track_caller]
fn assert_no_raw_terminal_controls(case: &str, text: &str, allow_tab: bool) {
    for ch in text.chars() {
        if ch == '\n' || (allow_tab && ch == '\t') {
            continue;
        }
        assert!(
            !orbit_types::plugin::is_unsafe_terminal_char(ch),
            "{case}: raw terminal control character U+{:04X} in {text:?}",
            ch as u32
        );
    }
}

#[cfg(unix)]
#[track_caller]
fn assert_terminal_output_escapes_stored_controls(case: &str, raw_stdout: &str) {
    let normalized = normalize_pty_newlines(raw_stdout);
    let stripped = strip_ansi_sgr(&normalized);
    assert_no_raw_terminal_controls(case, &stripped, false);
}

/// Stored ESC, C1 and bidirectional control characters must be visibly escaped
/// across CLI list, search, friction and attention views in both terminal table
/// and plain forms while preserving Orbit's own styling, intended line breaks,
/// plain separator escaping and byte-exact `--json` output.
#[test]
fn human_cli_views_escape_terminal_controls_and_preserve_json() {
    const CONTROL_PROBE: &str = "probe \x1b[1A\x1b[2K forged \u{009b}2K\u{202e}rtl";
    const ESCAPED_PROBE: &str = r"probe \u{1b}[1A\u{1b}[2K forged \u{9b}2K\u{202e}rtl";
    const MULTILINE_BODY: &str =
        "first body line\nprobe \x1b[1A\x1b[2K forged \u{009b}2K\u{202e}rtl\nlast body line";
    const COMBINED_PLAIN_TITLE: &str =
        "probe plain\nsecond\tfield\\slash\r\x1b[2K\u{009b}2K\u{202e}rtl";
    const ESCAPED_PLAIN_TITLE: &str =
        r"probe plain\nsecond\tfield\\slash\r\u{1b}[2K\u{9b}2K\u{202e}rtl";

    let workspace = workspace();

    // 1. `orbit friction add`: default human output escapes stored controls
    //    while keeping intended line breaks in the record and body.
    let friction_add_out = workspace.run(
        &[
            "friction",
            "add",
            "--title",
            CONTROL_PROBE,
            "--body",
            MULTILINE_BODY,
            "--tag",
            "other",
            "--model",
            "codex",
        ],
        "friction add with terminal controls",
    );
    let add_stdout = utf8(friction_add_out.stdout);
    assert_no_raw_terminal_controls("friction add", &add_stdout, false);
    assert_has(
        "friction add",
        &add_stdout,
        &[
            "ID: ",
            "first body line\n",
            ESCAPED_PROBE,
            "\nlast body line",
        ],
    );
    let friction_id = add_stdout
        .lines()
        .find_map(|line| line.strip_prefix("ID: "))
        .expect("friction ID in add output")
        .trim()
        .to_string();

    // 2. `orbit friction show`: plain, `--format table`, PTY terminal and `--json`.
    for (case, args) in [
        (
            "friction show plain",
            vec!["friction", "show", &friction_id],
        ),
        (
            "friction show table",
            vec!["friction", "show", &friction_id, "--format", "table"],
        ),
    ] {
        let stdout = utf8(workspace.run(&args, case).stdout);
        assert_no_raw_terminal_controls(case, &stdout, false);
        assert_has(
            case,
            &stdout,
            &["first body line\n", ESCAPED_PROBE, "\nlast body line"],
        );
    }
    let friction_json = document(&workspace, &format!("friction show {friction_id} --json"));
    assert_eq!(friction_json["title"], CONTROL_PROBE);
    assert_eq!(friction_json["body"], MULTILINE_BODY);

    // 3. `orbit friction list`: plain, `--format table`, PTY terminal and `--json`.
    for (case, args, allow_tab) in [
        ("friction list plain", words("friction list"), true),
        (
            "friction list explicit plain",
            words("friction list --format plain"),
            true,
        ),
        (
            "friction list table",
            words("friction list --format table"),
            false,
        ),
    ] {
        let stdout = utf8(workspace.run(&args, case).stdout);
        assert_no_raw_terminal_controls(case, &stdout, allow_tab);
        assert_has(case, &stdout, &[&friction_id, ESCAPED_PROBE]);
    }
    let friction_list_json = document(&workspace, "friction list --json");
    let listed_friction = friction_list_json
        .as_array()
        .expect("friction list array")
        .iter()
        .find(|record| record["id"] == friction_id)
        .expect("seeded friction in list JSON");
    assert_eq!(listed_friction["title"], CONTROL_PROBE);

    // 4. `orbit task list`: plain (including reversible `\t`/`\n`/`\r`/`\\`
    //    escaping combined with control escaping), `--format table`, PTY and `--json`.
    let seeded = workspace.seed_tasks(&[
        workspace.task_seed(CONTROL_PROBE),
        workspace.task_seed(COMBINED_PLAIN_TITLE),
    ]);
    let probe_task_id = seeded[0]["id"].as_str().expect("probe task id").to_string();
    run(
        &workspace,
        &format!("task update {probe_task_id} --priority high --json"),
    );

    let task_plain = stdout_of(&workspace, "task list");
    assert_no_raw_terminal_controls("task list plain", &task_plain, true);
    let plain_cells: Vec<&str> = task_plain.lines().flat_map(tabbed).collect();
    assert!(
        plain_cells.contains(&ESCAPED_PROBE),
        "task list plain must carry exact escaped CONTROL_PROBE field without synthetic resets: {plain_cells:?}"
    );
    assert!(
        plain_cells.contains(&ESCAPED_PLAIN_TITLE),
        "task list plain must carry exact escaped COMBINED_PLAIN_TITLE field without double-escaping or synthetic resets: {plain_cells:?}"
    );
    let task_table = stdout_of(&workspace, "task list --format table");
    assert_no_raw_terminal_controls("task list table", &task_table, false);
    assert_has(
        "task list table",
        &task_table,
        &[&probe_task_id, ESCAPED_PROBE],
    );
    assert_lacks("task list table", &task_table, &[r"\u{1b}[0m"]);

    let task_list_json = document(&workspace, "task list --json");
    let task_titles: Vec<&str> = task_list_json
        .as_array()
        .expect("task list array")
        .iter()
        .filter_map(|task| task["title"].as_str())
        .collect();
    assert!(
        task_titles.contains(&CONTROL_PROBE),
        "task list --json must keep CONTROL_PROBE: {task_titles:?}"
    );
    assert!(
        task_titles.contains(&COMBINED_PLAIN_TITLE),
        "task list --json must keep COMBINED_PLAIN_TITLE: {task_titles:?}"
    );

    // 5. `orbit search probe`: plain, `--format table`, PTY and `--json`.
    for (case, line, allow_tab) in [
        ("search plain", "search probe", true),
        ("search table", "search probe --format table", false),
    ] {
        let stdout = stdout_of(&workspace, line);
        assert_no_raw_terminal_controls(case, &stdout, allow_tab);
        assert_has(case, &stdout, &[&probe_task_id, ESCAPED_PROBE]);
    }
    let search_json = document(&workspace, "search probe --json");
    let search_titles: Vec<&str> = search_json["results"]
        .as_array()
        .expect("search results array")
        .iter()
        .filter_map(|hit| {
            hit.get("title")
                .or_else(|| hit.get("summary"))
                .and_then(Value::as_str)
        })
        .collect();
    assert!(
        search_titles.contains(&CONTROL_PROBE),
        "search --json must keep CONTROL_PROBE: {search_titles:?}"
    );

    // 6. Real PTY terminal checks: Orbit's own styling survives while stored
    //    ESC, C1 and bidi characters remain visibly escaped.
    #[cfg(unix)]
    {
        let (friction_show_pty, _) =
            terminal(&workspace, &format!("friction show {friction_id}"), "200");
        assert_terminal_output_escapes_stored_controls("friction show PTY", &friction_show_pty);
        assert_has(
            "friction show PTY",
            &normalize_pty_newlines(&friction_show_pty),
            &["first body line\n", ESCAPED_PROBE, "\nlast body line"],
        );

        let (friction_list_pty, _) = terminal(&workspace, "friction list", "200");
        assert_terminal_output_escapes_stored_controls("friction list PTY", &friction_list_pty);
        assert_has(
            "friction list PTY",
            &friction_list_pty,
            &["\x1b[2m", &friction_id, ESCAPED_PROBE],
        );

        let (task_list_pty, _) = terminal(&workspace, "task list --format table", "240");
        assert_terminal_output_escapes_stored_controls("task list PTY", &task_list_pty);
        assert_has(
            "task list PTY",
            &task_list_pty,
            &[
                "\x1b[2m",
                "\x1b[93mproposed",
                "\x1b[91mhigh",
                &probe_task_id,
                ESCAPED_PROBE,
            ],
        );
        assert_lacks("task list PTY", &task_list_pty, &[r"\u{1b}[0m"]);

        let (search_pty, _) = terminal(&workspace, "search probe", "240");
        assert_terminal_output_escapes_stored_controls("search PTY", &search_pty);
        assert_has(
            "search PTY",
            &search_pty,
            &["\x1b[2m", &probe_task_id, ESCAPED_PROBE],
        );

        // Attention through the real CLI on a pilot warning containing CONTROL_PROBE.
        let warning = json!({"text": CONTROL_PROBE, "holds_promotion": true});
        let receipt = format!(
            "operation_id={}\n{}",
            "b".repeat(64),
            json!({"assessment": {"utility_warnings": [warning]}})
        );
        orbit_command(&workspace)
            .env("ORBIT_ACTOR", "task-pilot")
            .args([
                "task",
                "update",
                &probe_task_id,
                "--comment",
                &receipt,
                "--json",
            ])
            .assert()
            .success();

        let attention = "attention --kind pilot_warning";
        let attention_plain =
            utf8(operator(&workspace, &format!("{attention} --format plain")).stdout);
        assert_no_raw_terminal_controls("attention plain", &attention_plain, true);
        assert_has("attention plain", &attention_plain, &[ESCAPED_PROBE]);

        let attention_pty =
            normalize_pty_newlines(&operator_terminal(&workspace, attention, "240"));
        assert_terminal_output_escapes_stored_controls("attention PTY", &attention_pty);
        assert_has(
            "attention PTY",
            &attention_pty,
            &["\n  Reason: ", "\n  Next: ", ESCAPED_PROBE],
        );

        let attention_json: Value =
            serde_json::from_slice(&operator(&workspace, &format!("{attention} --json")).stdout)
                .expect("attention JSON");
        assert!(
            attention_json["items"][0]["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains(CONTROL_PROBE)),
            "attention --json must keep raw stored warning text: {attention_json}"
        );
    }

    // 7. Attention rows across all stored fields (`host`, `workspace`, `reference`,
    //    `reason`, `next_command`, `acknowledged`, `degraded`) in table and plain forms.
    for (mode, allow_tab) in [("table", false), ("plain", true)] {
        let output = run_child(
            "table_rendering::render_attention_control_escape_child",
            ("ORBIT_ATTENTION_ESCAPE_MODE", mode),
        );
        let body = marked(&utf8(output.stdout), "ATTENTION_ESCAPE");
        assert_no_raw_terminal_controls(&format!("attention {mode}"), &body, allow_tab);
        assert_has(&format!("attention {mode}"), &body, &[ESCAPED_PROBE]);
        if mode == "table" {
            assert_has(
                "attention table line breaks",
                &body,
                &["\n  Reason: ", "\n  Next: "],
            );
        } else {
            assert_has(
                "attention plain separator escaping",
                &body,
                &[ESCAPED_PLAIN_TITLE],
            );
        }
    }
}

/// Distinct stored titles whose escaped display strings match must not cause
/// automatic terminal mode to suppress the `TITLE` column, while genuinely
/// uniform columns remain suppressed and displayed values stay escaped.
#[cfg(unix)]
#[test]
fn task_list_auto_terminal_keeps_title_when_only_escaped_values_match() {
    const NEWLINE_TITLE: &str = "alpha\nbeta";
    const LITERAL_ESCAPE_TITLE: &str = r"alpha\nbeta";
    let workspace = workspace();
    let seeded = workspace.seed_tasks(&[
        workspace.task_seed(NEWLINE_TITLE),
        workspace.task_seed(LITERAL_ESCAPE_TITLE),
    ]);
    let first_id = seeded[0]["id"].as_str().expect("first task id");
    let second_id = seeded[1]["id"].as_str().expect("second task id");

    let (raw_stdout, stderr) = terminal(&workspace, "task list", "240");
    assert_terminal_output_escapes_stored_controls("task list auto PTY", &raw_stdout);
    let plain = strip_ansi_sgr(&normalize_pty_newlines(&raw_stdout));
    let lines = plain.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 3, "header plus two one-line rows: {plain:?}");

    let headers = lines[0].split_whitespace().collect::<Vec<_>>();
    assert_eq!(
        headers,
        vec!["ID", "TITLE"],
        "distinct titles keep TITLE while uniform columns stay suppressed: {plain:?}"
    );
    assert_eq!(
        plain.matches(LITERAL_ESCAPE_TITLE).count(),
        2,
        "both rows display the terminal-safe escaped title: {plain:?}"
    );
    assert_has("task list auto PTY rows", &plain, &[first_id, second_id]);
    assert!(
        !stderr.contains(SHORTENING_HINT),
        "wide terminal does not shorten this table: {stderr:?}"
    );

    let json = document(&workspace, "task list --json");
    let titles = json
        .as_array()
        .expect("task list array")
        .iter()
        .filter_map(|task| task["title"].as_str())
        .collect::<Vec<_>>();
    assert!(
        titles.contains(&NEWLINE_TITLE) && titles.contains(&LITERAL_ESCAPE_TITLE),
        "JSON retains both distinct stored titles: {titles:?}"
    );
}

#[test]
fn render_attention_control_escape_child() {
    let Ok(mode) = std::env::var("ORBIT_ATTENTION_ESCAPE_MODE") else {
        return;
    };
    const CONTROL_PROBE: &str = "probe \x1b[1A\x1b[2K forged \u{009b}2K\u{202e}rtl";
    const COMBINED_PLAIN: &str = "probe plain\nsecond\tfield\\slash\r\x1b[2K\u{009b}2K\u{202e}rtl";
    let format = match mode.as_str() {
        "table" => FormatArg::Table,
        "plain" => FormatArg::Plain,
        other => panic!("unknown attention escape mode: {other}"),
    };
    let sink = OutputSink::resolve(false, &SinkEnv::default(), None, Some(format), false);
    let envelope = json!({
        "message": format!("1 item needs attention: {CONTROL_PROBE}"),
        "hosts": [{"name": CONTROL_PROBE}],
        "items": [{
            "severity": "high",
            "kind": "friction_untriaged",
            "host": {"name": CONTROL_PROBE},
            "workspace": {"name": CONTROL_PROBE},
            "refs": {"friction_id": CONTROL_PROBE},
            "age_seconds": 3600,
            "reason": COMBINED_PLAIN,
            "next": {"command": CONTROL_PROBE}
        }],
        "acknowledged": [{"name": CONTROL_PROBE, "reason": CONTROL_PROBE}],
        "degraded": [{"scope": "ws", "kind": "source", "message": CONTROL_PROBE}],
        "counts": {"returned": 1},
        "cursor": {"next": "atc1.x"}
    });
    let output = attention::envelope_output(envelope).expect("envelope");
    writeln!(std::io::stdout(), "BEGIN_ATTENTION_ESCAPE").expect("start marker");
    render::emit(output, &sink, &mut || {}).expect("emit");
    writeln!(std::io::stdout(), "END_ATTENTION_ESCAPE").expect("end marker");
}

/// A value inside Orbit's own styling is escaped like any other text of a
/// detail view; only the codes Orbit adds reach the terminal.
#[test]
fn styled_values_escape_terminal_controls() {
    for color in ["on", "off"] {
        let output = run_child(
            "table_rendering::render_styled_control_escape_child",
            ("ORBIT_STYLED_ESCAPE_COLOR", color),
        );
        let body = marked(&utf8(output.stdout), "STYLED_ESCAPE");
        let plain = strip_ansi_sgr(&body);
        assert_no_raw_terminal_controls(&format!("styled color {color}"), &plain, false);
        assert!(!body.contains("\x1b[31m"), "color {color}: {body:?}");
        let shown = plain.matches(r"\u{1b}[31mforged \u{9b}\u{202e}").count();
        assert_eq!(shown, 3, "color {color}: {body:?}");
        assert_eq!(body.contains("\x1b[1m"), color == "on", "{body:?}");
        assert_eq!(body.contains('\x1b'), color == "on", "{body:?}");
    }
}

#[test]
fn render_styled_control_escape_child() {
    use crate::output::payload::{Block, Payload};

    let Ok(color_mode) = std::env::var("ORBIT_STYLED_ESCAPE_COLOR") else {
        return;
    };
    const PROBE: &str = "\x1b[31mforged \u{009b}\u{202e}";
    colored::control::set_override(color_mode == "on");
    let text = format!(
        "Title: {}\nUpdated: {}\nStatus: {}\n",
        color::bold(PROBE),
        color::dimmed(PROBE),
        color::text(PROBE, color::Domain::TaskStatus),
    );
    let sink = OutputSink::resolve(
        false,
        &SinkEnv::default(),
        None,
        Some(FormatArg::Table),
        false,
    );
    let payload = Payload::blocks(json!({}), vec![Block::prose(text)]);
    writeln!(std::io::stdout(), "BEGIN_STYLED_ESCAPE").expect("start marker");
    render::emit(payload.into(), &sink, &mut || {}).expect("emit");
    writeln!(std::io::stdout(), "END_STYLED_ESCAPE").expect("end marker");
}

/// Detail views print no raw terminal control or formatting character from
/// stored text. Line breaks, tabs and Orbit's own styling stay, and `--json`
/// gives the stored text back.
#[cfg(unix)]
#[test]
fn detail_views_escape_terminal_controls_and_preserve_json() {
    const PROBE: &str = "probe \x1b[1A\x1b[2K \x1b[31mforged \u{009b}2K\u{202e}rtl\u{200b}";
    const ESCAPED: &str = r"probe \u{1b}[1A\u{1b}[2K \u{1b}[31mforged \u{9b}2K\u{202e}rtl\u{200b}";
    const BODY: &str = "first line\r\n\tindented \x1b[2K\u{009b}\u{202e}\nlast line";
    const ESCAPED_BODY_LINE: &str = "\tindented \\u{1b}[2K\\u{9b}\\u{202e}\n";

    let workspace = workspace();
    init_machine(&workspace, "box");

    let task = workspace.add_task(PROBE);
    workspace.run(
        &[
            "task",
            "update",
            &task,
            "--description",
            BODY,
            "--comment",
            PROBE,
            "--json",
        ],
        "seed task text",
    );

    post_notice_as_operator(&workspace, "info", "Probe");
    let notices = document(&workspace, "notice list --json");
    let notice = notices["notices"][0]["id"]
        .as_str()
        .expect("notice id")
        .to_string();

    let auto_tasks = workspace.work.join(".orbit/auto_tasks");
    std::fs::create_dir_all(&auto_tasks).expect("auto-task directory");
    let yaml_probe = r#""probe \e[1A\e[2K \e[31mforged \x9b2K\u202Ertl\u200B""#;
    std::fs::write(
        auto_tasks.join("probe.yaml"),
        format!(
            "schemaVersion: 1\nname: probe\ndescription: {yaml_probe}\nenabled: false\n\
             schedule:\n  every_minutes: 60\ntemplate:\n  title: {yaml_probe}\n  \
             description: body\n  task_type: chore\n"
        ),
    )
    .expect("auto-task definition");

    let resident = workspace.add_task_with_tags(PROBE, &["resident"]);
    let resident = resident["id"].as_str().expect("resident id").to_string();

    let config =
        std::fs::read(workspace.work.join(".orbit/config.yaml")).expect("workspace config");
    let config: Value = serde_yaml::from_slice(&config).expect("workspace config YAML");
    let workspace_id = config["workspace_id"].as_str().expect("workspace id");
    let database =
        rusqlite::Connection::open(workspace.home.join(".orbit/orbit.db")).expect("host database");
    database
        .execute(
            "INSERT INTO job_runs (run_id, workspace_id, job_id, attempt, state, scheduled_at, \
             created_at, input_json) VALUES ('jrun-probe', ?1, 'task_ship', 1, 'success', \
             '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', ?2)",
            rusqlite::params![workspace_id, json!({ "task_id": task }).to_string()],
        )
        .expect("seed run");
    // Posting refuses control characters, so the stored record is rewritten.
    database
        .execute(
            "UPDATE notices SET record_json = json_set(record_json, '$.title', ?1, \
             '$.body', ?2, '$.evidence', json_array(json_object('type', 'run', 'value', ?1))) \
             WHERE id = ?3",
            rusqlite::params![PROBE, BODY, notice],
        )
        .expect("seed notice text");
    let audit = document(&workspace, "audit list --json")[0]["id"]
        .as_i64()
        .expect("audit row id");
    database
        .execute(
            "UPDATE audit_events SET command = ?1, target_type = 'task', target_id = ?1, \
             self_reported_actor = ?1 WHERE id = ?2",
            rusqlite::params![PROBE, audit],
        )
        .expect("seed audit text");

    for line in [
        format!("task show {task}"),
        format!("notice show {notice}"),
        "auto-task show probe".to_string(),
        "auto-task mint probe".to_string(),
        format!("resident show {resident}"),
        "run show jrun-probe --no-reconcile".to_string(),
        format!("audit show {audit}"),
    ] {
        let stdout = utf8(operator(&workspace, &line).stdout);
        assert_no_raw_terminal_controls(&line, &stdout, true);
        assert_has(&line, &stdout, &[ESCAPED]);
    }

    for line in [format!("task show {task}"), format!("notice show {notice}")] {
        let stdout = stdout_of(&workspace, &line);
        assert_has(
            &line,
            &stdout,
            &["first line\n", ESCAPED_BODY_LINE, "last line"],
        );
    }

    for line in [
        format!("task show {task}"),
        "run show jrun-probe --no-reconcile".to_string(),
    ] {
        let raw = normalize_pty_newlines(&terminal(&workspace, &line, "400").0);
        assert_has(&line, &raw, &["\x1b[1m"]);
        assert_no_raw_terminal_controls(&line, &strip_ansi_sgr(&raw), true);
        assert_has(&line, &strip_ansi_sgr(&raw), &[ESCAPED]);
    }

    let shown = document(&workspace, &format!("task show {task} --json"));
    assert_eq!(shown["title"], PROBE);
    assert_eq!(shown["description"], BODY);
}

#[cfg(unix)]
#[test]
fn attention_short_renders_one_line_per_item_summary_and_compact_json() {
    let workspace = workspace();
    let friction_out = workspace.run(
        &[
            "tool",
            "run",
            "orbit.friction",
            "--input",
            r#"{"action":"add","title":"Short check friction","body":"Verify short view","tags":["other"]}"#,
        ],
        "add friction",
    );
    let friction: Value = serde_json::from_slice(&friction_out.stdout).expect("friction JSON");
    let friction_id = friction["id"].as_str().expect("friction id").to_string();
    let short_json = serde_json::from_str::<Value>(&utf8(
        operator(
            &workspace,
            "attention --kind friction_untriaged --short --json",
        )
        .stdout,
    ))
    .expect("short json");
    let top = short_json.as_object().expect("short object");
    assert!(top.contains_key("counts"));
    assert!(top.contains_key("degraded"));
    assert!(top.contains_key("cursor"));
    assert!(top.contains_key("items"));
    for omitted in ["filters", "message", "hosts", "schema_version"] {
        assert!(
            !top.contains_key(omitted),
            "short json leaked {omitted}: {short_json}"
        );
    }
    assert_eq!(short_json["items"].as_array().unwrap().len(), 1);
    let compact = &short_json["items"][0];
    assert_eq!(compact["ref"], friction_id);
    for omitted in ["reason_full", "next", "detail", "fingerprint", "task"] {
        assert!(
            compact.get(omitted).is_none(),
            "compact item leaked {omitted}: {compact}"
        );
    }

    // Default JSON stays full and unchanged.
    let full_json = serde_json::from_str::<Value>(&utf8(
        operator(&workspace, "attention --kind friction_untriaged --json").stdout,
    ))
    .expect("full json");
    assert!(full_json.get("filters").is_some());
    assert!(full_json.get("message").is_some());
    assert!(full_json["items"][0].get("next").is_some());
    assert!(full_json["items"][0].get("detail").is_some());
    assert!(full_json["items"][0].get("fingerprint").is_some());

    // Terminal --short prints one line per item with no Next: block plus summary.
    let rendered = operator_terminal(
        &workspace,
        "attention --kind friction_untriaged --short",
        "120",
    );
    let lines: Vec<&str> = rendered.lines().collect();
    assert_eq!(lines.len(), 2, "{rendered}");
    assert!(lines[0].contains("friction_untriaged"), "{rendered}");
    assert!(lines[0].contains(&friction_id), "{rendered}");
    assert!(lines[0].contains(" — "), "{rendered}");
    assert!(!rendered.contains("Next:"), "{rendered}");
    assert!(lines[1].contains("1 item"), "{rendered}");
    assert!(lines[1].contains("degraded: 0"), "{rendered}");

    // Plain --short --header omits NEXT and appends the one-line summary.
    let plain = utf8(
        operator(
            &workspace,
            "attention --kind friction_untriaged --short --format plain --header",
        )
        .stdout,
    );
    let plain_lines: Vec<&str> = plain.lines().collect();
    assert_eq!(plain_lines.len(), 3, "{plain}");
    assert_eq!(
        plain_lines[0],
        "SEVERITY\tKIND\tWORKSPACE\tREF\tAGE\tREASON"
    );
    assert!(plain_lines[2].contains("degraded: 0"), "{plain}");

    // Renderer boundary check: multi-line reason, degraded entry, terminal escaping.
    let output = run_child(
        "table_rendering::render_attention_short_child",
        ("ORBIT_ATTENTION_SHORT_CHILD", "1"),
    );
    let body = marked(&utf8(output.stdout), "ATTENTION_SHORT");
    let body_lines: Vec<&str> = body.lines().collect();
    assert_eq!(body_lines.len(), 2, "{body}");
    assert!(
        body_lines[0].starts_with("high blocked orbit ORB-9 [2h] — line one line two"),
        "{body}"
    );
    assert!(!body.contains("Next:"), "{body}");
    assert!(
        body_lines[1].contains(
            "1/3 items (high: 1, truncated); degraded: 1 (ws:orbit ci_red:source_timeout)"
        ),
        "{body}"
    );
}

#[test]
fn render_attention_short_child() {
    if std::env::var_os("ORBIT_ATTENTION_SHORT_CHILD").is_none() {
        return;
    }
    let sink = OutputSink::resolve(
        false,
        &SinkEnv::default(),
        None,
        Some(FormatArg::Table),
        false,
    );
    let short = json!({
        "counts": {
            "matching": 3,
            "returned": 1,
            "truncated": true,
            "by_kind": {"blocked": 1},
            "by_severity": {"high": 1}
        },
        "cursor": {"next": "atc1.x", "status": "none"},
        "degraded": [
            {"scope": "ws:orbit", "kind": "ci_red", "code": "source_timeout"}
        ],
        "items": [
            {
                "severity": "high",
                "kind": "blocked",
                "awaits": "operator",
                "workspace": "orbit",
                "host": "box-1",
                "ref": "ORB-9",
                "age_s": 7200,
                "reason": "line one\n  line two"
            }
        ]
    });
    let output = attention::envelope_output(short).expect("short envelope");
    writeln!(std::io::stdout(), "BEGIN_ATTENTION_SHORT").expect("start marker");
    render::emit(output, &sink, &mut || {}).expect("emit");
    writeln!(std::io::stdout(), "END_ATTENTION_SHORT").expect("end marker");
}
