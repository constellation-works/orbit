//! The output sink: one answer per invocation to "who is reading this?".
//!
//! Resolved once at startup from stdout, the process environment, and the
//! global `--format` argument, per `docs/design/terminal-interface/specs/output-modes.md`
//! §1–§2 ([ADR-0306]). Nothing downstream re-derives these answers: this module
//! is the only place in the crate that queries terminal state, a property
//! enforced by `scripts/architecture/check-terminal-state-guard.sh`.
//!
//! `main` resolves the sink, calls [`OutputSink::apply_color_policy`], and
//! hands the sink to `output::common::render`, which is the only consumer. Commands
//! return payloads and never see a sink at all, so there is no process global
//! to read: the value is a parameter of the single render call [ORB-10586,
//! superseding ADR-0314's process-global decision]. Color emission is decided
//! in exactly one place: `apply_color_policy` overrides the `colored` crate's
//! own env detection, and `output::common::table` is handed the same answer for
//! `comfy_table`, so the two styling backends can no longer disagree about
//! `NO_COLOR` [ADR-0308].

use clap::ValueEnum;
use orbit_common::Env;
use std::ffi::OsStr;
use std::io::IsTerminal;

use super::wrap::{display_width, wrap_prose_lines};

/// The widest `Label:` (colon included) that counts as a label. Longer
/// prefixes are sentences that happen to contain a colon; hanging under
/// them would narrow every continuation line.
const MAX_LABEL_COLUMNS: usize = 32;

/// The value of the global `--format` argument, and of `ORBIT_FORMAT`.
///
/// `auto` is a request to decide from the sink; the other values name a
/// rendering directly. `plain` selects the untruncated piped form on any sink.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum FormatArg {
    /// Decide from the sink: a table on a terminal, plain text otherwise.
    Auto,
    /// Aligned columns with a header.
    Table,
    /// Untruncated text with tab-separated fields; a header row only with --header.
    Plain,
    /// A single JSON document.
    Json,
    /// One complete JSON document per line.
    Ndjson,
}

/// The mode a renderer renders in, after `auto` has been resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputMode {
    /// Aligned columns with a header, truncated to the sink's width.
    Table,
    /// `table` with the header suppressed (unless `--header` asked for it),
    /// borders and ANSI absent, truncation disabled, and single-tab field
    /// separators — the form `cut -f` expects.
    Plain,
    /// A single JSON document.
    Json,
    /// One complete JSON document per line, flushed per record.
    Ndjson,
}

/// The environment variables the sink reads, captured once so that resolution
/// is a pure function of its inputs and can be tested without mutating the
/// process environment.
#[derive(Clone, Debug, Default)]
pub struct SinkEnv {
    /// `COLUMNS` — an explicit terminal width, preferred over querying stdout.
    pub columns: Option<String>,
    /// `ORBIT_FORMAT` — the environment rung of the mode precedence.
    pub format: Option<String>,
    /// `NO_COLOR` — any non-empty value disables color.
    pub no_color: Option<String>,
    /// `CLICOLOR_FORCE` — captured but ignored by the shared ANSI policy: it
    /// never overrides an off condition or enables color on a non-terminal.
    pub clicolor_force: Option<String>,
    /// `TERM` — `dumb` disables color unconditionally.
    pub term: Option<String>,
}

impl SinkEnv {
    /// Read the sink-relevant variables from the captured process environment.
    pub fn from_process(env: &Env) -> Self {
        Self {
            columns: read_var(env.columns()),
            format: read_var(env.orbit_format()),
            no_color: read_var(env.no_color()),
            clicolor_force: read_var(env.clicolor_force()),
            term: read_var(env.term()),
        }
    }
}

/// Everything a renderer is allowed to know about its destination, resolved
/// once per invocation.
#[derive(Clone, Copy, Debug)]
pub struct OutputSink {
    is_tty: bool,
    width: u16,
    color_allowed: bool,
    mode: OutputMode,
    explicit_table: bool,
    legacy_json: bool,
    plain_header: bool,
}

impl OutputSink {
    /// Resolve the sink for this invocation from the real process environment.
    ///
    /// Called exactly once, from `main`. `requested` is the global `--format`
    /// value, absent when the flag was not passed; `legacy_json` is whether the
    /// global `--json` or command-local `--ops` boolean was set (mode
    /// precedence rung 2, migration step 2).
    pub fn from_process(env: &Env, requested: Option<FormatArg>, legacy_json: bool) -> Self {
        let is_tty = std::io::stdout().is_terminal();
        // Only ask the terminal for its size when there is a terminal; a
        // non-TTY sink has width 0 no matter what the ioctl would report.
        let terminal_width = if is_tty { query_terminal_width() } else { None };
        Self::resolve(
            is_tty,
            &SinkEnv::from_process(env),
            terminal_width,
            requested,
            legacy_json,
        )
    }

    /// Resolve a sink from explicit inputs.
    ///
    /// `terminal_width` is what querying the terminal reported, or `None` when
    /// there is nothing to query. `legacy_json` selects the global `--json` or command-local
    /// `--ops` compatibility rung (mode precedence rung 2).
    ///
    /// Tests must construct sinks through here rather than through
    /// [`OutputSink::from_process`]: `make ci` runs without a TTY, so a test
    /// that relies on the ambient environment asserts the piped path while
    /// appearing to test the terminal path.
    pub fn resolve(
        is_tty: bool,
        env: &SinkEnv,
        terminal_width: Option<u16>,
        requested: Option<FormatArg>,
        legacy_json: bool,
    ) -> Self {
        let mode = resolve_mode(is_tty, env, requested, legacy_json);
        Self {
            is_tty,
            width: resolve_width(is_tty, env, terminal_width),
            color_allowed: mode != OutputMode::Plain && resolve_color(is_tty, env),
            mode,
            explicit_table: requested == Some(FormatArg::Table),
            legacy_json,
            plain_header: false,
        }
    }

    /// Prepend each table's header row to its plain form, as the global
    /// `--header` asks (`specs/output-modes.md` §1). Off by default, so the
    /// plain form a script already parses keeps its bytes.
    #[must_use]
    pub fn with_plain_header(mut self, plain_header: bool) -> Self {
        self.plain_header = plain_header;
        self
    }

    /// Whether a table's plain form starts with its header row.
    pub fn plain_header(&self) -> bool {
        self.plain_header
    }

    /// Whether stdout is a terminal.
    pub fn is_tty(&self) -> bool {
        self.is_tty
    }

    /// The width to truncate to. `0` means "do not truncate" — never a
    /// guessed default, because assuming a width for a sink that has none
    /// silently truncates data in a file.
    pub fn width(&self) -> u16 {
        self.width
    }

    /// Whether ANSI styling may be emitted.
    pub fn color_allowed(&self) -> bool {
        self.color_allowed
    }

    /// The resolved output mode.
    pub fn mode(&self) -> OutputMode {
        self.mode
    }

    /// The width to fit a rendering into, or `None` when the sink has none and
    /// nothing may be truncated. The `0`-means-no-truncation encoding of
    /// [`OutputSink::width`] is converted here so no renderer has to know it.
    pub fn truncate_width(&self) -> Option<usize> {
        (self.width > 0).then(|| usize::from(self.width))
    }

    /// Word-wrap human prose to the terminal's display width, preserving
    /// explicit line breaks and indentation. Plain and machine-readable modes,
    /// pipes and terminals with no known width retain the original bytes.
    /// Words wider than an entire line are split only when necessary to fit.
    pub(crate) fn wrap_prose<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
        if !self.is_tty || self.mode != OutputMode::Table || self.width == 0 {
            return std::borrow::Cow::Borrowed(text);
        }
        let lines = text.split('\n').map(|line| {
            if line.is_empty() {
                return String::new();
            }
            let width = usize::from(self.width);
            let (mut prefix, mut content, mut indent) = prose_prefix(line, width);
            // A hanging indent must not force a fitting token to split, or
            // leave less room than a wide grapheme needs. Wrap the whole line
            // without padding when any token needs the extra columns.
            if indent > 0
                && content
                    .split_whitespace()
                    .any(|word| display_width(word) > width - indent)
            {
                (prefix, content, indent) = ("", line, 0);
            }
            let mut lines = wrap_prose_lines(content, width, indent).into_iter();
            let Some(first) = lines.next() else {
                return line.to_string();
            };
            let mut wrapped = format!("{prefix}{}", first.get(indent..).unwrap_or_default());
            for continuation in lines {
                wrapped.push('\n');
                wrapped.push_str(&continuation);
            }
            wrapped
        });
        std::borrow::Cow::Owned(lines.collect::<Vec<_>>().join("\n"))
    }

    /// Whether a spinner, bar, or ticker may be drawn (spec §6).
    ///
    /// A terminal is necessary but not sufficient: `json` and `ndjson` are
    /// chosen by consumers who are not watching, so they stay silent on a TTY
    /// too.
    pub fn progress_allowed(&self) -> bool {
        self.is_tty && !matches!(self.mode, OutputMode::Json | OutputMode::Ndjson)
    }

    /// Whether JSON should be pretty-printed.
    ///
    /// Spec §3 says "only when `is_tty`", and that is what `--format json`
    /// does. The global `--json` rung is pinned to pretty
    /// regardless: every one of those branches called
    /// `output::common::json::print_pretty` unconditionally before the conversion, and
    /// existing `--json` invocations must remain byte-identical. The
    /// two rungs therefore differ deliberately — `--json | jq` keeps the bytes
    /// it has always had, and `--format json` gets the spec's shape.
    pub fn pretty_json(&self) -> bool {
        self.is_tty || self.legacy_json
    }

    /// Whether a column carrying the same value in every row may be dropped
    /// (`specs/table-rendering.md` §5).
    ///
    /// Suppression is a readability heuristic for a human reading columns, so
    /// it applies to the `table` rendering only. The plain form is what a pipe
    /// receives, and there a dropped column silently shifts every later field
    /// left with no header to say so — `orbit audit list --status denied` is
    /// the case that found this, emitting three fields for a result set whose
    /// timestamps happened to agree while a mixed one emitted six [ORB-12113].
    ///
    /// Asking for `--format table` explicitly is asking for the table's full
    /// shape, so it turns the heuristic off too; `auto` on a terminal retains
    /// it. A command that renders a fixed-shape view rather than a result set
    /// opts out separately, via
    /// [`Table::keep_all_columns`](crate::output::common::table::Table::keep_all_columns).
    pub fn suppress_uniform_columns(&self) -> bool {
        self.mode == OutputMode::Table && !self.explicit_table
    }

    /// Point the `colored` crate at this sink's answer instead of its own
    /// environment detection.
    ///
    /// `colored` and `comfy_table` each ship a private `NO_COLOR`/TTY probe, and
    /// they do not agree — that disagreement is why a redirect used to capture
    /// escape sequences from the line-rendering paths. Overriding here, once,
    /// makes the sink the single decider for both: `comfy_table` is told
    /// per-render by `output::common::table`, and every `colored` call in the crate is
    /// covered by this override.
    pub fn apply_color_policy(&self) {
        colored::control::set_override(self.color_allowed);
    }
}

fn read_var(value: Option<&OsStr>) -> Option<String> {
    value.and_then(OsStr::to_str).map(ToOwned::to_owned)
}

// Return the literal first-line prefix and its display width. ANSI SGR sequences
// in labels are retained but do not occupy columns. Keep at least one column
// available for prose on unusually narrow terminals. A `- ` bullet, a leading
// timestamp (see `stamp_prefix_end`) or a short `Label: ` (see
// `is_short_label`) hangs its continuation under the text it introduces.
fn prose_prefix(line: &str, width: usize) -> (&str, &str, usize) {
    use unicode_width::UnicodeWidthStr;

    let leading = line.len() - line.trim_start_matches(' ').len();
    let rest = &line[leading..];
    let mut end = leading;
    if rest.starts_with("- ") {
        end += 2;
    } else if let Some(stamp_end) = stamp_prefix_end(rest) {
        end = leading + stamp_end;
    } else {
        let mut visible = String::new();
        let mut chars = rest.char_indices().peekable();
        let mut colon = false;
        while let Some((offset, ch)) = chars.next() {
            if ch == '\x1b' && chars.peek().is_some_and(|(_, c)| *c == '[') {
                chars.next();
                for (_, c) in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
                continue;
            }
            if colon && ch == ' ' {
                if is_short_label(&visible) {
                    end = leading + offset + 1;
                }
                break;
            }
            if colon {
                break;
            }
            visible.push(ch);
            if visible.width() > MAX_LABEL_COLUMNS {
                break;
            }
            colon = ch == ':';
        }
    }
    let prefix = &line[..end];
    let visible_prefix = if end == leading {
        String::new()
    } else {
        let mut visible = String::new();
        let mut chars = prefix.chars();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' {
                for c in chars.by_ref() {
                    if c == 'm' {
                        break;
                    }
                }
            } else {
                visible.push(ch);
            }
        }
        visible
    };
    let indent = if end == leading {
        leading
    } else {
        visible_prefix.width()
    };
    if indent >= width {
        return ("", line, 0);
    }
    (prefix, &line[end..], indent)
}

/// Whether the visible text scanned so far, ending in `:`, is a label rather
/// than the opening of a sentence. The scan has already refused anything
/// wider than [`MAX_LABEL_COLUMNS`]; a label is also at most three words and
/// parenthesis-free, so `… (left out: …)` and
/// `grok tool telemetry unavailable (json): …` wrap at the line's own indent
/// while `Claim mutation receipts: …` still hangs.
fn is_short_label(visible: &str) -> bool {
    visible.split_whitespace().count() <= 3 && !visible.contains(['(', ')'])
}

/// The byte offset just past a timestamp that opens `rest` and the space after
/// it: `[04:03] `, `[11-30 04:03] ` or `[2026-11-30 04:03] `. A history or
/// comment row starts this way, so its wrapped text hangs under the words after
/// the stamp instead of falling back to the entry's own column.
fn stamp_prefix_end(rest: &str) -> Option<usize> {
    let mut visible = visible_chars(rest);
    if visible.next()?.1 != '[' {
        return None;
    }
    let mut colon = false;
    while let Some((_, ch)) = visible.next() {
        match ch {
            ']' => {
                let (offset, space) = visible.next()?;
                return (colon && space == ' ').then_some(offset + 1);
            }
            ':' => colon = true,
            '0'..='9' | '-' | ' ' => {}
            _ => return None,
        }
    }
    None
}

/// The characters of `text` outside ANSI CSI sequences, each with its byte
/// offset in `text`. Escape sequences are skipped whole, so a dimmed stamp is
/// read as its visible text.
fn visible_chars(text: &str) -> impl Iterator<Item = (usize, char)> + '_ {
    let mut chars = text.char_indices().peekable();
    std::iter::from_fn(move || {
        loop {
            let (offset, ch) = chars.next()?;
            if ch == '\x1b' && chars.peek().is_some_and(|(_, c)| *c == '[') {
                chars.next();
                for (_, c) in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
                continue;
            }
            return Some((offset, ch));
        }
    })
}

/// Whether process stdin is a terminal.
///
/// Interactive prompts (`orbit init`) wait without a deadline when a human is
/// at stdin, and apply a hang-breaker on a pipe or socket. This is independent
/// of [`OutputSink::is_tty`], which describes stdout.
pub fn stdin_is_terminal() -> bool {
    std::io::stdin().is_terminal()
}

/// Whether stderr has a terminal for an explicit prompt, such as an
/// administrator authentication prompt or the browser-kit offer. A shell
/// installer may arrive via a stdin pipe while stderr still points at the
/// user's terminal.
pub fn stderr_is_terminal() -> bool {
    std::io::stderr().is_terminal()
}

/// `COLUMNS` first, then what the terminal reported, then 0.
///
/// A non-TTY sink is 0 regardless of either, so `COLUMNS=200 orbit … > file`
/// cannot width-adapt a file.
fn resolve_width(is_tty: bool, env: &SinkEnv, terminal_width: Option<u16>) -> u16 {
    if !is_tty {
        return 0;
    }
    env.columns
        .as_deref()
        .and_then(parse_width)
        .or(terminal_width)
        .unwrap_or(0)
}

/// A width is a positive integer; `0` and unparseable values mean "unknown"
/// and fall through to the next source rather than truncating to nothing.
fn parse_width(raw: &str) -> Option<u16> {
    match raw.trim().parse::<u16>() {
        Ok(0) | Err(_) => None,
        Ok(width) => Some(width),
    }
}

/// Color precedence, per `specs/color-and-styling.md` §2.
///
/// Delegates to the process-wide policy shared with the stderr log layer
/// (`orbit_common::observability::logging::ansi_allowed`): a non-TTY sink,
/// `TERM=dumb`, or a non-empty `NO_COLOR` disable color; otherwise a TTY gets
/// color.
fn resolve_color(is_tty: bool, env: &SinkEnv) -> bool {
    orbit_common::observability::logging::ansi_allowed(
        is_tty,
        env.term.as_deref(),
        env.no_color.as_deref(),
        env.clicolor_force.as_deref(),
    )
}

/// Mode precedence, per `specs/output-modes.md` §2. First match wins.
fn resolve_mode(
    is_tty: bool,
    env: &SinkEnv,
    requested: Option<FormatArg>,
    legacy_json: bool,
) -> OutputMode {
    // 1. `--format <mode>` explicitly passed.
    if let Some(format) = requested {
        return render_as(format, is_tty);
    }
    // 2. Global `--json` shorthand or command-local `--ops`.
    if legacy_json {
        return OutputMode::Json;
    }
    // 3. `ORBIT_FORMAT`. An unrecognized value falls through to `auto` rather
    //    than failing the command — an exported variable must not break every
    //    invocation in the shell that set it.
    if let Some(format) = env
        .format
        .as_deref()
        .and_then(|raw| FormatArg::from_str(raw.trim(), true).ok())
    {
        return render_as(format, is_tty);
    }
    // 4. `auto`.
    render_as(FormatArg::Auto, is_tty)
}

/// Resolve `auto` against the sink; the other modes name their rendering.
fn render_as(format: FormatArg, is_tty: bool) -> OutputMode {
    match format {
        FormatArg::Auto if is_tty => OutputMode::Table,
        FormatArg::Auto => OutputMode::Plain,
        FormatArg::Table => OutputMode::Table,
        FormatArg::Plain => OutputMode::Plain,
        FormatArg::Json => OutputMode::Json,
        FormatArg::Ndjson => OutputMode::Ndjson,
    }
}

/// Ask the terminal attached to stdout for its column count.
#[cfg(unix)]
fn query_terminal_width() -> Option<u16> {
    // SAFETY: `winsize` is a plain-data struct with no invalid bit patterns,
    // and `TIOCGWINSZ` only writes into it. The return code is checked before
    // the struct is read.
    let size = unsafe {
        let mut size: libc::winsize = std::mem::zeroed();
        let rc = libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &raw mut size);
        if rc != 0 {
            return None;
        }
        size
    };
    (size.ws_col > 0).then_some(size.ws_col)
}

/// No terminal query outside unix; `COLUMNS` is the only width source there.
#[cfg(not(unix))]
fn query_terminal_width() -> Option<u16> {
    None
}

/// Return stderr for prompts and child-process progress kept off stdout.
pub(crate) fn stderr() -> std::io::Stderr {
    std::io::stderr()
}
