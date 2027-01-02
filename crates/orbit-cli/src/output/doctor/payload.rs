use orbit_core::app::doctor::{
    Outcome, Providers, ToolTelemetry, ToolTelemetryStatus, WorkspaceDoctorStatus, doctor_row_json,
};
use orbit_types::policy::DEFAULT_POLICY_NAME;
use serde_json::{Value, json};

use super::report::status_label;
use crate::output::common::payload::{Block, Payload};
use crate::output::common::table::{Column, Table};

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
