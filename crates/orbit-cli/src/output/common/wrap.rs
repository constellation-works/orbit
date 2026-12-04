//! The one word-wrapping engine for terminal prose.
//!
//! Every width here is a terminal display width (`unicode_width`), never a
//! scalar count, so wide glyphs wrap the same way everywhere. Callers keep
//! their own layout recognition (help's aligned columns, config's blurb
//! column, doctor's `Fix:` prefix) and hand the mechanics to these functions.

use comfy_table::{Cell, ColumnConstraint, ContentArrangement, Table, Width, presets};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// What [`wrap_hanging`] does with a word the line cannot hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Overflow {
    /// Hard-split a word wider than a whole line. A first word too wide for
    /// the first line's remainder moves whole to a continuation when it fits
    /// there; otherwise the split starts on the first line.
    Split,
    /// Never split. A first word that does not fit after the prefix moves to
    /// a continuation, leaving the prefix alone on the first line; a word
    /// wider than a continuation overflows on a line of its own.
    Move,
    /// Never split. The first word stays on the first line even when it
    /// overflows; later words wider than a line overflow on their own line.
    Keep,
}

/// Display width of `text` in terminal columns.
pub(crate) fn display_width(text: &str) -> usize {
    text.width()
}

/// Split `text` after the longest run of chars whose display width is at most
/// `columns`, always taking at least one char so a wide glyph on a one-column
/// line still makes progress.
pub(crate) fn split_at_width(text: &str, columns: usize) -> (&str, &str) {
    let mut used = 0;
    for (offset, ch) in text.char_indices() {
        let next = used + ch.width().unwrap_or(0);
        if next > columns && offset > 0 {
            return text.split_at(offset);
        }
        used = next;
    }
    (text, "")
}

/// Wrap `text` into lines of at most `width` columns using the table
/// library's display-width-aware wrapping, which preserves internal
/// whitespace and splits only words wider than the whole line. Every line
/// carries `indent` columns of left padding and has trailing whitespace
/// trimmed. Nothing is truncated.
pub(crate) fn wrap_prose_lines(text: &str, width: usize, indent: usize) -> Vec<String> {
    let mut prose = Table::new();
    prose.load_style(presets::NOTHING);
    prose.force_no_tty();
    prose.set_content_arrangement(ContentArrangement::Disabled);
    prose.add_row(vec![Cell::new(text)]);
    if let Some(column) = prose.column_mut(0) {
        column.set_padding((clamp_u16(indent), 0));
        column.set_constraint(ColumnConstraint::Absolute(Width::Fixed(clamp_u16(width))));
    }
    prose
        .lines()
        .map(|line| line.trim_end().to_string())
        .collect()
}

fn clamp_u16(value: usize) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

/// Wrap the whitespace-separated words of `trailing` into chunks: the first
/// holds at most `first_available` columns, later ones at most
/// `rest_available`. The first chunk is empty when its first word moved to a
/// continuation (see [`Overflow`]). There is always at least one chunk.
pub(crate) fn wrap_words(
    trailing: &str,
    first_available: usize,
    rest_available: usize,
    overflow: Overflow,
) -> Vec<String> {
    let first_available = first_available.max(1);
    let rest_available = rest_available.max(1);
    let mut chunks: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut current_width = 0;
    let mut available = first_available;
    for word in trailing.split_whitespace() {
        let mut rest = word;
        loop {
            let rest_width = rest.width();
            if current.is_empty() {
                if rest_width <= available {
                    current.push_str(rest);
                    current_width = rest_width;
                    break;
                }
                let first_word = chunks.is_empty();
                let moves = match overflow {
                    Overflow::Split => rest_width <= rest_available,
                    Overflow::Move => true,
                    Overflow::Keep => false,
                };
                if first_word && moves {
                    chunks.push(String::new());
                    available = rest_available;
                    if rest_width <= available || overflow == Overflow::Move {
                        current.push_str(rest);
                        current_width = rest_width;
                        break;
                    }
                    continue;
                }
                if overflow == Overflow::Split {
                    let (head, tail) = split_at_width(rest, available);
                    chunks.push(head.to_string());
                    available = rest_available;
                    rest = tail;
                    continue;
                }
                // Never split: the word overflows the line it starts.
                current.push_str(rest);
                current_width = rest_width;
                break;
            }
            if current_width + 1 + rest_width <= available {
                current.push(' ');
                current.push_str(rest);
                current_width += 1 + rest_width;
                break;
            }
            chunks.push(std::mem::take(&mut current));
            available = rest_available;
        }
    }
    // A split whose tail is empty already emitted its last chunk; never add a
    // blank chunk after it.
    if !current.is_empty() || chunks.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// Wrap `trailing` after `prefix` into lines of at most `width` columns:
/// the first follows `prefix`, continuations sit at `hanging_indent` columns.
/// Words are separated by single spaces whatever whitespace the input had.
/// When the first word moved to a continuation no gutter is left behind: the
/// first line is the prefix with its trailing whitespace trimmed.
pub(crate) fn wrap_hanging(
    prefix: &str,
    trailing: &str,
    hanging_indent: usize,
    width: usize,
    overflow: Overflow,
) -> String {
    let chunks = wrap_words(
        trailing,
        width.saturating_sub(prefix.width()),
        width.saturating_sub(hanging_indent),
        overflow,
    );
    let mut out = String::new();
    for (index, chunk) in chunks.iter().enumerate() {
        if index > 0 {
            out.push('\n');
            out.push_str(&" ".repeat(hanging_indent));
        } else if chunk.is_empty() && chunks.len() > 1 {
            out.push_str(prefix.trim_end());
        } else {
            out.push_str(prefix);
        }
        out.push_str(chunk);
    }
    out
}
