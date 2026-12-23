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

use orbit_types::task::TaskStatus;
use serde_json::Value;
use std::process::Output;

use crate::task_workspace::{TaskSeed, TestWorkspace};

const BOX_GLYPHS: &[char] = &['─', '│', '┌', '┐', '└', '┘', '├', '┤', '┬', '┴', '┼'];

const LONG_TITLE: &str = "Terminal tables are borderless with a one-line row invariant, and this title is deliberately far longer than any terminal is wide so that it has to be truncated rather than wrapped";

const SHORTENING_HINT: &str =
    "Table details shortened. Use --format plain or --json for full output.";

struct OverflowFixture {
    stdout: String,
    stderr: String,
}

#[test]
fn task_list_renders_one_line_per_task() {
    let workspace = workspace();
    workspace.seed_tasks(
        &(0..3)
            .map(|i| workspace.task_seed(&format!("{LONG_TITLE} ({i})")))
            .collect::<Vec<_>>(),
    );

    assert_both_forms(&workspace, &["task", "list"], 3, "orbit task list");
}

/// Terminal tables identify when their cells or columns are shortened, while
/// pipe and machine-readable output keep their existing full-text forms.
#[cfg(unix)]
#[test]
fn shortened_cli_tables_print_a_hint_only_in_terminal_table_mode() {
    let workspace = workspace();
    workspace.seed_tasks(&[workspace.task_seed(LONG_TITLE)]);

    for (args, label) in [
        (vec!["task", "list"], "task list"),
        (vec!["tool", "list"], "tool list"),
        (vec!["tool", "show", "github.run.logs"], "tool show"),
    ] {
        let output = run_cli_on_terminal_at_width(&workspace, &args, "80");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            stderr.matches(SHORTENING_HINT).count(),
            1,
            "{label} reports one shortening hint on stderr at 80 columns: {stderr:?}"
        );
        assert!(
            !stdout.contains(SHORTENING_HINT),
            "{label} stdout contains only the table payload: {stdout:?}"
        );
        assert!(
            !stdout.trim().is_empty(),
            "{label} keeps its table payload on stdout: {stdout:?}"
        );
    }

    let doctor = run_cli_on_terminal_at_width(&workspace, &["doctor"], "20");
    let doctor_stdout = String::from_utf8_lossy(&doctor.stdout);
    let doctor_stderr = String::from_utf8_lossy(&doctor.stderr);
    let doctor_stderr_collapsed = doctor_stderr
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(
        doctor_stderr_collapsed.matches(SHORTENING_HINT).count(),
        1,
        "doctor reports one shortening hint on stderr at 20 columns: {doctor_stderr:?}"
    );
    assert!(
        !doctor_stdout.contains(SHORTENING_HINT),
        "doctor stdout contains only the table payload: {doctor_stdout:?}"
    );
    assert!(
        !doctor_stdout.trim().is_empty(),
        "doctor keeps its table payload on stdout: {doctor_stdout:?}"
    );

    let wide = run_cli_on_terminal_at_width(&workspace, &["task", "list"], "500");
    let wide_stdout = String::from_utf8_lossy(&wide.stdout);
    let wide_stderr = String::from_utf8_lossy(&wide.stderr);
    assert!(
        !wide_stdout.contains(SHORTENING_HINT) && !wide_stderr.contains(SHORTENING_HINT),
        "a table that fits its terminal has no shortening hint: {wide:?}"
    );

    let empty =
        run_cli_on_terminal_at_width(&workspace, &["task", "list", "--status", "done"], "80");
    let empty_stdout = String::from_utf8_lossy(&empty.stdout);
    let empty_stderr = String::from_utf8_lossy(&empty.stderr);
    assert!(
        !empty_stdout.contains(SHORTENING_HINT) && !empty_stderr.contains(SHORTENING_HINT),
        "a table with no rows has no shortened content: {empty:?}"
    );

    for (args, label) in [
        (vec!["task", "list"], "task list"),
        (vec!["tool", "list"], "tool list"),
        (vec!["tool", "show", "github.run.logs"], "tool show"),
    ] {
        let piped = workspace.run(&args, label);
        let explicit_plain = workspace.run(
            &[args.clone(), vec!["--format", "plain"]].concat(),
            "explicit plain output",
        );
        assert_eq!(piped.stdout, explicit_plain.stdout, "{label} plain bytes");
        assert!(
            !String::from_utf8_lossy(&piped.stdout).contains(SHORTENING_HINT),
            "{label} pipe output has no terminal hint"
        );

        let mut json_args = args.clone();
        json_args.push("--json");
        let json = workspace.run(&json_args, "JSON output");
        assert!(
            !String::from_utf8_lossy(&json.stdout).contains(SHORTENING_HINT),
            "{label} JSON output has no terminal hint"
        );
        serde_json::from_slice::<Value>(&json.stdout).expect("valid JSON output");
    }
}

/// Attention keeps its repair command beside the reason at narrow terminal
/// widths, and gives pipe consumers a separate final TSV field.
#[cfg(unix)]
#[test]
fn attention_items_keep_the_reason_and_next_command_together() {
    use assert_cmd::cargo::cargo_bin_cmd;
    use orbit_common::test_env;

    let workspace = workspace();
    let task_id = workspace.add_task("Attention output regression");
    let receipt = format!(
        "operation_id={}\n{}",
        "a".repeat(64),
        serde_json::json!({
            "assessment": {
                "utility_warnings": [{
                    "text": "A reproduced warning needs an operator action.",
                    "holds_promotion": true
                }]
            }
        })
    );
    let mut update = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        update.env_remove(name);
    });
    update
        .current_dir(&workspace.work)
        .env("HOME", &workspace.home)
        .env("USERPROFILE", &workspace.home)
        .env("ORBIT_ACTOR", "task-pilot")
        .args(["task", "update", &task_id, "--comment", &receipt, "--json"])
        .assert()
        .success();

    let json = workspace.run_as_operator(
        &["attention", "--kind", "pilot_warning", "--json"],
        "read attention JSON",
    );
    let document: Value = serde_json::from_slice(&json.stdout).expect("attention JSON");
    assert_eq!(document["counts"]["returned"], 1, "{document}");
    assert_eq!(document["items"][0]["refs"]["task_id"], task_id);
    let reason = document["items"][0]["reason"]
        .as_str()
        .expect("attention reason");
    let next = document["items"][0]["next"]["command"]
        .as_str()
        .expect("next command");
    assert!(!next.is_empty(), "the fixture has a suggested next command");
    assert_eq!(document["message"], "1 item needs attention");

    for width in ["60", "80", "120"] {
        let output = run_cli_on_terminal_at_width_as_operator(
            &workspace,
            &["attention", "--kind", "pilot_warning"],
            width,
        );
        let stdout = String::from_utf8(output.stdout)
            .expect("terminal attention output")
            .replace("\r\n", "\n");
        let normalized = stdout.split_whitespace().collect::<Vec<_>>().join(" ");
        let normalized_command = next.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(stdout.starts_with("1 item needs attention\n"), "{stdout:?}");
        assert!(stdout.contains("Reason:"), "{stdout:?}");
        assert!(stdout.contains("Next:"), "{stdout:?}");
        assert!(stdout.contains(reason), "the reason is visible: {stdout:?}");
        assert!(
            normalized.contains(&normalized_command),
            "the complete suggested command is visible at {width} columns: {stdout:?}"
        );
    }

    for args in [
        vec!["attention", "--kind", "pilot_warning"],
        vec!["attention", "--kind", "pilot_warning", "--format", "plain"],
    ] {
        let output = workspace.run_as_operator(&args, "read plain attention");
        let stdout = String::from_utf8(output.stdout).expect("plain attention output");
        assert!(
            !stdout.contains("\\n"),
            "plain output has no escaped newline: {stdout:?}"
        );
        let records = stdout.lines().collect::<Vec<_>>();
        assert_eq!(records.len(), 2, "one summary plus one item: {stdout:?}");
        assert_eq!(records[0], "1 item needs attention");
        let fields = records[1].split('\t').collect::<Vec<_>>();
        assert!(
            fields.contains(&reason),
            "reason has its own field: {fields:?}"
        );
        assert!(
            fields.contains(&next),
            "next command has its own field: {fields:?}"
        );
        assert_eq!(
            fields.last(),
            Some(&next),
            "next command is a separate final field"
        );
    }

    let header_output = workspace.run_as_operator(
        &[
            "attention",
            "--kind",
            "pilot_warning",
            "--format",
            "plain",
            "--header",
        ],
        "read plain attention with header",
    );
    let stdout = String::from_utf8(header_output.stdout).expect("plain attention output");
    let records = stdout.lines().collect::<Vec<_>>();
    assert_eq!(records.len(), 3, "summary, header and one item: {stdout:?}");
    assert_eq!(records[0], "1 item needs attention");
    assert_eq!(
        records[1], "SEVERITY\tKIND\tWORKSPACE\tREF\tAGE\tREASON\tNEXT",
        "the global --header labels the plain fields: {stdout:?}"
    );
    assert_eq!(
        records[2].split('\t').count(),
        records[1].split('\t').count(),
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
    let config = if config_path.exists() {
        std::fs::read_to_string(&config_path).unwrap()
    } else {
        String::new()
    };
    std::fs::write(
        config_path,
        format!("{config}\n[crews.readout]\nmodel = \"fixture\"\nprovider = \"readout\"\n"),
    )
    .unwrap();
    let executors = workspace.home.join(".orbit/resources/executors");
    std::fs::create_dir_all(&executors).unwrap();
    std::fs::write(executors.join("readout.yaml"),
        "schemaVersion: 2\nkind: Executor\nmetadata:\n  name: readout\nspec:\n  executor_type: direct_agent\n  command: readout\n  host_os: [macos]\n").unwrap();
    workspace.run(
        &[
            "tool",
            "run",
            "orbit.task.update",
            "--input",
            &serde_json::json!({"id": id, "crew": "readout", "model": "codex"}).to_string(),
        ],
        "assign constrained crew",
    );
    let shown = workspace.run(&["task", "show", id], "human task show");
    assert!(String::from_utf8_lossy(&shown.stdout).contains("Runs on: macOS hosts (crew readout)"));
    let shown = workspace.run(&["task", "show", id, "--json"], "JSON task show");
    let task: Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert_eq!(
        task["os_requirement"]["any_of"],
        serde_json::json!(["macos"])
    );
    let field = workspace.run(
        &["task", "show", id, "--fields", "os_requirement", "--json"],
        "projected task show",
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&field.stdout).unwrap(),
        task["os_requirement"]
    );
    for (os, count) in [("macos", 1), ("linux", 0)] {
        let listed = workspace.run(
            &["task", "list", "--runs-on", os, "--json"],
            "effective OS filter",
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&listed.stdout)
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            count
        );
    }
    let listed = workspace.run(&["task", "list", "--format", "table"], "task OS column");
    assert!(String::from_utf8_lossy(&listed.stdout).contains("macOS hosts (crew readout)"));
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

    let plain = workspace.run(&["task", "list"], "plain task list");
    let stdout = String::from_utf8(plain.stdout).expect("utf-8 stdout");
    assert!(
        !stdout.contains('\r'),
        "a raw carriage return reached the pipe: {stdout:?}"
    );
    let rows = stdout.lines().collect::<Vec<_>>();
    assert_eq!(rows.len(), 2, "one physical line per task: {stdout:?}");
    let fields = rows
        .iter()
        .map(|row| row.split('\t').collect::<Vec<_>>())
        .collect::<Vec<_>>();
    assert_eq!(
        fields[0].len(),
        fields[1].len(),
        "every row carries the same field count: {stdout:?}"
    );
    let titles = fields
        .iter()
        .flat_map(|row| row.iter().copied())
        .collect::<Vec<_>>();
    assert!(
        titles.contains(&ESCAPED_TITLE),
        "the embedded separators are escaped within one field: {stdout:?}"
    );
    assert!(
        titles.contains(&ORDINARY_TITLE),
        "an ordinary title renders unchanged: {stdout:?}"
    );

    let json = workspace.run(&["task", "list", "--format", "json"], "task list JSON");
    let tasks: Value = serde_json::from_slice(&json.stdout).expect("task list JSON");
    let json_titles = tasks
        .as_array()
        .expect("task array")
        .iter()
        .map(|task| task["title"].as_str().expect("title").to_string())
        .collect::<Vec<_>>();
    assert!(
        json_titles.iter().any(|title| title == RAW_TITLE),
        "JSON keeps the stored title: {json_titles:?}"
    );

    let ndjson = workspace.run(&["task", "list", "--format", "ndjson"], "task list NDJSON");
    let ndjson_titles = String::from_utf8(ndjson.stdout)
        .expect("utf-8 NDJSON")
        .lines()
        .map(|line| {
            let task: Value = serde_json::from_str(line).expect("NDJSON record");
            task["title"].as_str().expect("title").to_string()
        })
        .collect::<Vec<_>>();
    assert_eq!(ndjson_titles.len(), 2, "one NDJSON record per task");
    assert!(
        ndjson_titles.iter().any(|title| title == RAW_TITLE),
        "NDJSON keeps the stored title: {ndjson_titles:?}"
    );
}

/// Plain output is read positionally (`cut -f`), so the `task list --full`
/// header must not gain SCHEDULED or tool columns when a listed task gains a
/// scheduled start or tool grants: only `--full` selects columns.
#[test]
fn plain_task_list_full_header_ignores_scheduled_and_tool_data() {
    let workspace = workspace();
    workspace.seed_tasks(&[workspace.task_seed("Plain header stability")]);

    let header = |label: &str| {
        let output = workspace.run(
            &["--format", "plain", "--header", "task", "list", "--full"],
            label,
        );
        let stdout = String::from_utf8(output.stdout).expect("utf-8 stdout");
        stdout.lines().next().expect("plain header row").to_string()
    };

    let before = header("plain task list header before scheduled data");
    workspace.run(
        &[
            "task",
            "add",
            "--title",
            "Scheduled plain header",
            "--complexity",
            "low",
            "--not-before",
            "2027-01-01T00:00:00Z",
            "--required-tools",
            "orbit.search",
            "--json",
        ],
        "add scheduled tooled task",
    );
    let after = header("plain task list header after scheduled data");
    assert_eq!(before, after);
    assert_eq!(
        before,
        "ID\tTITLE\tSTATUS\tPRIORITY\tTYPE\tRUNS ON\tSCHEDULED\tREQUIRED TOOLS\tGRANTED TOOLS\tIMPLEMENTED_BY\tCREATED_AT\tUPDATED_AT"
    );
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
    workspace.run(
        &["run", "task-pilot", "--max-tasks", "0", "--json"],
        "persist a run row",
    );

    // Wait until the fixture worker settles. A run still `pending` or `running`
    // has no error yet, so the ERROR column would appear between the two header
    // reads below; `wait_for_runs` in output_goldens.rs waits the same way.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let job_id = loop {
        let output = workspace.run(
            &["run", "history", "--no-reconcile", "--json"],
            "poll fixture run history",
        );
        let history: Value = serde_json::from_slice(&output.stdout).expect("run history JSON");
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

    let header = |args: &[&str], label: &str| {
        let output = workspace.run(args, label);
        let stdout = String::from_utf8(output.stdout).expect("utf-8 stdout");
        stdout.lines().next().expect("plain header row").to_string()
    };
    let unfiltered = header(
        &[
            "--format",
            "plain",
            "--header",
            "run",
            "history",
            "--no-reconcile",
        ],
        "plain run history header",
    );
    let filtered = header(
        &[
            "--format",
            "plain",
            "--header",
            "run",
            "history",
            "--no-reconcile",
            "-j",
            &job_id,
        ],
        "plain run history header under -j",
    );
    assert_eq!(unfiltered, filtered);
    assert!(
        unfiltered.split('\t').any(|column| column == "JOB_ID"),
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
    let low_id = tasks[0]["id"].as_str().expect("low priority task id");
    let high_id = tasks[1]["id"].as_str().expect("high priority task id");
    let done_id = tasks[2]["id"].as_str().expect("done task id");
    workspace.run(
        &["task", "update", low_id, "--priority", "low", "--json"],
        "set low priority",
    );
    workspace.run(
        &["task", "update", high_id, "--priority", "high", "--json"],
        "set high priority",
    );
    workspace.run(
        &["task", "update", done_id, "--priority", "high", "--json"],
        "set completed task priority",
    );

    let status_table = run_on_terminal(
        &workspace,
        &["task", "list", "--status", "proposed", "--format", "table"],
    );
    let status_stdout = String::from_utf8(status_table.stdout)
        .expect("terminal task table is UTF-8")
        .replace("\r\n", "\n");
    assert!(
        status_stdout.contains("STATUS"),
        "filtered status column stays visible: {status_stdout:?}"
    );
    assert!(
        status_stdout.contains("proposed"),
        "filtered status value stays visible: {status_stdout:?}"
    );
    assert!(
        !status_stdout.contains("\x1b[93mproposed") && !status_stdout.contains("\x1b[2mproposed"),
        "a filtered status has neither severity foreground nor dim styling: {status_stdout:?}"
    );
    assert!(
        status_stdout.contains("\x1b[91mhigh"),
        "unfiltered high priority keeps its role: {status_stdout:?}"
    );
    assert!(
        status_stdout.contains("\x1b[2mlow"),
        "unfiltered low priority keeps its role: {status_stdout:?}"
    );

    let priority_table = run_on_terminal(
        &workspace,
        &["task", "list", "--priority", "high", "--format", "table"],
    );
    let priority_stdout = String::from_utf8(priority_table.stdout)
        .expect("terminal task table is UTF-8")
        .replace("\r\n", "\n");
    assert!(
        priority_stdout.contains("PRIORITY"),
        "filtered priority column stays visible: {priority_stdout:?}"
    );
    assert!(
        priority_stdout.contains("high"),
        "filtered priority value stays visible: {priority_stdout:?}"
    );
    assert!(
        !priority_stdout.contains("\x1b[91mhigh") && !priority_stdout.contains("\x1b[2mhigh"),
        "a filtered priority has neither severity foreground nor dim styling: {priority_stdout:?}"
    );
    assert!(
        priority_stdout.contains("\x1b[93mproposed"),
        "unfiltered proposed status keeps its role: {priority_stdout:?}"
    );
    assert!(
        priority_stdout.contains("\x1b[92mdone"),
        "unfiltered done status keeps its role: {priority_stdout:?}"
    );

    let dimmed_priority_table = run_on_terminal(
        &workspace,
        &["task", "list", "--priority", "low", "--format", "table"],
    );
    let dimmed_priority_stdout = String::from_utf8(dimmed_priority_table.stdout)
        .expect("terminal task table is UTF-8")
        .replace("\r\n", "\n");
    assert!(dimmed_priority_stdout.contains("PRIORITY"));
    assert!(dimmed_priority_stdout.contains("low"));
    assert!(
        !dimmed_priority_stdout.contains("\x1b[2mlow")
            && !dimmed_priority_stdout.contains("\x1b[91mlow"),
        "a filtered dim priority has neither dim nor severity styling: {dimmed_priority_stdout:?}"
    );
    assert!(
        dimmed_priority_stdout.contains("\x1b[93mproposed"),
        "unfiltered status remains styled beside a filtered dim priority: {dimmed_priority_stdout:?}"
    );

    let plain = workspace.run(
        &["task", "list", "--status", "proposed", "--format", "plain"],
        "plain filtered task list",
    );
    let plain_stdout = String::from_utf8(plain.stdout).expect("plain task list is UTF-8");
    assert!(
        !plain_stdout.contains('\x1b'),
        "plain output has no styling: {plain_stdout:?}"
    );
    let plain_rows = plain_stdout.lines().collect::<Vec<_>>();
    assert_eq!(
        plain_rows.len(),
        2,
        "plain output retains both filtered records: {plain_stdout:?}"
    );
    assert!(
        plain_rows
            .iter()
            .all(|row| row.split('\t').nth(2) == Some("proposed"))
    );

    let json = workspace.run(
        &["task", "list", "--status", "proposed", "--format", "json"],
        "JSON filtered task list",
    );
    let records: Value = serde_json::from_slice(&json.stdout).expect("task list JSON");
    let records = records.as_array().expect("task list remains a JSON array");
    assert_eq!(
        records.len(),
        2,
        "JSON output retains both filtered records"
    );
    assert!(records.iter().all(|record| {
        record.is_object()
            && record["status"] == "proposed"
            && matches!(record["priority"].as_str(), Some("low" | "high"))
    }));
}

#[test]
fn job_show_json_contains_no_human_step_rows() {
    let workspace = workspace();

    let json = workspace.run(
        &["job", "show", "task_pr_pipeline", "--format", "json"],
        "job show JSON",
    );
    let document: Value = serde_json::from_slice(&json.stdout).expect("job show JSON");
    assert!(document.is_object(), "job show returned {document}");
    assert!(
        !String::from_utf8_lossy(&json.stdout).contains("ID:"),
        "JSON output contained human step rows: {}",
        String::from_utf8_lossy(&json.stdout)
    );

    let human = workspace.run(
        &["job", "show", "task_pr_pipeline"],
        "job show human output",
    );
    let human_stdout = String::from_utf8_lossy(&human.stdout);
    assert!(human_stdout.contains("Steps:"), "{human_stdout}");
    assert!(human_stdout.contains("ID:"), "{human_stdout}");
}

#[test]
fn a_list_with_no_matches_leaves_stdout_empty_and_explains_itself_on_stderr() {
    let workspace = workspace();
    workspace.add_task(LONG_TITLE);

    // Every task starts in `proposed`, so a `done` filter matches nothing.
    let empty = workspace.run(&["task", "list", "--status", "done"], "empty task list");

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

/// Assert the one-record-per-line invariant plus the absence of borders, for
/// both renderings of a list: plain (no header) and `--format table` (one).
fn assert_both_forms(workspace: &TestWorkspace, args: &[&str], records: usize, label: &str) {
    let plain = workspace.run(args, label);
    assert_record_lines(&plain, records, false, &format!("{label} (plain)"));

    let mut table_args = args.to_vec();
    table_args.extend(["--format", "table"]);
    let table = workspace.run(&table_args, label);
    assert_record_lines(&table, records, true, &format!("{label} --format table"));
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

/// The shortening hint is advisory. A stderr pipe whose reader is gone must not
/// turn a table that already reached stdout into a panic (exit 101), and the
/// same invocation with a writable stderr still prints the hint exactly once.
#[cfg(unix)]
#[test]
fn shortened_table_survives_a_closed_stderr_pipe() {
    let workspace = workspace();
    workspace.seed_tasks(&[workspace.task_seed(LONG_TITLE)]);

    let (reader, writer) = std::io::pipe().expect("stderr pipe");
    drop(reader);
    let closed = run_cli_on_terminal_at_width_with_operator(
        &workspace,
        &["task", "list"],
        "120",
        false,
        writer.into(),
    );
    let closed_stdout = String::from_utf8_lossy(&closed.stdout);
    assert!(
        closed_stdout.contains("Terminal tables"),
        "task list writes its table to stdout when stderr is closed: {closed_stdout:?}"
    );

    let writable = run_cli_on_terminal_at_width(&workspace, &["task", "list"], "120");
    let writable_stdout = String::from_utf8_lossy(&writable.stdout);
    let writable_stderr = String::from_utf8_lossy(&writable.stderr);
    assert_eq!(
        writable_stderr.trim(),
        SHORTENING_HINT,
        "a writable stderr receives only the one shortening hint: {writable_stderr:?}"
    );
    assert!(
        writable_stdout.contains("Terminal tables") && !writable_stdout.contains(SHORTENING_HINT),
        "the hint stays off stdout, which carries the table payload: {writable_stdout:?}"
    );
}

#[cfg(unix)]
fn run_on_terminal(workspace: &TestWorkspace, args: &[&str]) -> Output {
    run_cli_on_terminal_at_width(workspace, args, "120")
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
fn run_cli_on_terminal_at_width_as_operator(
    workspace: &TestWorkspace,
    args: &[&str],
    width: &str,
) -> Output {
    run_cli_on_terminal_at_width_with_operator(
        workspace,
        args,
        width,
        true,
        std::process::Stdio::piped(),
    )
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

    use orbit_common::test_env;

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
    use assert_cmd::cargo::cargo_bin_cmd;
    use orbit_common::test_env;

    let workspace = workspace();
    workspace.add_task(LONG_TITLE);
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    let output = command
        .current_dir(&workspace.work)
        .env("HOME", &workspace.home)
        .env("USERPROFILE", &workspace.home)
        .env("COLUMNS", "200")
        .env("CLICOLOR_FORCE", "1")
        .env_remove("ORBIT_FORMAT")
        .args(["task", "list", "--format", "table"])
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

#[test]
fn workspace_list_obeys_format_plain_and_header_and_table_and_ndjson() {
    let workspace = workspace();

    // 1. Plain without header: 1 record, tab-separated fields, NO header row.
    let plain = workspace.run(
        &["workspace", "list", "--format", "plain"],
        "workspace list plain",
    );
    let stdout = String::from_utf8(plain.stdout).expect("utf-8 stdout");
    let lines = stdout.lines().collect::<Vec<_>>();
    assert_eq!(
        lines.len(),
        1,
        "exactly one line for one workspace in plain mode: {stdout:?}"
    );
    let fields = lines[0].split('\t').collect::<Vec<_>>();
    assert!(
        fields.len() >= 7,
        "tab-separated fields in plain row: {stdout:?}"
    );
    assert!(
        !lines[0].starts_with("NAME\t"),
        "no header row without --header: {stdout:?}"
    );

    // 2. Plain with --header: header row first, tab-separated fields.
    let plain_header = workspace.run(
        &["workspace", "list", "--format", "plain", "--header"],
        "workspace list plain --header",
    );
    let stdout_header = String::from_utf8(plain_header.stdout).expect("utf-8 stdout");
    let lines_header = stdout_header.lines().collect::<Vec<_>>();
    assert_eq!(
        lines_header.len(),
        2,
        "header row plus one data row: {stdout_header:?}"
    );
    assert!(
        lines_header[0].contains('\t'),
        "header row is tab-separated: {stdout_header:?}"
    );
    assert!(
        lines_header[1].contains('\t'),
        "data row is tab-separated: {stdout_header:?}"
    );
    assert_eq!(
        lines_header[0].split('\t').count(),
        lines_header[1].split('\t').count(),
        "header and data rows have same field count: {stdout_header:?}"
    );

    // 3. Table: aligned columns with header, exactly 2 lines.
    let table = workspace.run(
        &["workspace", "list", "--format", "table"],
        "workspace list table",
    );
    let stdout_table = String::from_utf8(table.stdout).expect("utf-8 stdout");
    let lines_table = stdout_table.lines().collect::<Vec<_>>();
    assert_eq!(
        lines_table.len(),
        2,
        "header row plus one data row in table: {stdout_table:?}"
    );
    assert!(
        !stdout_table.chars().any(|c| BOX_GLYPHS.contains(&c)),
        "table must not draw box rules: {stdout_table}"
    );

    // 4. NDJSON: one line per workspace, valid JSON document.
    let ndjson = workspace.run(
        &["workspace", "list", "--format", "ndjson"],
        "workspace list ndjson",
    );
    let stdout_ndjson = String::from_utf8(ndjson.stdout).expect("utf-8 stdout");
    let lines_ndjson = stdout_ndjson.lines().collect::<Vec<_>>();
    assert_eq!(
        lines_ndjson.len(),
        1,
        "one line per workspace: {stdout_ndjson:?}"
    );
    let doc: Value = serde_json::from_str(lines_ndjson[0]).expect("valid JSON line");
    assert!(doc.is_object());
    assert!(doc.get("id").is_some());
    assert!(doc.get("name").is_some());
    assert!(doc.get("status").is_some());

    // 5. JSON: array of workspace objects preserving current fields.
    let json = workspace.run(
        &["workspace", "list", "--format", "json"],
        "workspace list json",
    );
    let doc_json: Value = serde_json::from_slice(&json.stdout).expect("valid JSON array");
    let array = doc_json.as_array().expect("array");
    assert_eq!(array.len(), 1);
    assert!(array[0].get("id").is_some());
    assert!(array[0].get("name").is_some());
    assert!(array[0].get("status").is_some());
}

#[test]
fn config_keys_obeys_format_plain_and_header_and_table_and_ndjson() {
    let workspace = workspace();

    // 1. JSON document keeps current {"keys": [...]} shape and fields
    let json = workspace.run(&["config", "keys", "--format", "json"], "config keys json");
    let doc_json: Value = serde_json::from_slice(&json.stdout).expect("valid JSON object");
    assert_eq!(
        doc_json
            .as_object()
            .expect("JSON object")
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["keys"]
    );
    let keys = doc_json["keys"].as_array().expect("keys array");
    assert!(!keys.is_empty(), "registry has keys");
    let key_count = keys.len();
    assert!(keys[0].get("key").is_some());
    assert!(keys[0].get("type").is_some());
    assert!(matches!(
        keys[0]["tier"].as_str(),
        Some("standard" | "advanced")
    ));
    assert!(keys[0].get("section").is_some());
    assert!(keys[0].get("description").is_some());
    assert!(keys[0].get("detail").is_some());
    assert!(keys[0].get("allowed").is_some());
    assert!(keys[0].get("value_type").is_none());
    assert!(keys[0].get("options").is_none());
    assert!(keys[0].get("section_title").is_none());
    assert!(keys[0].get("settable").is_none());
    let experiments_config_keys = keys
        .iter()
        .find(|key| key["key"] == "experiments.config_keys")
        .expect("experiments.config_keys registry entry");
    assert_eq!(
        experiments_config_keys["description"],
        "Listed keys arms may store for compatibility; they have no per-run effect."
    );

    // 2. Plain without header: key_count rows, all tab-separated, no header row.
    let plain = workspace.run(
        &["config", "keys", "--format", "plain"],
        "config keys plain",
    );
    let stdout = String::from_utf8(plain.stdout).expect("utf-8 stdout");
    let lines = stdout.lines().collect::<Vec<_>>();
    assert_eq!(
        lines.len(),
        key_count,
        "exactly one line per key: {stdout:?}"
    );
    for line in &lines {
        let fields = line.split('\t').collect::<Vec<_>>();
        assert_eq!(fields.len(), 5, "5 tab-separated fields per row: {line}");
    }
    assert!(
        !lines[0].starts_with("KEY\t"),
        "no header without --header: {stdout:?}"
    );

    // 3. Plain with --header: header row first, key_count + 1 lines.
    let plain_header = workspace.run(
        &["config", "keys", "--format", "plain", "--header"],
        "config keys plain --header",
    );
    let stdout_header = String::from_utf8(plain_header.stdout).expect("utf-8 stdout");
    let lines_header = stdout_header.lines().collect::<Vec<_>>();
    assert_eq!(
        lines_header.len(),
        key_count + 1,
        "header row plus keys: {stdout_header:?}"
    );
    for line in &lines_header {
        let fields = line.split('\t').collect::<Vec<_>>();
        assert_eq!(
            fields.len(),
            5,
            "5 tab-separated fields in each row: {line}"
        );
    }
    assert_eq!(
        lines_header[0], "KEY\tTYPE\tSECTION\tDESCRIPTION\tALLOWED",
        "header has expected 5 columns"
    );

    // 4. Table: aligned columns with header, key_count + 1 lines.
    let table = workspace.run(
        &["config", "keys", "--format", "table"],
        "config keys table",
    );
    let stdout_table = String::from_utf8(table.stdout).expect("utf-8 stdout");
    let lines_table = stdout_table.lines().collect::<Vec<_>>();
    assert_eq!(
        lines_table.len(),
        key_count + 1,
        "header plus keys in table: {stdout_table:?}"
    );
    for column in ["KEY", "TYPE", "SECTION", "DESCRIPTION", "ALLOWED"] {
        assert!(
            lines_table[0].contains(column),
            "table header missing {column}: {}",
            lines_table[0]
        );
    }
    assert!(
        !stdout_table.chars().any(|c| BOX_GLYPHS.contains(&c)),
        "table must not draw box rules: {stdout_table}"
    );

    // 5. NDJSON: one line per key, key_count lines, each a valid JSON document.
    let ndjson = workspace.run(
        &["config", "keys", "--format", "ndjson"],
        "config keys ndjson",
    );
    let stdout_ndjson = String::from_utf8(ndjson.stdout).expect("utf-8 stdout");
    let lines_ndjson = stdout_ndjson.lines().collect::<Vec<_>>();
    assert_eq!(
        lines_ndjson.len(),
        key_count,
        "one NDJSON line per key: {stdout_ndjson:?}"
    );
    for line in lines_ndjson {
        let doc: Value = serde_json::from_str(line).expect("valid JSON line");
        assert!(doc.is_object());
        assert!(doc.get("key").is_some());
        assert!(doc.get("type").is_some());
        assert!(matches!(
            doc["tier"].as_str(),
            Some("standard" | "advanced")
        ));
        assert!(doc.get("section").is_some());
        assert!(doc.get("description").is_some());
        assert!(doc.get("detail").is_some());
        assert!(doc.get("allowed").is_some());
        assert!(doc.get("value_type").is_none());
        assert!(doc.get("options").is_none());
        assert!(doc.get("section_title").is_none());
        assert!(doc.get("settable").is_none());
    }
}

/// An all-fixed table wider than the terminal warns instead of overflowing
/// silently [ORB-20485]: `orbit run history` builds only fixed columns, so the
/// shared fitter's shrink-and-drop path never engages and no "columns hidden"
/// notice fires. The renderer must still say the table does not fit and where
/// the full row lives, while leaving identifier cells whole. Pinned sink
/// widths stand in for a PTY, the way the doctor render fixtures do.
#[test]
fn all_fixed_overflow_warns_and_keeps_identifiers_whole() {
    for width in [60, 80, 120] {
        let rendered = render_overflow_fixture(&format!("fixed-{width}"));
        assert!(
            rendered
                .stderr
                .lines()
                .all(|line| line.chars().count() <= width),
            "fit notice must word-wrap at {width}: {}",
            rendered.stderr
        );
        assert_eq!(rendered.stdout.lines().count(), 2, "table rows stay whole");
    }
    let narrow = render_overflow_fixture("narrow-fixed");
    assert!(
        narrow.stderr.contains("wider than the terminal"),
        "an all-fixed overflow must say the table does not fit: {}",
        narrow.stderr
    );
    assert!(
        narrow.stderr.contains("--format plain") && narrow.stderr.contains("--json"),
        "the overflow notice must name where the full row lives: {}",
        narrow.stderr
    );
    assert!(
        !narrow.stderr.contains("columns hidden"),
        "no column was hidden, so none may be named: {}",
        narrow.stderr
    );
    assert!(
        narrow.stdout.contains("jrun-20261031-0843-c3"),
        "the identifier cell stays whole under overflow: {}",
        narrow.stdout
    );
    assert_eq!(
        narrow.stdout.lines().count(),
        2,
        "one header line plus one record line: {}",
        narrow.stdout
    );

    let wide = render_overflow_fixture("wide-fixed");
    assert!(
        !wide.stderr.contains("wider than the terminal") && !wide.stderr.contains("columns hidden"),
        "a fitting table warns about nothing: {}",
        wide.stderr
    );

    let flex = render_overflow_fixture("narrow-flex");
    assert!(
        flex.stderr
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .contains("columns hidden to fit the terminal: TITLE"),
        "a dropped flexible column is still named: {}",
        flex.stderr
    );
    assert!(
        !flex.stderr.contains("wider than the terminal"),
        "once the drop fits, no overflow remains to report: {}",
        flex.stderr
    );

    let plain = render_overflow_fixture("plain");
    assert!(
        !plain.stderr.contains("terminal"),
        "piped plain output carries no terminal-fit notice: {}",
        plain.stderr
    );
    assert!(
        plain.stdout.contains('\t') && plain.stdout.contains("jrun-20261031-0843-c3"),
        "piped plain output stays tab-separated and untruncated: {}",
        plain.stdout
    );
}

#[test]
fn optional_fixed_columns_fit_or_leave_required_cells_whole() {
    let fitting = render_overflow_fixture("optional-fit");
    assert!(fitting.stdout.contains("required-identifier"));
    assert!(fitting.stdout.contains("first-value"));
    assert!(!fitting.stdout.contains("second-value"));
    assert!(!fitting.stdout.contains("third-value"));
    let notice = fitting
        .stderr
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        notice.contains("columns hidden to fit the terminal: THIRD, SECOND"),
        "{notice}"
    );
    assert!(!notice.contains("wider than the terminal"));

    let overflow = render_overflow_fixture("optional-overflow");
    assert!(overflow.stdout.contains("required-identifier"));
    assert!(!overflow.stdout.contains("first-value"));
    let notice = overflow
        .stderr
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(notice.contains("THIRD, SECOND, FIRST"), "{notice}");
    assert!(notice.contains("wider than the terminal"), "{notice}");
    assert!(notice.contains("--format plain") && notice.contains("--json"));

    for case in ["optional-unbounded", "optional-plain"] {
        let full = render_overflow_fixture(case);
        for value in [
            "required-identifier",
            "first-value",
            "second-value",
            "third-value",
        ] {
            assert!(full.stdout.contains(value), "{case}: {}", full.stdout);
        }
        assert!(!full.stderr.contains("columns hidden"));
    }
}

#[test]
fn enveloped_lists_format_ndjson_streams_one_record_per_row() {
    let workspace = workspace();
    // `routine list` needs a machine identity.
    workspace.run(
        &[
            "init",
            "--non-interactive",
            "--skip-host-prerequisites",
            "--machine-name",
            "ndjson-test-host",
            "--task-prefix",
            "TST",
        ],
        "initialize machine identity",
    );
    // Each list with the `--json` keys that hold its rows.
    let lists: [(&[&str], &[&str]); 11] = [
        (&["routine", "list"], &["routines", "retired", "owner_only"]),
        (&["task", "eligible"], &["tasks"]),
        (&["search", "NDJSON"], &["results"]),
        (&["run", "settlements"], &["settlements"]),
        (&["run", "profiles"], &["profiles"]),
        (&["decision", "list"], &["requests"]),
        (&["experiment", "list"], &["experiments"]),
        (&["agents", "ci-failures"], &["records"]),
        (&["resident", "list"], &["mandates", "seats"]),
        (&["task", "locks", "list"], &["by_task", "by_reservation"]),
        (&["tool", "list", "--role", "agent"], &["tools"]),
    ];
    let check = || {
        for (command, keys) in lists {
            let label = command.join(" ");
            let json = workspace.run(&[command, &["--json"]].concat(), &label);
            let doc: Value = serde_json::from_slice(&json.stdout).expect("valid json document");
            let rows: Vec<&Value> = keys
                .iter()
                .flat_map(|key| doc[*key].as_array().expect("row array"))
                .collect();
            let ndjson = workspace.run(&[command, &["--format", "ndjson"]].concat(), &label);
            let records: Vec<Value> = String::from_utf8(ndjson.stdout)
                .expect("utf-8 stdout")
                .lines()
                .map(|line| serde_json::from_str(line).expect("valid ndjson line"))
                .collect();
            assert_eq!(records.len(), rows.len(), "{label}: {records:?}");
            for (record, row) in records.iter().zip(rows) {
                let keys = |value: &Value| {
                    value
                        .as_object()
                        .map(|object| object.keys().cloned().collect::<Vec<_>>())
                };
                assert_eq!(keys(record), keys(row), "{label}: {record}");
            }
        }
    };

    check();
    workspace.add_tasks(["First NDJSON task", "Second NDJSON task"]);
    check();

    // A note only the dropped document carried still reaches the reader.
    let noted = workspace.run(
        &["search", "qzxv wjkq", "--format", "ndjson"],
        "search note ndjson",
    );
    assert!(noted.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&noted.stderr).contains("note: "),
        "{}",
        String::from_utf8_lossy(&noted.stderr)
    );
}

#[test]
fn notice_list_format_ndjson_streams_records_without_envelope() {
    let workspace = workspace();

    let empty_ndjson = workspace.run(
        &["notice", "list", "--format", "ndjson"],
        "empty notice list ndjson",
    );
    assert!(
        String::from_utf8_lossy(&empty_ndjson.stdout)
            .trim()
            .is_empty(),
        "empty notice list must emit 0 ndjson lines: {}",
        String::from_utf8_lossy(&empty_ndjson.stdout)
    );

    workspace.run_as_operator(
        &[
            "notice",
            "post",
            "--kind",
            "info",
            "--scope",
            "workspace",
            "--title",
            "First NDJSON notice",
            "--json",
        ],
        "post first notice",
    );
    workspace.run_as_operator(
        &[
            "notice",
            "post",
            "--kind",
            "warn",
            "--scope",
            "workspace",
            "--title",
            "Second NDJSON notice",
            "--json",
        ],
        "post second notice",
    );

    let ndjson = workspace.run(
        &["notice", "list", "--format", "ndjson"],
        "notice list ndjson",
    );
    let stdout = String::from_utf8(ndjson.stdout).expect("utf-8 stdout");
    let records: Vec<Value> = stdout
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).expect("valid notice ndjson line"))
        .collect();
    assert_eq!(records.len(), 2, "one ndjson record per notice: {stdout}");
    for record in &records {
        assert!(
            record.get("notices").is_none() && record.get("id").is_some(),
            "ndjson must emit notice records, not the envelope: {record}"
        );
    }

    let json = workspace.run(&["notice", "list", "--json"], "notice list json");
    let doc: Value = serde_json::from_slice(&json.stdout).expect("valid notice json");
    assert_eq!(doc["notices"].as_array().map(Vec::len), Some(2), "{doc}");
    assert!(doc["degraded"].is_array(), "{doc}");
    let limited = workspace.run(
        &["notice", "list", "--limit", "1", "--format", "ndjson"],
        "limited notice list ndjson",
    );
    let limited_records: Vec<Value> = String::from_utf8_lossy(&limited.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).expect("valid ndjson"))
        .collect();
    assert_eq!(limited_records, records[..1]);
    assert!(String::from_utf8_lossy(&limited.stderr).contains("notices truncated"));
    assert!(String::from_utf8_lossy(&limited.stderr).contains("showing 1 of 2"));
    assert!(String::from_utf8_lossy(&limited.stderr).contains("--limit"));
    let limited_json = workspace.run(
        &["notice", "list", "--limit", "1", "--json"],
        "limited notice list json",
    );
    let limited_doc: Value = serde_json::from_slice(&limited_json.stdout).expect("valid json");
    assert_eq!(limited_doc["total"], 2);
    assert_eq!(limited_doc["truncated"], true);
    let exact = workspace.run(
        &[
            "notice", "list", "--kind", "info", "--limit", "1", "--format", "ndjson",
        ],
        "exact notice list ndjson",
    );
    assert_eq!(String::from_utf8_lossy(&exact.stdout).lines().count(), 1);
    assert!(!String::from_utf8_lossy(&exact.stderr).contains("truncated"));
    let exact_json = workspace.run(
        &["notice", "list", "--kind", "info", "--limit", "1", "--json"],
        "exact notice list json",
    );
    let exact_doc: Value = serde_json::from_slice(&exact_json.stdout).expect("valid json");
    assert_eq!(exact_doc["total"], 1);
    assert_eq!(exact_doc["truncated"], false);
}

#[cfg(unix)]
#[test]
fn notice_list_ndjson_reports_unreadable_federated_owner() {
    use std::os::unix::fs::PermissionsExt;

    let workspace = unenclosed_workspace();
    workspace.run(
        &[
            "init",
            "--non-interactive",
            "--skip-host-prerequisites",
            "--machine-name",
            "notice-test-host",
            "--task-prefix",
            "TST",
        ],
        "initialize machine identity",
    );
    workspace.run_as_operator(
        &[
            "notice",
            "post",
            "--kind",
            "info",
            "--scope",
            "workspace",
            "--title",
            "Readable owner notice",
            "--json",
        ],
        "post local notice",
    );
    std::fs::write(
        workspace.home.join(".orbit/hosts.toml"),
        "schema_version = 1\n\n[[hosts]]\nname = \"remote\"\nmachine_id = \"hm_remote\"\nssh = \"orbit-missing-host\"\ntask_prefix = \"RM\"\n",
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
    let mut command = assert_cmd::cargo::cargo_bin_cmd!("orbit");
    orbit_common::test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    let output = command
        .current_dir(&workspace.home)
        .env("HOME", &workspace.home)
        .env("USERPROFILE", &workspace.home)
        .env("PATH", path)
        .args(["notice", "list", "--format", "ndjson"])
        .output()
        .expect("run federated notice list");
    let stdout = String::from_utf8(output.stdout).expect("UTF-8 stdout");
    let stderr = String::from_utf8(output.stderr).expect("UTF-8 stderr");
    assert!(output.status.success(), "{stdout}\n{stderr}");
    let records: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).expect("valid notice NDJSON record"))
        .collect();
    assert_eq!(records.len(), 1, "{stdout}");
    assert_eq!(records[0]["title"], "Readable owner notice");
    assert!(records[0]["id"].is_string() && records[0].get("notices").is_none());
    assert!(
        stderr.contains("not read: orbit-missing-host (hm_remote)"),
        "{stderr}"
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
    workspace.run(
        &[
            "init",
            "--non-interactive",
            "--skip-host-prerequisites",
            "--machine-name",
            "notice-max-limit-host",
            "--task-prefix",
            "TST",
        ],
        "initialize machine identity",
    );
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
        for index in 0..NOTICE_LIST_MAX_LIMIT {
            let posted = post_notice(
                &runtime,
                &caller,
                NoticePostRequest {
                    kind: NoticeKind::Info,
                    title: format!("Closed notice {index:03}"),
                    body: None,
                    scope: None,
                    dedupe_key: Some(format!("max-limit-closed-{index:03}")),
                    linked_task: None,
                    close_on_linked_done: Some(false),
                    evidence: Vec::new(),
                    hosts: Vec::new(),
                    expires_in_hours: None,
                    expires_at: None,
                },
            )
            .expect("seed closed notice");
            close_notice(
                &runtime,
                &caller,
                NoticeSelector::Id(posted.notice.id),
                "resolved in fixture",
            )
            .expect("close seeded notice");
        }
        post_notice(
            &runtime,
            &caller,
            NoticePostRequest {
                kind: NoticeKind::Warn,
                title: "Open warn notice".into(),
                body: None,
                scope: None,
                dedupe_key: Some("max-limit-open-warn".into()),
                linked_task: None,
                close_on_linked_done: Some(false),
                evidence: Vec::new(),
                hosts: Vec::new(),
                expires_in_hours: None,
                expires_at: None,
            },
        )
        .expect("seed open warn notice");
    }

    let limit = NOTICE_LIST_MAX_LIMIT.to_string();
    let total_expected = NOTICE_LIST_MAX_LIMIT + 1;
    let assert_max_limit_stderr = |stderr: &str, mode: &str| {
        assert!(
            stderr.contains("notices truncated")
                && stderr.contains(&format!(
                    "showing {NOTICE_LIST_MAX_LIMIT} of {total_expected}"
                )),
            "{mode} must report truncation and count on stderr: {stderr}"
        );
        assert!(
            !stderr.contains("--limit"),
            "{mode} at max limit must not suggest raising --limit: {stderr}"
        );
        for flag in [
            "--status",
            "--kind",
            "--scope",
            "--link",
            "--author-class",
            "--host",
        ] {
            assert!(
                stderr.contains(flag),
                "{mode} stderr must suggest usable filter {flag}: {stderr}"
            );
        }
    };

    let table = workspace.run(
        &[
            "notice", "list", "--status", "all", "--limit", &limit, "--format", "table",
        ],
        "max-limit notice list table",
    );
    let table_stdout = String::from_utf8_lossy(&table.stdout);
    assert_eq!(
        table_stdout.lines().count(),
        NOTICE_LIST_MAX_LIMIT + 1,
        "table must render header plus {NOTICE_LIST_MAX_LIMIT} rows"
    );
    assert_max_limit_stderr(&String::from_utf8_lossy(&table.stderr), "table");

    let plain = workspace.run(
        &[
            "notice", "list", "--status", "all", "--limit", &limit, "--format", "plain",
        ],
        "max-limit notice list plain",
    );
    assert_eq!(
        String::from_utf8_lossy(&plain.stdout).lines().count(),
        NOTICE_LIST_MAX_LIMIT
    );
    assert_max_limit_stderr(&String::from_utf8_lossy(&plain.stderr), "plain");

    let ndjson = workspace.run(
        &[
            "notice", "list", "--status", "all", "--limit", &limit, "--format", "ndjson",
        ],
        "max-limit notice list ndjson",
    );
    let ndjson_records: Vec<Value> = String::from_utf8_lossy(&ndjson.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).expect("valid ndjson record"))
        .collect();
    assert_eq!(ndjson_records.len(), NOTICE_LIST_MAX_LIMIT);
    assert_max_limit_stderr(&String::from_utf8_lossy(&ndjson.stderr), "ndjson");

    let json = workspace.run(
        &[
            "notice", "list", "--status", "all", "--limit", &limit, "--json",
        ],
        "max-limit notice list json",
    );
    let doc: Value = serde_json::from_slice(&json.stdout).expect("valid json");
    assert_eq!(
        doc["notices"].as_array().map(Vec::len),
        Some(NOTICE_LIST_MAX_LIMIT)
    );
    assert_eq!(doc["total"], total_expected);
    assert_eq!(doc["truncated"], true);
    assert_max_limit_stderr(&String::from_utf8_lossy(&json.stderr), "json");

    let over_limit = workspace.run_raw(&[
        "notice",
        "list",
        "--status",
        "all",
        "--limit",
        &(NOTICE_LIST_MAX_LIMIT + 1).to_string(),
        "--json",
    ]);
    assert!(!over_limit.status.success(), "limit above max must fail");
    assert!(
        String::from_utf8_lossy(&over_limit.stderr)
            .contains(&format!("between 1 and {NOTICE_LIST_MAX_LIMIT}"))
    );

    let filtered = workspace.run(
        &[
            "notice", "list", "--status", "all", "--kind", "warn", "--limit", &limit, "--json",
        ],
        "filtered follow-up notice list",
    );
    let filtered_doc: Value =
        serde_json::from_slice(&filtered.stdout).expect("valid filtered json");
    assert_eq!(filtered_doc["total"], 1);
    assert_eq!(filtered_doc["truncated"], false);
    assert_eq!(filtered_doc["notices"][0]["title"], "Open warn notice");

    #[cfg(unix)]
    {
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
        let mut command = assert_cmd::cargo::cargo_bin_cmd!("orbit");
        orbit_common::test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        let federated = command
            .current_dir(&workspace.home)
            .env("HOME", &workspace.home)
            .env("USERPROFILE", &workspace.home)
            .env("PATH", path)
            .args([
                "notice", "list", "--status", "all", "--limit", &limit, "--format", "ndjson",
            ])
            .output()
            .expect("run federated max-limit notice list");
        let fed_stdout = String::from_utf8(federated.stdout).expect("UTF-8 stdout");
        let fed_stderr = String::from_utf8(federated.stderr).expect("UTF-8 stderr");
        assert!(federated.status.success(), "{fed_stdout}\n{fed_stderr}");
        assert_eq!(fed_stdout.lines().count(), NOTICE_LIST_MAX_LIMIT);
        assert!(
            fed_stderr.contains("not read: orbit-missing-host (hm_remote)"),
            "{fed_stderr}"
        );
        assert!(
            fed_stderr.contains(&format!(
                "notices truncated (showing {NOTICE_LIST_MAX_LIMIT}, max {NOTICE_LIST_MAX_LIMIT})"
            )),
            "degraded federated max-limit must report truncation without total: {fed_stderr}"
        );
        assert!(
            !fed_stderr.contains("--limit"),
            "degraded federated max-limit must not suggest --limit: {fed_stderr}"
        );
    }
}

#[test]
fn config_show_handles_dotted_crews_and_empty_policy_workspace_execution_warning() {
    let workspace = workspace();

    workspace.run(
        &[
            "config",
            "set",
            "--global",
            "execution.codex.approval_policy",
            "never",
        ],
        "set global execution policy",
    );

    let ws_config = workspace.work.join(".orbit/config.toml");

    // Empty / comment-only / table-only policy-setting workspace configs have no
    // Workspace-sourced effective entries yet still block global execution.* inheritance.
    for (label, content) in [
        ("empty", ""),
        ("comment-only", "# policy workspace file\n"),
        ("empty-execution-table", "[execution]\n"),
        ("review-skip-tags-table", "[workflow.review_skip_tags]\n"),
    ] {
        std::fs::write(&ws_config, content).expect("write workspace config");
        let shown = workspace.run(&["config", "show"], label);
        let text = String::from_utf8(shown.stdout).expect("utf-8 config show");
        let banner = "⚠ security keys (execution.*) do not inherit from global once a \
                      workspace file exists";
        assert!(
            text.contains(banner),
            "{label}: missing top-level banner:\n{text}"
        );
        let exec_heading = text
            .lines()
            .find(|line| line.starts_with("Execution"))
            .expect("Execution heading");
        assert!(
            exec_heading.contains("⚠ workspace file present: global execution values are ignored"),
            "{label}: missing Execution heading warning:\n{exec_heading}"
        );
    }

    // A `[plugin_enablement]`-only workspace file is not a policy layer.
    std::fs::write(&ws_config, "[plugin_enablement]\n").expect("write plugin_enablement only");
    let non_policy = workspace.run(&["config", "show"], "plugin_enablement only");
    let non_policy_text = String::from_utf8(non_policy.stdout).expect("utf-8 config show");
    assert!(
        !non_policy_text.contains("⚠ security keys (execution.*)"),
        "plugin_enablement-only file should not show banner:\n{non_policy_text}"
    );
    let non_policy_exec = non_policy_text
        .lines()
        .find(|line| line.starts_with("Execution"))
        .expect("Execution heading");
    assert!(
        !non_policy_exec.contains("⚠ workspace file present"),
        "plugin_enablement-only file should not show Execution heading warning:\n{non_policy_exec}"
    );

    // Dotted crew names keep their full name and columns without colliding on
    // the prefix before `.`.
    std::fs::write(
        &ws_config,
        concat!(
            "[workflow]\n",
            "default_crew = \"gpt-5.4\"\n\n",
            "[crews.\"gpt-5.3\"]\n",
            "provider = \"codex\"\n",
            "model = \"gpt-5.3\"\n\n",
            "[crews.\"gpt-5.4\"]\n",
            "provider = \"claude\"\n",
            "model = \"gpt-5.4\"\n",
        ),
    )
    .expect("write dotted crews config");

    let crews_shown = workspace.run(&["config", "show"], "dotted crews config show");
    let crews_text = String::from_utf8(crews_shown.stdout).expect("utf-8 config show");
    let line_53 = crews_text
        .lines()
        .find(|line| line.trim_start().starts_with("gpt-5.3 "))
        .unwrap_or_else(|| panic!("missing gpt-5.3 crew row:\n{crews_text}"));
    assert!(
        line_53.contains("codex") && line_53.contains("gpt-5.3"),
        "gpt-5.3 lost its fields: {line_53}"
    );
    let line_54 = crews_text
        .lines()
        .find(|line| line.trim_start().starts_with("gpt-5.4 "))
        .unwrap_or_else(|| panic!("missing gpt-5.4 crew row:\n{crews_text}"));
    assert!(
        line_54.contains("claude")
            && line_54.contains("gpt-5.4")
            && line_54.contains("workflow.default_crew"),
        "gpt-5.4 lost its fields or annotation: {line_54}"
    );
    assert!(
        !crews_text
            .lines()
            .any(|line| line.trim_start().starts_with("gpt-5 ")),
        "dotted crews must not collapse into gpt-5:\n{crews_text}"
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

    let plain = workspace.run_as_operator(
        &[
            "attention",
            "--kind",
            "friction_untriaged",
            "--format",
            "plain",
            "--header",
        ],
        "attention friction plain",
    );
    let plain_stdout = String::from_utf8(plain.stdout).expect("utf-8 stdout");
    let lines: Vec<&str> = plain_stdout.lines().collect();
    assert_eq!(lines.len(), 3, "{plain_stdout}");
    let headers: Vec<&str> = lines[1].split('\t').collect();
    let fields: Vec<&str> = lines[2].split('\t').collect();
    let ref_idx = headers
        .iter()
        .position(|h| *h == "REF")
        .expect("REF header");
    assert_eq!(fields[ref_idx], friction_id, "{plain_stdout}");

    let terminal = run_cli_on_terminal_at_width_as_operator(
        &workspace,
        &["attention", "--kind", "friction_untriaged"],
        "120",
    );
    let term_stdout = String::from_utf8(terminal.stdout).expect("utf-8 terminal stdout");
    assert!(
        term_stdout.contains(&format!("({friction_id})")),
        "terminal attention must render ({friction_id}):\n{term_stdout}"
    );

    // Also verify the full priority order across task_id, notice_id, friction_id,
    // run_id, claim_id, and routine through the attention output boundary.
    let logs =
        tempfile::tempdir_in(orbit_common::test_env::canonical_temp_dir()).expect("child logs");
    let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
    command
        .args([
            "--exact",
            "table_rendering::render_attention_ref_priority_child",
            "--nocapture",
        ])
        .env("ORBIT_ATTENTION_REF_CHILD", "1");
    let output = orbit_common::test_env::run_child_test(
        &mut command,
        "table_rendering::render_attention_ref_priority_child",
        logs.path(),
    );
    orbit_common::test_env::assert_child_test_passed(
        "table_rendering::render_attention_ref_priority_child",
        output.status,
        &output.stdout,
        &output.stderr,
    );
    let child_stdout = String::from_utf8(output.stdout).expect("utf-8 child stdout");
    let body = child_stdout
        .split_once("BEGIN_ATTENTION_REF\n")
        .expect("start marker")
        .1
        .split_once("END_ATTENTION_REF")
        .expect("end marker")
        .0;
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
    use crate::output::common::render;
    use crate::output::sink::{FormatArg, OutputSink, SinkEnv};
    use std::io::Write as _;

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
        serde_json::json!({
            "severity": "medium",
            "kind": "run_failed",
            "workspace": {"name": "ws"},
            "refs": refs,
            "age_seconds": 3600,
            "reason": "sample",
            "next": {"command": ""}
        })
    };
    let envelope = serde_json::json!({
        "message": "6 items need attention",
        "items": [
            item(serde_json::json!({"task_id": "ORB-1", "notice_id": "NTC-9", "run_id": "jrun-9"})),
            item(serde_json::json!({"notice_id": "NTC-1", "friction_id": "FR-9"})),
            item(serde_json::json!({"friction_id": "FR-1", "run_id": "jrun-9"})),
            item(serde_json::json!({"run_id": "jrun-1", "claim_id": "CLM-9", "routine": "other"})),
            item(serde_json::json!({"claim_id": "CLM-1", "routine": "other"})),
            item(serde_json::json!({
                "routine": "nightly-sweep", "run_id": null, "seat": "seat-name"
            })),
        ],
        "counts": {"returned": 6},
        "cursor": {"next": "atc1.x"},
        "degraded": []
    });
    let output = crate::output::attention::envelope_output(envelope).expect("envelope");
    writeln!(std::io::stdout(), "BEGIN_ATTENTION_REF").expect("start marker");
    render::emit(output, &sink, &mut || {}).expect("emit");
    writeln!(std::io::stdout(), "END_ATTENTION_REF").expect("end marker");
}

#[cfg(unix)]
#[test]
fn critical_priority_renders_with_error_styling_in_terminal_tables_and_show() {
    let workspace = workspace();
    let id = workspace.add_task("Critical priority styling check");
    workspace.run(
        &["task", "update", &id, "--priority", "critical", "--json"],
        "set critical priority",
    );
    workspace.run_as_operator(
        &["task", "update", &id, "--approve", "--json"],
        "approve task to backlog",
    );

    let list_table = run_on_terminal(&workspace, &["task", "list", "--format", "table"]);
    let list_stdout = String::from_utf8(list_table.stdout).expect("utf-8 list stdout");
    assert!(
        list_stdout.contains("\x1b[91mcritical"),
        "task list must render critical priority with error styling:\n{list_stdout:?}"
    );

    let eligible_table = run_on_terminal(&workspace, &["task", "eligible", "--format", "table"]);
    let eligible_stdout = String::from_utf8(eligible_table.stdout).expect("utf-8 eligible stdout");
    assert!(
        eligible_stdout.contains("\x1b[91mcritical"),
        "task eligible must render critical priority with error styling:\n{eligible_stdout:?}"
    );

    let show_table = run_on_terminal(&workspace, &["task", "show", &id, "--format", "table"]);
    let show_stdout = String::from_utf8(show_table.stdout).expect("utf-8 show stdout");
    assert!(
        show_stdout.contains("\x1b[31mcritical"),
        "task show must render critical priority with error styling:\n{show_stdout:?}"
    );
}

fn render_overflow_fixture(case: &str) -> OverflowFixture {
    use orbit_common::test_env;
    let logs = tempfile::tempdir_in(test_env::canonical_temp_dir()).expect("child logs");
    let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
    command
        .args([
            "--exact",
            "table_rendering::render_overflow_child",
            "--nocapture",
        ])
        .env("ORBIT_TABLE_OVERFLOW_CASE", case);
    let output = test_env::run_child_test(
        &mut command,
        "table_rendering::render_overflow_child",
        logs.path(),
    );
    test_env::assert_child_test_passed(
        "table_rendering::render_overflow_child",
        output.status,
        &output.stdout,
        &output.stderr,
    );
    let stdout = String::from_utf8(output.stdout).expect("utf-8 child stdout");
    let body = stdout
        .split_once("BEGIN_TABLE\n")
        .expect("start marker")
        .1
        .split_once("END_TABLE")
        .expect("end marker")
        .0
        .to_string();
    OverflowFixture {
        stdout: body,
        stderr: String::from_utf8(output.stderr).expect("utf-8 child stderr"),
    }
}

#[test]
fn render_overflow_child() {
    use crate::output::common::render;
    use crate::output::payload::{Block, Payload};
    use crate::output::sink::{FormatArg, OutputSink, SinkEnv};
    use crate::output::table::{Column, Table};
    use std::io::Write as _;
    let Ok(case) = std::env::var("ORBIT_TABLE_OVERFLOW_CASE") else {
        return;
    };
    // History-shaped: every column fixed, so the fitter can neither shrink
    // nor drop its way to the sink width.
    let mut history = Table::new(vec![
        Column::new("RUN_ID").fixed(),
        Column::new("JOB_ID").fixed(),
        Column::new("TASK").fixed(),
        Column::new("STARTED_AT").fixed(),
        Column::new("FINISHED_AT").fixed(),
        Column::new("DURATION").fixed(),
    ]);
    history.add_row(vec![
        comfy_table::Cell::new("jrun-20261031-0843-c3"),
        comfy_table::Cell::new("task_pr_pipeline"),
        comfy_table::Cell::new("ORB-20463"),
        comfy_table::Cell::new("2026-10-31T08:43:04Z"),
        comfy_table::Cell::new("2026-10-31T08:44:46Z"),
        comfy_table::Cell::new("1m 42s"),
    ]);
    // Task-list-shaped: one flexible column that must be dropped at a narrow
    // width, so the existing "columns hidden" notice still fires by name.
    let mut flexible = Table::new(vec![
        Column::new("ID").fixed(),
        Column::new("TITLE"),
        Column::new("STATUS").fixed(),
    ]);
    flexible.add_row(vec![
        comfy_table::Cell::new("ORB-1"),
        comfy_table::Cell::new("a title far longer than any narrow terminal line should ever hold"),
        comfy_table::Cell::new("proposed"),
    ]);
    let mut optional = Table::new(vec![
        Column::new("ID").fixed(),
        Column::new("FIRST").fixed().optional(),
        Column::new("SECOND").fixed().optional(),
        Column::new("THIRD").fixed().optional(),
    ]);
    optional.add_row(vec![
        "required-identifier",
        "first-value",
        "second-value",
        "third-value",
    ]);
    let doc = serde_json::json!([]);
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
