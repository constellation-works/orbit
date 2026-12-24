//! Compact inherited options without changing a command's own help.
//!
//! Grouped command lists share one layout in [`group`]: a single description
//! column per template derived from the longest command name in that template,
//! plus a two-space gap. On a terminal the descriptions wrap to the available
//! width with continuation lines indented to the column, or stack with a
//! smaller indent when the terminal is narrow. Off a terminal (width 0, the
//! piped/golden path) every row stays on one line. The column is computed from
//! the real names, not hand-typed spaces, so a longer name widens the column
//! instead of drifting [ORB-19912].
//!
//! The [`option_row`] module renders each argument on one line and has every
//! command's template print the rows.
//!
//! What Clap still renders (about text, its command lists) is wrapped by Clap
//! itself once `wrap_help` is on and the command
//! carries the sink width. Footer text is the exception: Clap re-flows a long
//! footer line from column 0, which strands a continuation of an indented
//! example away from its command, so [`hang_wrap_footers`] wraps footers first.

mod group;
mod option_row;

use clap::{Command, Id};

use crate::output::common::wrap::{Overflow, display_width, wrap_hanging};

pub(crate) use self::group::{
    MAX_GROUP_COMMANDS, plugin_group_help_template, root_help_template, run_help_template,
    task_help_template,
};
#[cfg(test)]
pub(crate) use self::option_row::LINE_COLUMNS;
pub(crate) use self::option_row::{fit_option_texts, install_option_rows};

/// Extra columns a continuation sits under the line it continues, when that
/// line is itself indented.
const HANG_INDENT: usize = 2;

/// Fewest columns an aligned explanation needs to wrap into readable phrases.
/// A shared description column that leaves less than this stacks the block's
/// explanations under their commands instead of wrapping them a word per line.
const MIN_EXPLANATION_WIDTH: usize = 24;

/// Spaces before a grouped row.
const GROUP_INDENT: usize = 2;

/// Minimum spaces between the longest name and its description.
const GROUP_GAP: usize = 2;

/// Render the inherited options as a compact reference instead, ahead of any
/// existing footer. Root help remains the source of their full descriptions.
pub(crate) fn compact_globals(mut command: Command, global_ids: &[Id]) -> Command {
    let mut section = String::from("Global options (see 'orbit --help' for descriptions):");
    for id in global_ids {
        if let Some(arg) = command.get_arguments().find(|arg| arg.get_id() == id) {
            section.push_str(&format!("\n  --{}", arg.get_long().unwrap_or(id.as_str())));
            if arg.get_action().takes_values() {
                let value = arg
                    .get_value_names()
                    .and_then(|names| names.first())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| id.as_str().to_uppercase());
                section.push_str(&format!(" <{value}>"));
            }
        }
    }
    let short = match command.get_after_help() {
        Some(footer) => format!("{section}\n\n{footer}"),
        None => section.clone(),
    };
    let long = command
        .get_after_long_help()
        .map(|footer| format!("{section}\n\n{footer}"));
    for id in global_ids {
        // Keep the flags in usage and suggestions; only their help is custom.
        command = command.mut_arg(id, |arg| arg.hide_short_help(true).hide_long_help(true));
    }
    command = command.after_help(short);
    if let Some(long) = long {
        command = command.after_long_help(long);
    }
    command
}

/// Wrap every footer in `command`'s tree to `width` columns with a hanging
/// indent: a continuation of an indented line sits two columns deeper than the
/// line it continues, so it stays with its example. Width `0` (piped) leaves
/// the footers untouched.
pub(crate) fn hang_wrap_footers(mut command: Command, width: usize) -> Command {
    if width == 0 {
        return command;
    }
    if let Some(footer) = command.get_after_help().map(ToString::to_string) {
        command = command.after_help(hang_wrap_text(&footer, width));
    }
    if let Some(footer) = command.get_after_long_help().map(ToString::to_string) {
        command = command.after_long_help(hang_wrap_text(&footer, width));
    }
    let names: Vec<String> = command
        .get_subcommands()
        .map(|sub| sub.get_name().to_string())
        .collect();
    for name in names {
        command = command.mut_subcommand(name, |sub| hang_wrap_footers(sub, width));
    }
    command
}

/// Wrap the lines of `text` that are wider than `width` at word boundaries.
/// Lines that fit are left exactly as written, so aligned columns survive. A
/// prose paragraph hard-wrapped in the source (unindented lines, each ending
/// mid-sentence) is re-flowed as one when any of its lines is too wide, so the
/// narrow wrap does not leave a ragged stub after every source line break.
///
/// Contiguous indented lines form a block. When such a block holds an aligned
/// two-column layout (two or more rows starting their description at the same
/// column) and any row is too wide, the overflowing aligned rows keep that
/// shared column: their explanation wraps with continuation lines indented to
/// the column. When the column leaves under `MIN_EXPLANATION_WIDTH` columns,
/// every aligned row of the block stacks onto its own indented lines instead,
/// so the block keeps one layout. Single-column rows in the same block keep the
/// plain hanging indent.
fn hang_wrap_text(text: &str, width: usize) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut paragraph: Vec<&str> = Vec::new();
    let mut block: Vec<&str> = Vec::new();
    let flush_paragraph = |paragraph: &mut Vec<&str>, out: &mut Vec<String>| {
        if paragraph.iter().any(|line| display_width(line) > width) {
            out.push(hang_wrap_line(&paragraph.join(" "), width));
        } else {
            out.extend(paragraph.iter().map(|line| line.to_string()));
        }
        paragraph.clear();
    };
    let flush_block = |block: &mut Vec<&str>, out: &mut Vec<String>| {
        if !block.is_empty() {
            hang_wrap_block(block, width, out);
            block.clear();
        }
    };
    for line in text.split('\n') {
        let prose = !line.is_empty() && !line.starts_with(' ');
        if prose {
            flush_block(&mut block, &mut out);
            paragraph.push(line);
            // A line that ends a sentence or introduces a list closes its paragraph.
            if line.ends_with(['.', ':', ';']) {
                flush_paragraph(&mut paragraph, &mut out);
            }
            continue;
        }
        flush_paragraph(&mut paragraph, &mut out);
        if line.is_empty() {
            flush_block(&mut block, &mut out);
            out.push(String::new());
            continue;
        }
        block.push(line);
    }
    flush_paragraph(&mut paragraph, &mut out);
    flush_block(&mut block, &mut out);
    out.join("\n")
}

/// Char-index where an indented two-column row starts its description, if the
/// line holds a command, a run of two or more spaces, then an explanation.
fn aligned_description_column(line: &str) -> Option<usize> {
    let chars: Vec<char> = line.chars().collect();
    let lead = chars.iter().take_while(|c| **c == ' ').count();
    if lead == 0 || lead >= chars.len() {
        return None;
    }
    if !chars[lead..].iter().any(|c| *c != ' ') {
        return None;
    }
    let mut index = lead;
    while index < chars.len() {
        if chars[index] != ' ' {
            index += 1;
            continue;
        }
        let run_start = index;
        while index < chars.len() && chars[index] == ' ' {
            index += 1;
        }
        let run_len = index - run_start;
        if run_len >= 2 && chars[lead..run_start].iter().any(|c| *c != ' ') && index < chars.len() {
            return Some(index);
        }
    }
    None
}

/// Wrap one block of contiguous indented lines. Blocks without a shared
/// description column, or where every row fits, keep the previous per-line
/// behavior so piped and wide output stays byte-identical.
fn hang_wrap_block(block: &[&str], width: usize, out: &mut Vec<String>) {
    if block.iter().all(|line| display_width(line) <= width) {
        out.extend(block.iter().map(|line| line.to_string()));
        return;
    }
    let mut counts = std::collections::BTreeMap::new();
    for line in block {
        if let Some(column) = aligned_description_column(line) {
            *counts.entry(column).or_insert(0usize) += 1;
        }
    }
    let Some((&column, _)) = counts.iter().max_by_key(|(_, count)| **count) else {
        for line in block {
            out.push(hang_wrap_line(line, width));
        }
        return;
    };
    if counts.get(&column).is_none_or(|count| *count < 2) {
        for line in block {
            out.push(hang_wrap_line(line, width));
        }
        return;
    }
    // Too little room beside the shared column would wrap the explanations a
    // word per line, so the block stacks all of them: one layout per block.
    let stack_block = width.saturating_sub(column) < MIN_EXPLANATION_WIDTH;
    for line in block {
        let aligned = aligned_description_column(line) == Some(column);
        if aligned && stack_block {
            out.push(hang_stack_aligned_row(line, column, width));
        } else if display_width(line) <= width {
            out.push(line.to_string());
        } else if aligned {
            out.push(hang_wrap_aligned_row(line, column, width));
        } else {
            out.push(hang_wrap_line(line, width));
        }
    }
}

/// Split an aligned row at its shared description `column` into the command
/// text, padding included, and the trimmed explanation. `None` when the row has
/// no explanation at that column.
fn split_aligned_row(line: &str, column: usize) -> Option<(String, String)> {
    let chars: Vec<char> = line.chars().collect();
    if column == 0 || column >= chars.len() {
        return None;
    }
    let prefix: String = chars[..column].iter().collect();
    let explanation: String = chars[column..].iter().collect();
    let explanation = explanation.trim();
    if explanation.is_empty() {
        return None;
    }
    Some((prefix, explanation.to_string()))
}

/// Stack one aligned row at any width: the command on its own line and its
/// explanation wrapped beneath it. Used when the shared column leaves too little
/// room to read the explanation beside the command.
fn hang_stack_aligned_row(line: &str, column: usize, width: usize) -> String {
    let Some((prefix, explanation)) = split_aligned_row(line, column) else {
        return hang_wrap_line(line, width);
    };
    let lead = line.chars().take_while(|c| *c == ' ').count();
    stack_aligned_row(&prefix, &explanation, lead, width)
}

/// The command on its own line (wrapped itself when it alone overflows), then
/// the explanation stacked beneath it.
fn stack_aligned_row(prefix: &str, explanation: &str, lead: usize, width: usize) -> String {
    let command = prefix.trim_end();
    let mut stacked = if display_width(command) > width {
        hang_wrap_line(command, width)
    } else {
        command.to_string()
    };
    stacked.push('\n');
    stacked.push_str(&hang_wrap_stacked_explanation(explanation, lead, width));
    stacked
}

/// Wrap one over-wide aligned row keeping its shared description `column`.
/// The explanation wraps with continuations indented to the column; when the
/// column leaves no room, or the first word cannot fit beside it, the explanation
/// stacks onto its own indented lines.
fn hang_wrap_aligned_row(line: &str, column: usize, width: usize) -> String {
    let Some((prefix, explanation)) = split_aligned_row(line, column) else {
        return hang_wrap_line(line, width);
    };
    let explanation = explanation.as_str();
    let lead = line.chars().take_while(|c| *c == ' ').count();
    if width <= column
        || explanation
            .split_whitespace()
            .next()
            .is_none_or(|word| display_width(word) > width - column)
    {
        return stack_aligned_row(&prefix, explanation, lead, width);
    }
    wrap_hanging(&prefix, explanation, column, width, Overflow::Keep)
}

/// Wrap a stacked explanation onto its own lines indented past `lead`.
fn hang_wrap_stacked_explanation(explanation: &str, lead: usize, width: usize) -> String {
    let indent = lead + HANG_INDENT;
    let indent = if indent + 1 >= width {
        lead.min(width.saturating_sub(1))
    } else {
        indent
    };
    wrap_hanging(
        &" ".repeat(indent),
        explanation,
        indent,
        width,
        Overflow::Keep,
    )
}

fn hang_wrap_line(line: &str, width: usize) -> String {
    if display_width(line) <= width {
        return line.to_string();
    }
    let lead = line.chars().take_while(|c| *c == ' ').count();
    let continuation = if lead > 0 { lead + HANG_INDENT } else { 0 };
    // A hang so deep it leaves no room would never make progress; fall back to
    // the line's own indent.
    let continuation = if continuation + 1 >= width {
        lead.min(width.saturating_sub(1))
    } else {
        continuation
    };
    wrap_hanging(
        &" ".repeat(lead.min(width.saturating_sub(1))),
        line,
        continuation,
        width,
        Overflow::Keep,
    )
}
