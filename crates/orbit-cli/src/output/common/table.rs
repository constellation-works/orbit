//! Borderless list rendering: a header row followed by exactly one line per record.
//!
//! No box glyphs, two-space gutters, and cells truncated to width rather than
//! wrapped, so `grep`/`cut`/`awk` see whole records. The contract is
//! `docs/design/terminal-interface/specs/table-rendering.md` (ADR-0307).
//!
//! [`Table::add_row`] is the only way to add a row and it caps every row at one
//! line; `comfy_table`'s unbounded row constructor is not reachable from outside
//! this module.
//!
//! Width and styling both come from the `OutputSink` the renderer passes in
//! (ADR-0306): a zero-width sink truncates nothing, and a sink that disallows
//! color renders the same bytes a file redirect would.

use comfy_table::{
    Attribute, Cell as GridCell, CellAlignment, ColumnConstraint, ContentArrangement, Row,
    Table as Grid, Width, presets,
};
use orbit_types::plugin::escape_terminal_control;
use std::borrow::Cow;
use std::io::Write;

use crate::output::common::color::Role;
use crate::output::common::render;
use crate::output::common::sink::{OutputMode, OutputSink};

/// Spaces between two rendered columns.
const GUTTER: usize = 2;

/// Narrowest a flexible column may be squeezed before it is dropped instead.
const FLEXIBLE_FLOOR: usize = 8;

/// Marks a value that did not fit its column.
const ELLIPSIS: &str = "…";

/// Whether a column may be squeezed when the result set is wider than the sink.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sizing {
    /// IDs, statuses, timestamps: rendered whole or not at all.
    Fixed,
    /// Prose and names: shrink first, down to [`FLEXIBLE_FLOOR`].
    Flexible,
}

/// Which end of an overlong value is sacrificed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Overflow {
    /// Prose: the beginning identifies the value.
    Tail,
    /// Paths, refs, hashes: both ends identify the value.
    Middle,
    /// Coupled path pairs joined by ` <-> `: shorten each member independently.
    PathPair,
}

/// One column of a list view: its header plus the policy for width, alignment,
/// and overflow that the renderer applies to every cell beneath it.
pub struct Column {
    header: String,
    align: CellAlignment,
    sizing: Sizing,
    overflow: Overflow,
    optional: bool,
    keep_when_uniform: bool,
    neutral_when_filtered: bool,
}

impl Column {
    /// A name or prose column: left aligned, shrinks under width pressure, and
    /// loses its tail when it overflows.
    ///
    /// Headers are written uppercase by the caller, so that a unit suffix
    /// (`DURATION (ms)`) keeps the casing its unit is defined with.
    pub fn new(header: &str) -> Self {
        Self {
            header: header.to_string(),
            align: CellAlignment::Left,
            sizing: Sizing::Flexible,
            overflow: Overflow::Tail,
            optional: false,
            keep_when_uniform: false,
            neutral_when_filtered: false,
        }
    }

    /// An identifier, status, or timestamp: never squeezed, so the value a
    /// caller would copy out of the list is always whole.
    #[must_use]
    pub fn fixed(mut self) -> Self {
        self.sizing = Sizing::Fixed;
        self
    }

    /// Allow this column to be hidden under terminal width pressure.
    #[must_use]
    pub fn optional(mut self) -> Self {
        self.optional = true;
        self
    }

    /// A count or duration: right aligned so magnitudes compare vertically, and
    /// never squeezed. Name the unit in the header (`DURATION (ms)`) rather than
    /// repeating it in every cell.
    #[must_use]
    pub fn number(mut self) -> Self {
        self.align = CellAlignment::Right;
        self.sizing = Sizing::Fixed;
        self
    }

    /// A path, ref, or hash, whose tail identifies it: overflow eats the middle.
    #[must_use]
    pub fn path(mut self) -> Self {
        self.overflow = Overflow::Middle;
        self
    }

    /// Two paths joined by `" <-> "`: shorten each member independently so both
    /// identities and the separator remain visible.
    #[must_use]
    pub(crate) fn path_pair(mut self) -> Self {
        self.overflow = Overflow::PathPair;
        self
    }

    /// Keep this column when every row carries the same value because the
    /// caller filtered on it. The table also renders its cells neutrally.
    #[must_use]
    pub fn filtered(mut self, filtered: bool) -> Self {
        if filtered {
            self.keep_when_uniform = true;
        }
        self.neutral_when_filtered = filtered;
        self
    }

    /// Keep this column when every row carries the same value for a reason
    /// other than a caller filter.
    #[must_use]
    pub fn keep_when_uniform(mut self, keep: bool) -> Self {
        self.keep_when_uniform = keep;
        self
    }
}

/// One buffered cell of a [`Table`]: raw stored text plus a semantic [`Role`].
///
/// Stored text stays unparsed until render time so `comfy_table`'s
/// `custom_styling` pass never interprets raw ESC sequences inside cell values
/// or injects synthetic ANSI resets.
#[derive(Clone, Debug)]
pub struct Cell {
    content: String,
    role: Role,
}

impl Cell {
    /// Create an unstyled table cell from its raw text value.
    pub fn new(content: impl ToString) -> Self {
        Self {
            content: content.to_string(),
            role: Role::Neutral,
        }
    }

    /// Create a role-styled table cell from its raw text value.
    pub(crate) fn with_role(content: impl ToString, role: Role) -> Self {
        Self {
            content: content.to_string(),
            role,
        }
    }

    /// Raw text stored in this cell before escaping or truncation.
    pub(crate) fn content(&self) -> &str {
        &self.content
    }
}

impl<T: ToString> From<T> for Cell {
    fn from(content: T) -> Self {
        Self::new(content)
    }
}

/// A list view under construction. Rows are buffered so that column widths and
/// uniform-column suppression can be computed from the whole result set.
pub struct Table {
    columns: Vec<Column>,
    rows: Vec<Vec<Cell>>,
    empty_message: String,
    suppress_uniform: bool,
    trailing_notices: Vec<String>,
}

impl Table {
    /// Build a table from explicit column policies.
    pub fn new(columns: Vec<Column>) -> Self {
        Self {
            columns,
            rows: Vec::new(),
            empty_message: "no results".to_string(),
            suppress_uniform: true,
            trailing_notices: Vec::new(),
        }
    }

    /// The line printed to stderr — leaving stdout empty — when there are no
    /// records. Name what was searched, and why it may be empty where that is
    /// cheap to say.
    #[must_use]
    pub fn empty_message(mut self, message: impl Into<String>) -> Self {
        self.empty_message = message.into();
        self
    }

    /// Render every column even when its value repeats. For fixed-shape views
    /// (a status readout, a parameter schema) rather than result sets, where a
    /// missing column reads as a missing field.
    #[must_use]
    pub fn keep_all_columns(mut self) -> Self {
        self.suppress_uniform = false;
        self
    }

    /// Add a trailing notice — a truncation count, say — to print to stderr
    /// after the table in human modes, or for the renderer to print on
    /// machine-readable paths.
    #[must_use]
    pub fn trailing_notice(mut self, notice: impl Into<String>) -> Self {
        let notice = notice.into();
        self.trailing_notices
            .push(render::escape_multiline_control(&notice).into_owned());
        self
    }

    /// Notices for the renderer to print to stderr in machine-readable modes
    /// (where [`Table::emit`] is not called), or printed after the table in
    /// human modes.
    pub(crate) fn trailing_notices(&self) -> &[String] {
        &self.trailing_notices
    }

    /// Add one record. The row occupies exactly one line however long its cells
    /// are; there is no unbounded variant.
    pub fn add_row<T: Into<Cell>>(&mut self, cells: Vec<T>) {
        self.rows.push(cells.into_iter().map(Into::into).collect());
    }

    /// Write the list to stdout in the sink's mode, or the empty-state line to
    /// stderr when there are no records. Notices about dropped columns and
    /// terminal overflow go to stderr so that they never land in a consumer's
    /// record stream. This
    /// table's own trailing notices (a truncation count, say) are printed to
    /// stderr after the body in both table and plain modes (ORB-12206), and
    /// after the empty-state line when there is no body.
    ///
    /// Returns whether any cell was shortened or a column hidden.
    /// Called only by `output::common::render`; a command hands its table back inside a
    /// payload rather than emitting one itself.
    pub(crate) fn emit(&self, sink: &OutputSink) -> bool {
        if self.rows.is_empty() {
            eprintln!(
                "{}",
                sink.wrap_prose(&render::escape_multiline_control(&self.empty_message))
            );
            for notice in &self.trailing_notices {
                eprintln!("{}", sink.wrap_prose(notice));
            }
            return false;
        }
        if sink.mode() == OutputMode::Plain {
            println!("{}", self.render_plain(sink));
            std::io::stdout().flush().ok();
            for notice in &self.trailing_notices {
                eprintln!("{}", sink.wrap_prose(notice));
            }
            return false;
        }
        let rendered = self.render_at(
            sink.truncate_width(),
            sink.color_allowed(),
            sink.suppress_uniform_columns(),
        );
        for notice in &rendered.notices {
            eprintln!("{}", sink.wrap_prose(notice));
        }
        println!("{}", rendered.body);
        std::io::stdout().flush().ok();
        for notice in &self.trailing_notices {
            eprintln!("{}", sink.wrap_prose(notice));
        }
        rendered.truncated
    }

    /// The plain form: the same visible columns and the same cell values as
    /// `table`, with the header suppressed, no borders or ANSI, no truncation,
    /// and a single tab between fields — what `cut -f` expects (spec §2).
    /// A sink that asked for `--header` gets the header row first, in the
    /// same tab-separated form.
    ///
    /// Truncation is disabled by construction rather than by passing a width:
    /// a plain sink has no width, and silently shortening a value on its way
    /// into a pipe is the failure this form exists to avoid. Each value is
    /// passed through [`escape_plain`] so an embedded tab or line break cannot
    /// split one record into extra fields or lines (spec §1).
    fn render_plain(&self, sink: &OutputSink) -> String {
        let visible = self.visible_columns(sink.suppress_uniform_columns());
        let header = sink.plain_header().then(|| {
            visible
                .iter()
                .map(|index| escape_plain(&self.columns[*index].header))
                .collect::<Vec<_>>()
                .join("\t")
        });
        let rows = self.rows.iter().map(|row| {
            visible
                .iter()
                .map(|index| escape_plain(row.get(*index).map_or("", Cell::content)))
                .collect::<Vec<_>>()
                .join("\t")
        });
        header
            .into_iter()
            .chain(rows)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Render at an explicit width. `sink_width` of `None` means the sink has no
    /// width and nothing is truncated; `styled` carries whether the sink accepts
    /// ANSI styling, and `suppress_uniform` whether a column whose value repeats
    /// may be dropped.
    ///
    /// All three come from the sink in [`Table::emit`]. Tests pass them directly
    /// so geometry and styling are pinned rather than inherited from whatever
    /// terminal ran `cargo test`.
    fn render_at(
        &self,
        sink_width: Option<usize>,
        styled: bool,
        suppress_uniform: bool,
    ) -> Rendered {
        let visible = self.visible_columns(suppress_uniform);
        let natural = self.natural_widths(&visible);
        let (layout, dropped) = self.resolve_widths(&visible, &natural, sink_width);

        let mut grid = Grid::new();
        grid.load_style(presets::NOTHING);
        grid.set_content_arrangement(ContentArrangement::Disabled);
        grid.set_truncation_indicator(ELLIPSIS);
        // Told, never asked. Left to itself `comfy_table` probes stdout and
        // ignores `NO_COLOR`, which is exactly the disagreement with `colored`
        // that let a redirect capture escape sequences [ADR-0308].
        if styled {
            grid.enforce_styling();
        } else {
            grid.force_no_tty();
        }
        grid.set_header(layout.iter().map(|(index, _)| {
            GridCell::new(escape_terminal_control(&self.columns[*index].header))
                .add_attribute(Attribute::Dim)
        }));
        for row in &self.rows {
            let cells = layout
                .iter()
                .map(|(index, width)| grid_cell(&self.columns[*index], row, *index, *width))
                .collect::<Vec<_>>();
            let mut single_line = Row::from(cells);
            single_line.max_height(1);
            grid.add_row(single_line);
        }

        for (position, (index, width)) in layout.iter().enumerate() {
            let gutter = if position + 1 == layout.len() {
                0
            } else {
                GUTTER
            };
            let Some(column) = grid.column_mut(position) else {
                continue;
            };
            column.set_padding((0, clamp_u16(gutter)));
            column.set_cell_alignment(self.columns[*index].align);
            column.set_constraint(ColumnConstraint::Absolute(Width::Fixed(clamp_u16(
                width + gutter,
            ))));
        }

        let body = grid
            .lines()
            .map(|line| trim_line_padding(&line))
            .collect::<Vec<_>>()
            .join("\n");
        // comfy-table routes its named base colors through crossterm's 256-color
        // SGR form. Convert only the four foreground colors our role vocabulary
        // attaches to cells, after layout so escape length cannot affect widths.
        let body = if styled {
            basic_role_colors(body)
        } else {
            body
        };
        let mut notices = if dropped.is_empty() {
            Vec::new()
        } else {
            vec![format!(
                "columns hidden to fit the terminal: {}",
                dropped.join(", ")
            )]
        };
        // An all-fixed layout can still be wider than the sink: nothing was
        // squeezed or hidden, so say the table does not fit and where the
        // full row lives. Fixed cells are never cut, so identifiers stay
        // whole; the plain and JSON forms carry them untruncated.
        if let Some(limit) = sink_width {
            let width = total_width(&layout);
            if width > limit {
                notices.push(format!(
                    "table wider than the terminal ({width} columns for a {limit}-column terminal): use --format plain or --json for the full row"
                ));
            }
        }
        let truncated = !dropped.is_empty()
            || layout.iter().any(|(index, width)| {
                visible
                    .iter()
                    .position(|visible| visible == index)
                    .is_some_and(|position| natural[position] > *width)
            });
        Rendered {
            body,
            notices,
            truncated,
        }
    }

    /// Columns that survive uniform-value suppression, in order.
    ///
    /// `sink_allows` is the sink's answer (`--format table` asked for the full
    /// shape); `self.suppress_uniform` is the table's own (a fixed-shape view
    /// is not a result set). Either one is enough to keep every column.
    fn visible_columns(&self, sink_allows: bool) -> Vec<usize> {
        let all = (0..self.columns.len()).collect::<Vec<_>>();
        // A single record is no evidence that a column is uninformative.
        if !sink_allows || !self.suppress_uniform || self.rows.len() < 2 {
            return all;
        }
        let kept = all
            .iter()
            .copied()
            .filter(|index| self.columns[*index].keep_when_uniform || !self.is_uniform(*index))
            .collect::<Vec<_>>();
        // A result set whose every column repeats still has to render as rows.
        if kept.is_empty() { all } else { kept }
    }

    fn is_uniform(&self, index: usize) -> bool {
        let mut values = self.rows.iter().map(|row| {
            let content = row.get(index).map_or("", Cell::content);
            escape_terminal_control(content)
        });
        let Some(first) = values.next() else {
            return false;
        };
        values.all(|value| value == first)
    }

    /// Maximum display width of each visible column's header and cells, measured
    /// in grapheme clusters by the same code that lays the grid out.
    fn natural_widths(&self, visible: &[usize]) -> Vec<usize> {
        let mut probe = Grid::new();
        probe.load_style(presets::NOTHING);
        probe.set_content_arrangement(ContentArrangement::Disabled);
        probe.set_header(
            visible
                .iter()
                .map(|index| GridCell::new(escape_terminal_control(&self.columns[*index].header))),
        );
        for row in &self.rows {
            probe.add_row(
                visible
                    .iter()
                    .map(|index| {
                        let content = row.get(*index).map_or("", Cell::content);
                        GridCell::new(escape_terminal_control(content))
                    })
                    .collect::<Vec<_>>(),
            );
        }
        probe
            .column_max_content_widths()
            .into_iter()
            .map(usize::from)
            .collect()
    }

    /// Fit the visible columns into `sink_width`: shrink flexible columns widest
    /// first down to the floor, then drop them from the right. If necessary,
    /// drop optional fixed columns from the right; required fixed cells stay whole.
    fn resolve_widths(
        &self,
        visible: &[usize],
        natural: &[usize],
        sink_width: Option<usize>,
    ) -> (Vec<(usize, usize)>, Vec<String>) {
        let mut layout = visible
            .iter()
            .copied()
            .zip(natural.iter().copied())
            .collect::<Vec<_>>();
        let mut dropped = Vec::new();
        let Some(limit) = sink_width else {
            return (layout, dropped);
        };

        while total_width(&layout) > limit {
            let widest = layout
                .iter_mut()
                .filter(|(index, width)| {
                    self.columns[*index].sizing == Sizing::Flexible && *width > FLEXIBLE_FLOOR
                })
                .max_by_key(|(_, width)| *width);
            let Some(column) = widest else {
                break;
            };
            column.1 -= 1;
        }

        while total_width(&layout) > limit {
            let Some(position) = layout
                .iter()
                .rposition(|(index, _)| self.columns[*index].sizing == Sizing::Flexible)
            else {
                break;
            };
            let (index, _) = layout.remove(position);
            dropped.push(escape_terminal_control(&self.columns[index].header).into_owned());
        }

        while total_width(&layout) > limit {
            let Some(position) = layout
                .iter()
                .rposition(|(index, _)| self.columns[*index].optional)
            else {
                break;
            };
            let (index, _) = layout.remove(position);
            dropped.push(escape_terminal_control(&self.columns[index].header).into_owned());
        }

        (layout, dropped)
    }
}

/// A rendered list plus the notices that belong on stderr.
pub(crate) struct Rendered {
    pub(crate) body: String,
    pub(crate) notices: Vec<String>,
    /// A cell was shortened or a column was hidden to fit the sink.
    pub(crate) truncated: bool,
}

/// Build a table whose columns are all plain left-aligned text. Commands with
/// numeric, duration, identifier, or path columns should describe them with
/// [`Column`] and [`Table::new`] instead.
pub fn build_table(headers: &[&str]) -> Table {
    Table::new(headers.iter().map(|header| Column::new(header)).collect())
}

/// Build the cell as the grid should receive it. Tail truncation is left to
/// `comfy-table`, which is width-accurate and preserves the cell's styling;
/// middle and pair truncation have to be applied here because the library has
/// no such modes.
fn grid_cell(column: &Column, row: &[Cell], index: usize, width: usize) -> GridCell {
    let raw = row.get(index);
    let content = raw.map_or("", Cell::content);
    let escaped = escape_terminal_control(content);
    let role = if column.neutral_when_filtered {
        Role::Neutral
    } else {
        raw.map_or(Role::Neutral, |cell| cell.role)
    };
    let text = match column.overflow {
        Overflow::Tail => escaped,
        Overflow::Middle if escaped.chars().count() > width => {
            Cow::Owned(truncate_middle(&escaped, width))
        }
        Overflow::PathPair if escaped.chars().count() > width => {
            Cow::Owned(truncate_path_pair(&escaped, width))
        }
        Overflow::Middle | Overflow::PathPair => escaped,
    };
    styled_grid_cell(text.as_ref(), role)
}

fn styled_grid_cell(text: &str, role: Role) -> GridCell {
    let cell = GridCell::new(text);
    let cell = match role.table_color() {
        Some(color) => cell.fg(color),
        None => cell,
    };
    if role.is_dim() {
        cell.add_attribute(Attribute::Dim)
    } else {
        cell
    }
}

/// Encode a plain-form field so it cannot contain the form's field or record
/// separator or raw terminal control/formatting characters: backslash, tab,
/// line feed, and carriage return become `\\`, `\t`, `\n`, and `\r`, and any
/// remaining terminal control or bidirectional formatting characters are
/// escaped with [`orbit_types::plugin::escape_terminal_control`]. Escaping the
/// backslash first keeps the separator encoding reversible without
/// double-escaping control-escape backslashes.
pub(crate) fn escape_plain(value: &str) -> String {
    if !value.contains(['\\', '\t', '\n', '\r']) {
        return escape_terminal_control(value).into_owned();
    }
    let mut escaped = String::with_capacity(value.len() + 2);
    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '\t' => escaped.push_str("\\t"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            other => escaped.push(other),
        }
    }
    match escape_terminal_control(&escaped) {
        Cow::Borrowed(_) => escaped,
        Cow::Owned(safe) => safe,
    }
}

fn total_width(layout: &[(usize, usize)]) -> usize {
    layout.iter().map(|(_, width)| width).sum::<usize>() + GUTTER * layout.len().saturating_sub(1)
}

fn clamp_u16(value: usize) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

fn basic_role_colors(mut body: String) -> String {
    for (extended, basic) in [
        ("\x1b[38;5;9m", "\x1b[91m"),  // red
        ("\x1b[38;5;10m", "\x1b[92m"), // green
        ("\x1b[38;5;11m", "\x1b[93m"), // yellow
        ("\x1b[38;5;14m", "\x1b[96m"), // cyan
    ] {
        body = body.replace(extended, basic);
    }
    body
}

/// A styled final cell can place its reset after its right padding. Keep the
/// reset, but discard that padding just as the unstyled line's `trim_end` does.
fn trim_line_padding(line: &str) -> String {
    let mut end = line.len();
    while line[..end].ends_with('m') {
        let Some(start) = line[..end].rfind("\x1b[") else {
            break;
        };
        if !line[start + 2..end - 1]
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b';')
        {
            break;
        }
        end = start;
    }
    format!("{}{}", line[..end].trim_end(), &line[end..])
}

/// Keep the head and the identifying tail: `crates/orbit-cli/…/table.rs`.
///
/// Width is counted in `char`s rather than display columns because the values
/// routed here — paths, refs, hashes — are ASCII. A wide-character value would
/// be measured short, and the row's `max_height(1)` cap is what still
/// guarantees it renders as one line.
fn truncate_middle(value: &str, width: usize) -> String {
    let chars = value.chars().collect::<Vec<_>>();
    if chars.len() <= width {
        return value.to_string();
    }
    if width <= 1 {
        return ELLIPSIS.to_string();
    }
    let kept = width - 1;
    let head = kept.div_ceil(2);
    let tail = kept - head;
    let mut truncated = chars[..head].iter().collect::<String>();
    truncated.push_str(ELLIPSIS);
    truncated.extend(&chars[chars.len() - tail..]);
    truncated
}

/// Shorten a `"<left> <-> <right>"` pair cell to fit `width` while keeping both
/// member identities and the `" <-> "` separator visible.
///
/// Coupling tables pair this column with an explicit `ABSENT MEMBER` column, so
/// when the cell overflows we strip the verbose ` [absent at HEAD]` suffix
/// from each member before fitting, freeing space for the leaf filenames.
fn truncate_path_pair(value: &str, width: usize) -> String {
    const PAIR_SEPARATOR: &str = " <-> ";
    const ABSENT_MARKER: &str = " [absent at HEAD]";

    let Some((left_raw, right_raw)) = value.split_once(PAIR_SEPARATOR) else {
        return truncate_middle(value, width);
    };
    let left = left_raw.strip_suffix(ABSENT_MARKER).unwrap_or(left_raw);
    let right = right_raw.strip_suffix(ABSENT_MARKER).unwrap_or(right_raw);

    let sep_len = PAIR_SEPARATOR.chars().count();
    let left_len = left.chars().count();
    let right_len = right.chars().count();
    if left_len + sep_len + right_len <= width {
        return format!("{left}{PAIR_SEPARATOR}{right}");
    }
    if width <= sep_len + 2 {
        return truncate_middle(&format!("{left}{PAIR_SEPARATOR}{right}"), width);
    }

    let budget = width - sep_len;
    let (left_budget, right_budget) = if left_len <= budget / 2 {
        (left_len, budget - left_len)
    } else if right_len <= budget - budget / 2 {
        (budget - right_len, right_len)
    } else {
        let left_half = budget.div_ceil(2);
        (left_half, budget - left_half)
    };

    let mut left_short = truncate_path_member(left, left_budget);
    let mut right_short = truncate_path_member(right, right_budget);

    if left != right {
        let prefix = common_dir_prefix(left, right);
        if !prefix.is_empty() {
            let left_rel = &left[prefix.len()..];
            let right_rel = &right[prefix.len()..];
            // Members sharing a directory prefix and a file name truncate to
            // a shared head plus a shared tail, hiding both distinguishing
            // directories. Odd budgets give the members different widths, so
            // the truncated fragments differ while saying nothing; the
            // equality check alone never fires there.
            let hides_distinguishing_dir = leaf_file_name(left) == leaf_file_name(right)
                && left.chars().count() > left_budget
                && right.chars().count() > right_budget;
            if !left_rel.is_empty()
                && !right_rel.is_empty()
                && (left_short == right_short || hides_distinguishing_dir)
            {
                left_short = truncate_relative_member(left_rel, left_budget);
                right_short = truncate_relative_member(right_rel, right_budget);
            }
        }
    }

    format!("{left_short}{PAIR_SEPARATOR}{right_short}")
}

/// Shorten one path member to `width`, prioritizing its trailing `/filename`
/// so distinctive leaf file names remain visible at narrow widths.
fn truncate_path_member(path: &str, width: usize) -> String {
    let chars = path.chars().collect::<Vec<_>>();
    if chars.len() <= width {
        return path.to_string();
    }
    if width <= 1 {
        return ELLIPSIS.to_string();
    }
    let kept = width - 1;
    let tail = match chars.iter().rposition(|&c| c == '/') {
        Some(slash) => (chars.len() - slash).clamp(kept / 2, kept),
        None => kept / 2,
    };
    let head = kept - tail;
    let mut truncated = chars[..head].iter().collect::<String>();
    truncated.push_str(ELLIPSIS);
    truncated.extend(&chars[chars.len() - tail..]);
    truncated
}

fn truncate_relative_member(rel: &str, width: usize) -> String {
    if width <= 2 {
        return truncate_path_member(rel, width);
    }
    if rel.chars().count() + 2 <= width {
        return format!("{ELLIPSIS}/{rel}");
    }
    format!("{ELLIPSIS}/{}", truncate_middle(rel, width - 2))
}

/// The file name after the final `/`, or the whole value when it has none.
fn leaf_file_name(path: &str) -> &str {
    match path.rfind('/') {
        Some(index) => &path[index + 1..],
        None => path,
    }
}

fn common_dir_prefix<'a>(left: &'a str, right: &str) -> &'a str {
    let mut last_slash = 0;
    for ((byte_index, left_char), right_char) in left.char_indices().zip(right.chars()) {
        if left_char != right_char {
            break;
        }
        if left_char == '/' {
            last_slash = byte_index + 1;
        }
    }
    &left[..last_slash]
}
