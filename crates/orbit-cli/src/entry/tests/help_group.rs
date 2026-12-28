//! Every help page with more than seven visible commands groups them under
//! short headings of at most seven commands each (except root `Setup`), and
//! every visible command appears on its page (STD-01 R41).

use clap::Command;
use orbit_core::adapter::command::{PluginCliGroup, PluginCliVerb};
use serde_json::json;
use std::collections::BTreeSet;

use crate::entry::discover::cli_command_for_test;
use crate::help::MAX_GROUP_COMMANDS;

/// One rendered heading and the command names listed beneath it (excluding
/// clap's generated `help` entry).
#[derive(Debug, PartialEq, Eq)]
struct RenderedGroup {
    heading: Option<String>,
    commands: Vec<String>,
}

/// Extract command sections between `Usage:` and the first `Arguments:` /
/// `Options:` section of a piped help page.
fn parse_command_groups(help: &str) -> Vec<RenderedGroup> {
    let lines: Vec<&str> = help.lines().collect();
    let Some(usage_idx) = lines.iter().position(|line| line.starts_with("Usage:")) else {
        return Vec::new();
    };
    let mut index = usage_idx + 1;
    // Skip any continuation lines of `Usage:` up to the blank line after it.
    while index < lines.len() && !lines[index].is_empty() {
        index += 1;
    }

    let mut groups: Vec<RenderedGroup> = Vec::new();
    let mut current: Option<RenderedGroup> = None;

    for line in &lines[index..] {
        if line.is_empty() {
            continue;
        }
        if !line.starts_with(' ') {
            if matches!(*line, "Arguments:" | "Options:") {
                break;
            }
            if let Some(title) = line.strip_suffix(':') {
                if let Some(group) = current.take() {
                    groups.push(group);
                }
                current = Some(RenderedGroup {
                    heading: Some(title.to_string()),
                    commands: Vec::new(),
                });
                continue;
            }
            // Non-heading prose outside the command sections stops the scan.
            break;
        }
        // Command names sit at column 2 (`  name  desc`); deeper lines are
        // wrapped continuations and ignored.
        if line.starts_with("  ")
            && !line.starts_with("   ")
            && let Some(name) = line.split_whitespace().next()
        {
            if name == "help" {
                continue;
            }
            let group = current.get_or_insert_with(|| RenderedGroup {
                heading: None,
                commands: Vec::new(),
            });
            group.commands.push(name.to_string());
        }
    }
    if let Some(group) = current {
        groups.push(group);
    }
    groups
}

/// Validate one rendered help page against STD-01 R41.
fn page_grouping_problems(
    path: &str,
    mode: &str,
    visible_commands: &[&str],
    help: &str,
) -> Vec<String> {
    if visible_commands.is_empty() {
        return Vec::new();
    }
    let groups = parse_command_groups(help);
    let mut problems = Vec::new();
    let mut seen = BTreeSet::new();

    for group in &groups {
        for name in &group.commands {
            if !seen.insert(name.as_str()) {
                problems.push(format!("{path} ({mode}): command `{name}` listed twice"));
            }
        }
    }

    let expected: BTreeSet<&str> = visible_commands.iter().copied().collect();
    for missing in expected.difference(&seen) {
        problems.push(format!(
            "{path} ({mode}): visible command `{missing}` missing from help page"
        ));
    }
    for extra in seen.difference(&expected) {
        problems.push(format!(
            "{path} ({mode}): unlisted command `{extra}` shown on help page"
        ));
    }

    if visible_commands.len() > MAX_GROUP_COMMANDS {
        for group in &groups {
            match group.heading.as_deref() {
                None => problems.push(format!(
                    "{path} ({mode}): commands listed under no heading: {:?}",
                    group.commands
                )),
                Some("Commands") => problems.push(format!(
                    "{path} ({mode}): {} commands in flat `Commands:` list (must group over {MAX_GROUP_COMMANDS})",
                    visible_commands.len()
                )),
                Some(heading) => {
                    if heading.is_empty() || heading.ends_with(['.', '!', '?']) {
                        problems.push(format!(
                            "{path} ({mode}): heading `{heading}` must be short, not a sentence"
                        ));
                    }
                    let exempt = path == "orbit" && heading == "Setup";
                    if !exempt && group.commands.len() > MAX_GROUP_COMMANDS {
                        problems.push(format!(
                            "{path} ({mode}): heading `{heading}` holds {} commands (max {MAX_GROUP_COMMANDS})",
                            group.commands.len()
                        ));
                    }
                }
            }
        }
    } else {
        for group in &groups {
            if let Some(heading) = group.heading.as_deref()
                && !(path == "orbit" && heading == "Setup")
                && group.commands.len() > MAX_GROUP_COMMANDS
            {
                problems.push(format!(
                    "{path} ({mode}): heading `{heading}` holds {} commands (max {MAX_GROUP_COMMANDS})",
                    group.commands.len()
                ));
            }
        }
    }

    problems
}

/// Recursively validate every visible command page in `command`'s tree.
fn collect_tree_grouping_problems(
    command: &Command,
    path: &str,
    offenders: &mut Vec<String>,
    pages_checked: &mut usize,
) {
    let visible: Vec<&str> = command
        .get_subcommands()
        .filter(|sub| !sub.is_hide_set() && sub.get_name() != "help")
        .map(Command::get_name)
        .collect();
    if !visible.is_empty() {
        *pages_checked += 1;
        let long_help = command.clone().render_long_help().to_string();
        offenders.extend(page_grouping_problems(path, "--help", &visible, &long_help));
        let short_help = command.clone().render_help().to_string();
        offenders.extend(page_grouping_problems(path, "-h", &visible, &short_help));
    }
    for sub in command
        .get_subcommands()
        .filter(|sub| !sub.is_hide_set() && sub.get_name() != "help")
    {
        collect_tree_grouping_problems(
            sub,
            &format!("{path} {}", sub.get_name()),
            offenders,
            pages_checked,
        );
    }
}

#[test]
fn every_long_help_page_groups_commands_under_short_headings() {
    let mut tree = cli_command_for_test(&[]);
    tree.build();
    let mut offenders = Vec::new();
    let mut pages_checked = 0;
    collect_tree_grouping_problems(&tree, "orbit", &mut offenders, &mut pages_checked);
    assert!(
        pages_checked >= 20,
        "expected whole command tree walk, only checked {pages_checked} pages"
    );
    assert!(
        offenders.is_empty(),
        "STD-01 R41 violations in CLI help tree:\n{}",
        offenders.join("\n")
    );

    // Negative checks: prove the walker catches every R41 violation and honors
    // the root `Setup` exemption.
    let eight = ["a", "b", "c", "d", "e", "f", "g", "h"];
    let flat_page = "\
Demo tool

Usage: orbit demo <COMMAND>

Commands:
  a  First
  b  Second
  c  Third
  d  Fourth
  e  Fifth
  f  Sixth
  g  Seventh
  h  Eighth

Options:
  -h, --help  Print help
";
    let flat_problems = page_grouping_problems("orbit demo", "--help", &eight, flat_page);
    assert!(
        flat_problems
            .iter()
            .any(|msg| msg.contains("flat `Commands:`")),
        "flat 8-command page must fail: {flat_problems:?}"
    );

    let unheaded_page = "\
Demo tool

Usage: orbit demo <COMMAND>

  a  First
  b  Second
  c  Third
  d  Fourth
  e  Fifth
  f  Sixth
  g  Seventh
  h  Eighth

Options:
  -h, --help  Print help
";
    let unheaded_problems = page_grouping_problems("orbit demo", "--help", &eight, unheaded_page);
    assert!(
        unheaded_problems
            .iter()
            .any(|msg| msg.contains("under no heading")),
        "unheaded command must fail: {unheaded_problems:?}"
    );

    let missing_cmd_page = "\
Demo tool

Usage: orbit demo <COMMAND>

First:
  a  First
  b  Second
  c  Third
  d  Fourth

Second:
  e  Fifth
  f  Sixth
  g  Seventh

Options:
  -h, --help  Print help
";
    let missing_problems = page_grouping_problems("orbit demo", "--help", &eight, missing_cmd_page);
    assert!(
        missing_problems
            .iter()
            .any(|msg| msg.contains("`h` missing")),
        "missing visible command must fail: {missing_problems:?}"
    );

    let oversized_heading_page = "\
Demo tool

Usage: orbit demo <COMMAND>

Group:
  a  First
  b  Second
  c  Third
  d  Fourth
  e  Fifth
  f  Sixth
  g  Seventh
  h  Eighth

Options:
  -h, --help  Print help
";
    let oversized_problems =
        page_grouping_problems("orbit demo", "--help", &eight, oversized_heading_page);
    assert!(
        oversized_problems
            .iter()
            .any(|msg| msg.contains("heading `Group` holds 8 commands")),
        "non-Setup heading over 7 must fail: {oversized_problems:?}"
    );

    let root_setup_page = oversized_heading_page.replace("Group:", "Setup:");
    assert_eq!(
        page_grouping_problems("orbit", "--help", &eight, &root_setup_page),
        Vec::<String>::new(),
        "root Setup heading is exempt from the 7-command cap"
    );
}

fn fixture_verb(namespace: &str, name: &str, description: &str, mutating: bool) -> PluginCliVerb {
    PluginCliVerb {
        verb: name.to_string(),
        tool_name: format!("{namespace}.{name}"),
        description: description.to_string(),
        input_schema: json!({"type": "object"}),
        positional: Vec::new(),
        mutating,
    }
}

fn fixture_plugin(namespace: &str, verbs: Vec<PluginCliVerb>) -> PluginCliGroup {
    PluginCliGroup {
        namespace: namespace.to_string(),
        version: "0.1.0".to_string(),
        description: format!("Fixture plugin {namespace}."),
        verbs,
    }
}

#[test]
fn fixture_plugin_groups_long_verb_lists_and_caps_root_plugins_heading() {
    let mixed = fixture_plugin(
        "alpha-mixed",
        vec![
            fixture_verb("alpha-mixed", "list", "List items.", false),
            fixture_verb("alpha-mixed", "show", "Show one item.", false),
            fixture_verb("alpha-mixed", "search", "Search items.", false),
            fixture_verb("alpha-mixed", "stats", "Show stats.", false),
            fixture_verb("alpha-mixed", "diff", "Compare items.", false),
            fixture_verb("alpha-mixed", "export", "Export items.", false),
            fixture_verb("alpha-mixed", "add", "Create an item.", true),
            fixture_verb("alpha-mixed", "update", "Edit an item.", true),
            fixture_verb("alpha-mixed", "delete", "Remove an item.", true),
            fixture_verb("alpha-mixed", "sync", "Sync items.", true),
        ],
    );
    let many_reads = fixture_plugin(
        "beta-reads",
        (1..=10)
            .map(|i| {
                let desc = match i {
                    1 => "Read {name} with braces.",
                    2 => "",
                    _ => "Read-only verb.",
                };
                fixture_verb("beta-reads", &format!("read-{i}"), desc, false)
            })
            .collect(),
    );
    let many_writes = fixture_plugin(
        "gamma-writes",
        (1..=9)
            .map(|i| {
                fixture_verb(
                    "gamma-writes",
                    &format!("write-{i}"),
                    "Mutating verb.",
                    true,
                )
            })
            .collect(),
    );
    let flat_seven = fixture_plugin(
        "delta-seven",
        (1..=7)
            .map(|i| fixture_verb("delta-seven", &format!("cmd-{i}"), "Flat verb.", false))
            .collect(),
    );
    let mut plugins = vec![mixed, many_reads, many_writes, flat_seven];
    for extra in ["epsilon", "zeta", "eta", "theta", "iota"] {
        plugins.push(fixture_plugin(
            extra,
            vec![fixture_verb(extra, "status", "Report status.", false)],
        ));
    }
    assert_eq!(plugins.len(), 9, "fixture installs > 7 plugins at root");

    let mut tree = cli_command_for_test(&plugins);
    tree.build();
    let mut offenders = Vec::new();
    let mut pages_checked = 0;
    collect_tree_grouping_problems(&tree, "orbit", &mut offenders, &mut pages_checked);
    assert!(
        offenders.is_empty(),
        "STD-01 R41 violations with fixture plugins:\n{}",
        offenders.join("\n")
    );

    // Root splits 9 plugins into `Plugins 1:` (7) and `Plugins 2:` (2).
    let root_help = tree.clone().render_long_help().to_string();
    let root_groups = parse_command_groups(&root_help);
    let plugin_groups: Vec<&RenderedGroup> = root_groups
        .iter()
        .filter(|g| {
            g.heading
                .as_deref()
                .is_some_and(|h| h.starts_with("Plugins"))
        })
        .collect();
    assert_eq!(
        plugin_groups.len(),
        2,
        "expected two Plugins sections:\n{root_help}"
    );
    assert_eq!(plugin_groups[0].heading.as_deref(), Some("Plugins 1"));
    assert_eq!(plugin_groups[0].commands.len(), 7);
    assert_eq!(plugin_groups[1].heading.as_deref(), Some("Plugins 2"));
    assert_eq!(plugin_groups[1].commands.len(), 2);

    // Mixed 10-verb plugin splits into `Read:` (6) and `Write:` (4).
    let mixed_help = tree
        .find_subcommand("alpha-mixed")
        .expect("alpha-mixed subcommand")
        .clone()
        .render_long_help()
        .to_string();
    let mixed_groups = parse_command_groups(&mixed_help);
    assert_eq!(
        mixed_groups
            .iter()
            .map(|g| (g.heading.as_deref(), g.commands.len()))
            .collect::<Vec<_>>(),
        vec![(Some("Read"), 6), (Some("Write"), 4)],
        "unexpected alpha-mixed groups:\n{mixed_help}"
    );

    // 10 read-only verbs split into `Read 1:` (7) and `Read 2:` (3), preserve
    // literal braces, and leave no trailing whitespace on empty descriptions.
    let reads_help = tree
        .find_subcommand("beta-reads")
        .expect("beta-reads subcommand")
        .clone()
        .render_long_help()
        .to_string();
    let reads_groups = parse_command_groups(&reads_help);
    assert_eq!(
        reads_groups
            .iter()
            .map(|g| (g.heading.as_deref(), g.commands.len()))
            .collect::<Vec<_>>(),
        vec![(Some("Read 1"), 7), (Some("Read 2"), 3)],
        "unexpected beta-reads groups:\n{reads_help}"
    );
    assert!(
        reads_help.contains("Read {name} with braces."),
        "literal braces in grouped plugin verb description must print verbatim:\n{reads_help}"
    );
    assert!(
        reads_help.lines().all(|line| !line.ends_with(' ')),
        "grouped plugin help must not have trailing spaces:\n{reads_help}"
    );

    // 9 mutating verbs split into `Write 1:` (7) and `Write 2:` (2).
    let writes_help = tree
        .find_subcommand("gamma-writes")
        .expect("gamma-writes subcommand")
        .clone()
        .render_long_help()
        .to_string();
    let writes_groups = parse_command_groups(&writes_help);
    assert_eq!(
        writes_groups
            .iter()
            .map(|g| (g.heading.as_deref(), g.commands.len()))
            .collect::<Vec<_>>(),
        vec![(Some("Write 1"), 7), (Some("Write 2"), 2)],
        "unexpected gamma-writes groups:\n{writes_help}"
    );

    // 7-verb plugin stays flat under `Commands:`.
    let seven_help = tree
        .find_subcommand("delta-seven")
        .expect("delta-seven subcommand")
        .clone()
        .render_long_help()
        .to_string();
    let seven_groups = parse_command_groups(&seven_help);
    assert_eq!(
        seven_groups
            .iter()
            .map(|g| (g.heading.as_deref(), g.commands.len()))
            .collect::<Vec<_>>(),
        vec![(Some("Commands"), 7)],
        "7-verb plugin must stay flat:\n{seven_help}"
    );
}
