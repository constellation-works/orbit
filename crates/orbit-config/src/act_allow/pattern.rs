//! An entry's pattern (operator acts §5.1): a line read into words as a
//! command line is, then matched word by word.
//!
//! | In a pattern word | Matches |
//! |---|---|
//! | `*` | Any run of letters, digits, `.`, `_`, `-` and `/` |
//! | `?` | One such character |
//! | A word that is exactly `**` | One word of any content |
//! | Anything else | Itself |
//!
//! A word matched by `*` or `?` cannot begin with `-` and cannot contain
//! `..`. A quoted `*` or `?` is itself.

use super::word::{ReadChar, WILDCARDS, first_shell_character, is_assignment, read_marked, text};

/// One piece of a wildcard word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Piece {
    Literal(char),
    /// `*`: any run of word characters.
    Run,
    /// `?`: one word character.
    One,
}

/// One pattern word.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PatternWord {
    /// A word with no wildcard: matches itself.
    Literal(String),
    /// A word with `*` or `?`.
    Wildcard(Vec<Piece>),
    /// Exactly `**`: one word of any content.
    AnyWord,
}

/// An admitted pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LinePattern {
    words: Vec<PatternWord>,
    shown: Vec<String>,
}

impl LinePattern {
    /// Read `line` as a pattern, or say which rule it breaks.
    pub(super) fn parse(line: &str) -> Result<Self, String> {
        let read = read_marked(line).map_err(|why| format!("the pattern is not plain: {why}"))?;
        if let Some(c) = first_shell_character(&read, WILDCARDS) {
            return Err(format!(
                "the pattern has `{c}` outside quotes; a pattern carries no shell operator, \
                 only the wildcards `*`, `?` and `**`"
            ));
        }
        let words: Vec<PatternWord> = read.iter().map(|word| pattern_word(word)).collect();
        let shown: Vec<String> = read.iter().map(|word| text(word)).collect();
        match words.first() {
            Some(PatternWord::Literal(first)) if is_assignment(first) => Err(format!(
                "the pattern's first word `{first}` is a NAME=value assignment"
            )),
            Some(PatternWord::Literal(_)) => Ok(Self { words, shown }),
            _ => Err(format!(
                "the pattern's first word `{}` has a wildcard; it names the program, written out",
                shown.first().map(String::as_str).unwrap_or_default()
            )),
        }
    }

    /// Why `words` do not match, or `None` when they do.
    pub(super) fn mismatch(&self, words: &[String]) -> Option<String> {
        if words.len() != self.words.len() {
            return Some(format!(
                "the line has {} words; the pattern has {}",
                words.len(),
                self.words.len()
            ));
        }
        self.words
            .iter()
            .zip(words)
            .enumerate()
            .find_map(|(index, (pattern, word))| {
                word_mismatch(pattern, word).map(|why| {
                    format!(
                        "word {} `{word}` does not match `{}`{why}",
                        index + 1,
                        self.shown[index]
                    )
                })
            })
    }
}

fn pattern_word(word: &[ReadChar]) -> PatternWord {
    let bare_wildcard = |c: &ReadChar| !c.quoted && WILDCARDS.contains(&c.value);
    if word.len() == 2 && word.iter().all(|c| !c.quoted && c.value == '*') {
        return PatternWord::AnyWord;
    }
    if !word.iter().any(bare_wildcard) {
        return PatternWord::Literal(text(word));
    }
    PatternWord::Wildcard(
        word.iter()
            .map(|c| match (c.quoted, c.value) {
                (false, '*') => Piece::Run,
                (false, '?') => Piece::One,
                (_, value) => Piece::Literal(value),
            })
            .collect(),
    )
}

/// Why `word` does not match `pattern`: `None` on a match, else a suffix
/// for the caller's sentence (empty when the words simply differ).
fn word_mismatch(pattern: &PatternWord, word: &str) -> Option<&'static str> {
    match pattern {
        PatternWord::AnyWord => None,
        PatternWord::Literal(literal) => (literal != word).then_some(""),
        PatternWord::Wildcard(pieces) => {
            if word.starts_with('-') {
                return Some("; a wildcard never matches a word that begins with `-`");
            }
            if word.contains("..") {
                return Some("; a wildcard never matches a word that contains `..`");
            }
            let chars: Vec<char> = word.chars().collect();
            (!glob_matches(pieces, &chars)).then_some("")
        }
    }
}

/// What `*` and `?` match: ASCII letters, digits, `.`, `_`, `-` and `/`.
fn is_word_character(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/')
}

/// Whether `pieces` match all of `word`.
fn glob_matches(pieces: &[Piece], word: &[char]) -> bool {
    // `rest[j]`: whether the pieces from the current one on match word[j..].
    let mut rest = vec![false; word.len() + 1];
    rest[word.len()] = true;
    for piece in pieces.iter().rev() {
        let mut here = vec![false; word.len() + 1];
        for j in (0..=word.len()).rev() {
            here[j] = match piece {
                Piece::Literal(c) => j < word.len() && word[j] == *c && rest[j + 1],
                Piece::One => j < word.len() && is_word_character(word[j]) && rest[j + 1],
                Piece::Run => {
                    rest[j] || (j < word.len() && is_word_character(word[j]) && here[j + 1])
                }
            };
        }
        rest = here;
    }
    rest[0]
}
