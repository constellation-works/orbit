//! The word reader (operator acts §5.1): a line read into words by the
//! shell's quoting rules and nothing more, and the test that says whether a
//! line is plain.
//!
//! Spaces separate words, quotes group them and a backslash escapes. Nothing
//! is expanded, substituted or redirected: a line that would need any of
//! that is not plain, and only a plain line can match an entry.
//! [`read_shell_words`] keeps operators and assignments, and refuses a line
//! the shell would expand or that cannot be read.

use std::fmt;

/// Characters a plain line never carries outside quotes.
pub(super) const SHELL_CHARACTERS: &[char] = &[
    ';', '&', '|', '<', '>', '(', ')', '{', '}', '$', '`', '*', '?', '[', ']', '~', '#', '!',
];

/// The wildcards a pattern may carry outside quotes.
pub(super) const WILDCARDS: &[char] = &['*', '?'];

/// One character of a read word, and whether quoting or a backslash made it
/// literal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ReadChar {
    pub(super) value: char,
    pub(super) quoted: bool,
}

/// One word as read: its characters, each marked quoted or bare.
pub(super) type ReadWord = Vec<ReadChar>;

/// Why a line is not plain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotPlain {
    /// The line has no words.
    Empty,
    /// The line carries a newline, tab or other control character.
    Control,
    /// A shell character outside quotes.
    ShellCharacter(char),
    /// A `$` or backtick inside double quotes.
    Substitution(char),
    /// A quote that never closes.
    Unclosed(char),
    /// A backslash that ends the line.
    TrailingBackslash,
    /// The first word is a `NAME=value` assignment.
    Assignment(String),
}

impl fmt::Display for NotPlain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "it has no words"),
            Self::Control => write!(f, "it carries a newline, tab or other control character"),
            Self::ShellCharacter(c) => write!(f, "it has `{c}` outside quotes"),
            Self::Substitution(c) => write!(f, "it has `{c}` inside double quotes"),
            Self::Unclosed(quote) => write!(f, "its `{quote}` never closes"),
            Self::TrailingBackslash => write!(f, "it ends in a backslash"),
            Self::Assignment(word) => {
                write!(f, "its first word `{word}` is a NAME=value assignment")
            }
        }
    }
}

/// Read `line` into words, each character marked quoted or bare. Refuses a
/// control character, an unclosed quote, a trailing backslash and a `$` or
/// backtick inside double quotes; the bare-character test is the caller's.
pub(super) fn read_marked(line: &str) -> Result<Vec<ReadWord>, NotPlain> {
    let mut words = Vec::new();
    let mut word = ReadWord::new();
    let mut started = false;
    let mut chars = line.chars().peekable();
    let quoted = |value| ReadChar {
        value,
        quoted: true,
    };
    while let Some(c) = chars.next() {
        if c.is_control() {
            return Err(NotPlain::Control);
        }
        match c {
            ' ' => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            '\'' => {
                started = true;
                loop {
                    match chars.next() {
                        None => return Err(NotPlain::Unclosed('\'')),
                        Some('\'') => break,
                        Some(c) if c.is_control() => return Err(NotPlain::Control),
                        Some(c) => word.push(quoted(c)),
                    }
                }
            }
            '"' => {
                started = true;
                loop {
                    match chars.next() {
                        None => return Err(NotPlain::Unclosed('"')),
                        Some('"') => break,
                        Some(c @ ('$' | '`')) => return Err(NotPlain::Substitution(c)),
                        Some('\\') => match chars.peek() {
                            // Inside double quotes a backslash escapes only
                            // these; before anything else it stays itself.
                            Some(&next @ ('"' | '\\')) => {
                                chars.next();
                                word.push(quoted(next));
                            }
                            _ => word.push(quoted('\\')),
                        },
                        Some(c) if c.is_control() => return Err(NotPlain::Control),
                        Some(c) => word.push(quoted(c)),
                    }
                }
            }
            '\\' => {
                started = true;
                match chars.next() {
                    None => return Err(NotPlain::TrailingBackslash),
                    Some(c) if c.is_control() => return Err(NotPlain::Control),
                    Some(c) => word.push(quoted(c)),
                }
            }
            c => {
                started = true;
                word.push(ReadChar {
                    value: c,
                    quoted: false,
                });
            }
        }
    }
    if started {
        words.push(word);
    }
    if words.is_empty() {
        return Err(NotPlain::Empty);
    }
    Ok(words)
}

/// The first bare shell character in `words` that `allowed` does not admit.
pub(super) fn first_shell_character(words: &[ReadWord], allowed: &[char]) -> Option<char> {
    words
        .iter()
        .flatten()
        .filter(|c| !c.quoted)
        .map(|c| c.value)
        .find(|c| SHELL_CHARACTERS.contains(c) && !allowed.contains(c))
}

/// The word's text, quoting dropped.
pub(super) fn text(word: &[ReadChar]) -> String {
    word.iter().map(|c| c.value).collect()
}

/// Whether `word` reads as a `NAME=value` assignment.
pub(super) fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Read `line` into the words quote and backslash removal produce.
///
/// Shell operators and a `NAME=value` assignment stay words: this is the
/// line a shell would see before expansion, not the plain-line subset
/// [`read_plain_words`] admits. A `$` or backtick the shell would expand,
/// an unclosed quote, a trailing backslash or a control character cannot
/// be read, because the words that would run are not this literal text.
pub fn read_shell_words(line: &str) -> Result<Vec<String>, NotPlain> {
    let words = read_marked(line)?;
    if let Some(c) = words
        .iter()
        .flatten()
        .filter(|c| !c.quoted)
        .map(|c| c.value)
        .find(|c| matches!(c, '$' | '`'))
    {
        return Err(NotPlain::ShellCharacter(c));
    }
    Ok(words.iter().map(|word| text(word)).collect())
}

/// Read `line` into the words it would run, or say why it is not plain.
///
/// A line is plain when, outside quotes, it has none of
/// ``; & | < > ( ) { } $ ` * ? [ ] ~ # !``, has no `$` or backtick inside
/// double quotes, and its first word is not an assignment.
pub fn read_plain_words(line: &str) -> Result<Vec<String>, NotPlain> {
    let words = read_marked(line)?;
    if let Some(c) = first_shell_character(&words, &[]) {
        return Err(NotPlain::ShellCharacter(c));
    }
    let words: Vec<String> = words.iter().map(|word| text(word)).collect();
    if let Some(first) = words.first()
        && is_assignment(first)
    {
        return Err(NotPlain::Assignment(first.clone()));
    }
    Ok(words)
}
