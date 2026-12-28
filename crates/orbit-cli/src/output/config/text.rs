use orbit_common::security::redaction::redact_home_dir;
use orbit_config::{
    CONFIG_KEY_REGISTRY, ConfigKeyDescriptor, ConfigKeyTier, ConfigSection, ConfigSnapshot,
    ConfigStore, ConfigValueSourceKind, ConfigValueState, EffectiveConfigValue, ShadowReason,
};
use orbit_core::app::config::ConfigShowRoots;
use serde_json::{Map, Value as JsonValue, json};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use super::crew::write_crews;
use crate::output::common::payload::Block;
use crate::output::common::render::detail_text;
use crate::output::common::sink::OutputMode;
use crate::output::common::wrap::{Overflow, display_width, split_at_width, wrap_hanging};

/// gives way to a shallower hanging indent.
const CONFIG_SHOW_MIN_TRAILING: usize = 24;

/// Rendered in place of a value that does not exist, so an unset key is not an
/// empty column that reads as an empty string.
pub(super) const NO_VALUE: &str = "–";

/// Width of the leading section/label column in the banner and section
/// headings, so the blurbs line up under each other.
pub(super) const HEADING_WIDTH: usize = 28;

/// Upper bounds on the aligned columns. A longer cell is never truncated in
/// the text this module builds — it pushes the rest of its own line right —
/// but one very long value does not indent every other row off the screen.
/// The output block fits this text to the terminal width on a terminal; piped
/// and plain output keeps every line whole.
const MAX_LABEL_WIDTH: usize = 32;

const MAX_VALUE_WIDTH: usize = 20;

/// `state` of the derived `execution.env.inherit` invariant: it is not a
/// settable key, so it is neither set, defaulted, nor unset.
const DERIVED_STATE: &str = "derived";

/// Text-view state for `machine.id` and `machine.task_prefix`. They are
/// identity facts `orbit init` writes once, not settings in the Machine table.
const IDENTITY_STATE: &str = "identity";

/// Aligned configuration text with trailing-prose boundaries supplied by its producer.
/// Offsets refer to UTF-8 line starts; columns are terminal display widths.
#[derive(Debug, Default)]
pub struct ConfigShow {
    pub(crate) text: String,
    pub(crate) trailing_columns: BTreeMap<usize, usize>,
}

impl ConfigShow {
    /// Append verbatim text without changing previously recorded boundaries.
    pub(crate) fn push_str(&mut self, text: &str) {
        self.text.push_str(text);
    }

    /// Mark the current position as this line's trailing prose column.
    /// Call after writing all padded cells and their final gutter.
    pub(crate) fn mark_trailing_column(&mut self) {
        let line_start = self.text.rfind('\n').map_or(0, |index| index + 1);
        let column = display_width(&self.text[line_start..]);
        self.trailing_columns.insert(line_start, column);
    }
}

impl std::fmt::Write for ConfigShow {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        self.push_str(text);
        Ok(())
    }
}

/// Every automatic-review switch with its source [ORB-13992] [ORB-20099]:
/// before-PR review (deprecated `review.timing = before_pr`, minutes, crew),
/// before-landing review (`review.timing = before_landing`) and after-landing
/// review (the `delivery-code-review` auto-task, its next batch and health).
/// The before-PR line marks its deprecated timing; deprecation alone is never
/// an error.
pub(super) struct ReviewView {
    pub(super) json: JsonValue,
    pub(super) text: String,
}

/// The effective `[workflow.review_skip_tags]` mappings: each tag's
/// `paths` and optional `guard`. Empty text when none is mapped (the
/// JSON still carries an empty object).
pub(super) struct ReviewSkipView {
    pub(super) json: JsonValue,
    pub(super) text: String,
}

/// One rendered setting line.
struct Row {
    label: String,
    value: String,
    /// `workspace` / `global` / `environment` / `default` / `unset`,
    /// `derived` for the non-settable invariant inside Execution, or
    /// `identity` for `machine.id` and `machine.task_prefix`.
    state: String,
    description: String,
    /// Shadowed-layer annotation, when the effective value hides one.
    note: Option<String>,
}

/// Column widths shared by every section, so the eye can scan one gutter.
struct Layout {
    label: usize,
    value: usize,
    state: usize,
}

impl Layout {
    fn measure(rows: &[Row]) -> Self {
        let width = |pick: fn(&Row) -> &str, cap: usize| {
            rows.iter()
                .map(|row| pick(row).chars().count())
                .max()
                .unwrap_or(0)
                .min(cap)
        };
        Self {
            label: width(|row| row.label.as_str(), MAX_LABEL_WIDTH),
            value: width(|row| row.value.as_str(), MAX_VALUE_WIDTH),
            state: width(|row| row.state.as_str(), usize::MAX),
        }
    }

    fn write_row(&self, out: &mut ConfigShow, row: &Row) {
        let _ = write!(
            out,
            "  {:<label$}  {:<value$}  {:<state$}",
            row.label,
            row.value,
            row.state,
            label = self.label,
            value = self.value,
            state = self.state,
        );
        if !row.description.is_empty() {
            out.push_str("  ");
            out.mark_trailing_column();
            out.push_str(&row.description);
        }
        if let Some(note) = &row.note {
            out.push_str("  ");
            if row.description.is_empty() {
                out.mark_trailing_column();
            }
            out.push_str(note);
        }
        let _ = writeln!(out);
    }
}

pub(super) struct SectionRows {
    pub(super) section: ConfigSection,
    rows: Vec<Row>,
    /// Appended to the section heading, for the execution security warning.
    heading_suffix: String,
    hidden_advanced: usize,
}

/// Build a `config show` block that fits trailing prose columns to the terminal
/// width in table mode while keeping plain mode unwrapped.
pub(crate) fn config_show_block(mut show: ConfigShow) -> Block {
    // One trailing newline is dropped because the renderer adds its own when
    // it prints the block.
    if show.text.ends_with('\n') {
        show.text.pop();
    }
    Block::custom(move |sink| {
        if sink.mode() == OutputMode::Table {
            println!("{}", detail_text(&config_show_text(&show, sink.width())));
        } else {
            println!("{}", detail_text(&show.text));
        }
    })
}

/// Fit `config show` text to `width` columns. Lines that fit are left exactly
/// as written, so aligned columns survive. A longer line wraps its trailing
/// prose at word boundaries with continuations aligned to that prose's
/// column: the blurb column of a heading (after the padded title), the
/// description column of a key row (after label/value/state), the trailing
/// column of a crew row, or the value column of a Paths row. When that column
/// would leave too little room — narrow terminals where the aligned columns
/// themselves approach the width — the whole line wraps with a shallow
/// hanging indent instead, so no line exceeds the width. Width `0` (no
/// terminal width) leaves the text whole.
fn config_show_text(text: &ConfigShow, width: u16) -> String {
    if width == 0 {
        return text.text.clone();
    }
    let mut line_start = 0;
    text.text
        .split('\n')
        .map(|line| {
            let column = text.trailing_columns.get(&line_start).copied();
            line_start += line.len() + 1;
            fit_config_show_line(line, usize::from(width), column)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn fit_config_show_line(line: &str, width: usize, trailing_column: Option<usize>) -> String {
    if display_width(line) <= width {
        return line.to_string();
    }
    // Row boundaries come from the command's padded cells, never word positions:
    // values, tags and path labels may all contain whitespace.
    let column = trailing_column.or_else(|| {
        // Headings retain their fixed padded title/blurb layout.
        if line.starts_with(' ') {
            None
        } else {
            find_blurb_start(line)
        }
    });
    let aligned = column.map(|column| {
        let (prefix, trailing) = split_at_width(line, column);
        (prefix.to_string(), trailing.to_string(), column)
    });
    if let Some((prefix, trailing, column)) = aligned
        && display_width(&prefix) + 8 <= width
    {
        // Keep the row's columns on the first line. Continuations align to
        // the trailing column when it leaves room; on a narrow terminal
        // they fall back to a shallow indent so the prose gets full width.
        let indent = if column + CONFIG_SHOW_MIN_TRAILING <= width {
            column
        } else {
            4.min(width.saturating_sub(1))
        };
        return wrap_hanging(&prefix, &trailing, indent, width, Overflow::Split);
    }
    // Fallback: wrap the whole line with a hanging indent two columns deeper
    // than its own indent (column 0 for headings).
    let lead = line.chars().take_while(|ch| *ch == ' ').count();
    let indent = if lead > 0 { lead + 2 } else { 0 };
    let indent = if indent + 1 >= width {
        lead.min(width.saturating_sub(1))
    } else {
        indent
    };
    let lead = lead.min(width.saturating_sub(1));
    wrap_hanging(
        &" ".repeat(lead),
        line.trim_start_matches(' '),
        indent,
        width,
        Overflow::Split,
    )
}

/// Display column where a heading's blurb starts: the end of the first run of
/// two or more spaces, when any text follows it.
fn find_blurb_start(line: &str) -> Option<usize> {
    let mut run = 0;
    let mut column = 0;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        column += display_width(ch.encode_utf8(&mut [0; 4]));
        if ch == ' ' {
            run += 1;
            if run >= 2 {
                while chars.next_if_eq(&' ').is_some() {
                    column += 1;
                }
                return chars.peek().is_some().then_some(column);
            }
        } else {
            run = 0;
        }
    }
    None
}

pub(super) fn review_switches(json: JsonValue) -> ReviewView {
    let text = match json["error"].as_str() {
        Some(error) => format!("\nReview: {error}\n"),
        None => format!(
            "\nReview:\n  before-PR: {}\n  before-landing: {}\n  after-landing: {}\n",
            json["before_pr"]["line"].as_str().unwrap_or_default(),
            json["before_landing"]["line"].as_str().unwrap_or_default(),
            json["after_landing"]["line"].as_str().unwrap_or_default(),
        ),
    };
    ReviewView { json, text }
}

pub(super) fn review_skip_view(
    entries: &[(String, Vec<String>, Option<String>)],
) -> ReviewSkipView {
    let mut map = Map::new();
    let mut text = String::new();
    if !entries.is_empty() {
        text.push_str("\nReview skip tags:\n");
        for (tag, paths, guard) in entries {
            map.insert(tag.clone(), json!({"paths": paths, "guard": guard}));
            let guard = guard.as_deref().unwrap_or("none");
            text.push_str(&format!(
                "  {tag}: paths=[{}] guard={guard}\n",
                paths.join(", ")
            ));
        }
    }
    ReviewSkipView {
        json: JsonValue::Object(map),
        text,
    }
}

/// The effective (layered) view: layers banner, workspace binding and grouped
/// sections. `--all` also appends resolved paths.
pub(super) fn effective_text(
    roots: &ConfigShowRoots,
    values: &[EffectiveConfigValue],
    all: bool,
) -> ConfigShow {
    let mut out = ConfigShow::default();
    let global_path = roots.global_root.join("config.toml");
    let workspace_path = roots.shared_root.join("config.toml");
    let has_workspace_layer = roots.has_workspace_layer;
    let workspace_file_exists = roots.workspace_exists;

    let _ = writeln!(out, "orbit config — effective{}", workspace_suffix(roots));
    let _ = writeln!(out);
    let _ = write!(
        out,
        "{:<HEADING_WIDTH$} built-in defaults → global {}",
        "Layers (later wins)",
        display_path(&global_path, roots.global_exists)
    );
    if has_workspace_layer {
        let _ = write!(
            out,
            " → workspace {}",
            display_path(&workspace_path, workspace_file_exists)
        );
    }
    let _ = writeln!(out);
    // A workspace file holding only `[plugin_enablement]` is not a policy
    // layer, so the exception is not in force for it.
    if roots.workspace_sets_policy {
        let _ = writeln!(
            out,
            "{:<HEADING_WIDTH$} ⚠ security keys (execution.*) do not inherit from global once a \
             workspace file exists",
            ""
        );
    }
    if let Some(line) = workspace_binding_line(roots) {
        let _ = writeln!(out);
        let _ = writeln!(out, "{line}");
    }

    // The effective view always composes the subprocess environment from the
    // allowlist; the invariant is surfaced here rather than as a settable key.
    let (identity, rows) = effective_rows(values, false, all, roots.workspace_sets_policy);
    write_sections(&mut out, &rows, values, all, &identity);
    // Paths restates the roots already named in the layers banner. `--all`
    // keeps the block; the default view does not.
    if all {
        write_paths(&mut out, &roots.path_rows);
    }
    out
}

/// One physical file resolved in isolation: the same grouping, without the
/// layering banner, shadowed-value notes, or crews (a scoped snapshot admits
/// registry keys only).
pub(super) fn scoped_text(
    roots: &ConfigShowRoots,
    store: &ConfigStore,
    snapshot: &ConfigSnapshot,
    settings: &[(&'static str, JsonValue)],
    all: bool,
) -> ConfigShow {
    let mut out = ConfigShow::default();
    let _ = writeln!(
        out,
        "orbit config — {} scope{}",
        store.scope().label(),
        workspace_suffix(roots)
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "{:<HEADING_WIDTH$} {}",
        "Source",
        display_path(store.path(), roots.store_exists)
    );
    if let Some(line) = workspace_binding_line(roots) {
        let _ = writeln!(out, "{line}");
    }

    let (identity, rows) = scoped_rows(store, settings, snapshot.execution_env_inherit, all);
    write_sections(&mut out, &rows, &[], all, &identity);
    if all {
        write_paths(&mut out, &roots.path_rows);
    }
    out
}

fn write_sections(
    out: &mut ConfigShow,
    rows: &[SectionRows],
    values: &[EffectiveConfigValue],
    all: bool,
    identity: &[Row],
) {
    let mut measured = identity.iter().map(clone_row).collect::<Vec<_>>();
    measured.extend(
        rows.iter()
            .flat_map(|section| section.rows.iter())
            .map(clone_row),
    );
    let layout = Layout::measure(&measured);
    write_identity(out, &layout, identity);
    for section in rows {
        let hidden = if section.hidden_advanced == 0 {
            String::new()
        } else {
            format!(
                " — {} advanced hidden (pass --all or --advanced to list them)",
                section.hidden_advanced
            )
        };
        let _ = writeln!(out);
        if section.section == ConfigSection::Crews {
            write_crews(out, values, section);
            continue;
        }
        let settable = section
            .rows
            .iter()
            .filter(|row| row.state != DERIVED_STATE)
            .collect::<Vec<_>>();
        let all_unset = !settable.is_empty() && settable.iter().all(|row| row.state == "unset");
        if all_unset && !all {
            let _ = writeln!(
                out,
                "{:<HEADING_WIDTH$} {} — {} keys unset (pass --all to list them){hidden}",
                section.section.title(),
                section.section.blurb(),
                settable.len()
            );
            continue;
        }
        let _ = writeln!(
            out,
            "{:<HEADING_WIDTH$} {}{}{hidden}",
            section.section.title(),
            section.section.blurb(),
            section.heading_suffix
        );
        for row in &section.rows {
            layout.write_row(out, row);
        }
    }
}

fn is_show_identity_key(key: &str) -> bool {
    matches!(key, "machine.id" | "machine.task_prefix")
}

fn clone_row(row: &Row) -> Row {
    Row {
        label: row.label.clone(),
        value: row.value.clone(),
        state: row.state.clone(),
        description: row.description.clone(),
        note: row.note.clone(),
    }
}

fn effective_rows(
    values: &[EffectiveConfigValue],
    env_inherit: bool,
    all: bool,
    workspace_sets_policy: bool,
) -> (Vec<Row>, Vec<SectionRows>) {
    let mut identity = Vec::new();
    let mut sections = Vec::new();
    for section in ConfigSection::ORDER {
        let mut rows = Vec::new();
        let mut hidden_advanced = 0;
        if *section != ConfigSection::Crews {
            for descriptor in ordered_keys(*section) {
                let Some(entry) = values.iter().find(|entry| entry.key == descriptor.key) else {
                    continue;
                };
                // Even a non-inherited global security setting is configured:
                // keep its explanatory row visible.
                if !all
                    && descriptor.tier == ConfigKeyTier::Advanced
                    && entry.source.kind() == ConfigValueSourceKind::BuiltIn
                    && entry.shadowed_by.is_empty()
                {
                    hidden_advanced += 1;
                    continue;
                }
                let row = Row {
                    label: label_for(*section, &entry.key),
                    value: render_value(&entry.value),
                    state: if is_show_identity_key(&entry.key) {
                        IDENTITY_STATE.to_string()
                    } else {
                        effective_state(entry)
                    },
                    description: described(descriptor),
                    note: shadow_note(entry),
                };
                if is_show_identity_key(&entry.key) {
                    identity.push(row);
                } else {
                    rows.push(row);
                }
            }
        }
        if *section == ConfigSection::Execution {
            rows.push(env_inherit_row(env_inherit));
        }
        let has_crews = *section == ConfigSection::Crews
            && values.iter().any(|entry| entry.key.starts_with("crews."));
        if rows.is_empty() && hidden_advanced == 0 && !has_crews && *section != ConfigSection::Crews
        {
            continue;
        }
        sections.push(SectionRows {
            section: *section,
            rows,
            heading_suffix: if *section == ConfigSection::Execution && workspace_sets_policy {
                "          ⚠ workspace file present: global execution values are ignored"
                    .to_string()
            } else {
                String::new()
            },
            hidden_advanced,
        });
    }
    (identity, sections)
}

fn scoped_rows(
    store: &ConfigStore,
    settings: &[(&'static str, JsonValue)],
    env_inherit: bool,
    all: bool,
) -> (Vec<Row>, Vec<SectionRows>) {
    let mut identity = Vec::new();
    let mut sections = Vec::new();
    for section in ConfigSection::ORDER {
        if *section == ConfigSection::Crews {
            continue;
        }
        let mut rows = Vec::new();
        let mut hidden_advanced = 0;
        for descriptor in ordered_keys(*section) {
            let Some((key, value)) = settings.iter().find(|(key, _)| *key == descriptor.key) else {
                continue;
            };
            if !all && descriptor.tier == ConfigKeyTier::Advanced && !store.is_key_set(key) {
                hidden_advanced += 1;
                continue;
            }
            let row = Row {
                label: label_for(*section, key),
                value: render_value(value),
                state: if is_show_identity_key(key) {
                    IDENTITY_STATE.to_string()
                } else {
                    scoped_state(store, key, value).1.to_string()
                },
                description: described(descriptor),
                note: None,
            };
            if is_show_identity_key(key) {
                identity.push(row);
            } else {
                rows.push(row);
            }
        }
        if *section == ConfigSection::Execution {
            rows.push(env_inherit_row(env_inherit));
        }
        if rows.is_empty() && hidden_advanced == 0 {
            continue;
        }
        sections.push(SectionRows {
            section: *section,
            rows,
            heading_suffix: String::new(),
            hidden_advanced,
        });
    }
    (identity, sections)
}

/// Identity facts lead the text view, outside the Machine key rows.
fn write_identity(out: &mut ConfigShow, layout: &Layout, rows: &[Row]) {
    if rows.is_empty() {
        return;
    }
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "{:<HEADING_WIDTH$} written once by orbit init; not settable",
        "Identity"
    );
    for row in rows {
        layout.write_row(out, row);
    }
}

/// `execution.env.inherit` is a derived invariant rather than a settable key
/// (see `orbit_config::ExecutionEnvPolicy`), so it is rendered inside the
/// section it governs but labelled as not settable.
fn env_inherit_row(inherit: bool) -> Row {
    Row {
        label: "env.inherit".to_string(),
        value: inherit.to_string(),
        state: DERIVED_STATE.to_string(),
        description: "Not settable: an agent subprocess environment is always composed from \
                      execution.env.pass."
            .to_string(),
        note: None,
    }
}

/// The resolved roots and store locations, replacing the old `derived:` block
/// and its single-line `persistence` JSON blob. The rows themselves come from
/// `orbit_core::app::config`, so this view and the dashboard's Paths grid name
/// the same locations.
fn write_paths(out: &mut ConfigShow, rows: &[(String, String)]) {
    let width = rows
        .iter()
        .map(|(label, _)| label.chars().count())
        .max()
        .unwrap_or(0);
    let _ = writeln!(out);
    let _ = writeln!(out, "Paths");
    for (label, value) in rows {
        let _ = write!(out, "  {label:<width$}  ");
        out.mark_trailing_column();
        let _ = writeln!(out, "{value}");
    }
}

/// Registry rows for one section, most relevant first.
fn ordered_keys(section: ConfigSection) -> Vec<&'static ConfigKeyDescriptor> {
    let mut keys = CONFIG_KEY_REGISTRY
        .iter()
        .filter(|descriptor| descriptor.section == section)
        .collect::<Vec<_>>();
    keys.sort_by(|left, right| left.order.cmp(&right.order).then(left.key.cmp(right.key)));
    keys
}

fn label_for(section: ConfigSection, key: &str) -> String {
    match section.key_prefix() {
        Some(prefix) => key
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_prefix('.'))
            .unwrap_or(key)
            .to_string(),
        None => key.to_string(),
    }
}

/// A row's description with its accepted values appended in brackets, so the
/// text view shows them beside the setting [ORB-22809].
fn described(descriptor: &ConfigKeyDescriptor) -> String {
    match descriptor.allowed.summary() {
        Some(allowed) => format!("{} [{allowed}]", descriptor.description),
        None => descriptor.description.to_string(),
    }
}

/// The layer that set the value, or the three-way state when no layer did.
fn effective_state(entry: &EffectiveConfigValue) -> String {
    match entry.state() {
        ConfigValueState::Set => entry.source.kind().label().to_string(),
        state => state.label().to_string(),
    }
}

/// `(scope, state)` for a scoped view: the file's own scope when it defines
/// the key, else the same three-way state as the effective view.
pub(super) fn scoped_state(
    store: &ConfigStore,
    key: &str,
    value: &JsonValue,
) -> (&'static str, &'static str) {
    if store.is_key_set(key) {
        return (store.scope().label(), ConfigValueState::Set.label());
    }
    if value.is_null() {
        return ("built-in", ConfigValueState::Unset.label());
    }
    ("built-in", ConfigValueState::Default.label())
}

fn shadow_note(entry: &EffectiveConfigValue) -> Option<String> {
    let shadow = entry.shadowed_by.first()?;
    let layer = shadow.layer.label();
    let value = render_value(&shadow.value);
    Some(match shadow.reason {
        ShadowReason::Overridden => format!("(overrides {layer}: {value})"),
        ShadowReason::NotInherited => format!("({layer} sets {value} — not inherited)"),
    })
}

pub(super) fn render_value(value: &JsonValue) -> String {
    match value {
        JsonValue::Null => NO_VALUE.to_string(),
        JsonValue::String(text) if text.is_empty() => "\"\"".to_string(),
        JsonValue::String(text) => text.clone(),
        JsonValue::Array(items) if items.is_empty() => "[]".to_string(),
        JsonValue::Array(items) => items
            .iter()
            .map(render_value)
            .collect::<Vec<_>>()
            .join(", "),
        other => other.to_string(),
    }
}

fn path_cell(path: &Path) -> String {
    redact_home_dir(&path.display().to_string())
}

fn display_path(path: &Path, exists: bool) -> String {
    let rendered = path_cell(path);
    if exists {
        rendered
    } else {
        format!("{rendered} (absent)")
    }
}

/// `(workspace: <name>)` for a registered checkout, taken from the repo root
/// directory name rather than an internal workspace id.
fn workspace_suffix(roots: &ConfigShowRoots) -> String {
    roots
        .workspace_binding
        .as_ref()
        .and_then(|binding| binding.repo_root.file_name().map(|name| name.to_owned()))
        .map(|name| format!(" (workspace: {})", name.to_string_lossy()))
        .unwrap_or_default()
}

/// The registry's own delivery values. They are what delivery uses, so a
/// mismatch against `workflow.base_branch` has to be visible here.
fn workspace_binding_line(roots: &ConfigShowRoots) -> Option<String> {
    let binding = roots.workspace_binding.as_ref()?;
    let base_branch = binding
        .base_branch
        .clone()
        .unwrap_or_else(|| "–".to_string());
    Some(format!(
        "{:<HEADING_WIDTH$} registered base branch: {base_branch}   ship mode: {}   (from \
         workspace registry, not config.toml)",
        "Workspace",
        binding.ship_mode.as_input_value(),
    ))
}

pub(super) fn format_value_for_display(value: &JsonValue) -> String {
    match value {
        JsonValue::String(text) => text.clone(),
        JsonValue::Null => "null".to_string(),
        other => other.to_string(),
    }
}
