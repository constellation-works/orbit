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
use orbit_common::test_env;
use orbit_types::task::TaskStatus;
use serde_json::{Value, json};
use std::io::Write as _;
use std::process::Output;

use crate::output::common::render;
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
        .chain([("doctor", "20")])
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
        let stdout = operator_terminal(&workspace, attention, width).replace("\r\n", "\n");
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
        let stdout = terminal(&workspace, &line, "120").0.replace("\r\n", "\n");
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
        ("agents ci-failures", &["records"]),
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
            post_notice(&runtime, &caller, request).expect("seed notice")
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
