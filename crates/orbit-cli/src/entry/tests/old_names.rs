//! Old command names: what each becomes, and what is left alone.

use super::super::discover::cli_command_for_test;
use super::super::old_names::rewrite;

/// The new command line and warning for `line`, split on spaces.
fn renamed(line: &str) -> Option<(String, String)> {
    let args: Vec<_> = line.split(' ').map(Into::into).collect();
    rewrite(&cli_command_for_test(&[]), &args).map(|renamed| {
        let words: Vec<_> = renamed
            .args
            .iter()
            .map(|arg| arg.to_str().unwrap())
            .collect();
        (words.join(" "), renamed.warning)
    })
}

#[test]
fn an_old_name_becomes_the_new_command_with_its_arguments() {
    for (old, new) in [
        (
            "orbit job run qa --input crew=luna --wait",
            "orbit run job qa --input crew=luna --wait",
        ),
        ("orbit routine init", "orbit clock install --dry-run"),
        (
            "orbit routine init --json",
            "orbit clock install --dry-run --json",
        ),
        ("orbit routine init --install-clock", "orbit clock install"),
        ("orbit clock pause", "orbit clock disable"),
        (
            "orbit experiment create a --arms []",
            "orbit experiment add a --arms []",
        ),
        (
            "orbit experiment delete a --reason b",
            "orbit experiment remove a --reason b",
        ),
        (
            "orbit auto-task delete a --force",
            "orbit auto-task remove a --force",
        ),
        (
            "orbit auto-task toggle a on --dry-run",
            "orbit auto-task enable a --dry-run",
        ),
        ("orbit auto-task toggle a off", "orbit auto-task disable a"),
        (
            "orbit auto-task toggle -- a off",
            "orbit auto-task disable -- a",
        ),
        (
            "orbit auto-task toggle on off",
            "orbit auto-task disable on",
        ),
        (
            "orbit auto-task toggle --help",
            "orbit auto-task enable --help",
        ),
        ("orbit agents scorecard", "orbit agent scorecard"),
        ("orbit log tail -f", "orbit log -f"),
        (
            "orbit --root clock --json clock --workspace pause pause",
            "orbit --root clock --json --workspace pause clock disable",
        ),
        (
            "orbit --format=json agents show",
            "orbit --format=json agent show",
        ),
    ] {
        let (line, warning) = renamed(old).unwrap_or_else(|| panic!("{old} is not rewritten"));
        assert_eq!(line, new, "{old}");
        assert_eq!(warning.matches("`orbit ").count(), 2, "{warning}");
    }
}

#[test]
fn a_line_that_is_no_old_name_is_left_alone() {
    for line in [
        "orbit",
        "orbit job list",
        "orbit --root agents task list",
        "orbit task add job run",
        // A word after a command's own option may be that option's value.
        "orbit log --target tail --lines x",
        // No state, or one that names no command.
        "orbit auto-task toggle a",
        "orbit auto-task toggle a maybe",
        "orbit auto-task toggle -- a --help",
    ] {
        assert_eq!(renamed(line), None, "{line}");
    }
}
