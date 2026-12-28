//! One line per argument: a flag, its text, its default and its values.
//!
//! Clap's `--help` puts an argument's text on the lines below it, so the
//! `Arguments:` and `Options:` sections are rendered here and printed by each
//! command's help template. `-h` and `--help` therefore print the same rows;
//! they still differ in the command's own description.
//!
//! A row is at most [`LINE_COLUMNS`] wide. Allowed values stay on the row when
//! they fit and explain themselves. Otherwise the row names a heading,
//! `--flag values`, that lists them once under the options. Arguments sharing
//! one list share its heading.

use clap::builder::{PossibleValue, Styles};
use clap::{Arg, Command};
use std::fmt::Write as _;

use super::GROUP_GAP;
use super::group::{apply_builtin_subcommand_order, builtin_subcommand_group_help};
use crate::output::common::wrap::{Overflow, display_width, wrap_hanging};

/// Widest line an option and its text may take.
pub(crate) const LINE_COLUMNS: usize = 100;

/// Fewest columns reserved for a row's help text: beside a long flag label or
/// value heading on a [`LINE_COLUMNS`] row, and beside the flag on a terminal
/// before the text moves below it.
const MIN_OPTION_HELP_WIDTH: usize = 16;

/// Indent of a text placed below its flag on a narrow terminal.
const STACKED_INDENT: usize = 10;

/// Template tag that prints the rendered sections. They cannot be template
/// text: clap reads every brace there as part of a tag and has no escape. They
/// are stored as the command's author instead, which clap prints without
/// reading tags in it. A grouped command's prefix sections (the root
/// `Plugins:` rows, whose descriptions come from plugin manifests) share
/// this channel ahead of them.
pub(super) const SECTIONS_TAG: &str = "{author}";

/// One argument row before layout.
struct Row {
    /// `--flag <VALUE>` with its indent, without styling.
    label: String,
    /// The text with the default, aliases and values it states.
    text: String,
}

/// A value list too long, or too detailed, for its row.
struct ValueList<'a> {
    title: String,
    values: Vec<&'a PossibleValue>,
}

/// Render every command's argument sections into its help template. A command
/// whose path is in `grouped` keeps that template around the sections; the
/// others get clap's default order. A grouped entry's third element is
/// sections printed ahead of the argument sections through the same
/// verbatim channel (empty for `orbit run` and `orbit task`). `width` is
/// the sink width, `0` when piped.
pub(crate) fn install_option_rows(
    command: Command,
    grouped: &[(String, String, String)],
    width: usize,
) -> Command {
    let path = command.get_name().to_string();
    install_at(command, &path, &[], grouped, width)
}

fn install_at(
    mut command: Command,
    path: &str,
    inherited: &[Arg],
    grouped: &[(String, String, String)],
    width: usize,
) -> Command {
    // Clap copies global arguments down only when it builds the tree, which is
    // after this, so the walk carries them.
    command = apply_builtin_subcommand_order(command, path);
    let mut args: Vec<Arg> = command.get_arguments().cloned().collect();
    for arg in inherited {
        if !args.iter().any(|own| own.get_id() == arg.get_id()) {
            args.push(arg.clone());
        }
    }
    let sections = argument_sections(&command, &args, width);
    let (template, prefix) = match grouped.iter().find(|(name, _, _)| name == path) {
        Some((_, template, prefix)) => (template.clone(), prefix.clone()),
        None => builtin_subcommand_group_help(&command, path, width)
            .unwrap_or_else(|| (default_template(&command), String::new())),
    };
    let sections = match (prefix.is_empty(), sections.is_empty()) {
        (true, _) => sections,
        (_, true) => prefix,
        (false, false) => format!("{prefix}\n\n{sections}"),
    };
    command = command.author(sections).help_template(template);

    let globals: Vec<Arg> = args.into_iter().filter(Arg::is_global_set).collect();
    let names: Vec<String> = command
        .get_subcommands()
        .map(|sub| sub.get_name().to_string())
        .collect();
    for name in names {
        let path = format!("{path} {name}");
        command =
            command.mut_subcommand(name, |sub| install_at(sub, &path, &globals, grouped, width));
    }
    command
}

/// Clap's default page order around the rendered sections.
fn default_template(command: &Command) -> String {
    let commands = if command.get_subcommands().any(|sub| !sub.is_hide_set()) {
        format!(
            "{}\n{{subcommands}}\n\n",
            heading(command.get_styles(), "Commands")
        )
    } else {
        String::new()
    };
    format!(
        "{{before-help}}{{about-with-newline}}\n{{usage-heading}} {{usage}}\n\n{commands}{SECTIONS_TAG}{{after-help}}"
    )
}

/// `title:` in the header style, as clap prints its own headings.
pub(super) fn heading(styles: &Styles, title: &str) -> String {
    let style = styles.get_header();
    format!("{style}{title}:{style:#}")
}

/// The `Arguments:`, `Options:` and `… values:` sections, without a trailing
/// newline.
fn argument_sections(command: &Command, args: &[Arg], width: usize) -> String {
    let values: Vec<Vec<PossibleValue>> = args.iter().map(listed_values).collect();
    let mut lists: Vec<ValueList<'_>> = Vec::new();
    let mut positionals = Vec::new();
    let mut options = Vec::new();
    for (arg, values) in args.iter().zip(&values) {
        if arg.is_hide_set() || arg.is_hide_long_help_set() {
            continue;
        }
        let (row, listed) = argument_row(arg, values, &lists);
        lists.extend(listed);
        if arg.is_positional() {
            positionals.push(row);
        } else {
            options.push(row);
        }
    }
    options.push(help_row(command));

    let mut sections = Vec::new();
    for (title, rows) in [("Arguments", positionals), ("Options", options)] {
        if !rows.is_empty() {
            let rows = lay_out_rows(command, &rows, width);
            sections.push(format!("{}\n{rows}", heading(command.get_styles(), title)));
        }
    }
    for list in &lists {
        let rows = value_rows(&list.values, width);
        sections.push(format!(
            "{}\n{rows}",
            heading(command.get_styles(), &list.title)
        ));
    }
    sections.join("\n\n")
}

/// The values a row must state: none for a flag, for a hidden list, or when
/// the value name already spells them (`<low|medium|hard>`).
fn listed_values(arg: &Arg) -> Vec<PossibleValue> {
    if !arg.get_action().takes_values() || arg.is_hide_possible_values_set() {
        return Vec::new();
    }
    let values: Vec<PossibleValue> = arg
        .get_possible_values()
        .into_iter()
        .filter(|value| !value.is_hide_set())
        .collect();
    let spelled = values
        .iter()
        .map(PossibleValue::get_name)
        .collect::<Vec<_>>()
        .join("|");
    let named = arg
        .get_value_names()
        .and_then(|names| names.first())
        .is_some_and(|name| name.as_str() == spelled);
    if named { Vec::new() } else { values }
}

/// The row of `arg`, with the value list it needs unless `lists` holds it.
fn argument_row<'a>(
    arg: &Arg,
    values: &'a [PossibleValue],
    lists: &[ValueList<'a>],
) -> (Row, Option<ValueList<'a>>) {
    let full_label = argument_label(arg);
    let help = arg
        .get_help()
        .or_else(|| arg.get_long_help())
        .map(ToString::to_string)
        .unwrap_or_default();
    let facts = facts(arg);
    let help_width = display_width(&help);
    let facts_width = display_width(&facts);
    let (suffix, list) = value_suffix(
        arg,
        values,
        lists,
        display_width(&full_label),
        help_width,
        facts_width,
    );
    let suffix_width = display_width(&suffix);
    let label = fit_label(&full_label, help_width, facts_width, suffix_width);
    let mut text = help;
    text.push_str(&facts);
    text.push_str(&suffix);
    let text = text.trim_start().to_string();
    (Row { label, text }, list)
}

/// How a row states its values: inline when the whole row fits, by sharing an
/// earlier heading, or under a new heading whose reference leaves room for the
/// flag and its help text within [`LINE_COLUMNS`].
fn value_suffix<'a>(
    arg: &Arg,
    values: &'a [PossibleValue],
    lists: &[ValueList<'a>],
    label_width: usize,
    help_width: usize,
    facts_width: usize,
) -> (String, Option<ValueList<'a>>) {
    if values.is_empty() {
        return (String::new(), None);
    }
    let names: Vec<&str> = values.iter().map(PossibleValue::get_name).collect();
    let inline = format!(" [values: {}]", names.join(", "));
    let explained = values.iter().any(|value| value.get_help().is_some());
    let used = label_width + help_width + facts_width;
    if !explained && used + GROUP_GAP + display_width(&inline) <= LINE_COLUMNS {
        return (inline, None);
    }
    let shared = lists.iter().find(|list| {
        list.values.len() == values.len() && list.values.iter().zip(values).all(|(a, b)| *a == b)
    });
    if let Some(list) = shared {
        return (format!(" [see \"{}\"]", list.title), None);
    }
    let owner = match arg.get_long() {
        Some(long) => format!("--{long}"),
        None => printable(arg).to_string(),
    };
    let natural_title = format!("{owner} values");
    let natural_suffix = format!(" [see \"{natural_title}\"]");
    let title = if label_width
        + GROUP_GAP
        + MIN_OPTION_HELP_WIDTH
        + facts_width
        + display_width(&natural_suffix)
        <= LINE_COLUMNS
    {
        natural_title
    } else {
        short_value_title(lists)
    };
    let suffix = format!(" [see \"{title}\"]");
    let values = values.iter().collect();
    (suffix, Some(ValueList { title, values }))
}

/// First unused compact heading (`values 1`, `values 2`, …) for a value list
/// whose natural `--flag values` heading would crowd out its row.
fn short_value_title(lists: &[ValueList<'_>]) -> String {
    (1usize..)
        .map(|index| format!("values {index}"))
        .find(|title| !lists.iter().any(|list| list.title == *title))
        .unwrap_or_else(|| "values".to_string())
}

/// Cap a rendered flag or positional label when its full spelling would leave
/// too little room for the row's help text, facts and value reference within
/// [`LINE_COLUMNS`]. Clap keeps the full spelling for parsing; only the help
/// row is shortened.
fn fit_label(
    full_label: &str,
    help_width: usize,
    facts_width: usize,
    suffix_width: usize,
) -> String {
    let trailing = if help_width > 0 {
        GROUP_GAP + help_width.min(MIN_OPTION_HELP_WIDTH) + facts_width + suffix_width
    } else if facts_width + suffix_width > 0 {
        // `argument_row` strips the leading space of `facts`/`suffix` when help is empty.
        GROUP_GAP + (facts_width + suffix_width).saturating_sub(1)
    } else {
        0
    };
    truncate_label(full_label, LINE_COLUMNS.saturating_sub(trailing))
}

/// Shorten `label` to at most `max_width` columns with `…`, keeping any
/// trailing value placeholder (` <VALUE>`, `[=<BOOL>]`) or positional closing
/// delimiter when enough room remains for the start of the name.
fn truncate_label(label: &str, max_width: usize) -> String {
    if display_width(label) <= max_width {
        return label.to_string();
    }
    if max_width == 0 {
        return String::new();
    }
    let trimmed = label.trim_start();
    let indent_len = label.len() - trimmed.len();
    let (head, tail) = if trimmed.starts_with('-') {
        match trimmed.find(['<', '[', '=']) {
            Some(pos) => {
                let spelling_end = trimmed[..pos].trim_end().len();
                (
                    &label[..indent_len + spelling_end],
                    &trimmed[spelling_end..],
                )
            }
            None => (label, ""),
        }
    } else if let Some(rest) = trimmed.strip_suffix("]...") {
        (&label[..indent_len + rest.len()], "]...")
    } else if let Some(rest) = trimmed.strip_suffix(">...") {
        (&label[..indent_len + rest.len()], ">...")
    } else if let Some(rest) = trimmed.strip_suffix(']') {
        (&label[..indent_len + rest.len()], "]")
    } else if let Some(rest) = trimmed.strip_suffix('>') {
        (&label[..indent_len + rest.len()], ">")
    } else {
        (label, "")
    };

    let tail_width = display_width(tail);
    let indent_width = display_width(&label[..indent_len]);
    let min_head_width = indent_width + 4;
    if !tail.is_empty() && tail_width + min_head_width <= max_width {
        let kept = prefix_within(head, max_width - tail_width - 1);
        return format!("{kept}…{tail}");
    }
    let kept = prefix_within(label, max_width.saturating_sub(1));
    format!("{kept}…")
}

/// The environment variable, default and aliases of `arg`, in clap's order.
fn facts(arg: &Arg) -> String {
    let mut out = String::new();
    if !arg.is_hide_env_set()
        && let Some(name) = arg.get_env()
    {
        let _ = write!(out, " [env: {}]", name.to_string_lossy());
    }
    let defaults = arg.get_default_values();
    if arg.get_action().takes_values() && !arg.is_hide_default_value_set() && !defaults.is_empty() {
        let shown: Vec<String> = defaults
            .iter()
            .map(|value| {
                let value = value.to_string_lossy();
                if value.is_empty() || value.contains(char::is_whitespace) {
                    format!("{value:?}")
                } else {
                    value.into_owned()
                }
            })
            .collect();
        let _ = write!(out, " [default: {}]", shown.join(" "));
    }
    let shorts = arg.get_visible_short_aliases().unwrap_or_default();
    let longs = arg.get_visible_aliases().unwrap_or_default();
    let aliases: Vec<String> = shorts
        .iter()
        .map(|short| format!("-{short}"))
        .chain(longs.iter().map(|long| format!("--{long}")))
        .collect();
    if !aliases.is_empty() {
        let _ = write!(out, " [aliases: {}]", aliases.join(", "));
    }
    out
}

/// The indented flag or value name. Long flags line up whether or not they
/// have a short form.
fn argument_label(arg: &Arg) -> String {
    let arg = &printable(arg);
    match (arg.get_short(), arg.get_long()) {
        (Some(short), Some(_)) => format!("  -{short}, {arg}"),
        (None, Some(_)) => format!("      {arg}"),
        _ => format!("  {arg}"),
    }
}

/// `arg` with the value count clap gives it while building the tree. An
/// argument without one cannot be printed.
fn printable(arg: &Arg) -> Arg {
    let arg = arg.clone();
    if arg.get_num_args().is_some() {
        return arg;
    }
    let count = if arg.get_action().takes_values() {
        arg.get_value_names().map_or(1, <[_]>::len)
    } else {
        0
    };
    arg.num_args(count)
}

/// Clap adds the help flag while building, after these rows are rendered.
fn help_row(command: &Command) -> Row {
    let detailed = command.get_long_about().is_some() || command.get_after_long_help().is_some();
    let text = if detailed {
        "Print help (-h prints a summary)"
    } else {
        "Print help"
    };
    Row {
        label: "  -h, --help".to_string(),
        text: text.to_string(),
    }
}

/// The column where most rows can start their text and still end within
/// [`LINE_COLUMNS`]; the leftmost such column.
fn text_column(rows: &[Row]) -> usize {
    let fits = |column: usize| {
        rows.iter()
            .filter(|row| starts_at(row, column) == column)
            .count()
    };
    let candidates = rows.iter().map(|row| display_width(&row.label) + GROUP_GAP);
    candidates
        .max_by_key(|column| (fits(*column), std::cmp::Reverse(*column)))
        .unwrap_or(0)
}

/// Where `row` starts its text: at `column`, or right after its flag when the
/// flag is too long for the column or the line would pass [`LINE_COLUMNS`].
fn starts_at(row: &Row, column: usize) -> usize {
    let after_flag = display_width(&row.label) + GROUP_GAP;
    if after_flag <= column && column + display_width(&row.text) <= LINE_COLUMNS {
        column
    } else {
        after_flag
    }
}

/// Lay rows out with most texts in one column. On a terminal too narrow for
/// the line, the text wraps under itself, or goes below the flag when too little
/// room is left beside it.
fn lay_out_rows(command: &Command, rows: &[Row], width: usize) -> String {
    let column = text_column(rows);
    let literal = command.get_styles().get_literal();
    let lines: Vec<String> = rows
        .iter()
        .map(|row| {
            let label_width = display_width(&row.label);
            if row.text.is_empty() {
                return style_label(&row.label, literal);
            }
            let start = starts_at(row, column);
            let label = style_label(&row.label, literal);
            if width == 0 || start + display_width(&row.text) <= width {
                let gap = " ".repeat(start - label_width);
                return format!("{label}{gap}{}", row.text);
            }
            let hang = if width.saturating_sub(start) >= MIN_OPTION_HELP_WIDTH {
                start
            } else {
                STACKED_INDENT.min(width.saturating_sub(1))
            };
            let text = wrap_hanging(&" ".repeat(hang), &row.text, hang, width, Overflow::Keep);
            if hang == start {
                let gap = " ".repeat(start - label_width);
                format!("{label}{gap}{}", text.trim_start())
            } else {
                format!("{label}\n{text}")
            }
        })
        .collect();
    lines.join("\n")
}

/// Style the flag spelling, leaving its indent and value name plain.
fn style_label(label: &str, literal: &clap::builder::styling::Style) -> String {
    let flag = label.trim_start();
    let indent = &label[..label.len() - flag.len()];
    if !flag.starts_with('-') {
        return label.to_string();
    }
    let end = flag.find(['<', '[', '=']).unwrap_or(flag.len());
    let spelling = flag[..end].trim_end();
    let rest = &flag[spelling.len()..];
    format!("{indent}{literal}{spelling}{literal:#}{rest}")
}

/// The body of a value heading: one row per value when any has an explanation,
/// else the names in a comma-separated paragraph.
fn value_rows(values: &[&PossibleValue], width: usize) -> String {
    let width = if width == 0 {
        LINE_COLUMNS
    } else {
        width.min(LINE_COLUMNS)
    };
    if values.iter().all(|value| value.get_help().is_none()) {
        let names: Vec<&str> = values.iter().map(|value| value.get_name()).collect();
        return wrap_hanging("  ", &names.join(", "), 2, width, Overflow::Keep);
    }
    let column = values
        .iter()
        .map(|value| display_width(value.get_name()))
        .max()
        .unwrap_or(0)
        + 2
        + GROUP_GAP;
    let rows: Vec<String> = values
        .iter()
        .map(|value| {
            let name = value.get_name();
            let Some(help) = value.get_help() else {
                return format!("  {name}");
            };
            let gap = " ".repeat(column - 2 - display_width(name));
            let prefix = format!("  {name}{gap}");
            wrap_hanging(&prefix, &help.to_string(), column, width, Overflow::Keep)
        })
        .collect();
    rows.join("\n")
}

/// Cut each argument's help at a word boundary so its row fits
/// [`LINE_COLUMNS`]. For one command's arguments whose text comes from a plugin
/// manifest, which nothing bounds; built-in texts are written to fit. `args`
/// must be in the order the command takes them: a row may name the value
/// heading of an earlier argument, which can be wider than its own.
pub(crate) fn fit_option_texts(args: Vec<Arg>) -> Vec<Arg> {
    let values: Vec<Vec<PossibleValue>> = args.iter().map(listed_values).collect();
    let mut lists: Vec<ValueList<'_>> = Vec::new();
    args.into_iter()
        .zip(&values)
        .map(|(arg, values)| {
            let arg = fit_option_text(arg, values, &lists);
            // Take the heading from the row as it will render: the cut text may
            // leave room for the values that the full text did not.
            lists.extend(argument_row(&arg, values, &lists).1);
            arg
        })
        .collect()
}

/// [`fit_option_texts`] for one argument following those that own `lists`.
fn fit_option_text<'a>(arg: Arg, values: &'a [PossibleValue], lists: &[ValueList<'a>]) -> Arg {
    let Some(help) = arg.get_help().map(ToString::to_string) else {
        return arg;
    };
    let flat = help.split_whitespace().collect::<Vec<_>>().join(" ");
    let full_label = argument_label(&arg);
    let label_width = display_width(&full_label);
    let flat_width = display_width(&flat);
    let facts_width = display_width(&facts(&arg));
    let (suffix, _) = value_suffix(&arg, values, lists, label_width, flat_width, facts_width);
    let suffix_width = display_width(&suffix);
    let shown_label_width = display_width(&fit_label(
        &full_label,
        flat_width,
        facts_width,
        suffix_width,
    ));
    let room =
        LINE_COLUMNS.saturating_sub(shown_label_width + GROUP_GAP + facts_width + suffix_width);
    if flat_width <= room {
        return arg.help(flat);
    }
    let head = prefix_within(&flat, room.saturating_sub(1));
    let kept = head.rfind(' ').map_or(head, |space| &head[..space]);
    arg.help(format!("{kept}…"))
}

/// The longest prefix of `text` at most `columns` wide. It measures whole
/// prefixes because an emoji sequence can be wider than its chars summed.
fn prefix_within(text: &str, columns: usize) -> &str {
    let end = text
        .char_indices()
        .map(|(start, ch)| start + ch.len_utf8())
        .take_while(|&end| display_width(&text[..end]) <= columns)
        .last()
        .unwrap_or(0);
    &text[..end]
}
