//! Tracing subscriber setup.
//!
//! One canonical initializer for any Orbit binary. Libraries should emit
//! via `tracing::{info, warn, error, debug, trace}` and never touch the
//! subscriber.
//!
//! `init_default_subscriber` writes human-readable fmt output to stderr and,
//! when possible, also appends machine-readable JSON Lines to
//! `$HOME/.orbit/state/logs/orbit.jsonl`. Agent stdout/stderr uses the separately
//! budgeted `orbit-agent.jsonl` beside it. Operational readers (`/api/log`,
//! `/api/log/stream`, the dashboard Log tab and status bar, and `orbit log`)
//! read `orbit.jsonl` only; `orbit run logs --follow` still reads
//! `orbit-agent.jsonl`. Logging is
//! global rather than workspace-local because logging starts before CLI argument parsing and
//! runtime root resolution. The one exception is a managed child that carries
//! an explicit `--root`/`ORBIT_ROOT` different from its managed registry root:
//! its feed lives under that explicit root, so a scratch invocation cannot
//! write startup tracing into the inherited registry. Unmanaged explicit-root
//! invocations keep the ordinary `$HOME` (or managed-registry) feed.
//!
//! The JSONL file is opened on the first tracing event, not at subscriber
//! init, so commands that never log (`orbit --help`) do not create the log
//! directory or open the file. Size rotation and archive pruning (see
//! `log_rotation`; ORB-00415) run from long-lived entry points and, on first
//! write, when a single `metadata()` check shows the active file exceeds its
//! budget. Multiple Orbit processes may append to the same file at the same
//! time; readers should tolerate malformed lines because writes larger than
//! `PIPE_BUF` can interleave across processes. JSONL timestamps are assigned
//! when the formatter writes the event, which may lag event emission slightly
//! when the non-blocking writer is under load.
//!
//! The operational feed drops a line when its queue is full, so a slow disk
//! does not stall ordinary tracing. The agent feed does not: a full queue
//! blocks the emitter, and the relay keeps every stdout and stderr line.
//!
//! Library crates enforce a `#![deny(clippy::print_stderr,
//! clippy::print_stdout)]` guard at their crate roots so new diagnostic output
//! must flow through `tracing` rather than ad-hoc stdout/stderr macros (see
//! T20260427-27). The CLI binary (`orbit-cli`) and `examples/` are exempt
//! because their stdout/stderr are user-facing surfaces.
//!
//! Redaction integration: both the stderr formatter and global JSONL formatter
//! use [`RedactingFields`], which applies [`redact_all`](crate::security::redaction::redact_all) to
//! string field values, `Error` chains, byte slices, `Debug`-formatted values,
//! unstructured `message` text, and span attributes before output is written.
//! Operational JSONL lines (`orbit.jsonl`) are then bounded to
//! [`MAX_OPERATIONAL_LOG_LINE_BYTES`] (2 KiB) while staying valid JSON with
//! fixed keys and `"truncated": true` when cut. [`log_record`]
//! owns the form of a line.
//! [`redact_event_text`] remains available for non-tracing surfaces that must
//! scrub text before writing it elsewhere.

use chrono::{SecondsFormat, Utc};
use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt as std_fmt;
use std::fs::File;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber, span};
use tracing_appender::non_blocking::{NonBlocking, NonBlockingBuilder, WorkerGuard};
use tracing_subscriber::field::{RecordFields, VisitOutput};
use tracing_subscriber::fmt::format::{DefaultVisitor, FormatEvent, FormatFields, Writer};
use tracing_subscriber::fmt::{self, FmtContext, FormattedFields, MakeWriter};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer, Registry};

use super::log_record;
use super::stderr_gate::{GatedStderrMakeWriter, StderrGate};
use super::trace::{LogSource, TraceContext};
use crate::fs::io::{append_private_file, create_private_dir_all};
use crate::fs::path::home_dir;
use crate::security::redaction;

pub use super::stderr_gate::StderrLogMode;

/// The JSONL writer's guard. Statics are never dropped, so the guard is held
/// in an `Option` that [`shutdown_jsonl_writer`] can take and drop at exit.
static FILE_GUARD: OnceLock<Mutex<Option<Vec<WorkerGuard>>>> = OnceLock::new();

/// The process stderr log gate installed by [`init_subscriber_with_stderr_mode`].
static STDERR_GATE: OnceLock<Arc<StderrGate>> = OnceLock::new();

// A reserved tracing field selects the independent agent-output writer while
// retaining relay targets and their existing RUST_LOG filters.
const AGENT_OUTPUT_FIELD: &str = "agent_output";

/// Lines each background JSONL writer may hold before it drops or blocks.
///
/// The queue is preallocated slot by slot when the layer is built, so the
/// `tracing_appender` default of 128 000 lines costs milliseconds of
/// initialization in every process, including one-shot commands that log
/// nothing. The operational feed drops new lines past this bound. The agent
/// feed blocks the emitter instead, so a full queue slows the relay and keeps
/// every line.
pub const JSONL_QUEUE_LINES: usize = 4_096;

/// Maximum length in bytes of one operational JSONL line, including its
/// trailing newline. Operational lines are cut after secret redaction while
/// remaining valid JSON with their fixed keys and `"truncated": true`.
pub const MAX_OPERATIONAL_LOG_LINE_BYTES: usize = 2048;

const MAX_OPERATIONAL_JSON_BYTES: usize = MAX_OPERATIONAL_LOG_LINE_BYTES - 1;

/// Keeps a log line's host from taking the room of what the line says.
const MAX_HOST_NAME_CHARS: usize = 64;

/// Fields queried by operational log readers (`/api/log`,
/// `/api/diagnostics/errors`, `orbit log`), retained ahead of arbitrary extra
/// fields if a line still exceeds [`MAX_OPERATIONAL_JSON_BYTES`] after
/// shrinking string values.
const READER_QUERY_FIELDS: &[&str] = &[
    "job_run_id",
    "run_id",
    "event_id",
    "step_id",
    "step",
    "activity_id",
    "task_id",
    "provider",
    "tool",
    "path",
    "profile",
    "matched_rule",
    "agent",
    "model",
    "summary",
    "outcome",
    "success",
    "attempt",
    "next_backoff_ms",
    "reason",
    "phase",
    "worker_count",
    "collected",
    "failed",
    "worker_index",
    "state",
    "iteration",
    "max_iterations",
    "error_message",
    "error",
    "message",
    "cwd",
];

/// Field formatter that redacts string-valued and `Debug`-formatted tracing
/// event fields and span attributes before they are written to stderr or the
/// JSONL tracing feed.
///
/// Field names and typed numeric/boolean values are preserved. Span attributes
/// recorded at span creation (`format_fields`) and via `Span::record`
/// (`add_fields`) go through the same redacting pass as event fields.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RedactingFields {
    format: RedactingFieldFormat,
}

impl RedactingFields {
    /// Human-readable field formatting for stderr.
    pub fn text() -> Self {
        Self {
            format: RedactingFieldFormat::Text,
        }
    }

    /// JSON-object field formatting for the global JSONL tracing feed.
    pub fn json() -> Self {
        Self {
            format: RedactingFieldFormat::Json,
        }
    }
}

impl Default for RedactingFields {
    fn default() -> Self {
        Self::text()
    }
}

impl<'writer> FormatFields<'writer> for RedactingFields {
    fn format_fields<R: RecordFields>(
        &self,
        mut writer: Writer<'writer>,
        fields: R,
    ) -> std_fmt::Result {
        match self.format {
            RedactingFieldFormat::Text => {
                let visitor = DefaultVisitor::new(writer, true);
                let mut visitor = RedactingVisitor::new(visitor);
                fields.record(&mut visitor);
                visitor.finish()
            }
            RedactingFieldFormat::Json => {
                let visitor = JsonFieldVisitor::new(&mut writer);
                let mut visitor = RedactingVisitor::new(visitor);
                fields.record(&mut visitor);
                visitor.finish()
            }
        }
    }

    fn add_fields(
        &self,
        current: &'writer mut FormattedFields<Self>,
        fields: &span::Record<'_>,
    ) -> std_fmt::Result {
        match self.format {
            RedactingFieldFormat::Text => {
                if !current.fields.is_empty() {
                    current.fields.push(' ');
                }
                self.format_fields(current.as_writer(), fields)
            }
            RedactingFieldFormat::Json => {
                let values = if current.fields.is_empty() {
                    BTreeMap::new()
                } else {
                    serde_json::from_str(&current.fields).map_err(|_| std_fmt::Error)?
                };
                let mut updated = String::new();
                let visitor = JsonFieldVisitor::with_values(&mut updated, values);
                let mut visitor = RedactingVisitor::new(visitor);
                fields.record(&mut visitor);
                visitor.finish()?;
                current.fields = updated;
                Ok(())
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RedactingFieldFormat {
    Text,
    Json,
}

#[derive(Debug)]
struct RedactingJsonEventFormat {
    /// The Orbit root the feed belongs to. Its `config.toml` names this machine.
    orbit_root: Option<PathBuf>,
    /// Read for the first line, so a command that logs nothing reads nothing.
    host: OnceLock<String>,
}

impl RedactingJsonEventFormat {
    fn for_feed(path: &Path) -> Self {
        Self {
            orbit_root: path.ancestors().nth(3).map(Path::to_path_buf),
            host: OnceLock::new(),
        }
    }

    fn host(&self) -> &str {
        self.host
            .get_or_init(|| log_host_name(self.orbit_root.as_deref()))
    }
}

impl<S, N> FormatEvent<S, N> for RedactingJsonEventFormat
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
    N: for<'writer> FormatFields<'writer> + 'static,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> std_fmt::Result {
        let mut fields_json = String::new();
        ctx.format_fields(Writer::new(&mut fields_json), event)?;
        let fields: Value = serde_json::from_str(&fields_json).map_err(|_| std_fmt::Error)?;
        let metadata = event.metadata();

        let text = |value: &str| Value::String(value.to_string());
        let context = TraceContext::current();
        let source = context
            .as_ref()
            .map_or(LogSource::Unknown, TraceContext::source);

        let mut line = serde_json::Map::new();
        line.insert(
            "timestamp".to_string(),
            Value::String(Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true)),
        );
        line.insert("level".to_string(), text(metadata.level().as_str()));
        line.insert("host".to_string(), text(self.host()));
        line.insert("source".to_string(), text(source.as_str()));
        line.insert("target".to_string(), text(metadata.target()));
        line.insert("fields".to_string(), fields);
        if let Some(context) = &context {
            log_record::add_context(&mut line, context);
        }

        // The message and the IDs move to the top level last, after the cut has
        // shared the room among everything the event said.
        let is_agent_output = metadata.fields().field(AGENT_OUTPUT_FIELD).is_some();
        let max_bytes = MAX_OPERATIONAL_JSON_BYTES - log_record::LIFT_RESERVE;
        if !is_agent_output && serialized_len(&line)? > max_bytes {
            line = truncate_operational_json_line(line, max_bytes)?;
        }
        let serialized =
            serde_json::to_string(&log_record::lift(line)).map_err(|_| std_fmt::Error)?;
        writeln!(writer, "{serialized}")
    }
}

struct RedactingVisitor<V> {
    inner: V,
}

impl<V> RedactingVisitor<V> {
    fn new(inner: V) -> Self {
        Self { inner }
    }
}

impl<V> Visit for RedactingVisitor<V>
where
    V: Visit,
{
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.inner.record_f64(field, value);
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.inner.record_i64(field, value);
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.inner.record_u64(field, value);
    }

    fn record_i128(&mut self, field: &Field, value: i128) {
        self.inner.record_i128(field, value);
    }

    fn record_u128(&mut self, field: &Field, value: u128) {
        self.inner.record_u128(field, value);
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.inner.record_bool(field, value);
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if is_credential_field(field) && !value.is_empty() {
            self.inner.record_str(field, "[REDACTED_AUTH]");
            return;
        }
        let redacted = redaction::redact_all(value);
        self.inner.record_str(field, &redacted);
    }

    fn record_bytes(&mut self, field: &Field, value: &[u8]) {
        if is_credential_field(field) && !value.is_empty() {
            self.inner.record_str(field, "[REDACTED_AUTH]");
            return;
        }
        let decoded = String::from_utf8_lossy(value);
        let redacted = redaction::redact_all(decoded.as_ref());
        self.inner.record_str(field, &redacted);
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        if is_credential_field(field) {
            self.inner.record_str(field, "[REDACTED_AUTH]");
            return;
        }
        let redacted = redaction::redact_all(&format_error_chain(value));
        self.inner.record_str(field, &redacted);
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std_fmt::Debug) {
        let formatted = format!("{value:?}");
        if is_credential_field(field) && !formatted.is_empty() && formatted != "\"\"" {
            self.inner
                .record_debug(field, &RedactedDebug("[REDACTED_AUTH]".to_string()));
            return;
        }
        let redacted = redaction::redact_all(&formatted);
        self.inner.record_debug(field, &RedactedDebug(redacted));
    }
}

impl<V> VisitOutput<std_fmt::Result> for RedactingVisitor<V>
where
    V: VisitOutput<std_fmt::Result>,
{
    fn finish(self) -> std_fmt::Result {
        self.inner.finish()
    }
}

struct RedactedDebug(String);

impl std_fmt::Debug for RedactedDebug {
    fn fmt(&self, f: &mut std_fmt::Formatter<'_>) -> std_fmt::Result {
        f.write_str(&self.0)
    }
}

struct JsonFieldVisitor<'writer> {
    values: BTreeMap<String, Value>,
    writer: &'writer mut dyn std_fmt::Write,
}

impl<'writer> JsonFieldVisitor<'writer> {
    fn new(writer: &'writer mut dyn std_fmt::Write) -> Self {
        Self::with_values(writer, BTreeMap::new())
    }

    fn with_values(
        writer: &'writer mut dyn std_fmt::Write,
        values: BTreeMap<String, Value>,
    ) -> Self {
        Self { values, writer }
    }

    fn insert(&mut self, field: &Field, value: Value) {
        self.values
            .insert(json_field_name(field).to_string(), value);
    }
}

impl Visit for JsonFieldVisitor<'_> {
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.insert(field, Value::from(value));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.insert(field, Value::from(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.insert(field, Value::from(value));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.insert(field, Value::from(value));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.insert(field, Value::String(value.to_string()));
    }

    fn record_bytes(&mut self, field: &Field, value: &[u8]) {
        self.insert(field, Value::from(value));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std_fmt::Debug) {
        self.insert(field, Value::String(format!("{value:?}")));
    }
}

impl VisitOutput<std_fmt::Result> for JsonFieldVisitor<'_> {
    fn finish(self) -> std_fmt::Result {
        let fields = serde_json::to_string(&self.values).map_err(|_| std_fmt::Error)?;
        self.writer.write_str(&fields)
    }
}

struct SplitJsonlWriter {
    operational: NonBlocking,
    agent: NonBlocking,
}

impl<'a> MakeWriter<'a> for SplitJsonlWriter {
    type Writer = NonBlocking;

    fn make_writer(&'a self) -> Self::Writer {
        self.operational.clone()
    }

    fn make_writer_for(&'a self, metadata: &tracing::Metadata<'_>) -> Self::Writer {
        if metadata.fields().field(AGENT_OUTPUT_FIELD).is_some() {
            self.agent.clone()
        } else {
            self.operational.clone()
        }
    }
}

/// Opens the JSONL file on first write. Construction is disk-free so
/// subscriber init does not create the log directory or open the active file.
enum JsonlFile {
    Closed,
    Open(File),
    Failed,
}

struct LazyJsonlWriter {
    path: PathBuf,
    file: JsonlFile,
    bytes_since_check: usize,
    /// Taken on the first write. Only the agent feed arms it, and only when
    /// [`crate::env_vars::ORBIT_TEST_AGENT_JSONL_GATE`] names a FIFO in a debug build.
    write_gate: Option<PathBuf>,
}

impl LazyJsonlWriter {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            file: JsonlFile::Closed,
            bytes_since_check: 0,
            write_gate: None,
        }
    }

    fn agent(path: PathBuf, write_gate: Option<PathBuf>) -> Self {
        Self {
            write_gate,
            ..Self::new(path)
        }
    }

    fn file(&mut self) -> io::Result<&mut File> {
        match self.file {
            JsonlFile::Open(_) => {}
            JsonlFile::Failed => {
                return Err(io::Error::other("JSONL tracing log unavailable"));
            }
            JsonlFile::Closed => match open_jsonl_file(&self.path) {
                Ok(file) => self.file = JsonlFile::Open(file),
                Err(err) => {
                    let warning = err.to_string();
                    self.file = JsonlFile::Failed;
                    emit_log_init_warning(&warning);
                    return Err(err);
                }
            },
        }
        match &mut self.file {
            JsonlFile::Open(file) => Ok(file),
            JsonlFile::Failed | JsonlFile::Closed => {
                Err(io::Error::other("JSONL tracing log unavailable"))
            }
        }
    }
}

impl Write for LazyJsonlWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // A regression holds this FIFO's write end closed until the agent
        // queue is full. The worker blocks here, on its first line, before
        // any byte reaches the log. A missing path does not stall the feed.
        if let Some(gate) = self.write_gate.take() {
            let _ = std::fs::File::open(gate);
        }
        // Reopen periodically so long-lived producers enforce size budgets
        // and stop appending to an inode another process has rotated away.
        // Never split a formatted record across two files.
        if self.bytes_since_check >= 1024 * 1024 {
            self.file = JsonlFile::Closed;
            self.bytes_since_check = 0;
        }
        let written = self.file()?.write(buf)?;
        self.bytes_since_check = self.bytes_since_check.saturating_add(written);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.file {
            JsonlFile::Open(file) => file.flush(),
            JsonlFile::Closed | JsonlFile::Failed => Ok(()),
        }
    }
}

/// Companion relay feed for the canonical operational log. Custom file paths
/// with other filenames remain single-file readers.
pub fn agent_jsonl_log_path(operational: &Path) -> Option<PathBuf> {
    (operational.file_name()? == "orbit.jsonl")
        .then(|| operational.with_file_name("orbit-agent.jsonl"))
}

/// Format an error and its causes, outermost first.
pub fn format_error_chain(value: &dyn std::error::Error) -> String {
    let mut formatted = value.to_string();
    let mut source = value.source();
    while let Some(error) = source {
        formatted.push_str(": ");
        formatted.push_str(&error.to_string());
        source = error.source();
    }
    formatted
}

/// The name of the machine that writes: its Orbit name, or the name the
/// operating system has for it before `orbit init` gave it one.
fn log_host_name(orbit_root: Option<&Path>) -> String {
    orbit_root
        .and_then(configured_machine_name)
        .or_else(os_host_name)
        .unwrap_or_else(|| "unknown".to_string())
}

/// `[machine] name` from the global `config.toml`. This runs inside the log
/// formatter, so it must not log, and any trouble only means no name.
fn configured_machine_name(orbit_root: &Path) -> Option<String> {
    let text = std::fs::read_to_string(orbit_root.join("config.toml")).ok()?;
    let config: toml::Table = text.parse().ok()?;
    log_name(config.get("machine")?.get("name")?.as_str()?)
}

#[cfg(unix)]
fn os_host_name() -> Option<String> {
    let mut buffer = [0u8; 256];
    // SAFETY: `gethostname` writes at most the given length into the live
    // buffer, and the last byte is left as a terminator.
    let status = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len() - 1) };
    if status != 0 {
        return None;
    }
    let end = buffer.iter().position(|byte| *byte == 0)?;
    log_name(std::str::from_utf8(&buffer[..end]).ok()?)
}

#[cfg(not(unix))]
fn os_host_name() -> Option<String> {
    None
}

fn log_name(raw: &str) -> Option<String> {
    let name: String = raw.trim().chars().take(MAX_HOST_NAME_CHARS).collect();
    (!name.is_empty()).then_some(name)
}

fn json_field_name(field: &Field) -> &str {
    field.name().strip_prefix("r#").unwrap_or(field.name())
}

fn is_credential_field(field: &Field) -> bool {
    let name = json_field_name(field);
    redaction::is_credential_json_key(name)
        || name.eq_ignore_ascii_case("x_orbit_press_token")
        || name.eq_ignore_ascii_case("set_cookie")
}

fn truncate_operational_json_line(
    mut line: serde_json::Map<String, Value>,
    max_bytes: usize,
) -> Result<serde_json::Map<String, Value>, std_fmt::Error> {
    line.insert("truncated".to_string(), Value::Bool(true));

    if let Some(Value::Object(fields)) = line.get_mut("fields") {
        // Pre-cap already-redacted strings to `max_bytes` so binary search
        // never rescans megabyte payloads.
        for value in fields.values_mut() {
            if let Value::String(text) = value {
                *text = truncate_json_string_to_encoded_budget(text, max_bytes);
            }
        }
    }

    if fit_fields_by_string_cap(&mut line, max_bytes)? {
        return Ok(line);
    }

    // Keys or non-string scalars alone exceed the budget. Drop non-reader
    // fields first, longest key first, then remaining fields if still over.
    drop_excess_fields(&mut line, max_bytes, false)?;
    if fit_fields_by_string_cap(&mut line, max_bytes)? {
        return Ok(line);
    }
    drop_excess_fields(&mut line, max_bytes, true)?;
    if fit_fields_by_string_cap(&mut line, max_bytes)? {
        return Ok(line);
    }

    // Last resort: an abnormally long target string prevents even empty fields
    // from fitting. Truncate target while preserving every fixed key.
    if let Some(Value::Object(fields)) = line.get_mut("fields") {
        fields.clear();
    }
    let current = serde_json::to_string(&line).map_err(|_| std_fmt::Error)?;
    if current.len() > max_bytes
        && let Some(Value::String(target)) = line.get_mut("target")
    {
        let target_encoded = json_encoded_str_len(target);
        let budget = target_encoded.saturating_sub(current.len() - max_bytes);
        *target = truncate_json_string_to_encoded_budget(target, budget);
    }
    Ok(line)
}

/// Cap every string field at the longest length with which the line fits, and
/// say whether there is one. The fields stay as they were when there is none.
fn fit_fields_by_string_cap(
    line: &mut serde_json::Map<String, Value>,
    max_bytes: usize,
) -> Result<bool, std_fmt::Error> {
    let original_fields = match line.get("fields") {
        Some(Value::Object(map)) => map.clone(),
        _ => return Ok(serialized_len(line)? <= max_bytes),
    };

    let mut try_cap = |cap: usize| -> Result<bool, std_fmt::Error> {
        let mut candidate = serde_json::Map::with_capacity(original_fields.len());
        for (key, value) in &original_fields {
            let capped = match value {
                Value::String(text) => {
                    Value::String(truncate_json_string_to_encoded_budget(text, cap))
                }
                other => other.clone(),
            };
            candidate.insert(key.clone(), capped);
        }
        line.insert("fields".to_string(), Value::Object(candidate));
        Ok(serialized_len(line)? <= max_bytes)
    };

    let mut lo = 2usize;
    if !try_cap(lo)? {
        line.insert("fields".to_string(), Value::Object(original_fields));
        return Ok(false);
    }
    let mut hi = max_bytes;
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if try_cap(mid)? {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    try_cap(lo)
}

fn serialized_len(line: &serde_json::Map<String, Value>) -> Result<usize, std_fmt::Error> {
    serde_json::to_string(line)
        .map(|serialized| serialized.len())
        .map_err(|_| std_fmt::Error)
}

fn drop_excess_fields(
    line: &mut serde_json::Map<String, Value>,
    max_bytes: usize,
    allow_reader_fields: bool,
) -> Result<(), std_fmt::Error> {
    let mut removable: Vec<String> = match line.get("fields") {
        Some(Value::Object(map)) => map
            .keys()
            .filter(|key| allow_reader_fields || !READER_QUERY_FIELDS.contains(&key.as_str()))
            .cloned()
            .collect(),
        _ => return Ok(()),
    };
    removable.sort_by_key(|key| std::cmp::Reverse(key.len()));

    for key in removable {
        if let Some(Value::Object(map)) = line.get_mut("fields") {
            map.remove(&key);
        }
        if fits_with_empty_strings(line, max_bytes)? {
            break;
        }
    }
    Ok(())
}

fn fits_with_empty_strings(
    line: &serde_json::Map<String, Value>,
    max_bytes: usize,
) -> Result<bool, std_fmt::Error> {
    let mut probe = line.clone();
    if let Some(Value::Object(map)) = probe.get_mut("fields") {
        for value in map.values_mut() {
            if matches!(value, Value::String(_)) {
                *value = Value::String(String::new());
            }
        }
    }
    let serialized = serde_json::to_string(&probe).map_err(|_| std_fmt::Error)?;
    Ok(serialized.len() <= max_bytes)
}

fn truncate_json_string_to_encoded_budget(raw: &str, max_encoded_bytes: usize) -> String {
    if max_encoded_bytes <= 2 {
        return String::new();
    }
    let content_budget = max_encoded_bytes - 2;
    let mut used = 0usize;
    let mut end = 0usize;
    for (idx, ch) in raw.char_indices() {
        let encoded = json_encoded_char_len(ch);
        if used + encoded > content_budget {
            break;
        }
        used += encoded;
        end = idx + ch.len_utf8();
    }
    raw[..end].to_string()
}

fn json_encoded_str_len(raw: &str) -> usize {
    2 + raw.chars().map(json_encoded_char_len).sum::<usize>()
}

fn json_encoded_char_len(ch: char) -> usize {
    match ch {
        '"' | '\\' | '\x08' | '\x0c' | '\n' | '\r' | '\t' => 2,
        c if (c as u32) < 0x20 => 6,
        c => c.len_utf8(),
    }
}

/// Install the default fmt + env-filter subscriber. Safe to call multiple
/// times — subsequent calls are no-ops (mirrors the current behaviour in
/// `orbit-cli/src/entry/run.rs`).
///
/// `default_filter` is applied when `RUST_LOG` is unset (e.g. `"warn"`,
/// `"orbit=debug"`).
///
/// The JSONL layer is installed immediately but opens the file only on the
/// first event. Path resolution reads environment variables only; it does
/// not walk the log directory or parse `config.toml`. Beside a run's broker
/// the run's host owns the feed, and no JSONL layer is installed.
pub fn init_default_subscriber(env: &crate::Env, default_filter: &str) {
    init_subscriber_with_file_filter(env, default_filter, default_filter);
}

/// Install stderr and JSONL layers with independent defaults. `RUST_LOG`, when
/// set and valid, overrides both; otherwise callers can retain additional file
/// evidence without also printing it as a terminal diagnostic.
pub fn init_subscriber_with_file_filter(
    env: &crate::Env,
    stderr_default: &str,
    file_default: &str,
) {
    init_subscriber_with_stderr_mode(
        env,
        stderr_default,
        Some(file_default),
        StderrLogMode::Direct,
    );
}

/// Install the stderr layer alone, for a process whose JSONL feed another
/// process owns: nothing here resolves, opens or rotates a log file.
/// `RUST_LOG`, when set and valid, overrides `stderr_default`.
pub fn init_stderr_subscriber(env: &crate::Env, stderr_default: &str) {
    init_subscriber_with_stderr_mode(env, stderr_default, None, StderrLogMode::Direct);
}

/// Install the stderr layer and optional JSONL file layer with a configurable
/// [`StderrLogMode`].
///
/// When `stderr_mode` is [`StderrLogMode::HeldUntilReady`] and `RUST_LOG` is
/// not explicitly set to a valid filter, formatted stderr log lines are held in
/// memory until [`release_stderr_logs`] flushes them to stderr or
/// [`discard_stderr_logs`] drops them. Any installed JSONL file layer is
/// unaffected and receives every event immediately.
///
/// No JSONL file layer is installed when `file_default` is `None` (for example
/// below a confined plugin backend whose host owns the feed), when
/// `run_host_owns_jsonl_feed` is true (`ORBIT_PLUGIN_BROKER` is set without an
/// explicit root diverting the feed from the managed registry root), or when
/// the log path cannot be initialized. In those stderr-only processes, held
/// warnings discarded by [`discard_stderr_logs`] before a machine-mode JSON
/// error (to keep stderr one JSON object per STD-01 R19) — or lost before
/// release on a panic while held, a closed-stdout early exit, or held output
/// past the gate's 256 KiB cap — are dropped with no local log copy. Setting an
/// explicit valid `RUST_LOG` bypasses the hold and writes diagnostics to stderr
/// immediately.
pub fn init_subscriber_with_stderr_mode(
    env: &crate::Env,
    stderr_default: &str,
    file_default: Option<&str>,
    stderr_mode: StderrLogMode,
) {
    let hold_stderr = stderr_mode == StderrLogMode::HeldUntilReady && !has_explicit_rust_log(env);
    let gate = Arc::new(if hold_stderr {
        StderrGate::held()
    } else {
        StderrGate::direct()
    });
    let _ = STDERR_GATE.set(Arc::clone(&gate));
    let stderr_layer = fmt::layer()
        .with_writer(GatedStderrMakeWriter(gate))
        .with_ansi(stderr_ansi_enabled(env))
        .fmt_fields(RedactingFields::default())
        .with_filter(env_filter(env, stderr_default));
    let Some(file_default) = file_default.filter(|_| !run_host_owns_jsonl_feed(env)) else {
        let _ = Registry::default().with(stderr_layer).try_init();
        return;
    };
    match global_jsonl_log_path(env) {
        Ok(path) => {
            let (file_layer, guards) = split_jsonl_layer_at_path(&path, agent_write_gate(env));
            if FILE_GUARD.set(Mutex::new(Some(guards))).is_ok() {
                let _ = Registry::default()
                    .with(stderr_layer)
                    .with(file_layer.with_filter(env_filter(env, file_default)))
                    .try_init();
            } else {
                let _ = Registry::default().with(stderr_layer).try_init();
                emit_log_init_warning("JSONL tracing worker guard was already initialized");
            }
        }
        Err(err) => {
            let _ = Registry::default().with(stderr_layer).try_init();
            emit_log_init_warning(&err.to_string());
        }
    }
}

/// Flush any held stderr tracing lines to stderr and switch subsequent stderr
/// logging to direct writes. No-op when not held or already finalized.
pub fn release_stderr_logs() {
    if let Some(gate) = STDERR_GATE.get() {
        gate.release();
    }
}

/// Drop any held stderr tracing lines and suppress subsequent stderr logging
/// while leaving any installed JSONL file feed untouched. When no JSONL layer
/// was installed (beside a run's broker without a diverting explicit root, or
/// below a confined plugin backend whose host owns the feed), dropped lines
/// have no local log copy. No-op when not held (including when an explicit
/// `RUST_LOG` bypassed the hold) or already finalized.
pub fn discard_stderr_logs() {
    if let Some(gate) = STDERR_GATE.get() {
        gate.discard();
    }
}

fn has_explicit_rust_log(env: &crate::Env) -> bool {
    env.rust_log()
        .and_then(OsStr::to_str)
        .is_some_and(|value| EnvFilter::try_new(value).is_ok())
}

/// Drain the JSONL writer's queue to disk and stop its worker.
///
/// The JSONL layer writes through a background worker, and only dropping its
/// guard flushes the queue and joins the worker. Rust never drops statics and
/// `std::process::exit` skips destructors, so a process that ends without
/// calling this loses whatever it logged last. Call it once when the process
/// is about to end; JSONL records emitted afterwards are discarded, while
/// stderr logging continues. Repeated calls are no-ops.
pub fn shutdown_jsonl_writer() {
    let Some(slot) = FILE_GUARD.get() else {
        return;
    };
    // Taken under the lock, dropped after it: the drop joins the worker.
    let guard = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
    drop(guard);
}

/// [`std::process::exit`] after [`shutdown_jsonl_writer`], so the records
/// logged right before an early exit reach the JSONL feed.
pub fn exit(code: i32) -> ! {
    shutdown_jsonl_writer();
    std::process::exit(code)
}

/// Whether a stream may carry ANSI styling, given its terminal-ness and the
/// color environment (`TERM`, `NO_COLOR`, `CLICOLOR_FORCE`).
///
/// This is the one color policy for the process: the CLI output sink decides
/// stdout with it and the stderr log layer decides stderr with it, so the two
/// cannot disagree. Only a terminal renders escapes. Everywhere else the
/// stream is captured as text — an MCP client keeps a stdio server's stderr as
/// its log, a supervisor writes it to a file — and the escapes would arrive as
/// literal `\x1b[2m` noise. On a terminal, `TERM=dumb` and a non-empty
/// `NO_COLOR` disable styling; a non-empty `CLICOLOR_FORCE` only restates the
/// terminal default, since forcing color into a non-terminal is not offered.
pub fn ansi_allowed(
    is_terminal: bool,
    term: Option<&str>,
    no_color: Option<&str>,
    clicolor_force: Option<&str>,
) -> bool {
    let is_set = |value: Option<&str>| value.is_some_and(|value| !value.is_empty());
    if !is_terminal || term == Some("dumb") || is_set(no_color) {
        return false;
    }
    // `CLICOLOR_FORCE` cannot turn on what the terminal check refused above.
    let _ = clicolor_force;
    true
}

/// [`ansi_allowed`] for stderr, reading the color environment from the process.
#[expect(
    clippy::disallowed_methods,
    reason = "subscriber color depends on whether stderr is a terminal"
)]
fn stderr_ansi_enabled(env: &crate::Env) -> bool {
    ansi_allowed(
        io::stderr().is_terminal(),
        env.term().map(OsStr::to_string_lossy).as_deref(),
        env.no_color().map(OsStr::to_string_lossy).as_deref(),
        env.clicolor_force().map(OsStr::to_string_lossy).as_deref(),
    )
}

/// Roll and prune the global JSONL feed.
///
/// Call from long-lived processes (`orbit mcp serve`, `orbit clock tick`,
/// `orbit web serve`) so archives are reaped even when
/// the active file is within budget. Short-lived commands skip this and
/// only rotate on first JSONL write when a single `metadata()` check shows
/// the active file is oversized.
pub fn rotate_global_jsonl_best_effort(env: &crate::Env) {
    let Ok(path) = global_jsonl_log_path(env) else {
        return;
    };
    let config = super::log_rotation::LogRotationConfig::default();
    super::log_rotation::rotate_and_prune(&path, &config);
    if let Some(agent_path) = agent_jsonl_log_path(&path) {
        super::log_rotation::rotate_and_prune(&agent_path, &config.agent_output());
    }
}

/// Pre-emission scrubber for callers that need to sanitize text before writing
/// it outside the tracing pipeline. Applies env-value redaction plus the
/// default HTTP header/JSON patterns.
///
/// `init_default_subscriber` installs field-level tracing redaction
/// automatically; prefer emitting raw structured fields to `tracing::*` and
/// reserve this helper for non-tracing surfaces such as audit blobs written
/// directly to disk.
pub fn redact_event_text(message: &str) -> String {
    redaction::redact_all(message)
}

// Visible to sibling-layout logging tests; the filter construction is a
// focused seam for subscriber behavior.
pub(super) fn env_filter(env: &crate::Env, default_filter: &str) -> EnvFilter {
    env.rust_log()
        .and_then(OsStr::to_str)
        .and_then(|value| EnvFilter::try_new(value).ok())
        .unwrap_or_else(|| EnvFilter::new(default_filter))
}

/// Resolve the canonical path to the global JSONL tracing feed
/// (`$HOME/.orbit/state/logs/orbit.jsonl`, or the managed child's registry
/// root). A managed child uses `ORBIT_REGISTRY_ROOT` only when the complete
/// managed-run context is present, matching global-root resolution in
/// `orbit-core` — except that an explicit `--root`/`ORBIT_ROOT` naming a
/// different root diverts the feed under that root, keeping a scratch
/// invocation's startup tracing out of the inherited registry. Returned as
/// `Result` because the path depends on environment
/// variables; callers that need a fallback should fall back to a
/// workspace-relative path or fail with a clear error.
///
/// Producers and readers MUST agree on this path — `init_default_subscriber`
/// writes here, and `orbit log` reads here by default.
pub fn global_jsonl_log_path(env: &crate::Env) -> io::Result<PathBuf> {
    let orbit_root = match managed_registry_root(env)? {
        Some(managed_root) => match explicit_log_root(env)? {
            Some(explicit_root) if !log_paths_equivalent(&explicit_root, &managed_root) => {
                explicit_root
            }
            _ => managed_root,
        },
        None => {
            let home = home_dir(env).map_err(|_| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "cannot resolve HOME/USERPROFILE for JSONL tracing log",
                )
            })?;
            home.join(".orbit")
        }
    };

    Ok(orbit_root.join("state").join("logs").join("orbit.jsonl"))
}

/// Whether this process runs beside a run's broker and would write that run's
/// host feed. The host owns the feed then, and the process's sandbox cannot
/// write it, so only stderr is installed. A command an explicit root diverts
/// to its own feed keeps that feed.
fn run_host_owns_jsonl_feed(env: &crate::Env) -> bool {
    if env.orbit_plugin_broker().is_none() {
        return false;
    }
    !matches!(
        (managed_registry_root(env), explicit_log_root(env)),
        (Ok(Some(managed)), Ok(Some(explicit))) if !log_paths_equivalent(&explicit, &managed)
    )
}

/// Resolve the registry root carried by an Orbit-managed child. The run ID is
/// part of the trust boundary: an inherited locator without it must not
/// redirect ordinary commands' logs.
fn managed_registry_root(env: &crate::Env) -> io::Result<Option<PathBuf>> {
    let managed = env
        .orbit_managed_run_context()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|value| matches!(value.trim(), "1" | "true" | "TRUE"));
    if !managed
        || env
            .orbit_run_id()
            .and_then(std::ffi::OsStr::to_str)
            .is_none_or(|value| value.trim().is_empty())
    {
        return Ok(None);
    }

    let Some(value) = env.orbit_registry_root().filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let root = PathBuf::from(value);
    if !root.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "ORBIT_REGISTRY_ROOT must be an absolute path inside an Orbit-managed run",
        ));
    }
    Ok(Some(root))
}

/// The explicit data root for log diversion, when argv or `ORBIT_ROOT` names
/// one. Only consulted after [`managed_registry_root`] has proved a complete
/// managed context, so unmanaged invocations never reach this diversion and
/// keep their ordinary home feed (the friction-tracing fixture depends on
/// that). `--root` is global and may appear after a subcommand (e.g.
/// `orbit clock tick --root …`), so the whole argv is scanned for its first
/// occurrence, mirroring `plugin_root_override` in `orbit-cli`; scanning
/// stops at `--`, after which `--root` belongs to a child command.
fn explicit_log_root(env: &crate::Env) -> io::Result<Option<PathBuf>> {
    if let Some(raw) = explicit_root_arg_value() {
        return resolve_explicit_log_root(env, &raw).map(Some);
    }
    let Some(value) = env.orbit_root().filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let raw = value.to_string_lossy();
    if raw.trim().is_empty() {
        return Ok(None);
    }
    resolve_explicit_log_root(env, &raw).map(Some)
}

fn explicit_root_arg_value() -> Option<String> {
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let arg = arg.to_string_lossy().into_owned();
        if arg == "--" {
            return None;
        }
        if let Some(value) = arg.strip_prefix("--root=") {
            return (!value.trim().is_empty()).then(|| value.to_string());
        }
        if arg == "--root" {
            return args
                .next()
                .map(|value| value.to_string_lossy().into_owned())
                .filter(|value| !value.trim().is_empty());
        }
    }
    None
}

/// Expand `~` and anchor a relative explicit root at the cwd, matching
/// `resolve_generation_root` in `orbit-runtime`. No existence requirement:
/// `orbit --root <new> init` logs before the root is created.
fn resolve_explicit_log_root(env: &crate::Env, raw: &str) -> io::Result<PathBuf> {
    let value = raw.trim();
    let path = if value == "~" || value.starts_with("~/") {
        let home = home_dir(env).map_err(|_| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "cannot expand '~' in explicit root because HOME/USERPROFILE is not set",
            )
        })?;
        let suffix = value.strip_prefix("~/").unwrap_or("");
        home.join(suffix.trim_start_matches('/'))
    } else {
        let path = PathBuf::from(value);
        if path.is_absolute() {
            path
        } else {
            std::env::current_dir()?.join(path)
        }
    };
    let mut normalized = PathBuf::new();
    for component in path.components() {
        if !matches!(component, std::path::Component::CurDir) {
            normalized.push(component.as_os_str());
        }
    }
    if normalized
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Ok(normalized.canonicalize().unwrap_or(normalized));
    }
    Ok(normalized)
}

fn log_paths_equivalent(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn split_jsonl_layer_at_path<S>(
    path: &Path,
    write_gate: Option<PathBuf>,
) -> (
    impl Layer<S> + Send + Sync + 'static + use<S>,
    Vec<WorkerGuard>,
)
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    let agent_path = path.with_file_name("orbit-agent.jsonl");
    // Operational lines are human-scale and stay lossy so a stalled disk cannot
    // block the process. Agent relay lines are the persistent feed: a full
    // queue blocks the emitter instead of discarding stdout or stderr.
    let (operational, operational_guard) = NonBlockingBuilder::default()
        .buffered_lines_limit(JSONL_QUEUE_LINES)
        .lossy(true)
        .thread_name("orbit-jsonl")
        .finish(LazyJsonlWriter::new(path.to_path_buf()));
    let (agent, agent_guard) = NonBlockingBuilder::default()
        .buffered_lines_limit(JSONL_QUEUE_LINES)
        .lossy(false)
        .thread_name("orbit-agent-log")
        .finish(LazyJsonlWriter::agent(agent_path, write_gate));
    let layer = fmt::layer()
        .event_format(RedactingJsonEventFormat::for_feed(path))
        .fmt_fields(RedactingFields::json())
        .with_ansi(false)
        .with_writer(SplitJsonlWriter { operational, agent });
    (layer, vec![operational_guard, agent_guard])
}

/// Debug builds can stall the agent writer's first disk write on a fixture
/// FIFO until the queue fills.
fn agent_write_gate(_env: &crate::Env) -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    {
        _env.orbit_test_agent_jsonl_gate()
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    }
    #[cfg(not(debug_assertions))]
    {
        None
    }
}

fn open_jsonl_file(path: &Path) -> io::Result<File> {
    let config = super::log_rotation::LogRotationConfig::default();
    let config = if path
        .file_name()
        .is_some_and(|name| name == "orbit-agent.jsonl")
    {
        config.agent_output()
    } else {
        config
    };
    super::log_rotation::rotate_if_active_exceeds_budget(path, &config);
    if let Some(parent) = path.parent() {
        create_private_dir_all(parent).map_err(|err| {
            io::Error::new(
                err.kind(),
                format!(
                    "cannot create JSONL tracing log directory {}: {err}",
                    parent.display()
                ),
            )
        })?;
    }
    append_private_file(path).map_err(|err| {
        io::Error::new(
            err.kind(),
            format!("cannot open JSONL tracing log {}: {err}", path.display()),
        )
    })
}

// Visible to sibling-layout logging tests that verify stderr fallback behavior.
pub(super) fn emit_log_init_warning(warning: &str) {
    tracing::warn!(
        target: "orbit_common::observability::logging",
        error = warning,
        "failed to initialize JSONL tracing log"
    );
}
