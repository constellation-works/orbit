//! Human and structured output for `orbit doctor` (`providers`, `fs-access`,
//! `admission-receipts`, and workspace diagnostics), including severity-ordered
//! findings shown after the terminal table.

#[path = "doctor/short.rs"]
mod short;

use orbit_common::OrbitError;
use orbit_core::app::doctor::{
    AttemptPinCleanup, OrphanTaskStoreRemoval, Outcome, Providers, Repaired,
    RetiredConfigKeyRepair, ToolTelemetry, ToolTelemetryStatus, WorkspaceDoctorResult,
    WorkspaceDoctorStatus, doctor_row_json,
};
use orbit_types::policy::DEFAULT_POLICY_NAME;
use orbit_types::telemetry::incident::DOCTOR_FINDINGS_MESSAGE_PREFIX;
use serde_json::{Value, json};

use crate::output::common::color;
use crate::output::common::color::{Domain, Role};
use crate::output::common::payload::{Block, CommandOutput, Payload};
use crate::output::common::render::detail_text;
use crate::output::common::sink::OutputMode;
use crate::output::common::table::{Cell, Column, Table};
use crate::output::common::wrap::{Overflow, display_width, wrap_hanging, wrap_prose_lines};

pub(crate) use short::short_report;

/// Which diagnostic rows `orbit doctor` renders.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DoctorReportFilter {
    /// Every diagnostic row.
    AllChecks,
    /// Short, actionable findings.
    Findings,
}

/// The short text-table label for one executor's tool telemetry.
fn telemetry_label(telemetry: &ToolTelemetry) -> String {
    match (telemetry.status, telemetry.output_format.as_deref()) {
        (ToolTelemetryStatus::NotApplicable, _) => "-".to_string(),
        (status, Some(format)) if status != ToolTelemetryStatus::Unknown => {
            format!("{} ({format})", status.as_str())
        }
        (status, _) => status.as_str().to_string(),
    }
}

fn telemetry_json(telemetry: &ToolTelemetry) -> Value {
    json!({
        "status": telemetry.status.as_str(),
        "output_format": telemetry.output_format,
        "cause": telemetry.cause,
        "remediation": telemetry.remediation,
    })
}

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

/// Report one finished repair on stderr and add its row.
pub(crate) fn push_repaired(
    results: &mut Vec<WorkspaceDoctorResult>,
    repair: Repaired,
    started: std::time::Instant,
) {
    let (check_name, status, message) = match repair {
        Repaired::MissingPrRefs(repaired) => (
            "fix-missing-pr-refs",
            WorkspaceDoctorStatus::Ok,
            format!(
                "Restored pull request references on {} review tasks.",
                repaired.len()
            ),
        ),
        Repaired::StateDirectoryPermissions(repaired) => (
            "fix-state-directory-permissions",
            WorkspaceDoctorStatus::Ok,
            format!(
                "Restricted {repaired} writable Orbit state director{} to owner-only access.",
                if repaired == 1 { "y" } else { "ies" }
            ),
        ),
        Repaired::StaleLocks(cleared) => (
            "fix-stale-locks",
            WorkspaceDoctorStatus::Ok,
            format!("Cleared {cleared} stale lock holder record(s)."),
        ),
        Repaired::StaleTaskLocks(released) => (
            "fix-stale-task-locks",
            WorkspaceDoctorStatus::Ok,
            format!("Released {released} stale task reservation(s)."),
        ),
        Repaired::Graph(removed) => (
            "remove-graph",
            WorkspaceDoctorStatus::Ok,
            format!("Removed {removed} retired graph location(s)."),
        ),
        Repaired::StaleArtifacts(removed) => (
            "fix-stale-artifacts",
            WorkspaceDoctorStatus::Ok,
            format!("Retired {removed} deprecated definition artifact(s)."),
        ),
        Repaired::OrphanTaskStores(removed) => (
            "fix-orphan-task-stores",
            WorkspaceDoctorStatus::Ok,
            orphan_task_store_removal_message(&removed),
        ),
        Repaired::AutomationPins(cleanup) => (
            "fix-automation-pins",
            if cleanup.kept.is_empty()
                && (cleanup.refused.is_none() || cleanup.retained_unproven == 0)
            {
                WorkspaceDoctorStatus::Ok
            } else {
                WorkspaceDoctorStatus::Warning
            },
            automation_pin_cleanup_message(&cleanup),
        ),
        Repaired::RetiredConfigKeys(repair) => (
            "fix-retired-config-keys",
            WorkspaceDoctorStatus::Ok,
            retired_config_key_repair_message(&repair),
        ),
    };
    push_repair_result(results, check_name, started, status, message);
}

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

/// Build the payload for `orbit doctor providers`.
pub(crate) fn providers_payload(providers: Providers) -> Payload {
    let Providers {
        executors,
        linux_probe,
        limit_findings,
    } = providers;
    let mut values = Vec::with_capacity(executors.len());
    let mut telemetry_notes: Vec<String> = Vec::new();
    // BWRAP, LIMITS and TOOLS are optional under width pressure; EXECUTOR,
    // TYPE, CLI, FOUND, SANDBOX and READY stay whole.
    let mut table = Table::new(vec![
        Column::new("EXECUTOR").fixed(),
        Column::new("TYPE").fixed(),
        Column::new("CLI").fixed(),
        Column::new("FOUND").fixed(),
        Column::new("SANDBOX").fixed(),
        Column::new("READY").fixed(),
        Column::new("BWRAP").fixed().optional(),
        Column::new("LIMITS").fixed().optional(),
        Column::new("TOOLS").fixed().optional(),
        Column::new("LAUNCHER").path(),
    ])
    .empty_message("no executors defined");
    for (def, launcher, telemetry) in &executors {
        // An executor without a `command` (e.g. `local-shell`) launches no
        // provider CLI, so availability does not apply rather than failing.
        let cli_available = def.command.as_ref().map(|_| launcher.is_some());
        // A declared `host_os` that excludes this host is not a missing
        // binary. An omitted declaration keeps the path probe.
        let unsupported_on_this_os = def.host_os.as_ref().is_some_and(|hosts| {
            !orbit_types::task::HostOs::current().is_some_and(|host| hosts.contains(&host))
        });
        let availability = if unsupported_on_this_os {
            Some("unsupported on this OS")
        } else {
            match cli_available {
                Some(true) => Some("installed"),
                Some(false) => Some("not installed"),
                None => None,
            }
        };
        let found = if unsupported_on_this_os {
            "unsupported"
        } else {
            match cli_available {
                Some(true) => "yes",
                Some(false) => "no",
                None => "-",
            }
        };
        let sandbox = def.sandbox.map_or("unspecified", |kind| kind.as_str());
        let readiness = (sandbox == "linux-bwrap")
            .then_some(linux_probe.as_ref())
            .flatten();
        // Which trusted Bubblewrap the probe selected — the host's or the
        // one bundled with Orbit — and its version once it passed.
        let wrapper = readiness.and_then(|probe| probe.source.map(|source| (source, probe)));
        let limits = limit_findings
            .iter()
            .filter(|(provider, _)| provider.as_deref().is_none_or(|name| name == def.name))
            .map(|(_, row)| row)
            .collect::<Vec<_>>();
        // The worst of them, as `orbit doctor` ranks a row.
        let limit_status = [
            WorkspaceDoctorStatus::Error,
            WorkspaceDoctorStatus::Warning,
            WorkspaceDoctorStatus::Ok,
            WorkspaceDoctorStatus::Info,
            WorkspaceDoctorStatus::Skipped,
        ]
        .into_iter()
        .find(|status| limits.iter().any(|row| row.status == *status));
        // Only a row the operator can act on gets prose under the table; the
        // rest stay in the TOOLS column and the JSON `tool_telemetry` object.
        if let (Some(cause), Some(remediation)) =
            (telemetry.cause.as_deref(), telemetry.remediation.as_deref())
        {
            telemetry_notes.push(format!(
                "{} tool telemetry {}: {cause} {remediation}",
                def.name,
                telemetry_label(telemetry)
            ));
        }
        values.push(json!({
            "name": def.name,
            "executor_type": def.executor_type.to_string(),
            "command": def.command,
            "args": def.args,
            "cli_available": cli_available,
            "availability": availability,
            "launcher": launcher.as_ref().map(|path| path.display().to_string()),
            "sandbox": def.sandbox,
            "sandbox_ready": readiness.map(|probe| probe.available),
            "sandbox_readiness_detail": readiness.map(|probe| probe.detail.as_str()),
            "sandbox_wrapper": wrapper.map(|(source, _)| source.as_str()),
            "sandbox_wrapper_path": wrapper.map(|(_, probe)| probe.trusted_path.as_str()),
            "sandbox_wrapper_version": wrapper.and_then(|(_, probe)| probe.version.as_deref()),
            "allow_fallback": def.allow_fallback,
            "tool_telemetry": telemetry_json(telemetry),
            "provider_limits": limits
                .iter()
                .map(|row| doctor_row_json(row))
                .collect::<Vec<_>>(),
        }));
        table.add_row(vec![
            def.name.clone(),
            def.executor_type.to_string(),
            def.command.clone().unwrap_or_else(|| "-".to_string()),
            found.to_string(),
            sandbox.to_string(),
            readiness.map_or_else(
                || "-".to_string(),
                |probe| if probe.available { "yes" } else { "no" }.to_string(),
            ),
            wrapper.map_or_else(
                || "-".to_string(),
                |(source, probe)| match &probe.version {
                    Some(version) => format!("{} {version}", source.as_str()),
                    None => source.as_str().to_string(),
                },
            ),
            limit_status.map_or_else(
                || "-".to_string(),
                |status| status_label(status).to_string(),
            ),
            telemetry_label(telemetry),
            launcher
                .as_ref()
                .map_or_else(|| "-".to_string(), |path| path.display().to_string()),
        ]);
    }
    let mut blocks = vec![Block::table(table)];
    blocks.extend(telemetry_notes.into_iter().map(Block::notice));
    let records = values.clone();
    Payload::blocks(Value::Array(values), blocks).with_records(records)
}

/// Build the payload for `orbit doctor fs-access`.
pub(crate) fn fs_access_payload(profile: &str, path: &str, outcome: Outcome) -> Payload {
    let Outcome::FsAccess { read, modify } = outcome else {
        unreachable!("an fs-access command answers with its verdicts")
    };
    let doc = json!({
        "policy": DEFAULT_POLICY_NAME,
        "profile": profile,
        "path": path,
        "read": {
            "allowed": read.allowed,
            "matched_rule": read.matched_rule,
        },
        "modify": {
            "allowed": modify.allowed,
            "matched_rule": modify.matched_rule,
        },
    });
    let verdict = |allowed: bool| if allowed { "allowed" } else { "denied" };
    let text = format!(
        "Policy:  {DEFAULT_POLICY_NAME}\nProfile: {profile}\nPath:    {path}\nread:    {} ({})\nmodify:  {} ({})",
        verdict(read.allowed),
        read.matched_rule,
        verdict(modify.allowed),
        modify.matched_rule
    );
    Payload::detail(doc, text)
}

/// Build the payload for `orbit doctor admission-receipts`.
pub(crate) fn admission_receipts_payload(outcome: Outcome) -> Payload {
    let Outcome::AdmissionReceipts {
        compacted_receipts,
        storage,
    } = outcome
    else {
        unreachable!("an admission-receipts command answers with its storage")
    };
    let text = format!(
        "Compacted admission receipts: {compacted_receipts}\nFull admission receipts: {} ({} logical payload bytes)\nPermanent tombstones: {} ({} logical payload bytes)\nClaim mutation receipts: {} ({} logical payload bytes; pruned separately on settlement after 7 days)\nLogical payload bytes exclude row keys, indexes, free pages and WAL.",
        storage.full_receipts.count,
        storage.full_receipts.logical_payload_bytes,
        storage.tombstones.count,
        storage.tombstones.logical_payload_bytes,
        storage.claim_mutation_receipts.count,
        storage.claim_mutation_receipts.logical_payload_bytes,
    );
    Payload::blocks(
        json!({"compacted_receipts": compacted_receipts, "storage": storage}),
        vec![Block::prose(text)],
    )
}

/// Build the payload for `orbit doctor artifact-blobs`.
pub(crate) fn artifact_blobs_payload(outcome: Outcome) -> Payload {
    let Outcome::ArtifactBlobs(report) = outcome else {
        unreachable!("an artifact-blobs command answers with its report")
    };
    let doc = serde_json::to_value(&report).unwrap_or(Value::Null);
    let mode = if report.dry_run {
        "Dry-run preview (no files modified)"
    } else {
        "Applied artifact-blob repair"
    };
    let summary = format!(
        "{mode}\nScanned {} task bundle(s), {} artifact entry/entries; {} affected task(s)\n\
         Missing: {}, acknowledged lost: {}, verified local matches: {}, restored: {}, \
         newly acknowledged: {}, corrupted/refused: {}",
        report.scanned_tasks,
        report.scanned_entries,
        report.affected_tasks,
        report.missing_entries,
        report.acknowledged_loss_entries,
        report.verified_local_matches,
        report.restored_entries,
        report.newly_acknowledged_entries,
        report.corrupted_or_refused_entries,
    );
    let mut blocks = vec![Block::prose(summary)];
    if !report.source_mismatches.is_empty() {
        let details = report.source_mismatches.join("\n");
        blocks.push(Block::prose(format!(
            "Confirmation would refuse these recovery sources:\n{details}"
        )));
    }
    if !report.entries.is_empty() {
        let mut table = Table::new(vec![
            Column::new("TASK").fixed(),
            Column::new("ARTIFACT").path(),
            Column::new("CONDITION").fixed(),
            Column::new("SIZE (B)").number(),
            Column::new("SHA-256").path().optional(),
            Column::new("MATCH").fixed(),
            Column::new("ACTION").fixed(),
        ]);
        for entry in &report.entries {
            table.add_row(vec![
                entry.task_id.clone(),
                entry.artifact_path.clone(),
                entry.condition.as_str().to_string(),
                entry.expected_size_bytes.to_string(),
                entry.expected_sha256.clone(),
                if entry.local_match { "yes" } else { "no" }.to_string(),
                entry.action.as_str().to_string(),
            ]);
        }
        blocks.push(Block::table(table));
    }
    if report.dry_run && (report.missing_entries > 0 || report.verified_local_matches > 0) {
        blocks.push(Block::notice(
            "Dry-run preview only; pass --confirm to apply repairs.".to_string(),
        ));
    }
    Payload::blocks(doc, blocks)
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

fn status_label(status: WorkspaceDoctorStatus) -> &'static str {
    match status {
        WorkspaceDoctorStatus::Ok => "ok",
        WorkspaceDoctorStatus::Warning => "warning",
        WorkspaceDoctorStatus::Error => "ERROR",
        WorkspaceDoctorStatus::Skipped => "skipped",
        WorkspaceDoctorStatus::Info => "info",
    }
}

fn push_repair_result(
    results: &mut Vec<WorkspaceDoctorResult>,
    check_name: &'static str,
    started: std::time::Instant,
    status: WorkspaceDoctorStatus,
    message: String,
) {
    eprintln!("{message}");
    results.push(WorkspaceDoctorResult {
        call: None,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        check_name: check_name.to_string(),
        status,
        message,
        remediation: None,
    });
}

/// The audit message for a completed run that reported failed checks, e.g.
/// `doctor reported findings: 1 failure (review), 3 warnings`. The prefix is
/// what lets the incident classifier tell this verdict from a crash.
fn findings_audit_message(results: &[WorkspaceDoctorResult], warnings: usize) -> String {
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

/// Render `--fix-orphan-task-stores --confirm`'s outcome, naming the empty
/// and populated partition counts separately so a run that deleted task
/// bundles is never described as removing only empty partitions [ORB-12144].
fn orphan_task_store_removal_message(removed: &OrphanTaskStoreRemoval) -> String {
    format!(
        "Removed {} empty orphaned task-store partition(s) and {} populated partition(s) \
         ({} task bundle(s)).",
        removed.empty_partitions, removed.populated_partitions, removed.task_bundles
    )
}

/// Render `--fix-retired-config-keys`: which replacement keys were written,
/// which keys were removed, the backup written beside each edited file, and the
/// task-id floor it saved. An empty repair changed nothing.
fn retired_config_key_repair_message(repair: &RetiredConfigKeyRepair) -> String {
    if repair.removed.is_empty() && repair.written.is_empty() {
        return "No retired, deprecated or unknown config keys were present.".to_string();
    }
    let mut groups: Vec<(String, String, Vec<&str>)> = Vec::new();
    for entry in &repair.removed {
        let config = entry.config_path.display().to_string();
        let backup = entry.backup_path.display().to_string();
        if let Some(group) = groups.iter_mut().find(|group| group.0 == config) {
            group.2.push(entry.key.as_str());
        } else {
            groups.push((config, backup, vec![entry.key.as_str()]));
        }
    }
    let detail = groups
        .iter()
        .map(|(config, backup, keys)| {
            format!("{} from {config} (backup {backup})", keys.join(", "))
        })
        .collect::<Vec<_>>()
        .join("; ");
    let count = repair.removed.len();
    let removed = format!(
        "Removed {count} retired, deprecated or unknown config key{}: {detail}",
        if count == 1 { "" } else { "s" }
    );
    let written = repair
        .written
        .iter()
        .map(|entry| format!("{} in {}", entry.key, entry.config_path.display()))
        .collect::<Vec<_>>()
        .join(", ");
    let message = match (count, written.is_empty()) {
        (_, true) => format!("{removed}."),
        (0, false) => format!("Rewrote deprecated config values: {written}."),
        (_, false) => format!("{removed}; wrote their replacements first: {written}."),
    };
    match repair.task_id_floor {
        Some(floor) if floor.changed => format!(
            "{message} Saved the task-id floor first: the next number is {}.",
            floor.next
        ),
        Some(floor) => format!(
            "{message} The task registry had already passed the task-id floor: the next number \
             stays {}.",
            floor.next
        ),
        None => message,
    }
}

/// Render `--fix-automation-pins`'s outcome: what it reclaimed, why the rest
/// of its own namespace stayed, and every pin it retained without proof of
/// ownership.
fn automation_pin_cleanup_message(cleanup: &AttemptPinCleanup) -> String {
    let mut message = match &cleanup.refused {
        Some(reason) => format!(
            "Reclaimed no automation attempt pins: ownership of {} is not proved ({reason}); \
             retained {} owned pin(s).",
            cleanup.namespace, cleanup.retained_unproven,
        ),
        None => format!(
            "Reclaimed {} unreferenced automation attempt pin(s) under {}; kept {} in flight, \
             {} live-run.",
            cleanup.released.len(),
            cleanup.namespace,
            cleanup.retained_active,
            cleanup.retained_live_run,
        ),
    };
    message.push_str(&format!(
        " Retained {} legacy shared pin(s) under refs/orbit/automation/ with no recorded owner \
         and {} pin namespace(s) owned by other Orbit roots or workspaces.",
        cleanup.retained_legacy, cleanup.foreign_owners,
    ));
    if !cleanup.kept.is_empty() {
        message.push_str(&format!(
            " Could not delete (moved or locked): {}.",
            cleanup.kept.join(", ")
        ));
    }
    if !cleanup.unrecognized.is_empty() {
        message.push_str(&format!(
            " Left unrecognized refs untouched: {}.",
            cleanup.unrecognized.join(", ")
        ));
    }
    message
}

fn human_detail(row: &WorkspaceDoctorResult) -> String {
    let mut detail = row.remediation.as_ref().map_or_else(
        || row.message.clone(),
        |remediation| format!("{}\nAction: {remediation}", row.message),
    );
    if row.duration_ms > 1000 {
        detail.push_str(&format!(" ({:.2} s)", row.duration_ms as f64 / 1000.0));
    }
    detail
}
