use orbit_core::app::doctor::{WorkspaceDoctorResult, WorkspaceDoctorStatus};
use orbit_types::telemetry::incident::DOCTOR_FINDINGS_MESSAGE_PREFIX;

use crate::output::common::payload::Block;
use crate::output::common::render::detail_text;
use crate::output::common::sink::OutputMode;
use crate::output::common::wrap::{Overflow, display_width, wrap_hanging, wrap_prose_lines};

/// Full doctor findings block shown only after the terminal table.
pub fn findings_block(rows: Vec<WorkspaceDoctorResult>) -> Block {
    Block::custom(move |sink| {
        if sink.mode() == OutputMode::Table {
            let findings = doctor_findings(&rows, sink.width());
            if !findings.is_empty() {
                println!("\n{}", detail_text(&findings));
            }
        }
    })
}

/// Full non-ok diagnostics in severity order. Long findings and repair
/// actions wrap onto indented lines when exceeding the terminal width.
fn doctor_findings(rows: &[WorkspaceDoctorResult], width: u16) -> String {
    use orbit_core::app::doctor::WorkspaceDoctorStatus as Status;
    let mut findings = Vec::new();
    for status in [Status::Error, Status::Warning, Status::Skipped] {
        for row in rows.iter().filter(|row| row.status == status) {
            let label = match status {
                Status::Error => "ERROR",
                Status::Warning => "WARN",
                Status::Skipped => "SKIP",
                // Informational rows are facts, not findings; the table
                // shows them.
                Status::Ok | Status::Info => continue,
            };
            let mut finding = format!(
                "{}  {label}\n{}",
                row.check_name,
                wrap_finding_message(&row.message, width)
            );
            if let Some(fix) = &row.remediation {
                finding.push('\n');
                finding.push_str(&wrap_action(fix, width));
            }
            findings.push(finding);
        }
    }
    if findings.is_empty() {
        String::new()
    } else {
        format!("Findings:\n\n{}", findings.join("\n\n"))
    }
}

/// Wrap a finding message onto indented lines, keeping each line within the terminal width.
fn wrap_finding_message(message: &str, width: u16) -> String {
    let indent = "  ";
    if width == 0 {
        return message
            .lines()
            .map(|line| {
                if line.is_empty() {
                    String::new()
                } else {
                    format!("{indent}{line}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    let available = width.saturating_sub(indent.len() as u16).max(1);
    let wrapped = wrap_message(message, available);
    wrapped
        .lines()
        .map(|line| {
            if line.is_empty() {
                String::new()
            } else {
                format!("{indent}{line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Wrap repair action text at the finding's two-space indent, with wrapped
/// lines on a four-space hanging indent so the remedy reads as part of its
/// finding.
fn wrap_action(fix: &str, width: u16) -> String {
    let prefix = "  Fix: ";
    let single_line = format!("{prefix}{fix}");
    if width == 0 || display_width(&single_line) <= usize::from(width) {
        return single_line;
    }
    wrap_hanging(prefix, fix, 4, usize::from(width), Overflow::Move)
}

/// Use display-width-aware wrapping without the list's one-line cap. No
/// message text is truncated.
fn wrap_message(message: &str, width: u16) -> String {
    if width == 0 {
        return message.to_string();
    }
    wrap_prose_lines(message, usize::from(width), 0).join("\n")
}

/// The audit message for a completed run that reported failed checks, e.g.
/// `doctor reported findings: 1 failure (review), 3 warnings`. The prefix is
/// what lets the incident classifier tell this verdict from a crash.
pub(super) fn findings_audit_message(results: &[WorkspaceDoctorResult], warnings: usize) -> String {
    let failed = results
        .iter()
        .filter(|row| row.status == WorkspaceDoctorStatus::Error)
        .map(|row| row.check_name.as_str())
        .collect::<Vec<_>>();
    format!(
        "{DOCTOR_FINDINGS_MESSAGE_PREFIX}{} {} ({}), {warnings} {}",
        failed.len(),
        if failed.len() == 1 {
            "failure"
        } else {
            "failures"
        },
        failed.join(", "),
        if warnings == 1 { "warning" } else { "warnings" },
    )
}
