//! Regression for diagnostic prose overflowing a real terminal.

use super::table_rendering::run_cli_on_terminal_at_width;
use crate::task_workspace::{PAST_TIMESTAMP, TaskSeed, TestWorkspace};

/// `orbit.common.fs.file_lock` warns only when a file lock wait or hold crosses
/// its threshold, which runner I/O stalls can trigger in one child and not its
/// sibling. These cases compare child stderr byte for byte, so that target is
/// silenced for their children. Every other warning stays enabled, as in a
/// normal CLI run.
const CHILD_LOG_FILTER: &str = "warn,orbit.common.fs.file_lock=off";

/// Formatted form of [`PAST_TIMESTAMP`] from `short_utc` (always cross-year).
const PAST_SHORT_UTC: &str = "2020-03-04 05:06";

/// Formats `raw` (RFC 3339 UTC) using the same rules as CLI `short_utc_str_at`.
fn short_utc_str_at(raw: &str, now: chrono::DateTime<chrono::Utc>) -> String {
    use chrono::Datelike;
    let at = chrono::DateTime::parse_from_rfc3339(raw)
        .expect("RFC 3339 timestamp")
        .with_timezone(&chrono::Utc);
    if at.date_naive() == now.date_naive() {
        at.format("%H:%M").to_string()
    } else if at.year() == now.year() {
        at.format("%m-%d %H:%M").to_string()
    } else {
        at.format("%Y-%m-%d %H:%M").to_string()
    }
}

/// Checks that `routine show`'s dynamic `Next due:` line shows one of `dues`
/// formatted at either endpoint of `[before, after]`, then replaces only that
/// timestamp value with `<NEXT_DUE>` so the rest of the output stays compared
/// byte for byte across UTC midnight. `dues` are the `next_due` values of the
/// `--json` reads taken around the render. An empty `dues` means no routine
/// `next_due`, so the text is returned unchanged.
fn check_and_mark_routine_next_due(
    text: &str,
    dues: &[String],
    before: chrono::DateTime<chrono::Utc>,
    after: chrono::DateTime<chrono::Utc>,
    context: &str,
) -> String {
    if dues.is_empty() {
        return text.to_owned();
    }
    let expected: Vec<String> = dues
        .iter()
        .flat_map(|raw| [short_utc_str_at(raw, before), short_utc_str_at(raw, after)])
        .collect();
    let mut found = false;
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let (stripped, nl) = match line.strip_suffix('\n') {
            Some(rest) => (rest, "\n"),
            None => (line, ""),
        };
        if let Some(value) = stripped.strip_prefix("Next due: ") {
            assert!(
                expected.iter().any(|candidate| candidate == value),
                "{context}: Next due {value:?} not in {expected:?}"
            );
            found = true;
            out.push_str(&format!("Next due: <NEXT_DUE>{nl}"));
        } else {
            out.push_str(line);
        }
    }
    assert!(found, "{context}: missing `Next due:` line:\n{text}");
    out
}

/// Checks a routine's `--json` text: its `next_due` must be one of `dues`, and
/// it is rewritten to `dues[0]`, the value of the first read, so the rest of the
/// document still compares byte for byte. An empty `dues` leaves it unchanged.
fn normalize_json_next_due(text: &str, dues: &[String], context: &str) -> String {
    if dues.is_empty() {
        return text.to_owned();
    }
    let doc: serde_json::Value = serde_json::from_str(text)
        .unwrap_or_else(|err| panic!("{context}: not JSON ({err}):\n{text}"));
    let Some(due) = doc["next_due"].as_str() else {
        return text.to_owned();
    };
    assert!(
        dues.iter().any(|candidate| candidate == due),
        "{context}: next_due {due:?} not in {dues:?}"
    );
    text.replace(&format!("\"{due}\""), &format!("\"{}\"", dues[0]))
}

/// A fixture whose children run with [`CHILD_LOG_FILTER`], piped and PTY alike.
fn diagnostic_workspace(name: &str) -> TestWorkspace {
    TestWorkspace::new(name, TaskSeed::new("")).with_child_log_filter(CHILD_LOG_FILTER)
}

/// `run readiness` samples live host CPU, I/O, memory and disk pressure, and
/// the throttle those samples close lowers its free slots. With the throttle
/// off, no live pressure sample reaches the snapshot, so two invocations do not
/// differ with the host load between them.
fn pin_readiness_to_fixture(workspace: &TestWorkspace) {
    workspace.run(
        &[
            "config",
            "set",
            "workflow.resource_throttle.enabled",
            "false",
            "--global",
        ],
        "disable the live resource throttle",
    );
}

#[test]
fn task_description_keeps_fitting_tokens_and_wide_graphemes() {
    use unicode_width::UnicodeWidthStr;

    let workspace = diagnostic_workspace("task-description-tokens");
    let ansi = regex::Regex::new(r"\x1b\[[0-9;]*m").unwrap();
    for (description, width) in [
        ("https://example.com/releases/abcdefghijklnmopqrstuv", "60"),
        ("日本語", "14"),
    ] {
        let mut seed = workspace.task_seed("Token wrapping");
        seed.description = description.into();
        let seeded = workspace.seed_tasks(&[seed]).remove(0);
        let id = seeded["id"].as_str().unwrap();
        workspace.pin_task_timestamps(id, PAST_TIMESTAMP);
        let show = ["task", "show", id];
        let piped = workspace.run(&show, "piped task");
        let piped_text = String::from_utf8_lossy(&piped.stdout);
        assert!(
            piped_text.contains(&format!("Created: {PAST_SHORT_UTC}"))
                && piped_text.contains(&format!("Updated: {PAST_SHORT_UTC}")),
            "task description fixture timestamps must be pinned to a past year:\n{piped_text}"
        );
        let json = workspace.run(&["task", "show", id, "--json"], "JSON task");
        let terminal = run_cli_on_terminal_at_width(&workspace, &show, width);
        let text = String::from_utf8(terminal.stdout)
            .unwrap()
            .replace("\r\n", "\n");
        let text = ansi.replace_all(&text, "");
        let lines: Vec<_> = text.lines().collect();
        let start = lines
            .iter()
            .position(|line| line.starts_with("Description:"))
            .unwrap();
        assert!(
            lines[start..].iter().any(|line| line.contains(description)),
            "description split: {text}"
        );
        assert!(lines[start].width() <= width.parse::<usize>().unwrap());
        assert!(lines[start + 1].width() <= width.parse::<usize>().unwrap());
        let plain = run_cli_on_terminal_at_width(
            &workspace,
            &["task", "show", id, "--format", "plain"],
            width,
        );
        assert_eq!(
            String::from_utf8(plain.stdout)
                .unwrap()
                .replace("\r\n", "\n")
                .as_bytes(),
            piped.stdout
        );
        let terminal_json =
            run_cli_on_terminal_at_width(&workspace, &["task", "show", id, "--json"], width);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&terminal_json.stdout).unwrap(),
            serde_json::from_slice::<serde_json::Value>(&json.stdout).unwrap()
        );
    }
}

/// Every word of `piped` appears in `wrapped`, in order. Only a word too long
/// for its line, such as a deep temporary path, may be split across lines.
fn assert_words_preserved(wrapped: &str, piped: &str, limit: usize, command: &str) {
    use unicode_width::UnicodeWidthStr;

    let mut pieces = wrapped.lines().flat_map(|line| {
        let indent = line.width() - line.trim_start().width();
        line.split_whitespace().map(move |piece| (indent, piece))
    });
    for word in piped.split_whitespace() {
        let mut shown = String::new();
        while shown.len() < word.len() {
            let (indent, piece) = pieces
                .next()
                .unwrap_or_else(|| panic!("{command} at {limit} columns dropped {word:?}"));
            assert!(
                shown.is_empty() || indent + word.width() > limit,
                "{command} at {limit} columns split {word:?}, which fits a line"
            );
            shown.push_str(piece);
        }
        assert_eq!(
            shown, word,
            "{command} at {limit} columns must preserve every word"
        );
    }
    assert_eq!(
        pieces.next(),
        None,
        "{command} at {limit} columns added words"
    );
}

/// Routine and auto-task details wrap their prose on a terminal. Pipes,
/// `--format plain` and `--json` retain their unwrapped output.
#[test]
fn routine_and_auto_task_show_prose_wrap_on_terminals_and_preserve_other_modes() {
    use std::fs;
    use unicode_width::UnicodeWidthStr;

    let workspace = diagnostic_workspace("routine-auto-task-show-prose");
    let description = concat!(
        "Routine descriptions wrap at the terminal width and keep each continuation ",
        "aligned beneath the value after its label. ",
    )
    .repeat(4);
    workspace.run(
        &[
            "init",
            "--non-interactive",
            "--machine-name",
            "prose-test-host",
            "--task-prefix",
            "PT",
        ],
        "initialize host root for routine show",
    );
    let routines = workspace.work.join(".orbit/routines");
    fs::create_dir_all(&routines).expect("create workspace routines directory");
    fs::write(
        routines.join("prose-wrap.yaml"),
        format!(
            "schemaVersion: 1\nname: prose-wrap\ndescription: {description:?}\nenabled: false\ntrigger:\n  cron: '0 4 * * *'\ntarget: job:store_gc_pipeline\n"
        ),
    )
    .expect("write routine fixture");

    let ansi = regex::Regex::new(r"\x1b\[[0-9;]*m").unwrap();
    for args in [
        ["routine", "show", "prose-wrap"],
        ["auto-task", "show", "code-review"],
    ] {
        let json_args = [args.as_slice(), &["--json"][..]].concat();
        let plain_args = [args.as_slice(), &["--format", "plain"][..]].concat();
        let context = |label: &str| format!("{} {label}", args.join(" "));

        // Every render below falls between two `--json` reads. A cron slot can pass
        // in that span, so a routine's `Next due:` may show the slot from either read.
        let window_start = chrono::Utc::now();
        let json = workspace.run(&json_args, "JSON detail");
        let piped = workspace.run(&args, "piped detail");
        let plain = workspace.run(&plain_args, "plain detail");
        let terminals: Vec<_> = ["60", "80", "120"]
            .into_iter()
            .map(|width| {
                (
                    width,
                    run_cli_on_terminal_at_width(&workspace, &args, width),
                    run_cli_on_terminal_at_width(&workspace, &plain_args, width),
                    run_cli_on_terminal_at_width(&workspace, &json_args, width),
                )
            })
            .collect();
        let json_after = workspace.run(&json_args, "JSON detail after");
        let window_end = chrono::Utc::now();

        let dues: Vec<String> = if args[0] == "routine" {
            let due_of = |out: &std::process::Output| -> Option<String> {
                let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
                doc["next_due"].as_str().map(str::to_owned)
            };
            let mut dues: Vec<String> = [due_of(&json), due_of(&json_after)]
                .into_iter()
                .flatten()
                .collect();
            dues.dedup();
            dues
        } else {
            Vec::new()
        };

        let piped_checked = check_and_mark_routine_next_due(
            &String::from_utf8_lossy(&piped.stdout),
            &dues,
            window_start,
            window_end,
            &context("piped"),
        );
        let plain_checked = check_and_mark_routine_next_due(
            &String::from_utf8_lossy(&plain.stdout),
            &dues,
            window_start,
            window_end,
            &context("plain"),
        );
        assert_eq!(
            plain_checked,
            piped_checked,
            "{} plain stdout",
            args.join(" ")
        );
        assert_eq!(
            plain.stderr,
            piped.stderr,
            "{} plain stderr",
            args.join(" ")
        );

        for (width, terminal, terminal_plain, terminal_json) in terminals {
            let raw = String::from_utf8(terminal.stdout).expect("terminal output is UTF-8");
            let output = ansi.replace_all(&raw, "").replace("\r\n", "\n");
            let limit = width.parse::<usize>().expect("terminal width");
            let lines: Vec<_> = output.lines().collect();
            for line in &lines {
                assert!(
                    line.width() <= limit,
                    "{} at {width} columns overflows: {line:?}",
                    args.join(" ")
                );
            }

            let output_checked = check_and_mark_routine_next_due(
                &output,
                &dues,
                window_start,
                window_end,
                &context(&format!("terminal at {width}")),
            );
            assert_words_preserved(&output_checked, &piped_checked, limit, &args.join(" "));

            if args[0] == "routine" {
                let start = lines
                    .iter()
                    .position(|line| line.starts_with("Description: "))
                    .expect("routine description line");
                assert!(
                    lines[start + 1].starts_with(&" ".repeat("Description: ".len())),
                    "routine description continuation at {width}: {:?}",
                    lines[start + 1]
                );
            } else if limit <= 80 {
                let start = lines
                    .iter()
                    .position(|line| line.starts_with("  Steady whole-tree code review"))
                    .expect("auto-task description line");
                assert!(
                    lines[start + 1].starts_with("  "),
                    "auto-task description continuation at {width}: {:?}",
                    lines[start + 1]
                );
                if limit == 60 {
                    let skip_label = "  skip_if_unchanged: ";
                    let skip = lines
                        .iter()
                        .position(|line| line.starts_with(skip_label))
                        .expect("skip_if_unchanged line");
                    assert!(
                        lines[skip + 1].starts_with(&" ".repeat(skip_label.len())),
                        "skip_if_unchanged continuation at {width}: {:?}",
                        lines[skip + 1]
                    );
                }
            }

            let tp_text = String::from_utf8(terminal_plain.stdout)
                .expect("plain terminal output is UTF-8")
                .replace("\r\n", "\n");
            let tp_checked = check_and_mark_routine_next_due(
                &tp_text,
                &dues,
                window_start,
                window_end,
                &context(&format!("terminal plain at {width}")),
            );
            assert_eq!(tp_checked, piped_checked);
            assert_eq!(terminal_plain.stderr, piped.stderr);

            let terminal_json_text = String::from_utf8(terminal_json.stdout)
                .expect("JSON terminal output is UTF-8")
                .replace("\r\n", "\n");
            let terminal_json_checked = normalize_json_next_due(
                &terminal_json_text,
                &dues,
                &context(&format!("terminal JSON at {width}")),
            );
            assert_eq!(terminal_json_checked.as_bytes(), json.stdout.as_slice());
            assert_eq!(terminal_json.stderr, json.stderr);
        }
    }
}

/// The `Next due:` check takes either `--json` read around the renders, so a slot
/// that passes between them is accepted. Fixed instants keep this clock-free.
#[test]
fn routine_next_due_accepts_either_read_around_a_slot_crossing() {
    let at = |raw: &str| {
        chrono::DateTime::parse_from_rfc3339(raw)
            .expect("RFC 3339 instant")
            .with_timezone(&chrono::Utc)
    };
    let (before, after) = (at("2026-12-31T03:59:59Z"), at("2026-12-31T04:00:01Z"));
    let dues = [
        "2026-12-31T04:00:00+00:00".to_owned(),
        "2027-01-01T04:00:00+00:00".to_owned(),
    ];
    for shown in ["04:00", "2027-01-01 04:00"] {
        let text = format!("Routine: prose-wrap\nNext due: {shown}\nEnabled: no\n");
        assert_eq!(
            check_and_mark_routine_next_due(&text, &dues, before, after, "crossed"),
            "Routine: prose-wrap\nNext due: <NEXT_DUE>\nEnabled: no\n"
        );
    }
}

/// A slot that neither read shows is still a failure, so the check does not
/// accept any later value.
#[test]
#[should_panic(expected = "not in")]
fn routine_next_due_rejects_a_slot_neither_read_showed() {
    let at = |raw: &str| {
        chrono::DateTime::parse_from_rfc3339(raw)
            .expect("RFC 3339 instant")
            .with_timezone(&chrono::Utc)
    };
    let (before, after) = (at("2026-12-31T03:00:00Z"), at("2026-12-31T03:00:02Z"));
    let dues = ["2026-12-31T04:00:00+00:00".to_owned()];
    check_and_mark_routine_next_due(
        "Next due: 2027-01-01 04:00\n",
        &dues,
        before,
        after,
        "no crossing",
    );
}

/// The `--json` check rewrites only a crossed `next_due` value. Every other byte
/// stays in the comparison, so a different field still differs.
#[test]
fn routine_json_next_due_is_rewritten_and_other_fields_stay_compared() {
    let dues = [
        "2026-12-31T04:00:00+00:00".to_owned(),
        "2027-01-01T04:00:00+00:00".to_owned(),
    ];
    let reference = r#"{"name":"prose-wrap","next_due":"2026-12-31T04:00:00+00:00"}"#;
    let crossed = r#"{"name":"prose-wrap","next_due":"2027-01-01T04:00:00+00:00"}"#;
    let renamed = r#"{"name":"other","next_due":"2027-01-01T04:00:00+00:00"}"#;
    assert_eq!(
        normalize_json_next_due(crossed, &dues, "crossed"),
        reference
    );
    assert_ne!(
        normalize_json_next_due(renamed, &dues, "renamed"),
        reference
    );
}

/// A `next_due` outside both reads fails, as a wrong slot always did.
#[test]
#[should_panic(expected = "not in")]
fn routine_json_next_due_outside_both_reads_fails() {
    let dues = [
        "2026-12-31T04:00:00+00:00".to_owned(),
        "2027-01-01T04:00:00+00:00".to_owned(),
    ];
    normalize_json_next_due(
        r#"{"next_due":"2027-01-02T04:00:00+00:00"}"#,
        &dues,
        "wrong slot",
    );
}

#[test]
fn diagnostic_prose_wraps_on_terminals_and_preserves_pipe_and_json() {
    let workspace = diagnostic_workspace("diagnostic-prose");
    pin_readiness_to_fixture(&workspace);
    let timestamp = regex::Regex::new(r"\d{4}-\d\d-\d\dT[0-9:.]+(?:Z|[+-]\d\d:\d\d)").unwrap();
    let normalize = |text: &str| {
        timestamp
            .replace_all(text, "TIMESTAMP")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let ansi = regex::Regex::new(r"\x1b\[[0-9;]*m").unwrap();
    for args in [
        vec!["agent", "scorecard", "--role", "implementers"],
        vec!["run", "readiness"],
        vec!["codebase", "analytics"],
        vec!["run", "history", "--no-reconcile"],
        vec!["doctor", "admission-receipts"],
    ] {
        let piped = workspace.run(&args, "piped diagnostics");
        let mut json_args = args.clone();
        json_args.push("--json");
        let piped_json = workspace.run(&json_args, "JSON diagnostics");
        let expected_json: serde_json::Value = serde_json::from_slice(&piped_json.stdout).unwrap();
        let mut plain_args = args.clone();
        plain_args.extend(["--format", "plain"]);
        for width in ["60", "80", "120"] {
            let terminal = run_cli_on_terminal_at_width(&workspace, &args, width);
            let stdout = String::from_utf8(terminal.stdout).unwrap();
            let stderr = String::from_utf8(terminal.stderr).unwrap();
            let stdout = ansi.replace_all(&stdout, "");
            let stderr = ansi.replace_all(&stderr, "");
            for line in stdout.lines().chain(stderr.lines()) {
                // Fixed table columns may overflow by contract; only prose wraps.
                let table_row =
                    args[0] == "task" && (line.starts_with("WINDOW ") || line.starts_with("20"));
                assert!(
                    table_row || line.chars().count() <= width.parse::<usize>().unwrap(),
                    "{args:?} at {width} columns overflows: {line:?}"
                );
            }
            if args[0] == "codebase" {
                // The covers line's colon sits inside a sentence, so a wrapped
                // continuation keeps the line's own two-space indent [ORB-44564].
                let limit = width.parse::<usize>().unwrap();
                let piped_text = String::from_utf8_lossy(&piped.stdout);
                let logicals: Vec<_> = piped_text
                    .lines()
                    .filter(|line| line.starts_with("  covers "))
                    .collect();
                let analytics_lines: Vec<_> = stdout.lines().collect();
                let starts: Vec<_> = analytics_lines
                    .iter()
                    .enumerate()
                    .filter(|(_, line)| line.starts_with("  covers "))
                    .map(|(index, _)| index)
                    .collect();
                assert_eq!(
                    starts.len(),
                    logicals.len(),
                    "{args:?} at {width} columns covers lines:\n{stdout}"
                );
                for (logical, start) in logicals.iter().zip(starts) {
                    if logical.chars().count() > limit {
                        let continuation = analytics_lines[start + 1];
                        assert!(
                            continuation.starts_with("  ") && !continuation.starts_with("   "),
                            "{args:?} at {width} columns covers continuation: {continuation:?}"
                        );
                    }
                }
            }
            if args[0] == "agent" {
                // `Units:` is a real label, so its continuation hangs under
                // the value after it [ORB-44564].
                let limit = width.parse::<usize>().unwrap();
                let piped_text = String::from_utf8_lossy(&piped.stdout);
                let logical = piped_text.lines().find(|line| line.starts_with("Units: "));
                if logical.is_some_and(|line| line.chars().count() > limit) {
                    let units_lines: Vec<_> = stdout.lines().collect();
                    let start = units_lines
                        .iter()
                        .position(|line| line.starts_with("Units: "))
                        .unwrap();
                    assert!(
                        units_lines[start + 1].starts_with(&" ".repeat("Units: ".len())),
                        "{args:?} at {width} columns units continuation: {:?}",
                        units_lines[start + 1]
                    );
                }
            }
            let terminal_text = normalize(&format!("{stdout} {stderr}"));
            for line in String::from_utf8_lossy(&piped.stdout)
                .lines()
                .chain(String::from_utf8_lossy(&piped.stderr).lines())
            {
                if line.chars().count() > width.parse::<usize>().unwrap() && !line.contains('\t') {
                    assert!(
                        terminal_text.contains(&normalize(line)),
                        "{args:?} must preserve whole words: {line:?} in {terminal_text:?}"
                    );
                }
            }
            let plain = run_cli_on_terminal_at_width(&workspace, &plain_args, width);
            assert_eq!(
                String::from_utf8_lossy(&plain.stdout).lines().count(),
                String::from_utf8_lossy(&piped.stdout).lines().count()
            );
            assert_eq!(
                String::from_utf8_lossy(&plain.stderr).lines().count(),
                String::from_utf8_lossy(&piped.stderr).lines().count()
            );
            assert_eq!(
                normalize(&String::from_utf8_lossy(&plain.stdout)),
                normalize(&String::from_utf8_lossy(&piped.stdout))
            );
            assert_eq!(
                normalize(&String::from_utf8_lossy(&plain.stderr)),
                normalize(&String::from_utf8_lossy(&piped.stderr))
            );
            let json = run_cli_on_terminal_at_width(&workspace, &json_args, width);
            let actual_json: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
            assert_eq!(
                normalize(&actual_json.to_string()),
                normalize(&expected_json.to_string()),
                "{args:?} JSON at {width}"
            );
            assert_eq!(
                normalize(&String::from_utf8_lossy(&json.stderr)),
                normalize(&String::from_utf8_lossy(&piped_json.stderr))
            );
        }
    }
}

/// `task show` on a terminal wraps its readiness reasons, criteria and
/// description to the sink width, keeping every word and the item's indent.
/// Pipes, `--format plain` and `--json` keep their bytes.
#[test]
fn task_show_prose_wraps_on_terminals_and_preserves_pipe_and_json() {
    let workspace = TestWorkspace::new("task-show-prose", TaskSeed::new(""));
    pin_readiness_to_fixture(&workspace);
    let mut seed = workspace.task_seed("Wrapped task show");
    seed.description = "A scratch task for review with a long description that should wrap nicely at narrow widths and so every reader can see the complete sentence and its continuation across a range of terminal widths without losing the last words.\nA second paragraph keeps its own explicit line break.".into();
    seed.acceptance_criteria = vec![
        "The criterion is one long sentence naming several observable outcomes, so it must wrap onto continuation lines at every width the command supports.".into(),
    ];
    let seeded = workspace.seed_tasks(&[seed]).remove(0);
    let id = seeded["id"].as_str().expect("task id").to_owned();
    let plan = "Step one is to do something long enough that the plan line wraps past the eighty column width too yes and continues across the widest terminal with additional words that make the wrapping visible to readers.";
    workspace.run(&["task", "update", &id, "--plan", plan], "set plan");
    workspace.run(
        &["task", "update", &id, "--status", "backlog"],
        "queue task",
    );
    workspace.pin_task_timestamps(&id, PAST_TIMESTAMP);
    let readiness = ["run", "readiness", id.as_str()];
    let readiness_pipe = workspace.run(&readiness, "piped readiness");
    let readiness_plain = workspace.run(
        &["run", "readiness", &id, "--format", "plain"],
        "plain readiness",
    );
    assert_eq!(readiness_pipe.stdout, readiness_plain.stdout);
    let readiness_json = workspace.run(&["run", "readiness", &id, "--json"], "JSON readiness");
    let expected_readiness_json: serde_json::Value =
        serde_json::from_slice(&readiness_json.stdout).unwrap();
    let show = ["task", "show", id.as_str()];
    let plain = ["task", "show", id.as_str(), "--format", "plain"];
    let json = ["task", "show", id.as_str(), "--json"];

    let ansi = regex::Regex::new(r"\x1b\[[0-9;]*m").unwrap();
    let piped = workspace.run(&show, "piped task show");
    let piped_stdout = String::from_utf8(piped.stdout).unwrap();
    assert!(
        piped_stdout.contains(&format!("Created: {PAST_SHORT_UTC}"))
            && piped_stdout.contains(&format!("Updated: {PAST_SHORT_UTC}"))
            && piped_stdout.contains(&format!("[{PAST_SHORT_UTC}]")),
        "fixture timestamps must be pinned to a past year:\n{piped_stdout}"
    );
    let piped_words = piped_stdout.split_whitespace().collect::<Vec<_>>();
    assert!(
        piped_stdout.lines().any(|line| line.chars().count() > 120),
        "fixture must produce prose wider than the widest checked terminal"
    );
    let expected_json: serde_json::Value =
        serde_json::from_slice(&workspace.run(&json, "JSON task show").stdout).unwrap();
    for width in ["60", "80", "120"] {
        let limit = width.parse::<usize>().unwrap();
        let terminal = run_cli_on_terminal_at_width(&workspace, &show, width);
        let raw = String::from_utf8(terminal.stdout).unwrap();
        let stdout = ansi.replace_all(&raw, "").replace("\r\n", "\n");
        for line in stdout.lines() {
            assert!(
                line.chars().count() <= limit,
                "task show at {width} columns overflows: {line:?}"
            );
        }
        assert_eq!(
            stdout.split_whitespace().collect::<Vec<_>>(),
            piped_words,
            "task show at {width} columns must keep every word, in order"
        );

        for label in ["Description: ", "Plan: "] {
            let lines: Vec<_> = stdout.lines().collect();
            let index = lines
                .iter()
                .position(|line| line.starts_with(label))
                .unwrap();
            let continuation = lines[index + 1];
            assert!(
                continuation.starts_with(&" ".repeat(label.len())),
                "{label} continuation at {width}: {continuation:?}"
            );
            let next_word = continuation.split_whitespace().next().unwrap();
            assert!(
                lines[index].chars().count() + 1 + next_word.chars().count() > limit,
                "{label} wrapped early at {width}: {:?} / {continuation:?}",
                lines[index]
            );
        }
        let lines: Vec<_> = stdout.lines().collect();
        for marker in ["  - missing_context_files", "  - The criterion"] {
            let index = lines
                .iter()
                .position(|line| line.starts_with(marker))
                .unwrap();
            assert!(
                lines[index + 1].starts_with("    "),
                "bullet continuation at {width}: {:?}",
                lines[index + 1]
            );
        }
        let ready = run_cli_on_terminal_at_width(&workspace, &readiness, width);
        let ready_raw = String::from_utf8(ready.stdout).unwrap();
        let ready_text = ansi.replace_all(&ready_raw, "");
        let ready_lines: Vec<_> = ready_text.lines().collect();
        let row = ready_lines
            .iter()
            .position(|line| line.starts_with(&format!("{id}: ")))
            .expect("readiness row");
        let pipe_text = String::from_utf8_lossy(&readiness_pipe.stdout);
        let pipe_row = pipe_text
            .lines()
            .find(|line| line.starts_with(&format!("{id}: ")))
            .unwrap();
        if pipe_row.chars().count() > limit {
            assert!(
                ready_lines[row + 1].starts_with(&" ".repeat(id.len() + 2)),
                "readiness continuation: {ready_text}"
            );
        }
        if limit == 60 {
            assert!(
                pipe_row.chars().count() > limit,
                "fixture must wrap: {pipe_row}"
            );
        }
        let ready_plain = run_cli_on_terminal_at_width(
            &workspace,
            &["run", "readiness", &id, "--format", "plain"],
            width,
        );
        assert_eq!(
            String::from_utf8(ready_plain.stdout)
                .unwrap()
                .replace("\r\n", "\n")
                .as_bytes(),
            readiness_pipe.stdout
        );
        let ready_json =
            run_cli_on_terminal_at_width(&workspace, &["run", "readiness", &id, "--json"], width);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&ready_json.stdout).unwrap(),
            expected_readiness_json
        );

        let plain_terminal = run_cli_on_terminal_at_width(&workspace, &plain, width);
        assert_eq!(
            String::from_utf8(plain_terminal.stdout)
                .unwrap()
                .replace("\r\n", "\n"),
            piped_stdout,
            "--format plain at {width} columns must match the pipe"
        );

        let json_terminal = run_cli_on_terminal_at_width(&workspace, &json, width);
        let actual_json: serde_json::Value = serde_json::from_slice(&json_terminal.stdout).unwrap();
        assert_eq!(actual_json, expected_json, "--json at {width} columns");
    }
}

#[test]
fn task_show_history_rows_hang_under_their_text_on_terminals() {
    let workspace = TestWorkspace::new("task-show-history-hang", TaskSeed::new(""));
    let seeded = workspace
        .seed_tasks(&[workspace.task_seed("History hang")])
        .remove(0);
    let id = seeded["id"].as_str().expect("task id").to_owned();
    // Two fields in one update make the history note long enough to wrap at
    // both checked widths.
    workspace.run(
        &[
            "task",
            "update",
            &id,
            "--description",
            "A description edited in the same update as the criteria, so the history note names both fields.",
            "--acceptance-criteria",
            "The criterion lands in the same history entry as the description.",
        ],
        "update two fields",
    );
    workspace.pin_task_timestamps(&id, PAST_TIMESTAMP);
    let show = ["task", "show", id.as_str()];
    let piped = String::from_utf8(workspace.run(&show, "piped task show").stdout).unwrap();
    assert!(
        piped.contains(&format!("Created: {PAST_SHORT_UTC}"))
            && piped.contains(&format!("Updated: {PAST_SHORT_UTC}"))
            && piped.contains(&format!("[{PAST_SHORT_UTC}]")),
        "history hang fixture timestamps must be pinned to a past year:\n{piped}"
    );
    let piped_row = piped
        .lines()
        .find(|line| line.starts_with("  [") && line.contains("task fields updated"))
        .expect("two-field history row");
    let ansi = regex::Regex::new(r"\x1b\[[0-9;]*m").unwrap();
    for width in ["60", "80"] {
        let limit = width.parse::<usize>().unwrap();
        assert!(
            piped_row.chars().count() > limit,
            "fixture must wrap at {width} columns: {piped_row}"
        );
        let terminal = run_cli_on_terminal_at_width(&workspace, &show, width);
        let raw = String::from_utf8(terminal.stdout).unwrap();
        let stdout = ansi.replace_all(&raw, "").replace("\r\n", "\n");
        assert_eq!(
            stdout.split_whitespace().collect::<Vec<_>>(),
            piped.split_whitespace().collect::<Vec<_>>(),
            "task show at {width} columns must keep every word, in order"
        );
        let lines: Vec<_> = stdout.lines().collect();
        let index = lines
            .iter()
            .position(|line| line.starts_with("  [") && line.contains(": updated"))
            .expect("history row");
        let continuation = lines[index + 1];
        assert!(
            continuation.starts_with("   ") && !continuation.trim().is_empty(),
            "wrapped history row at {width} columns must hang past its entry column: {continuation:?}"
        );
    }
}

#[test]
fn admission_receipt_summary_wraps_and_plain_bytes_stay_unchanged() {
    let workspace = diagnostic_workspace("admission-receipt-prose");
    let args = ["doctor", "admission-receipts"];
    let piped = workspace.run(&args, "piped admission-receipt report");
    let plain = workspace.run(
        &["doctor", "admission-receipts", "--format", "plain"],
        "explicit plain admission-receipt report",
    );
    assert_eq!(plain.stdout, piped.stdout);
    assert_eq!(plain.stderr, piped.stderr);

    let piped_json = workspace.run(
        &["doctor", "admission-receipts", "--json"],
        "JSON admission-receipt report",
    );
    let expected_json: serde_json::Value = serde_json::from_slice(&piped_json.stdout).unwrap();
    let ansi = regex::Regex::new(r"\x1b\[[0-9;]*m").unwrap();
    for width in ["60", "80", "120"] {
        let terminal = run_cli_on_terminal_at_width(&workspace, &args, width);
        let stdout = String::from_utf8_lossy(&terminal.stdout);
        let stdout = ansi.replace_all(&stdout, "");
        let width = width.parse::<usize>().unwrap();
        assert!(
            stdout.lines().all(|line| line.chars().count() <= width),
            "admission receipt prose at {width} columns:\n{stdout}"
        );
        let normalized = stdout.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            normalized.contains("Claim mutation receipts: 0 (0 logical payload bytes; pruned separately on settlement after 7 days)"),
            "the receipt label stays associated with its wrapped explanation:\n{stdout}"
        );
        assert!(
            stdout
                .lines()
                .any(|line| line.starts_with("Logical payload bytes exclude")),
            "the final explanation starts on its own section line:\n{stdout}"
        );
        if width < 120 {
            // The receipt label is a real label, so its continuation hangs
            // under the value after `Claim mutation receipts: ` [ORB-44564].
            let receipt_lines: Vec<_> = stdout.lines().collect();
            let start = receipt_lines
                .iter()
                .position(|line| line.starts_with("Claim mutation receipts: "))
                .expect("claim mutation receipts line");
            assert!(
                receipt_lines[start + 1]
                    .starts_with(&" ".repeat("Claim mutation receipts: ".len())),
                "claim mutation receipts continuation at {width} columns: {:?}",
                receipt_lines[start + 1]
            );
        }

        let terminal_plain = run_cli_on_terminal_at_width(
            &workspace,
            &["doctor", "admission-receipts", "--format", "plain"],
            &width.to_string(),
        );
        let terminal_plain_stdout =
            String::from_utf8_lossy(&terminal_plain.stdout).replace("\r\n", "\n");
        assert_eq!(terminal_plain_stdout.as_bytes(), piped.stdout);
        assert_eq!(terminal_plain.stderr, piped.stderr);

        let terminal_json = run_cli_on_terminal_at_width(
            &workspace,
            &["doctor", "admission-receipts", "--json"],
            &width.to_string(),
        );
        let actual_json: serde_json::Value = serde_json::from_slice(&terminal_json.stdout).unwrap();
        assert_eq!(actual_json, expected_json);
        assert_eq!(terminal_json.stderr, piped_json.stderr);
    }
}

#[test]
fn failed_run_header_wraps_without_changing_plain_or_json_output() {
    let workspace = diagnostic_workspace("failed-run-prose");
    let jobs = workspace.home.join(".orbit/resources/jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    let job = serde_json::json!({
        "schemaVersion": 2,
        "kind": "Job",
        "metadata": {"name": "long-failure"},
        "spec": {
            "state": "enabled",
            "kind": "workflow",
            "steps": [{
                "id": "script",
                "spec": {
                    "type": "deterministic",
                    "action": "local_shell",
                    "config": {"shell": "/bin/sh", "script": "exit 1"}
                }
            }]
        }
    });
    std::fs::write(jobs.join("long-failure.yaml"), job.to_string()).unwrap();
    let failed = workspace.run_raw(&["run", "job", "long-failure", "--wait", "--json"]);
    assert_eq!(
        failed.status.code(),
        Some(1),
        "failed fixture job: {failed:?}"
    );
    let failed_json: serde_json::Value = serde_json::from_slice(&failed.stdout).unwrap();
    let run_id = failed_json["run_id"].as_str().unwrap();
    let long_message = "provider reported a sustained capacity limit while preparing the signed execution context; the failed run retained this explanation so the operator can identify the resource, retry boundary, and affected service";
    let database = rusqlite::Connection::open(workspace.home.join(".orbit/orbit.db")).unwrap();
    let events = {
        let mut statement = database
            .prepare("SELECT event_id, payload_json FROM v2_audit_events WHERE run_id = ?1")
            .unwrap();
        statement
            .query_map([run_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    let mut changed = 0;
    for (event_id, payload_json) in events {
        let mut payload: serde_json::Value = serde_json::from_str(&payload_json).unwrap();
        if payload["step_id"] == "script" {
            payload["error_message"] = serde_json::json!(long_message);
            changed += database
                .execute(
                    "UPDATE v2_audit_events SET payload_json = ?1 WHERE event_id = ?2",
                    rusqlite::params![payload.to_string(), event_id],
                )
                .unwrap();
        }
    }
    assert!(changed > 0, "the disposable failed run has a recorded step");
    database
        .execute(
            "UPDATE job_runs SET scheduled_at = ?1, created_at = ?1, started_at = ?1, finished_at = ?1 WHERE run_id = ?2",
            rusqlite::params![PAST_TIMESTAMP, run_id],
        )
        .unwrap();

    let args = ["run", "show", run_id, "--no-reconcile"];
    let piped = workspace.run(&args, "piped failed-run summary");
    assert!(
        String::from_utf8_lossy(&piped.stdout).contains(&format!("Started: {PAST_SHORT_UTC}"))
            && String::from_utf8_lossy(&piped.stdout)
                .contains(&format!("Finished: {PAST_SHORT_UTC}")),
        "failed run timestamps must be pinned to a past year:\n{}",
        String::from_utf8_lossy(&piped.stdout)
    );
    let plain = workspace.run(
        &["run", "show", run_id, "--no-reconcile", "--format", "plain"],
        "explicit plain failed-run summary",
    );
    assert_eq!(plain.stdout, piped.stdout);
    assert_eq!(plain.stderr, piped.stderr);
    let piped_json = workspace.run(
        &["run", "show", run_id, "--no-reconcile", "--json"],
        "JSON failed-run summary",
    );
    let expected_json: serde_json::Value = serde_json::from_slice(&piped_json.stdout).unwrap();

    let ansi = regex::Regex::new(r"\x1b\[[0-9;]*m").unwrap();
    for width in ["60", "80", "120"] {
        let terminal = run_cli_on_terminal_at_width(&workspace, &args, width);
        let raw = String::from_utf8_lossy(&terminal.stdout);
        let stdout = ansi.replace_all(&raw, "");
        let lines = stdout.lines().collect::<Vec<_>>();
        let start = lines
            .iter()
            .position(|line| line.starts_with("Root cause:"))
            .expect("root cause header");
        let end = lines
            .iter()
            .enumerate()
            .skip(start + 1)
            .find_map(|(index, line)| line.starts_with("Logs:").then_some(index))
            .expect("root cause log label");
        let cause_lines = &lines[start..end];
        let width = width.parse::<usize>().unwrap();
        assert!(cause_lines.len() > 1, "the long cause wraps:\n{stdout}");
        assert!(
            cause_lines.iter().all(|line| line.chars().count() <= width),
            "root cause exceeds {width} columns:\n{}",
            cause_lines.join("\n")
        );
        let cause = cause_lines
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            cause.contains(long_message),
            "the wrapped lines remain associated with their label:\n{stdout}"
        );

        let terminal_plain = run_cli_on_terminal_at_width(
            &workspace,
            &["run", "show", run_id, "--no-reconcile", "--format", "plain"],
            &width.to_string(),
        );
        let terminal_plain_stdout =
            String::from_utf8_lossy(&terminal_plain.stdout).replace("\r\n", "\n");
        assert_eq!(terminal_plain_stdout.as_bytes(), piped.stdout);
        assert_eq!(terminal_plain.stderr, piped.stderr);
        let terminal_json = run_cli_on_terminal_at_width(
            &workspace,
            &["run", "show", run_id, "--no-reconcile", "--json"],
            &width.to_string(),
        );
        let actual_json: serde_json::Value = serde_json::from_slice(&terminal_json.stdout).unwrap();
        assert_eq!(actual_json, expected_json);
        assert_eq!(terminal_json.stderr, piped_json.stderr);
    }
}

/// The grok telemetry paragraph opens with a sentence, not a label, so its
/// wrapped lines use the full terminal width instead of starting forty
/// columns in [ORB-44564]. Piped output keeps the paragraph whole.
#[test]
fn doctor_providers_telemetry_paragraph_wraps_at_the_line_width() {
    use std::fs;

    let workspace = diagnostic_workspace("doctor-providers-telemetry");
    // Install the audited grok definition: single-document JSON output.
    let mut edited = Vec::new();
    for resources in [
        workspace.work.join(".orbit/resources/executors"),
        workspace.home.join(".orbit/resources/executors"),
    ] {
        let path = resources.join("grok.yaml");
        if path.exists() {
            let mut def: serde_yaml::Value =
                serde_yaml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
            def["spec"]["args"] = serde_yaml::to_value([
                "--permission-mode",
                "bypassPermissions",
                "--output-format",
                "json",
                "--no-plan",
                "--prompt-file",
                "/dev/stdin",
            ])
            .unwrap();
            fs::write(&path, serde_yaml::to_string(&def).unwrap()).unwrap();
            edited.push(path);
        }
    }
    assert!(!edited.is_empty(), "no grok executor definition installed");

    let args = ["doctor", "providers"];
    let piped = workspace.run(&args, "piped doctor providers");
    let piped_text = format!(
        "{}{}",
        String::from_utf8_lossy(&piped.stdout),
        String::from_utf8_lossy(&piped.stderr)
    );
    assert!(
        piped_text.contains("grok tool telemetry unavailable (json): "),
        "fixture must report the json transport:\n{piped_text}"
    );

    let ansi = regex::Regex::new(r"\x1b\[[0-9;]*m").unwrap();
    for width in ["60", "80"] {
        let limit = width.parse::<usize>().unwrap();
        let terminal = run_cli_on_terminal_at_width(&workspace, &args, width);
        let text = format!(
            "{}{}",
            ansi.replace_all(&String::from_utf8_lossy(&terminal.stdout), ""),
            ansi.replace_all(&String::from_utf8_lossy(&terminal.stderr), "")
        );
        let lines: Vec<_> = text.lines().collect();
        let start = lines
            .iter()
            .position(|line| line.starts_with("grok tool telemetry unavailable (json): "))
            .unwrap_or_else(|| panic!("telemetry paragraph at {width} columns:\n{text}"));
        for continuation in &lines[start + 1..start + 4] {
            assert!(
                !continuation.starts_with(' ') && continuation.chars().count() <= limit,
                "telemetry continuation at {width} columns: {continuation:?}"
            );
        }
        let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            normalized.contains("only runs started afterwards record tool calls."),
            "telemetry paragraph words at {width} columns:\n{text}"
        );
    }
}
