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

mod footer;
mod global;
mod group;
mod option_row;

pub(crate) use self::footer::hang_wrap_footers;
pub(crate) use self::global::compact_globals;
pub(crate) use self::group::{
    MAX_GROUP_COMMANDS, plugin_group_help_template, root_help_template, run_help_template,
    task_help_template,
};
#[cfg(test)]
pub(crate) use self::option_row::LINE_COLUMNS;
pub(crate) use self::option_row::{fit_option_texts, install_option_rows};

/// Fewest columns an aligned explanation needs to wrap into readable phrases.
/// A shared description column that leaves less than this stacks the block's
/// explanations under their commands instead of wrapping them a word per line.
const MIN_EXPLANATION_WIDTH: usize = 24;

/// Spaces before a grouped row.
const GROUP_INDENT: usize = 2;

/// Minimum spaces between the longest name and its description.
const GROUP_GAP: usize = 2;
