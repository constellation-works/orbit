use orbit_common::OrbitError;
use orbit_core::app::doctor::{WorkspaceDoctorResult, WorkspaceDoctorStatus, doctor_row_json};
use serde_json::{Value, json};

use super::DoctorReportFilter;
use super::finding::findings_audit_message;
use super::{findings_block, short_report};
use crate::output::common::color::{self, Domain, Role};
use crate::output::common::payload::{Block, CommandOutput, Payload};
use crate::output::common::render::detail_text;
use crate::output::common::sink::OutputMode;
use crate::output::common::table::{Cell, Column, Table};

/// Render the checks as `orbit doctor` reports them: a table sorted by
/// severity, JSON check rows, an NDJSON summary trailer, and a nonzero exit
/// when any check failed.
pub(crate) fn report_output(
    mut results: Vec<WorkspaceDoctorResult>,
    filter: DoctorReportFilter,
    check: Option<&str>,
    deferred: &[&str],
) -> Result<CommandOutput, OrbitError> {
    if let Some(check) = check {
        let row = results
            .iter()
            .find(|row| row.check_name == check)
            .ok_or_else(|| {
                OrbitError::InvalidInput(format!(
                    "no workspace diagnostic named '{check}'; run `orbit doctor --json` to list valid check names"
                ))
            })?;
        let failed = row.status == WorkspaceDoctorStatus::Error;
        let mut payload = Payload::detail(
            doctor_row_json(row),
            format!(
                "Check: {}\nStatus: {}\nDetails: {}",
                row.check_name,
                status_label(row.status),
                human_detail(row)
            ),
        )
        .with_exit_code(i32::from(failed));
        if failed {
            payload =
                payload.with_audit_message(findings_audit_message(std::slice::from_ref(row), 0));
        }
        return Ok(payload.into());
    }
    let failures = results
        .iter()
        .filter(|row| row.status == WorkspaceDoctorStatus::Error)
        .count();
    let warnings = results
        .iter()
        .filter(|row| row.status == WorkspaceDoctorStatus::Warning)
        .count();

    let summary = format!("{failures} failure(s), {warnings} warning(s).");
    let summary_record = json!({"summary": {
        "failures": failures,
        "warnings": warnings,
        "text": summary,
    }});
    let values = results.iter().map(doctor_row_json).collect::<Vec<_>>();
    let mut records = values.clone();
    records.push(summary_record);
    let mut blocks = match filter {
        DoctorReportFilter::AllChecks => {
            full_report_blocks(&mut results, summary, failures, warnings)
        }
        DoctorReportFilter::Findings => vec![Block::text(short_report(&results, deferred))],
    };
    // A quota record this process could not update (a read-only sandbox is
    // the usual cause) is stated once here in plain words; the store warns
    // about it only in the JSONL log, once per process.
    if let Some(notice) = orbit_core::app::doctor::quota_record_problem_notice() {
        blocks.push(Block::custom(move |sink| {
            if matches!(sink.mode(), OutputMode::Table | OutputMode::Plain) {
                eprintln!("{}", sink.wrap_prose(notice));
            }
        }));
    }

    // Unlike `tool doctor`, a failed check exits nonzero
    // so unattended callers (cron, CI, systemd) can alert on it.
    let exit_code = i32::from(failures > 0);
    let mut payload = Payload::blocks(Value::Array(values), blocks)
        .with_records(records)
        .with_exit_code(exit_code);
    if failures > 0 {
        payload = payload.with_audit_message(findings_audit_message(&results, warnings));
    }
    Ok(payload.into())
}

fn full_report_blocks(
    results: &mut [WorkspaceDoctorResult],
    summary: String,
    failures: usize,
    warnings: usize,
) -> Vec<Block> {
    let summary_block = if failures > 0 {
        Block::notice(summary)
    } else {
        Block::custom(move |sink| {
            eprintln!("{}", sink.wrap_prose(&detail_text(&summary)));
        })
    };
    results.sort_by_key(|row| match row.status {
        WorkspaceDoctorStatus::Error => 0,
        WorkspaceDoctorStatus::Warning => 1,
        WorkspaceDoctorStatus::Ok => 2,
        WorkspaceDoctorStatus::Info => 3,
        WorkspaceDoctorStatus::Skipped => 4,
    });
    let mut table = Table::new(vec![
        Column::new("CHECK").fixed(),
        Column::new("STATUS").fixed(),
        Column::new("DETAILS"),
    ])
    .empty_message("no workspace checks ran");
    for row in results.iter() {
        table.add_row(vec![
            Cell::new(&row.check_name),
            color::cell(status_label(row.status), Domain::DoctorStatus),
            Cell::new(human_detail(row).replace('\n', " | ")),
        ]);
    }
    let mut blocks = vec![
        summary_block,
        Block::table(table),
        findings_block(results.to_vec()),
    ];
    if failures == 0 && warnings == 0 {
        let healthy_notice = color::text("Workspace healthy.", Role::Ok);
        blocks.push(Block::custom(move |sink| {
            eprintln!("{}", sink.wrap_prose(&detail_text(&healthy_notice)));
        }));
    }
    blocks
}

pub(super) fn status_label(status: WorkspaceDoctorStatus) -> &'static str {
    match status {
        WorkspaceDoctorStatus::Ok => "ok",
        WorkspaceDoctorStatus::Warning => "warning",
        WorkspaceDoctorStatus::Error => "ERROR",
        WorkspaceDoctorStatus::Skipped => "skipped",
        WorkspaceDoctorStatus::Info => "info",
    }
}

pub(super) fn human_detail(row: &WorkspaceDoctorResult) -> String {
    let mut detail = row.remediation.as_ref().map_or_else(
        || row.message.clone(),
        |remediation| format!("{}\nAction: {remediation}", row.message),
    );
    if row.duration_ms > 1000 {
        detail.push_str(&format!(" ({:.2} s)", row.duration_ms as f64 / 1000.0));
    }
    detail
}
