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
    assert!(
        offenders.is_empty(),
        "long help paragraphs over {MAX_LONG_HELP_PARAGRAPH_CHARS} chars:\n{}",
        offenders.join("\n")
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
