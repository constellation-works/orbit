//! The one place the CLI writes a command's records to stdout.
//!
//! `main` resolves the sink, dispatches, and hands the returned
//! [`CommandOutput`] here. This module owns the projection from payload to
//! bytes for all four modes of
//! `docs/design/terminal-interface/specs/output-modes.md` §3 (ADR-0306,
//! step 3). No command body writes a record to stdout, so a rendering
//! decision cannot be made in 154 places any more — it is made here, once,
//! from the sink `main` already resolved.
//!
//! Non-record notices follow spec §5. Ordinary notices and table trailing
//! notices go to stderr in every mode. A `TerminalNotice` whose text is
//! already in the structured document goes to stderr in table and plain
//! modes, and in `ndjson` when a record stream replaces that document; a mode
//! that emits the document does not repeat it. Progress follows spec §6.

use orbit_common::OrbitError;
use orbit_types::plugin::{escape_terminal_control, is_unsafe_terminal_char};
use serde_json::Value;
use std::borrow::Cow;
use std::io::Write;

use crate::output::common::color;
use crate::output::common::payload::{Block, CommandOutput, View};
use crate::output::common::sink::{OutputMode, OutputSink};
use crate::output::common::{json, pipe};

/// Project a command's output into the resolved mode and write it to stdout.
///
/// `ready` releases the advisories of a successful command. A payload that is
/// already collected releases them before it is written; a stream only once it
/// has opened its input or succeeded, so a stream that fails to start reports
/// its error alone. It may be called more than once.
pub fn emit(
    output: CommandOutput,
    sink: &OutputSink,
    ready: &mut dyn FnMut(),
) -> Result<(), OrbitError> {
    let CommandOutput::Payload(payload) = output else {
        ready();
        return Ok(());
    };
    let (doc, records, view) = payload.into_parts();

    // A stream renders itself: its records cannot be collected before the
    // first write, which is what a `json` document would require. The closure
    // reads `sink.mode()` (and `color_allowed()`) so `--format json|ndjson`
    // still selects machine-readable lines.
    if let View::Stream(stream) = view {
        let mut stdout = std::io::stdout().lock();
        stream(sink, &mut stdout, ready)?;
        ready();
        return Ok(());
    }
    ready();

    match sink.mode() {
        // A list's trailing notices (a truncation count, say) belong on
        // stderr in every mode (spec §5). In table and plain modes,
        // `Table::emit` prints them after the table body (ORB-12206). In
        // machine-readable modes, `Table::emit` is not called, so we print
        // them here (ORB-12203).
        OutputMode::Json => {
            for notice in table_notices(&view) {
                eprintln!("{notice}");
            }
            for notice in block_notices(&view, false) {
                eprintln!("{}", detail_text(notice));
            }
            emit_json(&doc, sink.pretty_json())
        }
        OutputMode::Ndjson => {
            for notice in table_notices(&view) {
                eprintln!("{notice}");
            }
            // A record stream replaces the document, so a notice that only
            // the document carried has to reach stderr instead.
            for notice in block_notices(&view, records.is_some()) {
                eprintln!("{}", detail_text(notice));
            }
            emit_ndjson(&records.map_or(doc, Value::Array))
        }
        OutputMode::Table | OutputMode::Plain => emit_human(doc, view, sink),
    }
}

/// The trailing notices carried by a payload's table, if it has one. Read
/// here rather than inside `Table::emit` so a `json`/`ndjson` caller — which
/// never reaches `emit_human` — still receives them.
fn table_notices(view: &View) -> Vec<&str> {
    let View::Blocks(blocks) = view else {
        return Vec::new();
    };
    blocks
        .iter()
        .filter_map(|block| match block {
            Block::Table(table) => Some(table.trailing_notices()),
            Block::Text(_)
            | Block::Content(_)
            | Block::Prose(_)
            | Block::Notice(_)
            | Block::TerminalNotice(_)
            | Block::Custom(_) => None,
        })
        .flatten()
        .map(String::as_str)
        .collect()
}

/// The non-record notices carried as blocks, if the view has any. Read here
/// rather than inside `emit_human` so a `json`/`ndjson` caller — which never
/// reaches `emit_human` — still receives them on stderr (spec §5).
/// `TerminalNotice` is included only when `document_dropped`: otherwise its
/// text is already in the emitted document.
fn block_notices(view: &View, document_dropped: bool) -> Vec<&str> {
    let View::Blocks(blocks) = view else {
        return Vec::new();
    };
    blocks
        .iter()
        .filter_map(|block| match block {
            Block::Notice(text) => Some(text.as_str()),
            Block::TerminalNotice(text) if document_dropped => Some(text.as_str()),
            Block::Text(_)
            | Block::Content(_)
            | Block::Prose(_)
            | Block::Table(_)
            | Block::TerminalNotice(_)
            | Block::Custom(_) => None,
        })
        .collect()
}

/// One document, pretty-printed only for a human (spec §3).
fn emit_json(doc: &Value, pretty: bool) -> Result<(), OrbitError> {
    json::print_with_format(doc, pretty)
}

/// One complete JSON value per line, flushed per record (spec §3).
///
/// The flush is the point: `ndjson` is the mode a consumer picks for a long or
/// unbounded list, and a buffered writer would hold the whole list back to the
/// end and give them nothing that `json` did not already offer. A list
/// document streams its elements; a detail document is a single record.
fn emit_ndjson(doc: &Value) -> Result<(), OrbitError> {
    let mut stdout = std::io::stdout().lock();
    for record in ndjson_records(doc) {
        let line = json::render(record, false)?;
        match writeln!(stdout, "{line}") {
            Ok(()) => {}
            Err(err) if pipe::is_broken_pipe(&err) => return Ok(()),
            Err(err) => return Err(write_error(err)),
        }
        match stdout.flush() {
            Ok(()) => {}
            Err(err) if pipe::is_broken_pipe(&err) => return Ok(()),
            Err(err) => return Err(write_error(err)),
        }
    }
    Ok(())
}

/// The records a document yields in `ndjson`: a list's elements, or the
/// document itself when it is a single detail object.
fn ndjson_records(doc: &Value) -> &[Value] {
    match doc {
        Value::Array(records) => records,
        single => std::slice::from_ref(single),
    }
}

/// The `table` and plain forms share the human view.
fn emit_human(doc: Value, view: View, sink: &OutputSink) -> Result<(), OrbitError> {
    match view {
        View::Blocks(blocks) => {
            let mut truncated = false;
            for block in blocks {
                match block {
                    Block::Text(text) => println!("{}", detail_text(&text)),
                    Block::Content(text) if sink.is_tty() => {
                        let text = text.strip_suffix('\n').unwrap_or(&text);
                        println!("{}", detail_text(text));
                    }
                    Block::Content(text) => write_content(&text)?,
                    Block::Prose(text) => println!("{}", sink.wrap_prose(&detail_text(&text))),
                    Block::Notice(text) | Block::TerminalNotice(text) => {
                        eprintln!("{}", sink.wrap_prose(&detail_text(&text)));
                    }
                    Block::Table(table) => truncated |= table.emit(sink),
                    Block::Custom(render) => render(sink),
                }
            }
            if truncated {
                // Advisory and best effort: the table already reached stdout, so a
                // closed stderr must not turn a successful render into a panic.
                let _ = writeln!(
                    std::io::stderr(),
                    "{}",
                    sink.wrap_prose(
                        "\nTable details shortened. Use --format plain or --json for full output."
                    )
                );
            }
            Ok(())
        }
        // A payload with no human form renders as its document, pretty-printed
        // in every mode. These are the commands whose output has always been
        // JSON with no flag gating it (`tool run`, `task artifact get`), and
        // they have always been pretty: reflowing them onto one line when
        // stdout is a pipe would break the scripts already parsing them.
        // Asking for `--format json` explicitly still gets the spec's shape.
        View::Document => emit_json(&doc, true),
        // Handled before mode dispatch; a stream is mode-independent.
        View::Stream(_) => Ok(()),
    }
}

/// Write stored content without changing its bytes when stdout is redirected.
fn write_content(text: &str) -> Result<(), OrbitError> {
    let mut stdout = std::io::stdout().lock();
    match stdout.write_all(text.as_bytes()) {
        Ok(()) => {}
        Err(err) if pipe::is_broken_pipe(&err) => return Ok(()),
        Err(err) => return Err(write_error(err)),
    }
    match stdout.flush() {
        Ok(()) => Ok(()),
        Err(err) if pipe::is_broken_pipe(&err) => Ok(()),
        Err(err) => Err(write_error(err)),
    }
}

/// Write the one line a failed command still owes a human reader on stdout,
/// having no payload to render. A machine mode owes none: its stdout carries
/// only a payload, and the failure is one JSON object on stderr (spec §5, §7).
/// A closed stdout is ignored, so the command's own error stands.
pub fn emit_failure_line(line: &str, mode: OutputMode) {
    match mode {
        OutputMode::Table | OutputMode::Plain => {
            let _ = writeln!(std::io::stdout(), "{}", detail_text(line));
        }
        OutputMode::Json | OutputMode::Ndjson => {}
    }
}

/// Escape terminal control and formatting characters in `value` while
/// preserving explicit `\n` line breaks.
pub(crate) fn escape_multiline_control(value: &str) -> Cow<'_, str> {
    if !value
        .chars()
        .any(|ch| ch != '\n' && is_unsafe_terminal_char(ch))
    {
        return Cow::Borrowed(value);
    }
    Cow::Owned(
        value
            .split('\n')
            .map(escape_terminal_control)
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// Text of a human view as it is written: stored text shows as
/// [`escape_detail_value`] has it, and the styling Orbit applied itself (see
/// [`color::style_mark`]) is restored.
pub(crate) fn detail_text(value: &str) -> String {
    escape_detail_value(value).replace(color::style_mark(), "\x1b")
}

/// Control and formatting characters show as their escapes; line breaks and
/// tabs stay. A CRLF counts as a line break. The styling helpers apply this to
/// a value before they style it, so that only Orbit's own codes are marked.
pub(crate) fn escape_detail_value(value: &str) -> String {
    let value = value.replace("\r\n", "\n");
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        if ch != '\n' && ch != '\t' && is_unsafe_terminal_char(ch) {
            escaped.extend(ch.escape_default());
        } else {
            escaped.push(ch);
        }
    }
    escaped
}

/// A failed write to stdout, other than the broken pipe `output::common::pipe`
/// already turns into a silent exit.
fn write_error(error: std::io::Error) -> OrbitError {
    OrbitError::Execution(error.to_string())
}
