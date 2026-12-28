//! Human-readable rendering helpers for `orbit gc` reports.
//!
//! Prose and summary lines use [`Block::prose`] so terminal output wraps to
//! the sink width while preserving full paths on dedicated [`Block::text`]
//! lines. JSON output stays serialized directly from the core report types.

use chrono::{DateTime, Utc};
use orbit_core::app::gc::{
    AuditGcReport, BatchReport, DEFAULT_DEPLOYMENT_KEEP, DeploymentGcClass, DeploymentGcResult,
    JournalGcReport, RunGcReport, StoreSpaceReport, TmpGcResult,
};
use std::borrow::Cow;

use crate::command::Block;
use crate::output::common::timestamp::{parse_rfc3339, short_utc};

/// Build human-readable blocks for `orbit gc tmp`.
pub(super) fn tmp_blocks(result: &TmpGcResult) -> Vec<Block> {
    let mut header = Vec::new();
    if result.dry_run {
        let count = result.reports.len() as u64;
        header.push("Scratch cleanup (dry run)".to_string());
        header.push(format!(
            "Nothing was removed. {} ({}) would be removed.",
            plural(count, "entry", "entries"),
            format_bytes(result.bytes_reclaimable),
        ));
    } else {
        header.push("Scratch cleanup (applied)".to_string());
        if result.entries_removed == 0 {
            header.push("Nothing was removed. 0 entries (0 B) matched.".to_string());
        } else {
            header.push(format!(
                "Removed {} ({}).",
                plural(result.entries_removed as u64, "entry", "entries"),
                format_bytes(result.bytes_reclaimed),
            ));
        }
    }

    let mut blocks = vec![Block::prose(header.join("\n"))];
    if !result.reports.is_empty() {
        blocks.push(Block::prose("\nEntries:"));
        for report in &result.reports {
            let (action, bytes) = if result.dry_run {
                ("would remove", report.bytes_reclaimable)
            } else {
                ("removed", report.bytes_reclaimed)
            };
            blocks.push(Block::prose(
                format!("- {action}, {}", format_bytes(bytes),),
            ));
            blocks.push(Block::text(format!("  {}", report.path.display())));
        }
    }
    if result.dry_run {
        let next = if result.reports.is_empty() {
            "apply this plan"
        } else {
            "remove them"
        };
        blocks.push(Block::prose(format!(
            "\nRun `orbit gc tmp --confirm` to {next}."
        )));
    }
    blocks
}

/// Build human-readable blocks for `orbit gc deployments`.
pub(super) fn deployment_blocks(result: &DeploymentGcResult) -> Vec<Block> {
    let keep_note = format!("keep newest {} per class", result.keep);
    let kept_count = result
        .entries
        .iter()
        .filter(|entry| entry.action == "kept")
        .count() as u64;
    let removable_count = result
        .entries
        .iter()
        .filter(|entry| entry.action == "would_remove")
        .count() as u64;

    let mut header = Vec::new();
    if result.dry_run {
        header.push(format!("Deployment cleanup (dry run, {keep_note})"));
        header.push(format!(
            "Nothing was removed. {} ({}) would be removed; {} ({}) kept.",
            plural(removable_count, "entry", "entries"),
            format_bytes(result.bytes_reclaimable),
            plural(kept_count, "entry", "entries"),
            format_bytes(result.bytes_kept),
        ));
    } else {
        header.push(format!("Deployment cleanup (applied, {keep_note})"));
        if result.entries_removed == 0 {
            header.push(format!(
                "Nothing was removed. {} ({}) kept.",
                plural(kept_count, "entry", "entries"),
                format_bytes(result.bytes_kept),
            ));
        } else {
            header.push(format!(
                "Removed {} ({}); {} ({}) kept.",
                plural(result.entries_removed as u64, "entry", "entries"),
                format_bytes(result.bytes_reclaimed),
                plural(kept_count, "entry", "entries"),
                format_bytes(result.bytes_kept),
            ));
        }
    }

    let mut blocks = vec![Block::prose(header.join("\n"))];
    if !result.entries.is_empty() {
        blocks.push(Block::prose("\nEntries:"));
        for entry in &result.entries {
            let modified = entry
                .modified_at
                .as_deref()
                .map(|raw| format!(", {}", format_utc_str(raw)))
                .unwrap_or_default();
            blocks.push(Block::prose(format!(
                "- {}, {} ({}), {}{}",
                deployment_class_label(entry.class),
                deployment_action_label(entry.action),
                deployment_reason_label(entry.reason),
                format_bytes(entry.bytes),
                modified,
            )));
            blocks.push(Block::text(format!("  {}", entry.path.display())));
        }
    }
    if result.dry_run {
        let next = if removable_count == 0 {
            "apply this plan"
        } else {
            "remove them"
        };
        let keep_flag = if result.keep == DEFAULT_DEPLOYMENT_KEEP {
            String::new()
        } else {
            format!(" --keep {}", result.keep)
        };
        blocks.push(Block::prose(format!(
            "\nRun `orbit gc deployments{keep_flag} --confirm` to {next}."
        )));
    }
    blocks
}

/// Build human-readable blocks for `orbit gc audit`.
pub(super) fn audit_blocks(report: &AuditGcReport, older_than_days: Option<u32>) -> Vec<Block> {
    let cutoff = format_utc(report.cutoff);
    let selected_rows: u64 = report.tables.iter().map(|table| table.rows).sum();
    let selected_bytes: u64 = report.tables.iter().map(|table| table.bytes).sum();
    let removed_rows: u64 = report.tables.iter().map(|table| table.rows_removed).sum();
    let blobs = &report.blobs;

    let mut lines = Vec::new();
    if report.apply {
        lines.push("Audit cleanup (applied)".to_string());
        if removed_rows == 0 && blobs.removed == 0 {
            lines.push(format!(
                "Nothing was removed. No audit rows or blobs matched {}-day retention (cutoff {cutoff}).",
                report.retention_days,
            ));
        } else {
            lines.push(format!(
                "Removed {} and {} ({}) for {}-day retention (cutoff {cutoff}).",
                plural(removed_rows, "row", "rows"),
                plural(blobs.removed, "blob", "blobs"),
                format_bytes(blobs.removed_bytes),
                report.retention_days,
            ));
        }
    } else {
        lines.push("Audit cleanup (dry run)".to_string());
        lines.push(format!(
            "Nothing was removed. {} ({}) and {} ({}) would be removed for {}-day retention (cutoff {cutoff}).",
            plural(selected_rows, "row", "rows"),
            format_bytes(selected_bytes),
            plural(blobs.unreferenced, "unreferenced blob", "unreferenced blobs"),
            format_bytes(blobs.unreferenced_bytes),
            report.retention_days,
        ));
    }

    lines.push(String::new());
    lines.push("By category:".to_string());
    for table in &report.tables {
        let label = audit_table_label(table.table);
        let detail = if report.apply {
            if table.rows_removed == table.rows {
                format!(
                    "{} removed ({})",
                    plural(table.rows_removed, "row", "rows"),
                    format_bytes(table.bytes),
                )
            } else {
                format!(
                    "{} removed of {} selected ({})",
                    plural(table.rows_removed, "row", "rows"),
                    table.rows,
                    format_bytes(table.bytes),
                )
            }
        } else {
            format!(
                "{} ({})",
                plural(table.rows, "row", "rows"),
                format_bytes(table.bytes),
            )
        };
        lines.push(format!("- {label} ({}): {detail}", table.scope));
    }

    lines.push(String::new());
    let mut blob_parts = Vec::new();
    if report.apply {
        blob_parts.push(format!(
            "{} removed ({})",
            blobs.removed,
            format_bytes(blobs.removed_bytes),
        ));
        blob_parts.push(format!(
            "{} stored ({})",
            blobs.blobs,
            format_bytes(blobs.bytes),
        ));
        blob_parts.push(format!("{} pending", blobs.pending));
        blob_parts.push(format!("{} recent", blobs.recent));
        if blobs.markers_removed > 0 {
            blob_parts.push(format!(
                "{} stale {} removed",
                blobs.markers_removed,
                if blobs.markers_removed == 1 {
                    "marker"
                } else {
                    "markers"
                },
            ));
        }
        if blobs.retained_at_removal > 0 {
            blob_parts.push(format!("{} retained at removal", blobs.retained_at_removal,));
        }
    } else {
        blob_parts.push(format!(
            "{} stored ({})",
            blobs.blobs,
            format_bytes(blobs.bytes),
        ));
        blob_parts.push(format!(
            "{} unreferenced ({})",
            blobs.unreferenced,
            format_bytes(blobs.unreferenced_bytes),
        ));
        blob_parts.push(format!("{} pending", blobs.pending));
        blob_parts.push(format!("{} recent", blobs.recent));
        blob_parts.push(plural(blobs.stale_markers, "stale marker", "stale markers"));
    }
    lines.push(format!("Blobs: {}.", blob_parts.join(", ")));

    if report.apply || report.reservations.cleared > 0 || report.reservations.marked_unresolved > 0
    {
        lines.push(format!(
            "Reservations: {} cleared, {} marked unresolved.",
            report.reservations.cleared, report.reservations.marked_unresolved,
        ));
    }
    if let Some(writes) = writes_line(&report.writes) {
        lines.push(writes);
    }
    lines.push(store_space_line(&report.store));

    if !report.apply {
        lines.push(String::new());
        lines.push(apply_hint("audit", older_than_days));
    }
    vec![Block::prose(lines.join("\n"))]
}

/// Build human-readable blocks for `orbit gc runs`.
pub(super) fn run_blocks(report: &RunGcReport, older_than_days: Option<u32>) -> Vec<Block> {
    let cutoff = format_utc(report.cutoff);
    let resource_selected: u64 = report.resource_minutes.iter().map(|table| table.rows).sum();
    let resource_removed: u64 = report
        .resource_minutes
        .iter()
        .map(|table| table.rows_removed)
        .sum();
    let forecasts = &report.backlog_forecasts;

    let mut lines = Vec::new();
    if report.apply {
        lines.push("Run state cleanup (applied)".to_string());
        if report.runs_archived == 0 && resource_removed == 0 && forecasts.rows_removed == 0 {
            lines.push(format!(
                "Nothing was removed. 0 run states, 0 resource/admission rows, and 0 backlog forecasts matched ({}-day retention, cutoff {cutoff}).",
                report.retention_days,
            ));
        } else {
            lines.push(format!(
                "Removed pipeline state for {}, {}, and {} ({}-day retention, cutoff {cutoff}).",
                plural(report.runs_archived, "run", "runs"),
                plural(
                    resource_removed,
                    "resource/admission row",
                    "resource/admission rows",
                ),
                plural(
                    forecasts.rows_removed,
                    "backlog forecast",
                    "backlog forecasts",
                ),
                report.retention_days,
            ));
        }
    } else {
        lines.push("Run state cleanup (dry run)".to_string());
        lines.push(format!(
            "Nothing was removed. {} ({}), {}, and {} ({}) would be removed ({}-day retention, cutoff {cutoff}).",
            plural(report.runs, "terminal run state", "terminal run states"),
            format_bytes(report.state_bytes),
            plural(
                resource_selected,
                "resource/admission row",
                "resource/admission rows",
            ),
            plural(forecasts.rows, "backlog forecast", "backlog forecasts"),
            format_bytes(forecasts.bytes),
            report.retention_days,
        ));
    }

    lines.push(String::new());
    lines.push("By category:".to_string());
    let run_detail = if report.apply {
        if report.runs_archived == report.runs {
            format!(
                "{} removed ({})",
                plural(report.runs_archived, "run", "runs"),
                format_bytes(report.state_bytes),
            )
        } else {
            format!(
                "{} removed of {} selected ({})",
                plural(report.runs_archived, "run", "runs"),
                report.runs,
                format_bytes(report.state_bytes),
            )
        }
    } else {
        format!(
            "{} ({})",
            plural(report.runs, "run", "runs"),
            format_bytes(report.state_bytes),
        )
    };
    lines.push(format!("- Run pipeline state (workspace): {run_detail}"));

    for table in &report.resource_minutes {
        let label = resource_table_label(table.table);
        let kept_note = resource_keep_note(table.table, table.kept_newest);
        let detail = if report.apply {
            if table.rows_removed == table.rows {
                format!("{} removed", plural(table.rows_removed, "row", "rows"))
            } else {
                format!(
                    "{} removed of {} selected",
                    plural(table.rows_removed, "row", "rows"),
                    table.rows,
                )
            }
        } else {
            plural(table.rows, "row", "rows")
        };
        if let Some(kept_note) = kept_note {
            lines.push(format!(
                "- {label} (host, {}d): {detail} ({kept_note})",
                table.retention_days,
            ));
        } else {
            lines.push(format!(
                "- {label} (host, {}d): {detail}",
                table.retention_days,
            ));
        }
    }

    let forecast_detail = if report.apply {
        if forecasts.rows_removed == forecasts.rows {
            format!(
                "{} removed ({}, keeps newest {})",
                plural(forecasts.rows_removed, "row", "rows"),
                format_bytes(forecasts.bytes),
                forecasts.kept_newest,
            )
        } else {
            format!(
                "{} removed of {} selected ({}, keeps newest {})",
                plural(forecasts.rows_removed, "row", "rows"),
                forecasts.rows,
                format_bytes(forecasts.bytes),
                forecasts.kept_newest,
            )
        }
    } else {
        format!(
            "{} ({}, keeps newest {})",
            plural(forecasts.rows, "row", "rows"),
            format_bytes(forecasts.bytes),
            forecasts.kept_newest,
        )
    };
    lines.push(format!(
        "- Backlog forecasts (workspace, {}d): {forecast_detail}",
        forecasts.retention_days,
    ));

    lines.push(String::new());
    if let Some(writes) = writes_line(&report.writes) {
        lines.push(writes);
    }
    lines.push(store_space_line(&report.store));

    if !report.apply {
        lines.push(String::new());
        lines.push(apply_hint("runs", older_than_days));
    }
    vec![Block::prose(lines.join("\n"))]
}

/// Build human-readable blocks for `orbit gc journal`.
pub(super) fn journal_blocks(report: &JournalGcReport, older_than_days: Option<u32>) -> Vec<Block> {
    let cutoff = format_utc(report.cutoff);
    let mut lines = Vec::new();
    if report.apply {
        lines.push("Commit journal cleanup (applied)".to_string());
        if report.rows_removed == 0 {
            lines.push(format!(
                "Nothing was removed. 0 applied journal rows matched {}-day retention (cutoff {cutoff}).",
                report.retention_days,
            ));
        } else if report.rows_removed == report.rows {
            lines.push(format!(
                "Removed {} ({}) for {}-day retention (cutoff {cutoff}).",
                plural(
                    report.rows_removed,
                    "applied journal row",
                    "applied journal rows",
                ),
                format_bytes(report.bytes),
                report.retention_days,
            ));
        } else {
            lines.push(format!(
                "Removed {} of {} selected ({}) for {}-day retention (cutoff {cutoff}).",
                plural(
                    report.rows_removed,
                    "applied journal row",
                    "applied journal rows",
                ),
                report.rows,
                format_bytes(report.bytes),
                report.retention_days,
            ));
        }
    } else {
        lines.push("Commit journal cleanup (dry run)".to_string());
        lines.push(format!(
            "Nothing was removed. {} ({}) would be removed for {}-day retention (cutoff {cutoff}).",
            plural(report.rows, "applied journal row", "applied journal rows"),
            format_bytes(report.bytes),
            report.retention_days,
        ));
    }

    lines.push(String::new());
    if let Some(writes) = writes_line(&report.writes) {
        lines.push(writes);
    }
    lines.push(store_space_line(&report.store));
    lines.push(format!("Selection took {}ms.", report.selection_ms));

    if !report.apply {
        lines.push(String::new());
        lines.push(apply_hint("journal", older_than_days));
    }
    vec![Block::prose(lines.join("\n"))]
}

/// Format a byte count in binary units (`B`, `KiB`, `MiB`, `GiB`, ...).
pub(super) fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const UNITS: [&str; 6] = ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / KIB;
    let mut unit = UNITS[0];
    for next in &UNITS[1..] {
        if value < 1023.95 {
            break;
        }
        value /= KIB;
        unit = next;
    }
    let formatted = format!("{value:.1}");
    let trimmed = formatted.strip_suffix(".0").unwrap_or(&formatted);
    format!("{trimmed} {unit}")
}

fn format_utc(at: DateTime<Utc>) -> String {
    format!("{} UTC", short_utc(at))
}

fn format_utc_str(raw: &str) -> String {
    parse_rfc3339(raw).map_or_else(|| raw.to_string(), format_utc)
}

fn plural(count: u64, singular: &str, plural: &str) -> String {
    format!("{count} {}", if count == 1 { singular } else { plural })
}

fn store_space_line(store: &StoreSpaceReport) -> String {
    format!(
        "Store: {} on disk, {} free inside the file.",
        format_bytes(store.file_bytes),
        format_bytes(store.freelist_bytes),
    )
}

/// The dry-run line that names the `--confirm` command. A one-off
/// `--older-than-days` is repeated so the printed command applies the window
/// the plan previewed, not the configured one.
fn apply_hint(target: &str, older_than_days: Option<u32>) -> String {
    let window = older_than_days
        .map(|days| format!(" --older-than-days {days}"))
        .unwrap_or_default();
    format!("Run `orbit gc {target}{window} --confirm` to apply this plan.")
}

fn writes_line(writes: &BatchReport) -> Option<String> {
    (writes.batches > 0).then(|| {
        format!(
            "Writes: {} (max {}ms).",
            plural(writes.batches, "batch", "batches"),
            writes.max_batch_ms,
        )
    })
}

fn audit_table_label(table: &str) -> Cow<'static, str> {
    match table {
        "audit_events" => Cow::Borrowed("Command audit"),
        "v2_audit_events" => Cow::Borrowed("Run audit"),
        "caller_reports" => Cow::Borrowed("Caller reports"),
        other => Cow::Owned(other.replace('_', " ")),
    }
}

fn resource_table_label(table: &str) -> Cow<'static, str> {
    match table {
        "run_resource_minutes" => Cow::Borrowed("Run resource minutes"),
        "host_resource_minutes" => Cow::Borrowed("Host resource minutes"),
        "admission_forecasts" => Cow::Borrowed("Admission forecasts"),
        other => Cow::Owned(other.replace('_', " ")),
    }
}

fn resource_keep_note(table: &str, kept_newest: usize) -> Option<String> {
    if kept_newest == 0 {
        return None;
    }
    Some(match table {
        "run_resource_minutes" => format!("keeps newest {kept_newest} per key"),
        "host_resource_minutes" => format!("paired with newest {kept_newest} forecasts"),
        _ => format!("keeps newest {kept_newest}"),
    })
}

fn deployment_class_label(class: DeploymentGcClass) -> &'static str {
    match class {
        DeploymentGcClass::Deployment => "Deployment",
        DeploymentGcClass::BinaryBackup => "Binary backup",
        DeploymentGcClass::StoreBackup => "Store backup",
    }
}

fn deployment_action_label(action: &str) -> Cow<'static, str> {
    match action {
        "would_remove" => Cow::Borrowed("would remove"),
        "kept" => Cow::Borrowed("kept"),
        "removed" => Cow::Borrowed("removed"),
        other => Cow::Owned(other.replace('_', " ")),
    }
}

fn deployment_reason_label(reason: &str) -> Cow<'static, str> {
    match reason {
        "newest" => Cow::Borrowed("newest"),
        "rollback_target" => Cow::Borrowed("rollback target"),
        "installed_candidate" => Cow::Borrowed("installed candidate"),
        "rollback_candidate" => Cow::Borrowed("rollback candidate"),
        "beyond_retention" => Cow::Borrowed("beyond retention"),
        other => Cow::Owned(other.replace('_', " ")),
    }
}
