//! Read a description's Markdown: its blocks, its sentences and the
//! underscores that inline code keeps literal.

use std::ops::Range;

use super::{joins_after, joins_before};

/// Stands in for a literal underscore at the edge of an inline-code identifier.
/// A digit is a word byte, so the identifier stays one word and no emphasis
/// rule bounds or trims it.
const LITERAL_UNDERSCORE: char = '0';

/// A block with emphasis underscores removed. `text` keeps literal edge
/// underscores from inline code as `_` so modifier comparisons distinguish them
/// from digits; `scan` substitutes a word byte at those same offsets so
/// boundary checks keep those identifiers as single words.
pub(super) struct ResolvedBlock {
    pub(super) text: String,
    pub(super) scan: String,
}

/// One source line with its indentation and blockquote markers removed.
struct Line<'a> {
    /// The line is inside a blockquote (`>`).
    quoted: bool,
    /// Leading indentation permits a CommonMark fenced code block (at most 3
    /// spaces, no leading tab).
    fence_indent_ok: bool,
    content: &'a str,
}

impl<'a> Line<'a> {
    fn from_text(line: &'a str) -> Self {
        let mut rest = line;
        let mut quoted = false;
        while let Some(after) = rest.trim_start().strip_prefix('>') {
            quoted = true;
            rest = after.strip_prefix(' ').unwrap_or(after);
        }
        Self {
            quoted,
            fence_indent_ok: has_fence_indent(rest),
            content: rest.trim(),
        }
    }
}

/// Opening delimiter of a CommonMark fenced code block.
#[derive(Clone, Copy)]
struct Fence {
    ch: u8,
    len: usize,
    quoted: bool,
}

/// Sentences of a description, each with its whitespace collapsed. Sentence
/// punctuation ends a sentence, and so does the end of its block.
pub(super) fn sentences(description: &str) -> Vec<String> {
    blocks(description)
        .iter()
        .flat_map(|block| split_sentences(block))
        .collect()
}

/// Blocks of a description. A soft line break inside a paragraph, list item or
/// blockquote is a space, so a convention wrapped over `>` continuation lines
/// stays one sentence. Blank lines, headings, list items, table rows, fenced
/// code blocks and a blockquote that opens after plain text still end a block
/// [ORB-25039].
pub(super) fn blocks(description: &str) -> Vec<String> {
    let lines: Vec<Line<'_>> = description.lines().map(Line::from_text).collect();
    let table_rows = markdown_table_rows(&lines);
    let mut blocks = Vec::new();
    let mut current = String::new();
    let mut active_fence: Option<Fence> = None;
    let mut fence_closed = false;
    for (index, line) in lines.iter().enumerate() {
        let exited_quoted_fence = active_fence.is_some_and(|fence| fence.quoted && !line.quoted);
        if exited_quoted_fence {
            active_fence = None;
        }
        let new_block = if let Some(fence) = active_fence {
            if is_closing_fence(line, fence) {
                active_fence = None;
                fence_closed = true;
            }
            false
        } else {
            let opening = opening_fence(line);
            let boundary = index > 0
                && (exited_quoted_fence
                    || fence_closed
                    || opening.is_some()
                    || block_boundary(
                        &lines[index - 1],
                        line,
                        table_rows[index - 1],
                        table_rows[index],
                    ));
            fence_closed = false;
            active_fence = opening;
            boundary
        };
        if index > 0 {
            if new_block {
                blocks.push(std::mem::take(&mut current));
            } else {
                current.push(' ');
            }
        }
        current.push_str(line.content);
    }
    blocks.push(current);
    blocks
}

pub(super) fn split_sentences(block: &str) -> Vec<String> {
    block
        .split(['.', '!', '?'])
        .map(normalize_whitespace)
        .filter(|sentence| !sentence.is_empty())
        .collect()
}

/// Settle the underscores at the edge of a block's words, so emphasized prose
/// reads exactly like plain prose. Inline code keeps them literally: `_policy`
/// and `keep_` are identifiers, not a policy noun or a resolution verb
/// [ORB-45323]. Anywhere else they are Markdown emphasis and are dropped, for
/// every term and phrase alike: "not _undecided_" is "not undecided"
/// [ORB-45324]. An underscore inside a word stays, whatever alphabet the
/// letters beside it belong to.
pub(super) fn resolve_underscores(block: &str) -> ResolvedBlock {
    let bytes = block.as_bytes();
    let spans = code_spans(bytes);
    let mut text = String::with_capacity(block.len());
    let mut scan = String::with_capacity(block.len());
    for (at, character) in block.char_indices() {
        if character != '_' || (joins_before(block, at) && joins_after(block, at + 1)) {
            text.push(character);
            scan.push(character);
        } else if spans.iter().any(|span| span.contains(&at)) {
            text.push('_');
            scan.push(LITERAL_UNDERSCORE);
        }
    }
    ResolvedBlock { text, scan }
}

/// Contents of a block's inline code spans. A span opens and closes with
/// backtick runs of one length; an unmatched or backslash-escaped backtick is
/// literal text.
fn code_spans(bytes: &[u8]) -> Vec<Range<usize>> {
    let run_end = |from: usize| {
        from + bytes[from..]
            .iter()
            .take_while(|&&byte| byte == b'`')
            .count()
    };
    let mut spans = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 2,
            b'`' => {
                let start = run_end(index);
                let length = start - index;
                let mut from = start;
                index = start;
                while let Some(found) = bytes[from..].iter().position(|&byte| byte == b'`') {
                    let close = from + found;
                    from = run_end(close);
                    if from - close == length {
                        spans.push(start..close);
                        index = from;
                        break;
                    }
                }
            }
            _ => index += 1,
        }
    }
    spans
}

/// Whether a line has CommonMark fence indentation (at most 3 spaces, no tab).
fn has_fence_indent(raw: &str) -> bool {
    let mut spaces = 0;
    for byte in raw.bytes() {
        match byte {
            b' ' => {
                spaces += 1;
                if spaces > 3 {
                    return false;
                }
            }
            b'\t' => return false,
            _ => return true,
        }
    }
    false
}

/// Opening fence of a CommonMark backtick or tilde code block. A backtick
/// info string may not contain backticks.
fn opening_fence(line: &Line<'_>) -> Option<Fence> {
    if !line.fence_indent_ok {
        return None;
    }
    let bytes = line.content.as_bytes();
    let ch = *bytes.first()?;
    if !matches!(ch, b'`' | b'~') {
        return None;
    }
    let len = bytes.iter().take_while(|&&byte| byte == ch).count();
    if len < 3 {
        return None;
    }
    if ch == b'`' && bytes[len..].contains(&b'`') {
        return None;
    }
    Some(Fence {
        ch,
        len,
        quoted: line.quoted,
    })
}

/// Closing fence of the active CommonMark code block. Trailing whitespace is
/// already stripped from `line.content`.
fn is_closing_fence(line: &Line<'_>, fence: Fence) -> bool {
    if !line.fence_indent_ok {
        return false;
    }
    let bytes = line.content.as_bytes();
    let count = bytes.iter().take_while(|&&byte| byte == fence.ch).count();
    count >= fence.len && count == bytes.len()
}

/// Whether a line break between two lines ends the sentence. A soft break
/// inside a paragraph, list item or blockquote does not.
fn block_boundary(
    previous: &Line<'_>,
    next: &Line<'_>,
    previous_is_table_row: bool,
    next_is_table_row: bool,
) -> bool {
    previous.content.is_empty()
        || next.content.is_empty()
        || previous_is_table_row
        || next_is_table_row
        || previous.content.starts_with('#')
        || opens_block(next.content)
        || (next.quoted && !previous.quoted)
}

/// Mark rows in a Markdown table whose delimiter row establishes the table.
/// This handles both table styles with and without leading or trailing pipes.
fn markdown_table_rows(lines: &[Line<'_>]) -> Vec<bool> {
    let mut rows = vec![false; lines.len()];
    for (index, line) in lines.iter().enumerate() {
        if !is_table_delimiter_row(line.content) || index == 0 {
            continue;
        }
        let header = &lines[index - 1];
        if header.content.is_empty() || !header.content.contains('|') {
            continue;
        }
        rows[index - 1] = true;
        rows[index] = true;
        for (row, line) in lines.iter().enumerate().skip(index + 1) {
            if line.content.is_empty() || !line.content.contains('|') {
                break;
            }
            rows[row] = true;
        }
    }
    rows
}

fn is_table_delimiter_row(content: &str) -> bool {
    let cells: Vec<_> = content
        .split('|')
        .map(str::trim)
        .filter(|cell| !cell.is_empty())
        .collect();
    cells.len() >= 2
        && cells.iter().all(|cell| {
            let alignment = cell.trim_matches(':');
            !alignment.is_empty() && alignment.chars().all(|character| character == '-')
        })
}

/// A line that begins its own block: a table row, a heading or a list item.
fn opens_block(content: &str) -> bool {
    if content.starts_with(['|', '#']) {
        return true;
    }
    let digits = content.bytes().take_while(u8::is_ascii_digit).count();
    let after_marker = if digits > 0 {
        content[digits..].strip_prefix(['.', ')'])
    } else {
        content.strip_prefix(['-', '*', '+'])
    };
    after_marker.is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
}

pub(super) fn normalize_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
