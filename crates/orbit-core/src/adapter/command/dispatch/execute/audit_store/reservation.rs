//! The reservation a mutating call makes before it runs: its key, its target
//! and its refusal.

use orbit_common::OrbitError;
use orbit_common::security::redaction::redact_all;
use orbit_store::contract::{
    AUDIT_CALL_KEY_ORIGIN_CLAIM, AUDIT_RESERVATION_NO_TARGET, AuditCallKey, AuditCallScope,
    AuditReservationParams,
};
use orbit_types::tool::ToolSessionContext;
use serde_json::Value;
use std::sync::OnceLock;

use super::recorder::AuditRecorder;
use crate::redact_sensitive_env_text;

/// The input fields a reservation's target is read from: those that name
/// what a call acts on. Every other field (text, bodies, commands, paths,
/// tokens, values being set) is never read.
const TARGET_FIELDS: [&str; 40] = [
    "id",
    "task",
    "task_id",
    "task_ids",
    "source_task_id",
    "linked_task",
    "during_task",
    "run_id",
    "run_ids",
    "job_id",
    "job_run_id",
    "job_name",
    "claim_id",
    "request_id",
    "request_key",
    "reservation_id",
    "reconciliation_id",
    "handoff_id",
    "lineage_key",
    "reverses",
    "dedupe_key",
    "name",
    "definition",
    "key",
    "channel",
    "tool",
    "rule",
    "plugin",
    "arm",
    "number",
    "repo",
    "branch",
    "run",
    "job",
    "host",
    "machine_id",
    "session_id",
    "by_session",
    "to_workspace",
    "rehome_to",
];

/// The longest identifier a target keeps; a longer value is left out.
const TARGET_VALUE_MAX_BYTES: usize = 128;

/// The most identifiers a target keeps from one list field.
const TARGET_LIST_MAX: usize = 8;

/// The longest target stored.
const TARGET_MAX_BYTES: usize = 512;

/// The key a claimed worker gave a call delivered to this owner, bound to the
/// worker's claim: the run the claim binds and the owner workspace it acts in.
/// A key without a worker binding claims nothing.
pub(super) fn claimed_owner_call_key(
    name: &str,
    input: &Value,
    session: Option<&ToolSessionContext>,
) -> Option<AuditCallKey> {
    let session = session?;
    let binding = session.worker_invocation.as_ref()?;
    let key = session.call_key.clone()?;
    Some(AuditCallKey {
        scope: AuditCallScope {
            origin: AUDIT_CALL_KEY_ORIGIN_CLAIM.to_string(),
            run_id: binding.bound_run_id.clone(),
            workspace_id: binding.owner_workspace_id.clone(),
        },
        key,
        tool_name: name.to_string(),
        input_digest: orbit_common::protocol::canonical_call_digest(name, input),
    })
}

/// Reserve a mutating call's audit record, retrying once a lock that outlasts
/// one busy timeout, as completion does. A reservation that still fails
/// refuses the call before the tool runs.
pub(super) fn reserve_before_dispatch<R: AuditRecorder>(
    recorder: &mut R,
    name: &str,
    reservation: &AuditReservationParams,
    call_key: Option<&AuditCallKey>,
) -> Result<(), OrbitError> {
    let mut reserved = recorder.reserve(reservation, call_key);
    if reserved.as_ref().is_err_and(OrbitError::is_lock_busy) {
        tracing::warn!(
            tool = name,
            "audit reservation lost the audit-store lock; retrying with the busy timeout"
        );
        reserved = recorder.reserve(reservation, call_key);
    }
    // A key already claimed is the caller's own repeat, or another call
    // under its key: the reservation rolled back and the call does not run.
    // The call that claimed the key is the account of it.
    if let Err(err @ OrbitError::CallKeyClaimed { .. }) = reserved {
        tracing::warn!(
            tool = name,
            error = %err,
            "a call key was claimed again; the call did not run"
        );
        return Err(err);
    }
    if let Err(err) = reserved {
        let database = recorder.database_path().map_or_else(
            || "the audit database".to_string(),
            |path| format!("'{}'", path.display()),
        );
        return Err(reservation_refusal(name, &database, err));
    }
    tracing::debug!(
        tool = name,
        execution_id = %reservation.execution_id,
        "audit record reserved before the call runs"
    );
    Ok(())
}

/// The refusal of a call whose audit record could not be reserved in
/// `database`. Nothing ran. Whether the call can simply be retried follows
/// the store's typed cause: a busy or locked database can clear by itself; a
/// read-only or access-denied one must be made writable first, and keeps that
/// classification.
fn reservation_refusal(name: &str, database: &str, err: OrbitError) -> OrbitError {
    if err.is_readonly_or_access_failure() {
        return OrbitError::storage(
            orbit_common::StorageLayer::Store,
            true,
            format!(
                "tool '{name}' did not run: its audit record could not be reserved because \
                 {database} is not writable ({err}). Nothing was changed; make {database} \
                 writable before calling again."
            ),
        );
    }
    let advice = if err.is_lock_busy() {
        "the database stayed busy or locked, which passes by itself, so the call can be retried"
    } else {
        "check that database before calling again"
    };
    OrbitError::Store(format!(
        "tool '{name}' did not run: its audit record could not be reserved in {database} \
         ({err}). Nothing was changed; {advice}."
    ))
}

/// This process's start-identity token, read once: with the pid it tells
/// this process apart from a later one given the same pid.
pub(super) fn own_start_identity() -> Option<String> {
    static IDENTITY: OnceLock<Option<String>> = OnceLock::new();
    IDENTITY
        .get_or_init(|| {
            orbit_common::process::identity::process_start_identity_token(std::process::id())
        })
        .clone()
}

/// What a call is aimed at, for its audit reservation: the identifier fields
/// of its input as `field=value` pairs, or [`AUDIT_RESERVATION_NO_TARGET`].
/// A value is kept only when it is a short identifier the shared redaction
/// leaves unchanged; otherwise the field shows as `field=(omitted)`.
pub(super) fn reservation_target(input: &Value) -> String {
    let identifier = |value: &Value| -> Option<String> {
        let text = match value {
            Value::String(text) => text.trim().to_string(),
            Value::Number(number) => number.to_string(),
            _ => return None,
        };
        let shaped = !text.is_empty()
            && text.len() <= TARGET_VALUE_MAX_BYTES
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._:@#/-".contains(c));
        (shaped && redact_sensitive_env_text(&redact_all(&text)) == text).then_some(text)
    };
    let mut pairs = Vec::new();
    for field in TARGET_FIELDS {
        let Some(value) = input.get(field) else {
            continue;
        };
        let values = match value {
            Value::Array(items) => items
                .iter()
                .take(TARGET_LIST_MAX)
                .map(|item| identifier(item).unwrap_or_else(|| "(omitted)".to_string()))
                .chain(
                    (items.len() > TARGET_LIST_MAX)
                        .then(|| format!("+{} more", items.len() - TARGET_LIST_MAX)),
                )
                .collect::<Vec<_>>(),
            Value::Null => continue,
            value => vec![identifier(value).unwrap_or_else(|| "(omitted)".to_string())],
        };
        if !values.is_empty() {
            pairs.push(format!("{field}={}", values.join(",")));
        }
    }
    if pairs.is_empty() {
        return AUDIT_RESERVATION_NO_TARGET.to_string();
    }
    let mut target = String::new();
    for (index, pair) in pairs.iter().enumerate() {
        let separator = usize::from(!target.is_empty());
        let rest = format!(" +{} more", pairs.len() - index);
        if target.len() + separator + pair.len() + rest.len() > TARGET_MAX_BYTES {
            target.push_str(&rest[usize::from(target.is_empty())..]);
            break;
        }
        if separator == 1 {
            target.push(' ');
        }
        target.push_str(pair);
    }
    target
}
