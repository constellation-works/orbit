//! Every option of the rendered help shares one line of bounded width with its
//! text, and states its values and default once. Detail belongs in the command's
//! guide. Walks the assembled command tree because the rows come from derives
//! and from registry-built arguments, and the goldens do not cover every page.

use clap::Command;
use orbit_core::adapter::command::{PluginCliGroup, PluginCliVerb};
use serde_json::{Value, json};
use unicode_width::UnicodeWidthStr;

use crate::entry::discover::{cli_command_for_test, cli_command_with_width};
use crate::help::LINE_COLUMNS;

/// Longest summary, in chars, a subcommand's `-h` row may carry.
const MAX_SHORT_HELP_CHARS: usize = 120;

/// Command prose is measured per paragraph.
const MAX_LONG_HELP_PARAGRAPH_CHARS: usize = 300;

// Each exception is keyed by the command and the exact existing paragraph, so
// a new or expanded paragraph cannot inherit another paragraph's exception.
const COMMAND_HELP_ALLOWLIST: &[(&str, &str)] = &[
    (
        "orbit config browser-kit install",
        "An existing kit is adopted: steps it already satisfies are skipped, and an env.sh you wrote yourself is kept. On Linux, --with-deps installs Chromium's libraries system-wide with sudo. Without it, supported distributions unpack the missing libraries into the kit without root; other distributions report the unresolved libraries and the fix.",
    ),
    (
        "orbit migrate",
        "By default, this command lists pending upgrades without applying them. `--dry-run` explicitly requests the same inspection, while `--confirm` applies the pending upgrades. Orbit also applies required workspace upgrades automatically when it opens a workspace. `--adopt-authority` records which generation authority protects a workspace that has recorded none, without applying anything.",
    ),
    (
        "orbit update",
        "After the executable is replaced, the new binary applies pending .orbit layout and store migrations, reconciles managed workspace assets, then repoints the host scheduler clock unit at the installed binary, in that order. Re-running `orbit update` is idempotent and is the supported way to finish a run that did not.",
    ),
    (
        "orbit script",
        "A script is a manifest at `.orbit/resources/scripts/<name>.yaml` whose `entry` names a program file in the workspace. A job step names it as `target: script:<name>`. Grants are host-local consent bound to the manifest and entry digests: editing either file makes the grant stale until an operator grants again.",
    ),
    (
        "orbit gc deployments",
        "Without --confirm this only reports. Three classes are counted separately, and each keeps its newest entries. The installed executable and every <executable>.previous rollback copy are never removed, nor is a deployment whose manifest names those bytes; those do not count toward --keep. Links are removed, never followed.",
    ),
    (
        "orbit gc audit",
        "Without --confirm this only reports. The command audit (`audit_events`) is host-wide. Run audit rows are this workspace's, plus rows whose workspace id is no longer registered; another registered workspace keeps its own window. Blobs are this workspace's. A blob is kept while any remaining run audit row, run step or pipeline state names it.",
    ),
    (
        "orbit attention wait",
        "Exit codes: 0 changed items (printed with the next cursor), 3 timeout with no change, 4 degraded set changed, 5 the final read failed: either every read failed, or only the last one failed after earlier reads succeeded. Exit 5 prints no envelope; the `wait` record carries the error. A timeout still lists degraded sources: it is not all-clear while any are listed.",
    ),
    (
        "orbit doctor",
        "With no subcommand, checks the workspace: config, database, disk, indexes, locks, and runs. Default database checks read the header and schema; --deep also scans every database page with SQLite quick_check. The subcommands run focused diagnostics for provider CLIs, filesystem access, and admission receipt storage.",
    ),
    (
        "orbit agent scorecard",
        "The table shows each row's units, score and term counts; --json carries every rate per 100 units and the term definitions. Follow a row to its tasks with `orbit agent show --role <role> --crew <crew> --model <model> --effort <effort> --window <window>`, using the row's model and effort and this scorecard's window.",
    ),
    (
        "orbit agent ci-failures",
        "Classes: code (the failure cites a file the head changed, or the same head failed the same check again on a rerun), flaky (the same head later passed the same check), infrastructure (a declared infrastructure signature, the runner or network, a provider-stopped job (cancelled or timed_out), a dependency-handoff step failure of the whole failed set, or a base that fails the same check) and unknown.",
    ),
    (
        "orbit codebase analytics",
        "\"Touched\" means a task's declared footprint, not the landed diff. Regressions count against the paths their links record as sites, not the whole footprint. Follow a ranked path to its tasks with `orbit codebase show <path>`. Files absent from the checkout are marked; use --rollup dir for directory history.",
    ),
    (
        "orbit clock tick",
        "Evaluates due routines and auto-tasks on this host. Due routines dispatch normal runs; due auto-tasks mint tasks in-process. The OS clock invokes this pass. By default only noteworthy rows print; `--verbose` prints every row. `--dry-run` dispatches nothing, but it still persists checkout validation and opens the scheduler store. Pass the global `--workspace` to evaluate one workspace.",
    ),
    (
        "orbit routine",
        "Definitions are YAML files under `.orbit/routines/` in each checkout. `.orbit/` is per-user state that git ignores, so an edit applies to that checkout only. `enable` and `disable` edit the definition's versioned `enabled` field, are operator-only and are audited. Pauses and circuit breakers are host-local and never synced. The host scheduler is `orbit clock`.",
    ),
    (
        "orbit run settlements",
        "Lists, newest first, the failure and release settlements that claimed leaves on follower hosts sent this owner. `orbit run history` here never lists them. EVIDENCE is the most specific class the settlement carried. Without `--no-reconcile` the command recovers an interrupted commit before it reports.",
    ),
    (
        "orbit run settlements-hydrate",
        "Operator-only; run it on the owner. Reads each selected settled claim's leaf run record from its follower and keeps it as the claim's immutable `hydrated` evidence. `orbit run settlements --no-reconcile` then reports it as run_evidence. The result is immutable evidence; no claim, task or run changes.",
    ),
    (
        "orbit run cancel",
        "A cancelled task leaf's task ends in one of three states: - backlog (default): returned with the cancellation reason, its candidate kept for a later resume - review: an owner-local task whose delivery already landed, as a local fast-forward or a merged pull request on its delivery branch - blocked (`--block`): kept for manual recovery, even when its delivery landed",
    ),
    (
        "orbit run cancel",
        "A pull drain's released claims always return to the owner's backlog, even under `--block`, which only affects the stopped leaves' local tasks. A pull drain waits for launched leaves unless `--force`. What `--force` also stops: installed orbit-orchestrate skill `references/workflows-cancel-and-diagnose.md`.",
    ),
    (
        "orbit task eligible",
        "A task is eligible when its context-file lock surface overlaps no in-progress or review task's surface — the same lock test automatic dispatch applies. Nothing else is checked: not dependencies, complexity, groups or crew, and candidates are not checked against each other. Read-only: nothing is reserved, reconciled or changed.",
    ),
    (
        "orbit task show",
        "Show a task by ID. The `Runs on` readout summarizes the task's effective OS requirement by intersecting its OS tags with the stored crew executor's `host_os`. It identifies the source of the requirement or any unresolved or conflicting constraint. This readout is derived and never stored. Without a crew, automatic routing remains undecided.",
    ),
    (
        "orbit task recheck-blocked",
        "Only blocks caused by a missing provider launcher or by transient infrastructure (a busy lock, a locked task store) are re-checked; a task blocked by its own failure stays blocked. Without --confirm this only reports. A human's comment or write after the block, or a publication that did not authenticate, leaves the task for `orbit task requeue`.",
    ),
];

fn collect_command_help(command: &Command, path: &str, offenders: &mut Vec<String>) {
    let texts = [
        command.get_long_about().or_else(|| command.get_about()),
        command
            .get_after_long_help()
            .or_else(|| command.get_after_help()),
    ];
    for text in texts.into_iter().flatten() {
        let text = text.to_string();
        let mut in_examples = false;
        for paragraph in text.split("\n\n") {
            if paragraph.trim_start().starts_with("Examples:") {
                in_examples = true;
                continue;
            }
            if in_examples
                && paragraph
                    .lines()
                    .all(|line| line.is_empty() || line.starts_with(' '))
            {
                continue;
            }
            in_examples = false;
            let normalized = paragraph.split_whitespace().collect::<Vec<_>>().join(" ");
            let len = normalized.chars().count();
            if len > MAX_LONG_HELP_PARAGRAPH_CHARS
                && (len > 400 || !COMMAND_HELP_ALLOWLIST.contains(&(path, normalized.as_str())))
            {
                offenders.push(format!("{len:>4} {path}: {normalized}"));
            }
        }
    }
    for sub in command.get_subcommands().filter(|sub| !sub.is_hide_set()) {
        collect_command_help(sub, &format!("{path} {}", sub.get_name()), offenders);
    }
}

#[test]
fn every_short_help_row_fits_one_short_line() {
    let mut tree = cli_command_for_test(&[]);
    tree.build();
    let mut offenders = Vec::new();
    collect_long_rows(&tree, "orbit", &mut offenders);
    assert!(
        offenders.is_empty(),
        "-h rows over {MAX_SHORT_HELP_CHARS} chars; keep one short line and move detail to a \
         second doc paragraph (shown by --help):\n{}",
        offenders.join("\n")
    );
}

fn collect_long_rows(command: &Command, path: &str, offenders: &mut Vec<String>) {
    for subcommand in command.get_subcommands().filter(|sub| !sub.is_hide_set()) {
        let name = subcommand.get_name();
        let text = subcommand
            .get_about()
            .or_else(|| subcommand.get_long_about())
            .map(ToString::to_string)
            .unwrap_or_default();
        record(path, name, &text, offenders);
        collect_long_rows(subcommand, &format!("{path} {name}"), offenders);
    }
}

fn record(path: &str, row: &str, text: &str, offenders: &mut Vec<String>) {
    let len = text.chars().count();
    if len > MAX_SHORT_HELP_CHARS {
        offenders.push(format!("{len:>4}  {path} {row}"));
    }
}

#[test]
fn every_command_help_paragraph_is_bounded() {
    let mut tree = cli_command_for_test(&[]);
    tree.build();
    let mut offenders = Vec::new();
    collect_command_help(&tree, "orbit", &mut offenders);
    assert!(
        offenders.is_empty(),
        "long help paragraphs over {MAX_LONG_HELP_PARAGRAPH_CHARS} chars:\n{}",
        offenders.join("\n")
    );

    // Regression: prose paragraphs following an Examples: block (including after
    // indented example continuations) must be measured while example lines are skipped.
    let over_limit = "x".repeat(MAX_LONG_HELP_PARAGRAPH_CHARS + 1);
    let after_help =
        format!("Examples:\n  orbit demo run\n\n  orbit demo run --extra\n\n{over_limit}\n");
    let command = Command::new("demo").after_help(after_help);
    let mut probe = Vec::new();
    collect_command_help(&command, "orbit demo", &mut probe);
    assert_eq!(
        probe.len(),
        1,
        "expected prose after Examples: to fail: {probe:?}"
    );
    assert!(probe[0].starts_with(" 301 orbit demo:"), "{probe:?}");

    let example_only = format!("Examples:\n  orbit demo {}\n", "y".repeat(320));
    let command = Command::new("demo").after_help(example_only);
    let mut probe = Vec::new();
    collect_command_help(&command, "orbit demo", &mut probe);
    assert!(
        probe.is_empty(),
        "example lines should be skipped: {probe:?}"
    );
}

#[test]
fn command_prose_has_no_hand_placed_line_breaks() {
    let mut tree = cli_command_for_test(&[]);
    tree.build();
    let mut offenders = Vec::new();
    collect_hand_wrapped(&tree, "orbit", &mut offenders);
    assert!(
        offenders.is_empty(),
        "command about/long_about/after_help prose breaks a line inside a paragraph; write each \
         paragraph as one line (clap wraps it to the terminal) and separate paragraphs with a \
         blank line. Aligned rows, lists and examples are indented:\n{}",
        offenders.join("\n")
    );
}

fn collect_hand_wrapped(command: &Command, path: &str, offenders: &mut Vec<String>) {
    let texts = [
        ("about", command.get_about()),
        ("long_about", command.get_long_about()),
        ("after_help", command.get_after_help()),
        ("after_long_help", command.get_after_long_help()),
    ];
    for (field, text) in texts {
        let Some(text) = text else { continue };
        if let Some(line) = hand_wrapped_line(&text.to_string()) {
            offenders.push(format!("{path} {field}: {line:?}"));
        }
    }
    for sub in command.get_subcommands() {
        collect_hand_wrapped(sub, &format!("{path} {}", sub.get_name()), offenders);
    }
}

/// The first prose line that a single newline joins to the next prose line.
/// Prose lines start in column zero; indented lines are rows, lists and
/// examples, and a line ending in `:` introduces the block after it. An
/// `Examples:` heading always follows a blank line.
fn hand_wrapped_line(text: &str) -> Option<&str> {
    let lines: Vec<&str> = text.lines().collect();
    let is_prose = |line: &str| !line.is_empty() && !line.starts_with(' ');
    lines
        .windows(2)
        .find(|pair| {
            let heading = pair[1].starts_with("Examples:");
            is_prose(pair[0]) && is_prose(pair[1]) && (heading || !pair[0].ends_with(':'))
        })
        .map(|pair| pair[0])
}

/// What `check` finds in the rendered help of `command` and below it.
fn collect_page_problems(
    command: &Command,
    path: &str,
    check: fn(&str) -> Vec<String>,
    offenders: &mut Vec<String>,
) {
    let mut page = command.clone();
    let help = page.render_long_help().to_string();
    for problem in check(&help) {
        offenders.push(format!("{path}: {problem}"));
    }
    for sub in command.get_subcommands().filter(|sub| !sub.is_hide_set()) {
        let path = format!("{path} {}", sub.get_name());
        collect_page_problems(sub, &path, check, offenders);
    }
}

/// Rows whose text leaves the description column although the flag fits it,
/// and wrapped lines that do not hang under their row's text. A section's
/// column is where most of its texts start; the rightmost of a tie. A flag
/// too long for the column may have its text below it on a narrow terminal.
fn column_problems(help: &str) -> Vec<String> {
    let mut problems = Vec::new();
    // Rows of the open section: the flag's end, the text's start and the row.
    let mut rows: Vec<(usize, Option<usize>, &str)> = Vec::new();
    let mut in_rows = false;
    for line in help.lines().chain(["End:"]) {
        let row = line.trim_start();
        let indent = line.len() - row.len();
        if indent == 0 {
            if !line.is_empty() {
                let starts = || rows.iter().filter_map(|(_, start, _)| *start);
                let column = starts()
                    .max_by_key(|column| {
                        (starts().filter(|start| start == column).count(), *column)
                    })
                    .unwrap_or(0);
                problems.extend(rows.drain(..).filter_map(|(flag_end, start, row)| {
                    let at = start.map_or_else(|| "below".into(), |start| format!("at {start}"));
                    (flag_end + 2 <= column && start != Some(column))
                        .then(|| format!("text {at}, not column {column}: {row}"))
                }));
                in_rows = matches!(line, "Arguments:" | "Options:");
            }
        } else if !in_rows {
            continue;
        } else if indent <= 6 {
            let (flag, start) = match row.split_once("  ") {
                Some((flag, text)) => (flag, Some(line.width() - text.trim_start().width())),
                None => (row, None),
            };
            rows.push((indent + flag.width(), start, row));
        } else if let Some((_, start, _)) = rows.last()
            && indent != start.unwrap_or(10)
        {
            problems.push(format!("wrapped text not under its start: {row}"));
        }
    }
    problems
}

/// What is wrong with the `Arguments:` and `Options:` rows of one help page:
/// a row over [`LINE_COLUMNS`], a row whose text is missing or on the next line,
/// a default or a value given twice, or a named value heading that is absent.
/// Reads the page as printed, so it holds whatever renders the rows.
fn option_problems(help: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let mut in_rows = false;
    for line in help.lines() {
        if !line.starts_with(' ') {
            if !line.is_empty() {
                in_rows = matches!(line, "Arguments:" | "Options:");
            }
            continue;
        }
        if !in_rows {
            continue;
        }
        let row = line.trim_start();
        if line.chars().count() > LINE_COLUMNS {
            problems.push(format!("over {LINE_COLUMNS} columns: {row}"));
        }
        if !row.starts_with(['-', '<', '[']) {
            problems.push(format!("text on the line below its option: {row}"));
            continue;
        }
        let Some((_, text)) = row.split_once("  ") else {
            problems.push(format!("no text on the option's line: {row}"));
            continue;
        };
        problems
            .extend(repeated_facts(text.trim_start(), help).map(|fact| format!("{fact}: {row}")));
    }
    problems
}

/// The default or values that `text`, one row's text, gives twice, and the
/// value heading it names when `help` has none or several.
fn repeated_facts(text: &str, help: &str) -> Option<String> {
    let bracket = |label: &str| {
        let (words, rest) = text.split_once(&format!(" [{label}"))?;
        Some((words, rest.split_once(']')?.0))
    };
    let words = text.split_once(" [").map_or(text, |(words, _)| words);
    if bracket("default: ").is_some() && words.contains("default") {
        return Some("default given twice".to_string());
    }
    let mut values: Vec<&str> = Vec::new();
    if let Some((_, listed)) = bracket("values: ") {
        values.extend(listed.split(", "));
    }
    if let Some((_, title)) = bracket("see ") {
        let heading = format!("{}:", title.trim_matches('"'));
        let mut lines = help.lines().skip_while(|line| *line != heading);
        if lines.next().is_none() || lines.clone().any(|line| line == heading) {
            return Some(format!("needs one `{heading}` heading on the page"));
        }
        let body: Vec<&str> = lines.take_while(|line| line.starts_with(' ')).collect();
        // One value per row with its explanation, or a comma-separated list.
        if body
            .iter()
            .any(|line| line.contains(", ") && !line.trim().contains("  "))
        {
            values.extend(body.iter().flat_map(|line| line.split(',')).map(str::trim));
        } else {
            values.extend(
                body.iter()
                    .filter_map(|line| line.split_whitespace().next()),
            );
        }
    }
    values.retain(|value| !value.is_empty());
    let spoken: Vec<&str> = words
        .split(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_')))
        .collect();
    let named = values.iter().filter(|value| spoken.contains(value)).count();
    // One shared word is prose ("all tasks"); two or more restate the list.
    (named > 1).then(|| "values given twice".to_string())
}

#[test]
fn every_option_shares_one_line_with_its_text() {
    let mut tree = cli_command_for_test(&[]);
    tree.build();
    let mut offenders = Vec::new();
    collect_page_problems(&tree, "orbit", option_problems, &mut offenders);
    assert!(
        offenders.is_empty(),
        "option rows must be one line of at most {LINE_COLUMNS} columns that gives values and \
         default once; shorten the text and move the detail to the orbit skill's \
         references/cli-options-*.md:\n{}",
        offenders.join("\n")
    );

    assert_columns_hold();

    // Each rule must still catch the row that breaks it.
    let page = |rows: &str| format!("Usage: demo\n\nOptions:\n{rows}\n\nExamples:\n  demo --x\n");
    let good = "      --kind <KIND>  Only this kind [see \"--kind values\"]\n\
                \x20 -h, --help         Print help\n\n--kind values:\n  one, two";
    assert_eq!(option_problems(&page(good)), Vec::<String>::new());
    for (rows, problem) in [
        (
            format!("      --long  {}", "x".repeat(90)),
            "over 100 columns",
        ),
        (
            "      --next\n          Text below".to_string(),
            "no text on",
        ),
        (
            "      --next\n          Text below".to_string(),
            "text on the line below",
        ),
        (
            "      --n <N>  Rows (default 5) [default: 5]".to_string(),
            "default given twice",
        ),
        (
            "      --k <K>  Either one or two [values: one, two]".to_string(),
            "values given twice",
        ),
        (
            "      --k <K>  Kind [see \"--k values\"]".to_string(),
            "needs one `--k values:`",
        ),
        (
            "      --k <K>  one or two [see \"--k values\"]\n\n\
             --k values:\n  one  First\n  two  Second"
                .to_string(),
            "values given twice",
        ),
    ] {
        let problems = option_problems(&page(&rows));
        assert!(
            problems.iter().any(|found| found.starts_with(problem)),
            "{rows}: {problems:?}"
        );
    }
}

/// A flag that fits its page's description column starts its text there, piped
/// and on a terminal, where wrapped text also hangs under that start.
fn assert_columns_hold() {
    // A plugin verb's page carries the built-in `--input` rows.
    let plugin = PluginCliGroup {
        namespace: "fixture".into(),
        version: "1.0.0".into(),
        description: "Column fixture".into(),
        verbs: vec![PluginCliVerb {
            verb: "show".into(),
            tool_name: "fixture.show".into(),
            description: String::new(),
            input_schema: json!({"type": "object", "properties": {}}),
            positional: Vec::new(),
            mutating: true,
        }],
    };
    // Terminals, then piped.
    for width in [60, 80, 120, 0] {
        let mut tree = cli_command_with_width(std::slice::from_ref(&plugin), width);
        tree.build();
        let mut offenders = Vec::new();
        collect_page_problems(&tree, "orbit", column_problems, &mut offenders);
        assert!(
            offenders.is_empty(),
            "at width {width}, a flag that fits the description column must start its text \
             there; shorten the text and move the detail to the orbit skill's \
             references/cli-options-*.md:\n{}",
            offenders.join("\n")
        );
    }

    // The check must still catch each row that breaks it.
    let page = |rows: &str| format!("Usage: demo\n\nOptions:\n{rows}\n\nExamples:\n  demo --x\n");
    let good = "      --kind <KIND>  Only this kind\n\
                \x20     --all          Every kind, including the ones that are\n\
                \x20                    hidden\n\
                \x20     --a-flag-longer-than-the-column <V>  Text";
    assert_eq!(column_problems(&page(good)), Vec::<String>::new());
    for (rows, problem) in [
        (
            "      --kind <KIND>  Only this kind\n      --force  Apply it",
            "text at 15, not column 21",
        ),
        (
            "      --kind <KIND>  Only this kind\n      --force\n          Apply it",
            "text below, not column 21",
        ),
        (
            "      --kind <KIND>  Only this kind,\n           wrapped",
            "wrapped text not under",
        ),
    ] {
        let problems = column_problems(&page(rows));
        assert!(
            problems.iter().any(|found| found.starts_with(problem)),
            "{rows}: {problems:?}"
        );
    }
}

#[test]
fn option_help_prints_braces_as_written() {
    // Regression: rows were baked into clap's help template, which reads braces
    // as tags, so they were rewritten to parentheses.
    let texts = [
        ("shape", "A JSON array of {name, control}"),
        ("tags", "Not tags: {name} {options} {n}"),
        ("nested", r#"Like {"a": {"b": 1}} or {{workspace}}"#),
        ("lone", "A lone } or { stays"),
    ];
    let properties: serde_json::Map<String, Value> = texts
        .iter()
        .map(|(name, text)| {
            let property = json!({"type": "string", "description": text});
            (name.to_string(), property)
        })
        .collect();
    let plugin = PluginCliGroup {
        namespace: "fixture".into(),
        version: "1.0.0".into(),
        description: "Brace fixture".into(),
        verbs: vec![PluginCliVerb {
            verb: "show".into(),
            tool_name: "fixture.show".into(),
            description: String::new(),
            input_schema: json!({"type": "object", "properties": properties}),
            positional: Vec::new(),
            mutating: false,
        }],
    };
    let help = cli_command_for_test(&[plugin])
        .try_get_matches_from(["orbit", "fixture", "show", "--help"])
        .expect_err("--help stops parsing")
        .to_string();
    for (name, text) in texts {
        let flag = format!("--{name} ");
        assert!(
            help.lines()
                .any(|line| line.contains(&flag) && line.ends_with(text)),
            "{flag}must print {text:?}:\n{help}"
        );
    }
}

#[test]
fn plugin_description_prints_braces_as_written_on_root_help() {
    // Regression: plugin rows were baked into the root help template, which
    // reads braces as tags, so `{name}` expanded and an unpaired `{` dropped
    // the rest of the description and the line break before `Options:`.
    let texts = [
        ("fixture-tag", "Runs {name} jobs"),
        ("fixture-nested", r#"Like {"a": {"b": 1}} or {{workspace}}"#),
        ("fixture-lone-open", "Lone { drops this text"),
        ("fixture-lone-close", "A lone } stays"),
    ];
    let plugins: Vec<PluginCliGroup> = texts
        .iter()
        .map(|(namespace, description)| PluginCliGroup {
            namespace: (*namespace).into(),
            version: "1.0.0".into(),
            description: (*description).into(),
            verbs: vec![PluginCliVerb {
                verb: "show".into(),
                tool_name: format!("{namespace}.show"),
                description: String::new(),
                input_schema: json!({"type": "object", "properties": {}}),
                positional: Vec::new(),
                mutating: false,
            }],
        })
        .collect();
    let help = cli_command_for_test(&plugins)
        .try_get_matches_from(["orbit", "--help"])
        .expect_err("--help stops parsing")
        .to_string();
    for (namespace, text) in texts {
        assert!(
            help.lines()
                .any(|line| line.contains(namespace) && line.ends_with(text)),
            "{namespace} row must print {text:?}:\n{help}"
        );
    }
    assert!(
        help.contains("\n\nOptions:\n"),
        "Options must start on its own line after a blank line:\n{help}"
    );
}
