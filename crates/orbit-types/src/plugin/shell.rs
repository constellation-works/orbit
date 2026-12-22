//! Terminal-control neutralization and POSIX shell quoting for rendered plugin
//! commands (`STD-05@3 §R28`).

use std::borrow::Cow;

/// Result of preparing an untrusted value for a copy-pasteable shell command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderedShellArg<'a> {
    /// Safe to interpolate directly as one literal POSIX shell argument.
    Quoted(Cow<'a, str>),
    /// Contains terminal control or formatting characters, so safe literal
    /// command quoting cannot be guaranteed. Holds the control-escaped display
    /// form to present separately from `<source>`.
    Separated(String),
}

/// Whether `ch` is a control character or an invisible / bidirectional
/// formatting character that could forge terminal output or hide command text.
pub fn is_unsafe_terminal_char(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{00AD}'
                | '\u{061C}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{E0000}'..='\u{E007F}'
        )
}

/// Whether `value` contains any control or terminal formatting character.
pub fn has_terminal_control(value: &str) -> bool {
    value.chars().any(is_unsafe_terminal_char)
}

/// Escape control and terminal formatting characters so untrusted values
/// cannot inject ANSI sequences, newlines, or bidirectional overrides into
/// terminal output, while leaving ordinary printable characters untouched.
pub fn escape_terminal_control(value: &str) -> Cow<'_, str> {
    if !has_terminal_control(value) {
        return Cow::Borrowed(value);
    }
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if is_unsafe_terminal_char(ch) {
            out.extend(ch.escape_default());
        } else {
            out.push(ch);
        }
    }
    Cow::Owned(out)
}

/// Quote `value` as one POSIX shell word when it contains no terminal control
/// or formatting characters. Returns `None` when literal single-line quoting
/// cannot be guaranteed (`STD-05@3 §R28`).
pub fn posix_shell_word(value: &str) -> Option<Cow<'_, str>> {
    if has_terminal_control(value) {
        return None;
    }
    const SAFE: &[u8] = b"@%+=:,./-_";
    let bare = !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || SAFE.contains(&byte));
    if bare {
        Some(Cow::Borrowed(value))
    } else {
        Some(Cow::Owned(format!("'{}'", value.replace('\'', r"'\''"))))
    }
}

/// Prepare an untrusted value for a copy-pasteable shell command
/// (`STD-05@3 §R28`).
pub fn render_shell_arg(value: &str) -> RenderedShellArg<'_> {
    match posix_shell_word(value) {
        Some(word) => RenderedShellArg::Quoted(word),
        None => RenderedShellArg::Separated(escape_terminal_control(value).into_owned()),
    }
}
