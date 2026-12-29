//! The `host_unhealthy` items the attention fan-out builds itself, for a
//! destination it could not read or one whose build differs from this host's:
//! such a destination cannot report on itself.

use orbit_common::governance::attention::cursor;
use orbit_common::governance::attention::host::host_unhealthy;
use orbit_types::tool::{
    ATTENTION_REASON_FULL_MAX_CHARS, ATTENTION_REASON_MAX_CHARS, AttentionHost, AttentionItem,
    AttentionKind, AttentionNext, AttentionSeverity, AttentionWorkspace,
};
use serde_json::{Value, json};

use super::attention_hop::{READ_REFUSED, TOOL_MISSING};
use super::probe::DestinationSnapshot;

fn severity(owns: bool) -> AttentionSeverity {
    if owns {
        AttentionSeverity::Critical
    } else {
        AttentionSeverity::High
    }
}

/// The item the aggregator builds for a destination it could not read: the
/// destination cannot report on itself. Work stands still only when it `owns`
/// an in-scope workspace; the transport's failure never says a sign-in would
/// mend it.
pub(super) fn unhealthy_item(
    host: &AttentionHost,
    cause: &str,
    message: &str,
    owns: bool,
) -> AttentionItem {
    let first_line = message.lines().next().unwrap_or_default();
    let mut also = vec![next_step(
        "Re-probe every registered host",
        "orbit host list".into(),
    )];
    if cause == TOOL_MISSING {
        also.push(next_step(
            "Update Orbit on this host to a build that serves orbit.attention, then restart its \
             long-lived processes",
            format!("orbit host show '{}'", host.name),
        ));
    }
    let failure = if cause == READ_REFUSED {
        "attention read refused"
    } else {
        "unreachable"
    };
    host_item(
        host,
        cause,
        format!("{} {failure}: {first_line}", host.name),
        json!({
            "cause": cause,
            "message": attention_line(message),
            "sign_in_needed": false,
            "work_stopped": owns,
        }),
        severity(owns),
        also,
    )
}

/// A reachable host whose binary or pull protocol differs from this one's,
/// as `orbit host list` reports skew. Work stands still when one of the two
/// `pulls` from the other and they do not report the same pull protocol.
pub(super) fn skew_item(
    host: &AttentionHost,
    snapshot: &DestinationSnapshot,
    local: Option<&crate::HostFacts>,
    owns: bool,
    pulls: bool,
) -> Option<AttentionItem> {
    let local = local?;
    if snapshot.machine_id == local.machine_id {
        return None;
    }
    let differs = |theirs: &Option<String>, ours: &Option<String>| {
        theirs.is_some() && ours.is_some() && theirs != ours
    };
    let mut fields = Vec::new();
    if differs(&snapshot.host.binary_version, &local.binary_version) {
        fields.push(format!(
            "binary_version {} (this host {})",
            snapshot.host.binary_version.as_deref().unwrap_or_default(),
            local.binary_version.as_deref().unwrap_or_default()
        ));
    }
    if differs(
        &snapshot.host.protocol_fingerprint,
        &local.protocol_fingerprint,
    ) {
        fields.push("protocol_fingerprint".to_string());
    }
    if fields.is_empty() {
        return None;
    }
    let same_protocol = snapshot.host.protocol_fingerprint.is_some()
        && snapshot.host.protocol_fingerprint == local.protocol_fingerprint;
    Some(host_item(
        host,
        "version_skew",
        format!("{} differs in {}", host.name, fields.join(" and ")),
        json!({
            "cause": "version_skew",
            "binary_version": snapshot.host.binary_version,
            "protocol_fingerprint": snapshot.host.protocol_fingerprint,
            "sign_in_needed": false,
            "work_stopped": pulls && !same_protocol,
        }),
        severity(owns),
        vec![next_step(
            "Deploy matching Orbit builds on both hosts and restart their long-lived processes",
            "orbit host list".into(),
        )],
    ))
}

fn host_item(
    host: &AttentionHost,
    cause: &str,
    reason: String,
    detail: Value,
    severity: AttentionSeverity,
    also: Vec<AttentionNext>,
) -> AttentionItem {
    let kind = AttentionKind::HostUnhealthy;
    let (reason, reason_full) = attention_line_parts(&reason);
    let mut item = AttentionItem {
        id: cursor::attention_item_id(kind, &host.machine_id, "", &json!(cause)),
        kind,
        awaits: host_unhealthy(&detail),
        severity,
        workspace: AttentionWorkspace::none(),
        host: host.clone(),
        refs: json!({}),
        task: None,
        since: None,
        age_seconds: None,
        expires_at: None,
        reason,
        reason_full,
        detail,
        next: AttentionNext {
            also,
            ..next_step(
                "Diagnose the host",
                format!("orbit host show '{}'", host.name),
            )
        },
        cause: None,
        answers: Vec::new(),
        fingerprint: String::new(),
    };
    item.fingerprint = cursor::attention_fingerprint(&item, json!({"cause": cause}));
    item
}

fn next_step(summary: &str, command: String) -> AttentionNext {
    AttentionNext {
        summary: summary.into(),
        tool: None,
        input: None,
        command,
        needs: Vec::new(),
        also: Vec::new(),
    }
}

fn truncate_line_chars(line: &str, max_chars: usize) -> String {
    if line.chars().count() <= max_chars {
        return line.to_string();
    }
    let mut cut = line
        .chars()
        .take(max_chars.saturating_sub(1))
        .collect::<String>();
    cut.push('…');
    cut
}

/// One line of at most [`ATTENTION_REASON_MAX_CHARS`] characters, ending in `…` when cut.
fn attention_line(source: &str) -> String {
    let line = source.lines().next().unwrap_or_default().trim();
    truncate_line_chars(line, ATTENTION_REASON_MAX_CHARS)
}

/// Short (`reason`) and optional bounded full (`reason_full`) forms of one line.
fn attention_line_parts(source: &str) -> (String, Option<String>) {
    let line = source.lines().next().unwrap_or_default().trim();
    if line.chars().count() <= ATTENTION_REASON_MAX_CHARS {
        (line.to_string(), None)
    } else {
        (
            truncate_line_chars(line, ATTENTION_REASON_MAX_CHARS),
            Some(truncate_line_chars(line, ATTENTION_REASON_FULL_MAX_CHARS)),
        )
    }
}
