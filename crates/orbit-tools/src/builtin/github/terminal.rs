//! Removing terminal control sequences from runner output, so a log stays data.
//!
//! A runner log is untrusted text that may carry ANSI colour, cursor movement,
//! window titles or clipboard writes. Everything Orbit reads a log into (the
//! excerpt, the evidence drawn from it and the on-disk cache) takes its bytes
//! through [`TerminalFilter`], so none of them reaches a terminal, a record or
//! a prompt in a form that acts.

use std::borrow::Cow;

const ESCAPE: u8 = 0x1b;

const BELL: u8 = 0x07;

/// The UTF-8 lead byte of the C1 controls, U+0080 to U+009F. It also leads
/// ordinary characters, U+00A0 to U+00BF.
const C1_LEAD: u8 = 0xc2;

/// The second byte of the UTF-8 C1 string terminator, U+009C ST.
const C1_ST: u8 = 0x9c;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum State {
    #[default]
    Text,
    /// After `ESC`.
    Escape,
    /// After `ESC` and at least one intermediate byte, as in `ESC ( B`.
    EscapeIntermediate,
    /// Inside a CSI sequence: parameters and intermediates, then a final byte.
    ControlSequence,
    /// Inside an OSC, DCS, SOS, PM or APC string, up to BEL or ST.
    ControlString,
    /// After `ESC` inside such a string, which is its terminator or a new
    /// sequence.
    ControlStringEscape,
    /// Holding [`C1_LEAD`] until the next byte says what it leads.
    C1Lead,
    /// Holding [`C1_LEAD`] inside a control string until the next byte says
    /// whether it leads the C1 string terminator.
    ControlStringC1Lead,
}

/// Drops escape sequences and control characters from a byte stream that may be
/// split anywhere. Tab, carriage return and line feed are kept, as is every
/// other character.
///
/// No sequence runs past a line break, so an unterminated one cannot swallow the
/// rest of a log. Filtering filtered output changes nothing.
#[derive(Default)]
pub(super) struct TerminalFilter {
    state: State,
}

impl TerminalFilter {
    /// The text of the next `chunk` of the stream.
    pub(super) fn filter<'a>(&mut self, chunk: &'a [u8]) -> Cow<'a, [u8]> {
        if self.state == State::Text && !chunk.iter().copied().any(starts_control) {
            return Cow::Borrowed(chunk);
        }
        let mut text = Vec::with_capacity(chunk.len());
        for &byte in chunk {
            self.push(byte, &mut text);
        }
        Cow::Owned(text)
    }

    /// The byte still held when the stream ends: a lead byte nothing followed.
    pub(super) fn finish(&mut self) -> Option<u8> {
        (std::mem::take(&mut self.state) == State::C1Lead).then_some(C1_LEAD)
    }

    fn push(&mut self, byte: u8, text: &mut Vec<u8>) {
        self.state = match (self.state, byte) {
            (State::Text, ESCAPE) => State::Escape,
            (State::Text, C1_LEAD) => State::C1Lead,
            (State::Text, byte) => {
                if !starts_control(byte) {
                    text.push(byte);
                }
                State::Text
            }
            (State::C1Lead, 0x9b) => State::ControlSequence,
            (State::C1Lead, 0x90 | 0x98 | 0x9d..=0x9f) => State::ControlString,
            (State::C1Lead, 0x80..=0x9f) => State::Text,
            (State::Escape, b'[') => State::ControlSequence,
            (State::Escape, b']' | b'P' | b'X' | b'^' | b'_') => State::ControlString,
            (State::Escape | State::EscapeIntermediate, 0x20..=0x2f) => State::EscapeIntermediate,
            (State::Escape | State::EscapeIntermediate, 0x30..=0x7e) => State::Text,
            (State::ControlSequence, 0x20..=0x3f) => State::ControlSequence,
            (State::ControlSequence, 0x40..=0x7e) => State::Text,
            (State::ControlString, C1_LEAD) => State::ControlStringC1Lead,
            (State::ControlStringC1Lead, C1_ST | BELL) => State::Text,
            (State::ControlStringC1Lead, ESCAPE) => State::ControlStringEscape,
            (State::ControlStringC1Lead, C1_LEAD) => State::ControlStringC1Lead,
            (State::ControlStringC1Lead, byte) if byte != b'\n' => State::ControlString,
            (State::ControlString, BELL) => State::Text,
            (State::ControlString, ESCAPE) => State::ControlStringEscape,
            (State::ControlString, byte) if byte != b'\n' => State::ControlString,
            (State::ControlStringEscape, b'\\') => State::Text,
            // The byte does not belong to the sequence: end it and read the
            // byte for what it is.
            (state, byte) => {
                match state {
                    State::C1Lead => text.push(C1_LEAD),
                    State::ControlStringEscape => {
                        self.state = State::Escape;
                        return self.push(byte, text);
                    }
                    _ => {}
                }
                self.state = State::Text;
                return self.push(byte, text);
            }
        };
    }
}

/// Whether `byte` is, or may lead, something the filter removes.
fn starts_control(byte: u8) -> bool {
    matches!(byte, 0x00..=0x08 | 0x0b | 0x0c | 0x0e..=0x1f | 0x7f | C1_LEAD)
}

/// A whole log with its terminal control sequences removed.
pub(super) fn without_terminal_controls(log: &[u8]) -> Cow<'_, [u8]> {
    let mut filter = TerminalFilter::default();
    let mut text = filter.filter(log);
    if let Some(held) = filter.finish() {
        text.to_mut().push(held);
    }
    text
}

/// `input` with its terminal escape sequences and control characters removed.
pub fn strip_ansi_sequences(input: &str) -> String {
    String::from_utf8_lossy(&without_terminal_controls(input.as_bytes())).into_owned()
}

/// Normalize actual and caret-escaped terminal formatting for runner log parsing.
pub(super) fn strip_runner_escapes(input: &str) -> String {
    let plain = strip_ansi_sequences(input);
    strip_caret_sgr(&plain).unwrap_or(plain)
}

/// Strip caret-escaped ANSI SGR sequences (`^[[[0-9;]*m`) emitted by
/// `gh run view --log`, leaving regexes like `^[[:space:]]*` untouched.
fn strip_caret_sgr(input: &str) -> Option<String> {
    let start = input.find("^[[")?;
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = start;
    let mut copied = 0;
    while i + 3 < bytes.len() {
        if bytes[i] == b'^' && bytes[i + 1] == b'[' && bytes[i + 2] == b'[' {
            let mut j = i + 3;
            while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b';') {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'm' {
                out.push_str(&input[copied..i]);
                i = j + 1;
                copied = i;
                continue;
            }
        }
        i += 1;
    }
    if copied == 0 {
        return None;
    }
    out.push_str(&input[copied..]);
    Some(out)
}
