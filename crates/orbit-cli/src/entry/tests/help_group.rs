//! Every help page with more than ten visible commands groups them under short
//! headings of two to ten commands each (only root `Integration` and generated
//! `Plugins` may hold one command; no `Setup` exemption), subcommand pages use
//! only `Read`, `Create`, `Change`, `Finish`, generated `help` stands last, and
//! every visible command appears on its page exactly once (STD-01 v9).

use clap::Command;
use orbit_core::adapter::command::{PluginCliGroup, PluginCliVerb};
use serde_json::json;
use std::collections::BTreeSet;

use crate::entry::discover::cli_command_for_test;
use crate::help::MAX_GROUP_COMMANDS;

/// Fewest commands allowed in a grouped section other than root `Integration`
/// and generated `Plugins`.
const MIN_GROUP_COMMANDS: usize = 2;

/// Allowed base headings for grouped subcommand pages.
const SUBCOMMAND_STAGES: &[&str] = &["Read", "Create", "Change", "Finish"];

/// One rendered heading and the command names listed beneath it (including
/// clap's generated `help` entry in `all_commands`, excluding it in `commands`).
#[derive(Debug, PartialEq, Eq)]
struct RenderedGroup {
    heading: Option<String>,
    commands: Vec<String>,
    all_commands: Vec<String>,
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
                    all_commands: Vec::new(),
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
            let group = current.get_or_insert_with(|| RenderedGroup {
                heading: None,
                commands: Vec::new(),
                all_commands: Vec::new(),
            });
            group.all_commands.push(name.to_string());
            if name != "help" {
                group.commands.push(name.to_string());
            }
        }
    }
    if let Some(group) = current {
        groups.push(group);
    }
    groups
}

/// Whether `heading` may hold a single command under STD-01 v9.
fn allows_singleton(path: &str, heading: &str) -> bool {
    path == "orbit"
        && (heading == "Integration"
            || heading == "Plugins"
            || heading
                .strip_prefix("Plugins ")
                .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit())))
}

/// Whether `heading` is an allowed STD-01 v9 stage heading (`Read`, `Create`,
/// `Change`, `Finish`, with optional numeric suffix for split plugin pages).
fn is_stage_heading(heading: &str) -> bool {
    SUBCOMMAND_STAGES.iter().any(|stage| {
        heading == *stage
            || heading
                .strip_prefix(stage)
                .and_then(|rest| rest.strip_prefix(' '))
                .is_some_and(|num| !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()))
    })
}

/// Validate one rendered help page against STD-01 v9.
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

    // Rule 4: generated `help`, where shown, stands last on a flat page, last
    // in the final group of a grouped subcommand page, and ends `Setup` on root.
    for (index, group) in groups.iter().enumerate() {
        let Some(help_pos) = group.all_commands.iter().position(|name| name == "help") else {
            continue;
        };
        let is_last_in_group = help_pos + 1 == group.all_commands.len();
        if path == "orbit" {
            if group.heading.as_deref() != Some("Setup") || !is_last_in_group {
                problems.push(format!(
                    "{path} ({mode}): generated `help` must end `Setup`"
                ));
            }
        } else if index + 1 != groups.len() || !is_last_in_group {
            problems.push(format!(
                "{path} ({mode}): generated `help` must stand last on the page"
            ));
        }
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
                    if path != "orbit" && !is_stage_heading(heading) {
                        problems.push(format!(
                            "{path} ({mode}): subcommand heading `{heading}` must be Read, Create, Change, or Finish"
                        ));
                    }
                    if group.commands.len() > MAX_GROUP_COMMANDS {
                        problems.push(format!(
                            "{path} ({mode}): heading `{heading}` holds {} commands (max {MAX_GROUP_COMMANDS})",
                            group.commands.len()
                        ));
                    }
                    if group.commands.len() < MIN_GROUP_COMMANDS
                        && !allows_singleton(path, heading)
                    {
                        problems.push(format!(
                            "{path} ({mode}): heading `{heading}` holds {} command (min {MIN_GROUP_COMMANDS})",
                            group.commands.len()
                        ));
                    }
                }
            }
        }
    } else if groups.len() != 1 || groups[0].heading.as_deref() != Some("Commands") {
        problems.push(format!(
            "{path} ({mode}): {} commands must stay flat under `Commands:` (ceiling {MAX_GROUP_COMMANDS})",
            visible_commands.len()
        ));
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
        "STD-01 v9 violations in CLI help tree:\n{}",
        offenders.join("\n")
    );
    assert_builtin_pages_match_std01_v9_order(&tree);

    // Negative and boundary checks for 10 vs 11 commands, singletons, Setup,
    // stage headings, and generated `help` placement.
    let ten = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"];
    let eleven = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k"];
    let flat_ten_page = "\
Demo tool

Usage: orbit demo <COMMAND>

Commands:
  a  One
  b  Two
  c  Three
  d  Four
  e  Five
  f  Six
  g  Seven
  h  Eight
  i  Nine
  j  Ten
  help  Print this message

Options:
  -h, --help  Print help
";
    assert_eq!(
        page_grouping_problems("orbit demo", "--help", &ten, flat_ten_page),
        Vec::<String>::new(),
        "10-command page must stay flat with generated help last"
    );

    let grouped_ten_page = "\
Demo tool

Usage: orbit demo <COMMAND>

Read:
  a  One
  b  Two
  c  Three
  d  Four
  e  Five

Change:
  f  Six
  g  Seven
  h  Eight
  i  Nine
  j  Ten

Options:
  -h, --help  Print help
";
    let grouped_ten_problems =
        page_grouping_problems("orbit demo", "--help", &ten, grouped_ten_page);
    assert!(
        grouped_ten_problems
            .iter()
            .any(|msg| msg.contains("must stay flat")),
        "grouped 10-command page must fail: {grouped_ten_problems:?}"
    );

    let flat_eleven_page = "\
Demo tool

Usage: orbit demo <COMMAND>

Commands:
  a  One
  b  Two
  c  Three
  d  Four
  e  Five
  f  Six
  g  Seven
  h  Eight
  i  Nine
  j  Ten
  k  Eleven

Options:
  -h, --help  Print help
";
    let flat_problems = page_grouping_problems("orbit demo", "--help", &eleven, flat_eleven_page);
    assert!(
        flat_problems
            .iter()
            .any(|msg| msg.contains("flat `Commands:`")),
        "flat 11-command page must fail: {flat_problems:?}"
    );

    let unheaded_page = "\
Demo tool

Usage: orbit demo <COMMAND>

  a  One
  b  Two
  c  Three
  d  Four
  e  Five
  f  Six
  g  Seven
  h  Eight
  i  Nine
  j  Ten
  k  Eleven

Options:
  -h, --help  Print help
";
    let unheaded_problems = page_grouping_problems("orbit demo", "--help", &eleven, unheaded_page);
    assert!(
        unheaded_problems
            .iter()
            .any(|msg| msg.contains("under no heading")),
        "unheaded command must fail: {unheaded_problems:?}"
    );

    let missing_cmd_page = "\
Demo tool

Usage: orbit demo <COMMAND>

Read:
  a  One
  b  Two
  c  Three
  d  Four
  e  Five

Change:
  f  Six
  g  Seven
  h  Eight
  i  Nine
  j  Ten

Options:
  -h, --help  Print help
";
    let missing_problems =
        page_grouping_problems("orbit demo", "--help", &eleven, missing_cmd_page);
    assert!(
        missing_problems
            .iter()
            .any(|msg| msg.contains("`k` missing")),
        "missing visible command must fail: {missing_problems:?}"
    );

    let oversized_heading_page = "\
Demo tool

Usage: orbit demo <COMMAND>

Read:
  a  One
  b  Two
  c  Three
  d  Four
  e  Five
  f  Six
  g  Seven
  h  Eight
  i  Nine
  j  Ten
  k  Eleven

Options:
  -h, --help  Print help
";
    let oversized_problems =
        page_grouping_problems("orbit demo", "--help", &eleven, oversized_heading_page);
    assert!(
        oversized_problems
            .iter()
            .any(|msg| msg.contains("heading `Read` holds 11 commands")),
        "heading over 10 must fail: {oversized_problems:?}"
    );

    let root_setup_page = oversized_heading_page.replace("Read:", "Setup:");
    let root_setup_problems = page_grouping_problems("orbit", "--help", &eleven, &root_setup_page);
    assert!(
        root_setup_problems
            .iter()
            .any(|msg| msg.contains("heading `Setup` holds 11 commands")),
        "root Setup is no longer exempt from the 10-command cap: {root_setup_problems:?}"
    );

    let singleton_page = "\
Demo tool

Usage: orbit demo <COMMAND>

Read:
  a  One
  b  Two
  c  Three
  d  Four
  e  Five
  f  Six
  g  Seven
  h  Eight
  i  Nine
  j  Ten

Finish:
  k  Eleven

Options:
  -h, --help  Print help
";
    let singleton_problems =
        page_grouping_problems("orbit demo", "--help", &eleven, singleton_page);
    assert!(
        singleton_problems
            .iter()
            .any(|msg| msg.contains("heading `Finish` holds 1 command")),
        "singleton subcommand group must fail: {singleton_problems:?}"
    );

    let root_allowed_singletons = "\
Demo tool

Usage: orbit <COMMAND>

Setup:
  a  One
  b  Two
  c  Three
  d  Four
  e  Five
  f  Six
  g  Seven
  h  Eight
  i  Nine
  help  Print help

Integration:
  j  Ten

Plugins:
  k  Eleven

Options:
  -h, --help  Print help
";
    assert_eq!(
        page_grouping_problems("orbit", "--help", &eleven, root_allowed_singletons),
        Vec::<String>::new(),
        "root Integration and Plugins may hold 1 command, and help ends Setup"
    );

    let non_stage_page = "\
Demo tool

Usage: orbit demo <COMMAND>

Read:
  a  One
  b  Two
  c  Three
  d  Four
  e  Five

Write:
  f  Six
  g  Seven
  h  Eight
  i  Nine
  j  Ten
  k  Eleven

Options:
  -h, --help  Print help
";
    let non_stage_problems =
        page_grouping_problems("orbit demo", "--help", &eleven, non_stage_page);
    assert!(
        non_stage_problems
            .iter()
            .any(|msg| msg.contains("subcommand heading `Write`")),
        "non-stage subcommand heading must fail: {non_stage_problems:?}"
    );

    let misplaced_help_page = "\
Demo tool

Usage: orbit demo <COMMAND>

Read:
  a  One
  b  Two
  c  Three
  d  Four
  e  Five
  help  Print help

Change:
  f  Six
  g  Seven
  h  Eight
  i  Nine
  j  Ten
  k  Eleven

Options:
  -h, --help  Print help
";
    let misplaced_help_problems =
        page_grouping_problems("orbit demo", "--help", &eleven, misplaced_help_page);
    assert!(
        misplaced_help_problems
            .iter()
            .any(|msg| msg.contains("generated `help` must stand last")),
        "generated help not last in final group must fail: {misplaced_help_problems:?}"
    );
}

fn assert_builtin_pages_match_std01_v9_order(tree: &Command) {
    let rendered_groups = |path: &[&str]| -> Vec<(Option<String>, Vec<String>)> {
        let mut cmd = tree;
        for segment in path {
            cmd = cmd
                .find_subcommand(segment)
                .unwrap_or_else(|| panic!("missing subcommand {segment} in {path:?}"));
        }
        let help = cmd.clone().render_long_help().to_string();
        parse_command_groups(&help)
            .into_iter()
            .map(|group| (group.heading, group.commands))
            .collect()
    };

    let expected_root: &[(&str, &[&str])] = &[
        (
            "Setup",
            &[
                "init",
                "update",
                "config",
                "workspace",
                "host",
                "plugin",
                "migrate",
                "completions",
            ],
        ),
        (
            "Work",
            &[
                "task",
                "friction",
                "decision",
                "notice",
                "attention",
                "search",
            ],
        ),
        (
            "Operate",
            &["run", "job", "script", "tool", "experiment", "resident"],
        ),
        (
            "Scheduler",
            &["clock", "routine", "auto-task", "automation"],
        ),
        ("Observe", &["audit", "log", "agent", "codebase"]),
        ("Upkeep", &["doctor", "ps", "gc"]),
        ("Integration", &["mcp", "web"]),
    ];
    let root_actual: Vec<(Option<String>, Vec<String>)> = rendered_groups(&[]);
    let root_expected: Vec<(Option<String>, Vec<String>)> = expected_root
        .iter()
        .map(|(h, cmds)| {
            (
                Some((*h).to_string()),
                cmds.iter().map(|c| (*c).to_string()).collect(),
            )
        })
        .collect();
    assert_eq!(root_actual, root_expected, "root help page order mismatch");

    type ExpectedGroup = (&'static str, &'static [&'static str]);
    let expected_grouped: &[(&[&str], &[ExpectedGroup])] = &[
        (
            &["workspace"],
            &[
                ("Read", &["list", "show", "readiness"]),
                (
                    "Change",
                    &[
                        "init",
                        "sync",
                        "rebind",
                        "rename",
                        "source-remote",
                        "ship-mode",
                        "role",
                        "publication",
                    ],
                ),
                ("Finish", &["remove", "teardown"]),
            ],
        ),
        (
            &["plugin"],
            &[
                ("Read", &["list", "show", "doctor", "validate"]),
                ("Create", &["add", "scaffold", "migrate"]),
                (
                    "Change",
                    &[
                        "test", "sync", "upgrade", "enable", "disable", "secret", "remove",
                    ],
                ),
            ],
        ),
        (
            &["task"],
            &[
                ("Read", &["list", "show", "eligible", "lint"]),
                (
                    "Create",
                    &["add", "artifact", "export", "import", "publication"],
                ),
                (
                    "Change",
                    &[
                        "update",
                        "repilot",
                        "locks",
                        "review-reset",
                        "reconcile-review",
                        "retry-handoff",
                        "recover-claim",
                        "requeue",
                        "recheck-blocked",
                        "reindex",
                    ],
                ),
                ("Finish", &["revoke-handoff", "settle-merged", "archive"]),
            ],
        ),
        (
            &["run"],
            &[
                (
                    "Read",
                    &[
                        "show",
                        "history",
                        "logs",
                        "events",
                        "trace",
                        "settlements",
                        "readiness",
                        "profiles",
                    ],
                ),
                ("Create", &["auto", "ship", "task-pilot", "job"]),
                (
                    "Change",
                    &["concurrency", "extend", "settlements-hydrate", "cancel"],
                ),
            ],
        ),
        (
            &["decision"],
            &[
                ("Read", &["list", "show"]),
                ("Create", &["raise", "digest"]),
                (
                    "Change",
                    &[
                        "act",
                        "council",
                        "reverse",
                        "channel",
                        "rule-auto",
                        "apply-tool",
                    ],
                ),
                ("Finish", &["answer", "submit"]),
            ],
        ),
        (
            &["experiment"],
            &[
                ("Read", &["list", "show", "readout"]),
                ("Create", &["add", "clone"]),
                (
                    "Change",
                    &["update", "start", "pause", "resume", "reweight", "assign"],
                ),
                ("Finish", &["conclude", "abandon", "remove"]),
            ],
        ),
        (
            &["auto-task"],
            &[
                ("Read", &["list", "show"]),
                ("Create", &["add", "mint"]),
                (
                    "Change",
                    &[
                        "update", "enable", "disable", "restore", "recover", "reset", "remove",
                    ],
                ),
            ],
        ),
    ];
    for (path, groups) in expected_grouped {
        let expected: Vec<(Option<String>, Vec<String>)> = groups
            .iter()
            .map(|(h, cmds)| {
                (
                    Some((*h).to_string()),
                    cmds.iter().map(|c| (*c).to_string()).collect(),
                )
            })
            .collect();
        assert_eq!(
            rendered_groups(path),
            expected,
            "grouped page {path:?} mismatch"
        );
    }

    let expected_flat: &[(&[&str], &[&str])] = &[
        (
            &["config"],
            &["show", "get", "keys", "path", "set", "browser-kit"],
        ),
        (
            &["host"],
            &[
                "list", "show", "add", "rename", "offline", "online", "remove",
            ],
        ),
        (
            &["friction"],
            &[
                "list", "show", "stats", "tags", "add", "update", "rehome", "resolve",
            ],
        ),
        (&["script"], &["list", "show", "history", "grant", "revoke"]),
        (&["notice"], &["list", "show", "post", "close"]),
        (
            &["tool"],
            &[
                "list",
                "show",
                "doctor",
                "call-state",
                "add",
                "enable",
                "run",
                "disable",
                "remove",
            ],
        ),
        (
            &["audit"],
            &["list", "show", "stats", "export", "resolve", "prune"],
        ),
        (&["agent"], &["show", "scorecard", "ci-failures"]),
        (&["codebase"], &["show", "analytics", "related"]),
        (
            &["routine"],
            &[
                "list", "show", "enable", "disable", "pause", "resume", "breaker",
            ],
        ),
        (&["mcp"], &["init", "serve", "listen", "remove"]),
        (
            &["resident"],
            &[
                "list",
                "show",
                "digest",
                "metrics",
                "checkpoint",
                "grant",
                "relay",
                "control",
            ],
        ),
        (
            &["workspace", "publication"],
            &["show", "bind", "rebind", "remove"],
        ),
        (&["plugin", "secret"], &["list", "set", "rm"]),
        (&["task", "artifact"], &["get", "put"]),
        (
            &["task", "reconcile-review"],
            &["inspect", "status", "submit", "accept-baseline"],
        ),
        (
            &["task", "publication"],
            &["status", "inspect", "publish", "restore"],
        ),
        (
            &["decision", "channel"],
            &["list", "register", "rotate-key", "revoke"],
        ),
        (&["decision", "apply-tool"], &["list", "allow", "revoke"]),
    ];
    for (path, cmds) in expected_flat {
        let expected = vec![(
            Some("Commands".to_string()),
            cmds.iter().map(|c| (*c).to_string()).collect(),
        )];
        assert_eq!(
            rendered_groups(path),
            expected,
            "flat page {path:?} mismatch"
        );
    }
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
            fixture_verb("alpha-mixed", "archive", "Archive an item.", true),
        ],
    );
    let many_reads = fixture_plugin(
        "beta-reads",
        (1..=11)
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
        (1..=11)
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
    // Exactly ten mixed verbs stays flat. A mutating verb (`add`) is declared
    // first and sorts before every read name, so flat order must partition
    // reads (in manifest order) ahead of mutating verbs (in manifest order)
    // rather than follow declaration or alphabetical order.
    let flat_ten = fixture_plugin(
        "delta-ten",
        vec![
            fixture_verb("delta-ten", "add", "Create an item.", true),
            fixture_verb("delta-ten", "show", "Show one item.", false),
            fixture_verb("delta-ten", "archive", "Archive an item.", true),
            fixture_verb("delta-ten", "list", "List items.", false),
            fixture_verb("delta-ten", "delete", "Remove an item.", true),
            fixture_verb("delta-ten", "stats", "Show stats.", false),
            fixture_verb("delta-ten", "update", "Edit an item.", true),
            fixture_verb("delta-ten", "search", "Search items.", false),
            fixture_verb("delta-ten", "sync", "Sync items.", true),
            fixture_verb("delta-ten", "purge", "Purge items.", true),
        ],
    );
    // Crosses 10 verbs with 10 reads + 1 write: singleton write merges into Read.
    let mut read_heavy_verbs: Vec<PluginCliVerb> = (1..=10)
        .map(|i| fixture_verb("epsilon-mix", &format!("r-{i}"), "Read verb.", false))
        .collect();
    read_heavy_verbs.push(fixture_verb("epsilon-mix", "w-1", "Write verb.", true));
    let read_heavy = fixture_plugin("epsilon-mix", read_heavy_verbs);

    // Crosses 10 verbs with 1 read + 10 writes: singleton read merges into Change.
    let mut write_heavy_verbs = vec![fixture_verb("zeta-mix", "r-1", "Read verb.", false)];
    write_heavy_verbs
        .extend((1..=10).map(|i| fixture_verb("zeta-mix", &format!("w-{i}"), "Write verb.", true)));
    let write_heavy = fixture_plugin("zeta-mix", write_heavy_verbs);

    let mut plugins = vec![
        mixed,
        many_reads,
        many_writes,
        flat_ten,
        read_heavy,
        write_heavy,
    ];
    for extra in ["eta", "theta", "iota", "kappa", "lambda"] {
        plugins.push(fixture_plugin(
            extra,
            vec![fixture_verb(extra, "status", "Report status.", false)],
        ));
    }
    assert_eq!(plugins.len(), 11, "fixture installs > 10 plugins at root");

    let mut tree = cli_command_for_test(&plugins);
    tree.build();
    let mut offenders = Vec::new();
    let mut pages_checked = 0;
    collect_tree_grouping_problems(&tree, "orbit", &mut offenders, &mut pages_checked);
    assert!(
        offenders.is_empty(),
        "STD-01 v9 violations with fixture plugins:\n{}",
        offenders.join("\n")
    );

    // Root splits 11 plugins into `Plugins 1:` (10) and `Plugins 2:` (1).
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
    assert_eq!(plugin_groups[0].commands.len(), 10);
    assert_eq!(plugin_groups[1].heading.as_deref(), Some("Plugins 2"));
    assert_eq!(plugin_groups[1].commands.len(), 1);

    let summary_of = |ns: &str| {
        let help = tree
            .find_subcommand(ns)
            .unwrap_or_else(|| panic!("{ns} subcommand"))
            .clone()
            .render_long_help()
            .to_string();
        let summary: Vec<(Option<String>, usize)> = parse_command_groups(&help)
            .into_iter()
            .map(|g| (g.heading, g.commands.len()))
            .collect();
        (help, summary)
    };

    // Mixed 11-verb plugin splits into `Read:` (6) and `Change:` (5).
    let (mixed_help, mixed_summary) = summary_of("alpha-mixed");
    assert_eq!(
        mixed_summary,
        vec![
            (Some("Read".to_string()), 6),
            (Some("Change".to_string()), 5)
        ],
        "unexpected alpha-mixed groups:\n{mixed_help}"
    );

    // 11 read-only verbs split balanced into `Read 1:` (6) and `Read 2:` (5),
    // preserve literal braces, and leave no trailing whitespace.
    let (reads_help, reads_summary) = summary_of("beta-reads");
    assert_eq!(
        reads_summary,
        vec![
            (Some("Read 1".to_string()), 6),
            (Some("Read 2".to_string()), 5)
        ],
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

    // 11 mutating verbs split balanced into `Change 1:` (6) and `Change 2:` (5).
    let (writes_help, writes_summary) = summary_of("gamma-writes");
    assert_eq!(
        writes_summary,
        vec![
            (Some("Change 1".to_string()), 6),
            (Some("Change 2".to_string()), 5)
        ],
        "unexpected gamma-writes groups:\n{writes_help}"
    );

    // 10-verb mixed plugin stays flat under `Commands:`, with reads before
    // mutating verbs in exact partitioned manifest order on both help flags.
    let (ten_help, ten_summary) = summary_of("delta-ten");
    assert_eq!(
        ten_summary,
        vec![(Some("Commands".to_string()), 10)],
        "10-verb plugin must stay flat:\n{ten_help}"
    );
    let ten_expected: Vec<String> = [
        "show", "list", "stats", "search", "add", "archive", "delete", "update", "sync", "purge",
    ]
    .iter()
    .map(|name| (*name).to_string())
    .collect();
    let mut ten_command = tree
        .find_subcommand("delta-ten")
        .unwrap_or_else(|| panic!("delta-ten subcommand"))
        .clone();
    for rendered in [
        ten_command.clone().render_long_help().to_string(),
        ten_command.render_help().to_string(),
    ] {
        let groups = parse_command_groups(&rendered);
        assert_eq!(
            groups.len(),
            1,
            "delta-ten must have one Commands list:\n{rendered}"
        );
        assert_eq!(
            groups[0].commands, ten_expected,
            "delta-ten flat order must list reads before mutating verbs:\n{rendered}"
        );
    }

    // 10 read + 1 write merges the singleton into `Read 1:` (6) and `Read 2:` (5).
    let (rh_help, rh_summary) = summary_of("epsilon-mix");
    assert_eq!(
        rh_summary,
        vec![
            (Some("Read 1".to_string()), 6),
            (Some("Read 2".to_string()), 5)
        ],
        "unexpected epsilon-mix groups:\n{rh_help}"
    );

    // 1 read + 10 write merges the singleton into `Change 1:` (6) and `Change 2:` (5).
    let (wh_help, wh_summary) = summary_of("zeta-mix");
    assert_eq!(
        wh_summary,
        vec![
            (Some("Change 1".to_string()), 6),
            (Some("Change 2".to_string()), 5)
        ],
        "unexpected zeta-mix groups:\n{wh_help}"
    );
}
