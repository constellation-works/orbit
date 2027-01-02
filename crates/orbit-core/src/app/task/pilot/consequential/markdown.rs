//! Read a description's Markdown: its blocks, its sentences and the
//! underscores that inline code keeps literal.

use std::ops::Range;

use super::{joins_after, joins_before};

/// Stands in for a literal underscore at the edge of an inline-code identifier.
/// A digit is a word byte, so the identifier stays one word and no emphasis
/// rule bounds or trims it.
const LITERAL_UNDERSCORE: char = '0';

/// One source line with its indentation and blockquote markers removed.
struct Line<'a> {
    /// The line is inside a blockquote (`>`).
    quoted: bool,
    content: &'a str,
}

impl<'a> Line<'a> {
    fn from_text(line: &'a str) -> Self {
        let mut rest = line.trim_start();
        let quoted = rest.starts_with('>');
        while let Some(after) = rest.strip_prefix('>') {
            rest = after.trim_start();
        }
        Self {
            quoted,
            content: rest.trim_end(),
        }
    }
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
/// stays one sentence. Blank lines, headings, list items, table rows and a
/// blockquote that opens after plain text still end a block [ORB-25039].
pub(super) fn blocks(description: &str) -> Vec<String> {
    let lines: Vec<Line<'_>> = description.lines().map(Line::from_text).collect();
    let table_rows = markdown_table_rows(&lines);
    let mut blocks = Vec::new();
    let mut current = String::new();
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            if block_boundary(
                &lines[index - 1],
                line,
                table_rows[index - 1],
                table_rows[index],
            ) {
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
/// [ORB-45324]. An underscore inside a word stays.
pub(super) fn resolve_underscores(block: &str) -> String {
    let bytes = block.as_bytes();
    let spans = code_spans(bytes);
    block
        .char_indices()
        .filter_map(|(at, character)| {
            if character != '_' || (joins_before(bytes, at) && joins_after(bytes, at + 1)) {
                Some(character)
            } else if spans.iter().any(|span| span.contains(&at)) {
                Some(LITERAL_UNDERSCORE)
            } else {
                None
            }
        })
        .collect()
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
