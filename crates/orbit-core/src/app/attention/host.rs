//! Local `host_unhealthy`: the default `orbit doctor` workspace checks, less
//! the slow ones whose cost grows with the host's history.
//!
//! The doctor's workspace checks include the follower's latest pull drain, so
//! an owner refusing this host's `orbit.drain.probe` on protocol skew is one
//! of the failing rows. Registered hosts' reachability, version and protocol
//! are judged by the federated aggregator, which probes them on every call.

use orbit_common::OrbitError;
use orbit_common::governance::attention::cursor;
use orbit_types::tool::{
    AttentionHealthCheck, AttentionHost, AttentionItem, AttentionKind, AttentionNext,
    AttentionSeverity, AttentionWorkspace,
};
use serde_json::json;

use super::awaited_party::{check_stops_work, is_sign_in_check};
use super::source::{attention_reason_full, attention_reason_parts};
use crate::runtime::Run;

/// Checks kept in `detail.checks`; the fingerprint still covers every row.
const DETAIL_CHECK_CAP: usize = 32;

/// One item for `workspace` when a default doctor check fails or warns, or
/// `None` when every check passes or this runtime has no doctor source.
///
/// `catalog_runtime` lends the registry-backed catalog; `selected` is the
/// checkout the checks run against. Severity is `critical` when this host
/// owns the workspace and a check errors, else `high`: warnings alone never
/// rank critical.
pub(super) fn read_doctor_host_item(
    catalog_runtime: &Run,
    selected: &Run,
    workspace: &AttentionWorkspace,
    host: &AttentionHost,
    owner: bool,
) -> Result<Option<AttentionItem>, OrbitError> {
    let Some(catalog) = catalog_runtime.stored().workspace_catalog() else {
        return Ok(None);
    };
    let Some(checks) = catalog.attention_doctor_checks(selected.stored())? else {
        return Ok(None);
    };
    let mut failing = checks
        .into_iter()
        .filter(|check| check.status == "error" || check.status == "warning")
        .collect::<Vec<_>>();
    if failing.is_empty() {
        return Ok(None);
    }
    // Errors first, then report order.
    failing.sort_by_key(|check| check.status != "error");
    Ok(Some(doctor_item(failing, workspace, host, owner)))
}

fn doctor_item(
    failing: Vec<AttentionHealthCheck>,
    workspace: &AttentionWorkspace,
    host: &AttentionHost,
    owner: bool,
) -> AttentionItem {
    let kind = AttentionKind::HostUnhealthy;
    let first = &failing[0];
    let (reason, reason_full) =
        attention_reason_parts(&format!("{}: {}", first.check, first.message));
    let mut state = failing
        .iter()
        .map(|check| json!([check.check, check.status]))
        .collect::<Vec<_>>();
    state.sort_by_key(|entry| entry.to_string());
    let command = format!("orbit --workspace '{}' doctor", workspace.id);
    let next = AttentionNext {
        summary: first
            .remediation
            .as_deref()
            .map(attention_reason_full)
            .unwrap_or_else(|| "Run orbit doctor and fix the failing checks".into()),
        tool: None,
        input: None,
        command,
        needs: Vec::new(),
        also: vec![AttentionNext {
            summary: "Inspect this host's registered peers".into(),
            tool: None,
            input: None,
            command: "orbit host list".into(),
            needs: Vec::new(),
            also: Vec::new(),
        }],
    };
    let mut item = AttentionItem {
        id: cursor::attention_item_id(kind, &host.machine_id, &workspace.id, &json!("doctor")),
        kind,
        awaits: Default::default(),
        severity: doctor_severity(&failing, owner),
        workspace: workspace.clone(),
        host: host.clone(),
        refs: json!({}),
        task: None,
        since: None,
        age_seconds: None,
        expires_at: None,
        reason,
        reason_full,
        detail: json!({
            "cause": "doctor",
            "checks": failing.iter().take(DETAIL_CHECK_CAP).collect::<Vec<_>>(),
            "checks_truncated": failing.len() > DETAIL_CHECK_CAP,
            "sign_in_needed": failing.iter().any(|check| is_sign_in_check(&check.check)),
            "work_stopped": failing
                .iter()
                .any(|check| check_stops_work(&check.check, &check.status)),
        }),
        next,
        cause: None,
        answers: Vec::new(),
        fingerprint: String::new(),
    };
    item.fingerprint = cursor::attention_fingerprint(&item, json!(state));
    item
}

/// `critical` needs an owner whose doctor reports an error; a warning-only
/// result stays `high` so it does not outrank work-stopping items.
fn doctor_severity(failing: &[AttentionHealthCheck], owner: bool) -> AttentionSeverity {
    if owner && failing.iter().any(|check| check.status == "error") {
        AttentionSeverity::Critical
    } else {
        AttentionSeverity::High
    }
}

/// The `degraded` entry for a session that may not read host health.
pub(super) fn host_capability_degraded(
    host: &AttentionHost,
) -> orbit_types::tool::AttentionDegraded {
    orbit_types::tool::AttentionDegraded {
        awaits: Default::default(),
        scope: format!("host:{}", host.name),
        kind: AttentionKind::HostUnhealthy.as_str().into(),
        code: "capability".into(),
        message: "Host health requires the Operator capability".into(),
        subject: None,
    }
}
