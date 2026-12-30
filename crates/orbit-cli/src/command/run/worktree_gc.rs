//! What a worktree GC run kept and rescued, read from its step output
//! [ORB-15613].

use orbit_types::workflow::PipelineState;
use serde_json::Value;

use crate::output::common::color;

/// A summary line per worktree GC step, a `Failed worktree:` line for each
/// removal that failed (with its error), a `Kept worktree:` line for each
/// worktree it retained (reason and the bytes it still occupies), and a
/// `Rescued worktree:` line for each dirty worktree it removed (where the
/// candidate went), so a leak shows in `orbit run show` without reading code.
pub(super) fn worktree_gc_lines(state: Option<&PipelineState>) -> Vec<String> {
    let bold = color::bold;
    let mut lines = Vec::new();
    for (_, output) in state
        .into_iter()
        .flat_map(PipelineState::step_output_entries)
    {
        let (Some(_), Some(reports)) = (
            output.get("dry_run").and_then(Value::as_bool),
            output.get("reports").and_then(Value::as_array),
        ) else {
            continue;
        };
        let field = |report: &Value, key: &str| {
            report
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or("-")
                .to_string()
        };
        // The same classes the sweep counts: removed, reclaimed, failed, and
        // everything else kept. Counting from the reports also covers records
        // whose output predates the summary fields.
        let reclaimed = reports
            .iter()
            .filter(|report| {
                matches!(
                    field(report, "action").as_str(),
                    "reclaimed" | "would_reclaim"
                )
            })
            .count();
        let kept = reports
            .iter()
            .filter(|report| field(report, "action").starts_with("skipped:"))
            .collect::<Vec<_>>();
        let failed = reports
            .iter()
            .filter_map(|report| {
                let action = report.get("action").and_then(Value::as_str)?;
                Some((report, action.strip_prefix("failed:")?))
            })
            .collect::<Vec<_>>();
        let removed = reports
            .iter()
            .filter(|report| {
                let action = field(report, "action");
                action.starts_with("removed") || action == "would_remove"
            })
            .count();
        lines.push(format!(
            "{} reports={} removed={removed} reclaimed={reclaimed} kept={} failed={} bytes_reclaimed={}",
            bold("Worktree GC:"),
            reports.len(),
            kept.len(),
            failed.len(),
            output
                .get("bytes_reclaimed")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        ));
        for (report, error) in failed {
            lines.push(format!(
                "{} {} run_id={} task_id={} error={}",
                bold("Failed worktree:"),
                field(report, "path"),
                field(report, "run_id"),
                field(report, "task_id"),
                // One line per worktree, whatever Git wrote to stderr.
                error.trim().replace('\n', " "),
            ));
        }
        for report in kept {
            let mut line = format!(
                "{} {} action={} retained_bytes={} run_id={} task_id={}",
                bold("Kept worktree:"),
                field(report, "path"),
                field(report, "action"),
                report
                    .get("retained_bytes")
                    .and_then(Value::as_u64)
                    .map_or_else(|| "-".to_string(), |bytes| bytes.to_string()),
                field(report, "run_id"),
                field(report, "task_id"),
            );
            if let Some(detail) = report.get("detail").and_then(Value::as_str) {
                line.push_str(&format!(" detail={detail}"));
            }
            lines.push(line);
        }
        for report in reports {
            let Some(recovery) = report.get("recovery") else {
                continue;
            };
            lines.push(format!(
                "{} {} action={} recovery={} location={}",
                bold("Rescued worktree:"),
                field(report, "path"),
                field(report, "action"),
                field(recovery, "source"),
                field(recovery, "location"),
            ));
        }
    }
    lines
}
