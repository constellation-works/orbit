//! Word boundaries and character-safe slicing.

/// Whether `term` occurs in `haystack` as whole words. An underscore joins a
/// word only when a letter or digit lies beyond it, so a snake_case identifier
/// is one word and its parts do not match alone [F2026-12-666].
/// [`resolve_underscores`](super::markdown::resolve_underscores) has already
/// settled the ones at a word's edge. Punctuation, hyphens, quotes and
/// backticks bound a term too.
pub(super) fn contains_term(haystack: &str, term: &str) -> bool {
    haystack.match_indices(term).any(|(at, matched)| {
        let end = at + matched.len();
        !joins_before(haystack, at) && !joins_after(haystack, end)
    })
}

/// Whether the word continues before `at`, past any run of underscores.
pub(super) fn joins_before(text: &str, at: usize) -> bool {
    text[..at]
        .trim_end_matches('_')
        .chars()
        .next_back()
        .is_some_and(is_word_char)
}

/// Whether the word continues from `end`, past any run of underscores.
pub(super) fn joins_after(text: &str, end: usize) -> bool {
    text[end..]
        .trim_start_matches('_')
        .chars()
        .next()
        .is_some_and(is_word_char)
}

/// A letter or digit of any alphabet, or the combining accent of a decomposed
/// letter.
fn is_word_char(character: char) -> bool {
    character.is_alphanumeric() || ('\u{300}'..='\u{36f}').contains(&character)
}

pub(super) fn floor_char(text: &str, mut index: usize) -> usize {
    if index > text.len() {
        return text.len();
    }
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

pub(super) fn ceil_char(text: &str, mut index: usize) -> usize {
    if index > text.len() {
        return text.len();
    }
    while index < text.len() && !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

pub(super) fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        text.chars().take(max).collect()
    }
}
