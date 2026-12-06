//! Helpers for constructing command lines that cross a shell boundary.

/// Quote one argument for safe interpolation into a POSIX shell command.
///
/// This returns a single-quoted word. Embedded single quotes are represented
/// by ending the quoted section, emitting an escaped quote, and reopening it.
/// It is intended for boundaries such as SSH, where a command string is parsed
/// by a remote shell.
pub fn quote_posix_arg(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Quote one argument for a command line printed for a person to copy.
///
/// A value made only of characters a POSIX shell reads literally is returned
/// unchanged, so ordinary names print as they always have. Any other value is
/// quoted with [`quote_posix_arg`].
pub fn quote_posix_arg_if_needed(value: &str) -> String {
    let plain = !value.is_empty()
        && value.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || matches!(
                    character,
                    '_' | '-' | '.' | '/' | ':' | '@' | '%' | '+' | ',' | '='
                )
        });
    if plain {
        value.to_string()
    } else {
        quote_posix_arg(value)
    }
}
