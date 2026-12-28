//! Grouped help sections for long command pages (STD-01 R41).
//!
//! Any help page with more than [`MAX_GROUP_COMMANDS`] visible commands shows
//! them under short group headings, each holding at most [`MAX_GROUP_COMMANDS`]
//! commands (except the root `Setup` section, which R42 fixes).
//!
//! Every template uses one shared description column derived from the longest
//! command name on the page plus a two-space gap. On a terminal, descriptions
//! wrap to the sink width with continuation lines indented to that column, or
//! stack when the terminal is narrow. Off a terminal (width 0, the piped/golden
//! path) every row stays on one line.
//!
//! Headings and command names carry the command's clap header and literal
//! styles. Clap strips them when it prints to a sink without color.

use clap::Command;
use clap::builder::Styles;
use clap::builder::styling::Style;

use super::footer::hang_wrap_text;
use super::option_row::{SECTIONS_TAG, heading};
use super::{GROUP_GAP, GROUP_INDENT};
use crate::output::common::wrap::{Overflow, display_width, wrap_words};

/// Maximum commands allowed under one heading (other than root `Setup`), and
/// the flat-list ceiling above which a help page must group its commands.
pub(crate) const MAX_GROUP_COMMANDS: usize = 7;

/// Where the text an option row has no room for lives. The skill is installed
/// with Orbit, so the line holds outside a source checkout.
const ROOT_OPTION_DETAILS: &str =
    "Option details: the installed orbit skill, references/cli-options-*.md.";

const RUN_WORKFLOWS: &[GroupedRow] = &[
    (
        "auto",
        "Drain the workspace backlog for a window; --stop ends new admissions",
    ),
    (
        "ship",
        "Ship backlog or explicitly selected tasks through the gated task pipeline",
    ),
    (
        "task-pilot",
        "Preflight proposed/backlog tasks and persist validated selectors",
    ),
    ("job", "Run an arbitrary job by ID"),
];

const RUN_AUDITS: &[GroupedRow] = &[
    (
        "history",
        "Show recent job runs filtered by job, task, state or time",
    ),
    (
        "show",
        "Show structured state and step summary for a job run",
    ),
    ("logs", "Print raw stdout/stderr captured for a job run"),
    ("events", "Show audit events recorded for a job run"),
    ("trace", "Show audit event parent/child trace for a job run"),
    (
        "settlements",
        "Show failure and release settlements claimed leaves sent this owner",
    ),
    (
        "settlements-hydrate",
        "Keep settled leaf run evidence from its follower (operator)",
    ),
];

const RUN_MAINTENANCE: &[GroupedRow] = &[
    ("cancel", "Cancel a pending, running or retrying job run"),
    ("concurrency", "Retune a running drain's admission ceiling"),
    (
        "extend",
        "Lengthen a running drain's window, and optionally retune it",
    ),
    (
        "readiness",
        "Explain why backlog tasks are waiting in auto-drain",
    ),
    (
        "profiles",
        "Show what each kind of delivery costs on this host, minute by minute",
    ),
];

const TASK_TASKS: &[GroupedRow] = &[
    ("add", "Create a new task"),
    (
        "update",
        "Update task fields; `--approve` takes the next approval step",
    ),
    ("repilot", "Explicitly request one new pilot assessment"),
    ("artifact", "Manage task artifact files"),
    ("archive", "Archive a task"),
];

const TASK_INSPECT: &[GroupedRow] = &[
    ("list", "List tasks with optional filters"),
    (
        "eligible",
        "List backlog/proposed tasks that collide with no in-flight work",
    ),
    (
        "show",
        "Show one task in detail, by ID, across registered workspaces",
    ),
];

const TASK_HEALTH: &[GroupedRow] = &[
    (
        "lint",
        "Lint tasks for context-file and acceptance-criteria problems",
    ),
    (
        "locks",
        "Inspect, reserve, and release the file locks that gate dispatch",
    ),
    (
        "review-reset",
        "Reset one review lineage budget with an audited reason",
    ),
    (
        "reconcile-review",
        "Validate and review a recovered delivery's changed merged head",
    ),
];

const TASK_RECOVERY: &[GroupedRow] = &[
    (
        "retry-handoff",
        "Retry a stopped authorized handoff through normal owner landing",
    ),
    (
        "recover-claim",
        "Recover a live claim to a lifecycle-valid status with an audited reason",
    ),
    (
        "revoke-handoff",
        "Revoke a handoff's completion authority with an audited reason",
    ),
    (
        "requeue",
        "Requeue a blocked task onto its published candidate",
    ),
    (
        "recheck-blocked",
        "Requeue tasks whose infrastructure block has cleared",
    ),
    (
        "settle-merged",
        "Settle tasks whose delivery pull request merged outside Orbit",
    ),
];

const TASK_BUNDLES: &[GroupedRow] = &[
    (
        "export",
        "Export task bundles to a portable tar.zst archive",
    ),
    ("import", "Import task bundles from a tar.zst archive"),
    (
        "publication",
        "Publish, inspect, diagnose, or restore task snapshots",
    ),
    (
        "reindex",
        "Rebuild the registry index from on-disk task bundles",
    ),
];

const ROOT_SETUP: &[GroupedRow] = &[
    ("init", "Set up Orbit: create its root directory (~/.orbit)"),
    (
        "update",
        "Install an Orbit release and bring its files up to date",
    ),
    ("config", "Show or update Orbit configuration"),
    ("workspace", "Manage workspaces"),
    ("host", "Register and inspect remote Orbit hosts"),
    ("plugin", "Install and manage Orbit plugins"),
    (
        "migrate",
        "Apply or inspect pending .orbit layout/schema migrations",
    ),
    ("completions", "Print shell completions"),
];

const ROOT_WORK: &[GroupedRow] = &[
    ("task", "Create, update, and manage tasks"),
    ("friction", "Report, list, and triage friction records"),
    ("search", "Search tasks, frictions and decision requests"),
];

const ROOT_OPERATE: &[GroupedRow] = &[
    ("run", "Run workflows, drain the backlog, and inspect runs"),
    ("job", "List, show, replay and resume job workflows"),
    (
        "script",
        "Grant and inspect workspace scripts a job step may run",
    ),
    ("notice", "Post, close and list fleet notices"),
    (
        "tool",
        "Manage and run Orbit tools, including external MCP plugins",
    ),
    ("gc", "Inspect and explicitly reap Orbit-managed garbage"),
];

const ROOT_OBSERVE: &[GroupedRow] = &[
    ("attention", "List what waits on an operator"),
    ("audit", "Query the audit event log"),
    ("log", "Print and follow the unified Orbit log feed"),
    (
        "doctor",
        "Diagnose workspace health, provider CLIs, and filesystem access",
    ),
    ("ps", "List the live Orbit processes"),
];

const ROOT_ANALYTICS: &[GroupedRow] = &[
    ("agent", "Score agents by model and recorded effort"),
    (
        "codebase",
        "Rank the repository paths that are risky for agents to change",
    ),
];

const ROOT_SCHEDULER: &[GroupedRow] = &[
    (
        "clock",
        "Inspect, control, and manually tick the machine scheduler",
    ),
    (
        "routine",
        "Inspect and control scheduled routines on this machine",
    ),
    ("auto-task", "Define recurring auto-task templates"),
    (
        "automation",
        "Explain what condition-triggered routines and auto-tasks would match",
    ),
];

const ROOT_SERVICES: &[GroupedRow] = &[
    (
        "mcp",
        "Register MCP client integrations and run the MCP server",
    ),
    ("web", "Run the Orbit dashboard"),
];

const ROOT_ADVANCED: &[GroupedRow] = &[
    (
        "act",
        "Check command lines against the pre-approved act entries",
    ),
    (
        "decision",
        "List, show and answer human decision requests on held work",
    ),
    (
        "experiment",
        "Define, run and conclude experiments over agent treatments",
    ),
    (
        "resident",
        "Grant, narrow and inspect resident orchestrator mandates",
    ),
];

/// Grouping tables for built-in subcommand pages with more than
/// [`MAX_GROUP_COMMANDS`] visible commands. Descriptions come from clap so each
/// command's help string stays declared in one place (STD-01 R25).
const BUILTIN_SUBCOMMAND_GROUPS: &[(&str, &[SubcommandGroup])] = &[
    (
        "orbit plugin",
        &[
            ("Install", &["add", "sync", "upgrade", "remove"]),
            ("Control", &["enable", "disable", "secret"]),
            ("Inspect", &["list", "show", "doctor"]),
            ("Author", &["scaffold", "validate", "test", "migrate"]),
        ],
    ),
    (
        "orbit experiment",
        &[
            ("Define", &["add", "update", "clone"]),
            ("Run", &["start", "pause", "resume", "reweight", "assign"]),
            ("Inspect", &["list", "show", "readout"]),
            ("Close", &["conclude", "abandon", "remove"]),
        ],
    ),
    (
        "orbit workspace",
        &[
            (
                "Manage",
                &["init", "sync", "rebind", "rename", "remove", "teardown"],
            ),
            ("Inspect", &["list", "show", "readiness"]),
            (
                "Configure",
                &["source-remote", "ship-mode", "role", "publication"],
            ),
        ],
    ),
    (
        "orbit decision",
        &[
            ("Requests", &["list", "show", "raise", "answer", "reverse"]),
            ("Channels", &["channel", "digest", "submit"]),
            ("Policy", &["rule-auto", "council-report", "apply-tool"]),
        ],
    ),
    (
        "orbit auto-task",
        &[
            (
                "Definitions",
                &["add", "update", "enable", "disable", "remove", "restore"],
            ),
            ("Inspect", &["list", "show"]),
            ("Operate", &["mint", "recover", "reset"]),
        ],
    ),
    (
        "orbit tool",
        &[
            ("Use", &["list", "show", "run"]),
            ("Manage", &["add", "enable", "disable", "remove"]),
            ("Health", &["doctor", "call-state"]),
        ],
    ),
    (
        "orbit friction",
        &[
            ("Records", &["add", "update", "resolve", "rehome"]),
            ("Inspect", &["list", "show", "stats", "tags"]),
        ],
    ),
    (
        "orbit routine",
        &[
            ("Inspect", &["list", "show"]),
            ("Definitions", &["enable", "disable"]),
            ("Host", &["pause", "resume", "breaker"]),
        ],
    ),
    (
        "orbit resident",
        &[
            ("Operate", &["grant", "relay", "control", "checkpoint"]),
            ("Inspect", &["list", "show", "digest", "metrics"]),
        ],
    ),
];

/// One grouped row: the command spelling and its short help.
type GroupedRow = (&'static str, &'static str);

/// One named group of subcommand names whose descriptions are read from clap.
type SubcommandGroup = (&'static str, &'static [&'static str]);

/// Display width of a row name in terminal columns (character count is the
/// portable approximation; names are ASCII and descriptions use single-column
/// glyphs).
fn name_width(name: &str) -> usize {
    name.chars().count()
}

/// Description column for a template: indent plus the longest name in the
/// template plus the gap. One column per template keeps every section aligned
/// even when sections have different longest names.
fn template_column(sections: &[&[GroupedRow]], extra_rows: &[(&str, &str)]) -> usize {
    let longest = sections
        .iter()
        .flat_map(|rows| rows.iter().map(|(name, _)| name_width(name)))
        .chain(extra_rows.iter().map(|(name, _)| name_width(name)))
        .max()
        .unwrap_or(0);
    GROUP_INDENT + longest + GROUP_GAP
}

/// Description column for dynamically built sections.
fn dynamic_column(sections: &[(String, Vec<(String, String)>)]) -> usize {
    let longest = sections
        .iter()
        .flat_map(|(_, rows)| rows.iter().map(|(name, _)| name_width(name)))
        .max()
        .unwrap_or(0);
    GROUP_INDENT + longest + GROUP_GAP
}

/// Wrap a description to word boundaries fitting `available` columns.
fn wrap_description(description: &str, available: usize) -> Vec<String> {
    if available == 0 {
        return vec![description.to_string()];
    }
    wrap_words(description, available, available, Overflow::Keep)
}

/// Render grouped rows with a uniform description column and names in
/// `literal` style. `term_width` is the sink width: `0` (piped) keeps every row
/// on one line; otherwise a row that would exceed the width wraps with
/// continuation lines indented to the column so the command/description
/// association stays readable.
fn render_grouped_rows<'a>(
    rows: impl IntoIterator<Item = (&'a str, &'a str)>,
    column: usize,
    term_width: Option<usize>,
    literal: &Style,
) -> Vec<String> {
    let global_longest = column
        .saturating_sub(GROUP_INDENT)
        .saturating_sub(GROUP_GAP);
    rows.into_iter()
        .flat_map(|(name, about)| {
            // Widths come from the plain `name`: escapes occupy no columns.
            let styled = format!("{literal}{name}{literal:#}");
            if about.is_empty() {
                let indent = match term_width {
                    None | Some(0) => GROUP_INDENT,
                    Some(width) => GROUP_INDENT.min(width.saturating_sub(name_width(name))),
                };
                return vec![format!("{}{styled}", " ".repeat(indent))];
            }
            let padding = " ".repeat(global_longest.saturating_sub(name_width(name)) + GROUP_GAP);
            let prefix = format!("  {styled}{padding}");
            match term_width {
                None | Some(0) => vec![format!("{prefix}{about}")],
                Some(width) => {
                    let prefix_len = 2 + display_width(name) + padding.len();
                    let about_len = display_width(about);
                    if prefix_len + about_len <= width {
                        vec![format!("{prefix}{about}")]
                    } else if width <= column
                        || about
                            .split_whitespace()
                            .next()
                            .is_some_and(|word| display_width(word) > width - column)
                    {
                        // Stack rows when the description column leaves no room.
                        let name_indent = GROUP_INDENT.min(width.saturating_sub(name_width(name)));
                        let indent = GROUP_INDENT.min(width.saturating_sub(1));
                        let mut out = vec![format!("{}{styled}", " ".repeat(name_indent))];
                        for part in wrap_description(about, width - indent) {
                            out.push(format!("{}{}", " ".repeat(indent), part));
                        }
                        out
                    } else {
                        let available = width - column;
                        let mut out = Vec::new();
                        for (index, part) in wrap_description(about, available).iter().enumerate() {
                            if index == 0 {
                                out.push(format!("{prefix}{part}"));
                            } else {
                                out.push(format!("{}{}", " ".repeat(column), part));
                            }
                        }
                        out
                    }
                }
            }
        })
        .collect()
}

fn render_section(
    title: &str,
    rows: &[(&str, &str)],
    column: usize,
    term_width: Option<usize>,
    styles: &Styles,
) -> String {
    let rows = render_grouped_rows(
        rows.iter().copied(),
        column,
        term_width,
        styles.get_literal(),
    );
    format!("{}\n{}", heading(styles, title), rows.join("\n"))
}

/// Split `rows` into headings of at most [`MAX_GROUP_COMMANDS`] items.
/// Uses `heading` verbatim when one section fits; otherwise numbers them
/// `"{heading} 1"`, `"{heading} 2"`, … so no heading ever exceeds the limit.
fn chunk_sections(
    heading: &str,
    rows: &[(String, String)],
) -> Vec<(String, Vec<(String, String)>)> {
    if rows.is_empty() {
        return Vec::new();
    }
    if rows.len() <= MAX_GROUP_COMMANDS {
        return vec![(heading.to_string(), rows.to_vec())];
    }
    rows.chunks(MAX_GROUP_COMMANDS)
        .enumerate()
        .map(|(index, chunk)| (format!("{heading} {}", index + 1), chunk.to_vec()))
        .collect()
}

fn render_chunked_sections(
    title: &str,
    rows: &[(&str, &str)],
    column: usize,
    term_width: Option<usize>,
    styles: &Styles,
) -> String {
    if rows.is_empty() {
        return String::new();
    }
    if rows.len() <= MAX_GROUP_COMMANDS {
        return render_section(title, rows, column, term_width, styles);
    }
    rows.chunks(MAX_GROUP_COMMANDS)
        .enumerate()
        .map(|(index, chunk)| {
            render_section(
                &format!("{title} {}", index + 1),
                chunk,
                column,
                term_width,
                styles,
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn render_dynamic_sections(
    sections: &[(String, Vec<(String, String)>)],
    term_width: Option<usize>,
    styles: &Styles,
) -> String {
    let column = dynamic_column(sections);
    sections
        .iter()
        .map(|(heading, rows)| {
            let borrowed: Vec<(&str, &str)> = rows
                .iter()
                .map(|(name, about)| (name.as_str(), about.as_str()))
                .collect();
            render_section(heading, &borrowed, column, term_width, styles)
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Sink width `0` means piped: keep single-line rows for deterministic output.
fn width_option(term_width: u16) -> Option<usize> {
    if term_width == 0 {
        None
    } else {
        Some(usize::from(term_width))
    }
}

/// Template for a subcommand page whose grouped command sections travel
/// through [`SECTIONS_TAG`] ahead of `Options:`, so descriptions with braces
/// are printed verbatim.
fn grouped_subcommand_template() -> String {
    format!(
        "{{before-help}}{{about-with-newline}}\n{{usage-heading}} {{usage}}\n\n{SECTIONS_TAG}{{after-help}}"
    )
}

/// Grouped `orbit run` help with a uniform column and width-aware wrapping.
pub(crate) fn run_help_template(term_width: u16, styles: &Styles) -> String {
    let column = template_column(&[RUN_WORKFLOWS, RUN_AUDITS, RUN_MAINTENANCE], &[]);
    let width = width_option(term_width);
    format!(
        "{{about}}\n\n{{usage-heading}} {{usage}}\n\n{}\n\n{}\n\n{}\n\n{SECTIONS_TAG}{{after-help}}",
        render_section("Workflows", RUN_WORKFLOWS, column, width, styles),
        render_section("Audits", RUN_AUDITS, column, width, styles),
        render_section("Maintenance", RUN_MAINTENANCE, column, width, styles),
    )
}

/// Grouped `orbit task` help with a uniform column and width-aware wrapping.
pub(crate) fn task_help_template(term_width: u16, styles: &Styles) -> String {
    let column = template_column(
        &[
            TASK_TASKS,
            TASK_INSPECT,
            TASK_HEALTH,
            TASK_RECOVERY,
            TASK_BUNDLES,
        ],
        &[],
    );
    let width = width_option(term_width);
    format!(
        "{{about}}\n\n{{usage-heading}} {{usage}}\n\n{}\n\n{}\n\n{}\n\n{}\n\n{}\n\n{SECTIONS_TAG}{{after-help}}",
        render_section("Tasks", TASK_TASKS, column, width, styles),
        render_section("Inspect", TASK_INSPECT, column, width, styles),
        render_section("Health", TASK_HEALTH, column, width, styles),
        render_section("Recovery", TASK_RECOVERY, column, width, styles),
        render_section("Bundles", TASK_BUNDLES, column, width, styles),
    )
}

/// Grouped root help with a uniform column and width-aware wrapping.
///
/// Returns the template and the `Plugins:` section(s). The section stays out of
/// the template: a description comes from a plugin manifest and may hold
/// braces clap would read as tags. The caller passes it to
/// `install_option_rows` as the grouped prefix printed through the
/// sections tag ahead of the option rows, where clap prints it as
/// written. The section is empty when no plugin is enabled; when more than
/// [`MAX_GROUP_COMMANDS`] plugins are enabled, they split into numbered
/// `Plugins N:` sections of at most [`MAX_GROUP_COMMANDS`] each.
pub(crate) fn root_help_template(
    term_width: u16,
    plugin_rows: &[(String, String)],
    styles: &Styles,
) -> (String, String) {
    let plugin_rows: Vec<(&str, &str)> = plugin_rows
        .iter()
        .map(|(name, about)| (name.as_str(), about.as_str()))
        .collect();
    let column = template_column(
        &[
            ROOT_SETUP,
            ROOT_WORK,
            ROOT_OPERATE,
            ROOT_OBSERVE,
            ROOT_ANALYTICS,
            ROOT_SCHEDULER,
            ROOT_SERVICES,
            ROOT_ADVANCED,
        ],
        &plugin_rows,
    );
    let width = width_option(term_width);
    let sections = [
        render_section("Setup", ROOT_SETUP, column, width, styles),
        render_section("Work", ROOT_WORK, column, width, styles),
        render_section("Operate", ROOT_OPERATE, column, width, styles),
        render_section("Observe", ROOT_OBSERVE, column, width, styles),
        render_section("Analytics", ROOT_ANALYTICS, column, width, styles),
        render_section("Scheduler", ROOT_SCHEDULER, column, width, styles),
        render_section("Services", ROOT_SERVICES, column, width, styles),
        render_section("Advanced", ROOT_ADVANCED, column, width, styles),
    ];
    let plugins = render_chunked_sections("Plugins", &plugin_rows, column, width, styles);
    let details = match width {
        Some(width) => hang_wrap_text(ROOT_OPTION_DETAILS, width),
        None => ROOT_OPTION_DETAILS.to_string(),
    };
    let template = format!(
        "{{name}} {{version}}\n\n{{usage-heading}} {{usage}}\n\n{}\n\n{SECTIONS_TAG}\n\n{details}",
        sections.join("\n\n"),
    );
    (template, plugins)
}

/// Grouped help for a plugin namespace page (`orbit <ns>`) whose verbs exceed
/// [`MAX_GROUP_COMMANDS`]. Partitions verbs into `Read` (read-only) and `Write`
/// (mutating), chunking any bucket over [`MAX_GROUP_COMMANDS`] so no heading
/// exceeds the limit. Returns `(template, prefix)` with the rendered sections
/// in `prefix` so manifest descriptions with braces stay verbatim.
pub(crate) fn plugin_group_help_template(
    term_width: u16,
    read_rows: &[(String, String)],
    write_rows: &[(String, String)],
    styles: &Styles,
) -> (String, String) {
    let mut sections = chunk_sections("Read", read_rows);
    sections.extend(chunk_sections("Write", write_rows));
    let prefix = render_dynamic_sections(&sections, width_option(term_width), styles);
    (grouped_subcommand_template(), prefix)
}

/// Grouped help for a built-in subcommand page declared in
/// [`BUILTIN_SUBCOMMAND_GROUPS`], reading each visible subcommand's `about`
/// directly from `command` so descriptions are never duplicated.
pub(super) fn builtin_subcommand_group_help(
    command: &Command,
    path: &str,
    width: usize,
) -> Option<(String, String)> {
    let (_, groups) = BUILTIN_SUBCOMMAND_GROUPS
        .iter()
        .find(|(target, _)| *target == path)?;
    let about_for = |name: &str| -> Option<String> {
        let sub = command
            .get_subcommands()
            .find(|sub| !sub.is_hide_set() && sub.get_name() == name)?;
        Some(sub.get_about().map(ToString::to_string).unwrap_or_default())
    };
    let sections: Vec<(String, Vec<(String, String)>)> = groups
        .iter()
        .filter_map(|(heading, names)| {
            let rows: Vec<(String, String)> = names
                .iter()
                .filter_map(|name| about_for(name).map(|about| ((*name).to_string(), about)))
                .collect();
            (!rows.is_empty()).then(|| ((*heading).to_string(), rows))
        })
        .collect();
    let width = if width == 0 { None } else { Some(width) };
    let prefix = render_dynamic_sections(&sections, width, command.get_styles());
    Some((grouped_subcommand_template(), prefix))
}
