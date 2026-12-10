//! A flag's or subcommand's `-h` row is one short line; detail belongs in the
//! `--help` second paragraph or the docs. Walks the assembled command tree
//! because the rows come from derives and from registry-built arguments, and the
//! long-help goldens print the whole text, so they cannot show where `-h` ends.

use clap::Command;

use crate::entry::discover::cli_command;

/// Longest short-help text, in chars, a `-h` row may carry. Clap's
/// `[possible values]`, `[default]` and `[env]` suffixes are not part of it.
const MAX_SHORT_HELP_CHARS: usize = 120;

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
