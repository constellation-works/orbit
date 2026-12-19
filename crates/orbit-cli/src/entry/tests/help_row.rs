//! A flag's or subcommand's `-h` row is one short line; detail belongs in the
//! `--help` second paragraph or the docs. Walks the assembled command tree
//! because the rows come from derives and from registry-built arguments, and the
//! long-help goldens print the whole text, so they cannot show where `-h` ends.

use clap::Command;

use crate::entry::discover::cli_command;

/// Longest short-help text, in chars, a `-h` row may carry. Clap's
/// `[possible values]`, `[default]` and `[env]` suffixes are not part of it.
const MAX_SHORT_HELP_CHARS: usize = 120;

/// Long-help prose is measured per paragraph, before clap appends metadata.
const MAX_LONG_HELP_PARAGRAPH_CHARS: usize = 300;

// Existing exceptions awaiting focused documentation work. Entries identify the
// command and argument, so new oversized paragraphs do not silently pass.
const LONG_HELP_ALLOWLIST: &[(&str, &str)] = &[
    ("orbit plugin upgrade", "grant"),
    ("orbit plugin enable", "scope"),
    ("orbit doctor", "fix-orphan-task-stores"),
];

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
        "orbit agents scorecard",
        "The table shows each row's units, score and term counts; --json carries every rate per 100 units and the term definitions. Follow a row to its tasks with `orbit agents show --role <role> --crew <crew> --model <model> --effort <effort> --window <window>`, using the row's model and effort and this scorecard's window.",
    ),
    (
        "orbit agents ci-failures",
        "Classes: code (the failure cites a file the head changed, or the same head failed the same check again on a rerun), flaky (the same head later passed the same check), infrastructure (a declared infrastructure signature, the runner or network, or a base that fails the same check) and unknown. --json carries each record's evidence and its audited class changes.",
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
    let mut tree = cli_command(&[], &orbit_common::Env::default());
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
    for arg in command.get_arguments().filter(|arg| !arg.is_hide_set()) {
        // `-h` shows `help`, falling back to `long_help` when only that is set.
        let text = arg
            .get_help()
            .or_else(|| arg.get_long_help())
            .map(ToString::to_string)
            .unwrap_or_default();
        record(
            path,
            &format!("--{}", arg.get_long().unwrap_or(arg.get_id().as_str())),
            &text,
            offenders,
        );
    }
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
fn every_long_help_argument_paragraph_is_bounded() {
    let mut tree = cli_command(&[], &orbit_common::Env::default());
    tree.build();
    let mut offenders = Vec::new();
    collect_long_help(&tree, "orbit", &mut offenders);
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

fn collect_long_help(command: &Command, path: &str, offenders: &mut Vec<String>) {
    for arg in command.get_arguments().filter(|arg| !arg.is_hide_set()) {
        let name = arg.get_long().unwrap_or(arg.get_id().as_str());
        let text = arg
            .get_long_help()
            .or_else(|| arg.get_help())
            .map(ToString::to_string)
            .unwrap_or_default();
        for paragraph in text.split("\n\n") {
            let len = paragraph
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .count();
            if len > MAX_LONG_HELP_PARAGRAPH_CHARS && !LONG_HELP_ALLOWLIST.contains(&(path, name)) {
                offenders.push(format!("{len:>4}  {path} {name}"));
            }
        }
    }
    for sub in command.get_subcommands().filter(|sub| !sub.is_hide_set()) {
        collect_long_help(sub, &format!("{path} {}", sub.get_name()), offenders);
    }
}

#[test]
fn command_prose_has_no_hand_placed_line_breaks() {
    let mut tree = cli_command(&[], &orbit_common::Env::default());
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
