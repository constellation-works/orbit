use serde_json::Value;
use std::collections::HashMap;
use std::path::{Component, Path};

use super::pattern::redact_all;
use crate::error::FrictionNotLocal;
use crate::fs::io::FileLockTimeout;
use crate::{
    ArtifactOrigin, DependencyNotDelivered, OrbitError, RecoverableVcsConflict, WorkspaceClaimHeld,
};

/// Scrub sensitive environment values and known secret patterns from JSON strings.
///
/// Object keys and non-string values retain their types, so provider results
/// remain usable as structured step output after redaction.
pub fn redact_all_json(value: Value) -> Value {
    redact_json_with(value, redact_all)
}

/// [`redact_all_json`] that also replaces `$HOME` / `$USERPROFILE` with `~`
/// in JSON string values while preserving credential-key masking.
///
/// Object keys and non-string values retain their types, so stored reports
/// remain usable as structured JSON after redaction.
pub fn redact_all_and_home_json(value: Value) -> Value {
    redact_json_with(value, redact_all_and_home)
}

/// Replace `$HOME` / `$USERPROFILE` with `~` in the given string. Prevents
/// user-identifiable paths from leaking into logs. Addresses CodeQL
/// `rust/cleartext-logging`.
pub fn redact_home_dir(text: &str) -> String {
    if let Some(home) = super::env::redaction_home() {
        redact_path_prefix(text, &home)
    } else {
        text.to_string()
    }
}

/// Replace `prefix` with `~` wherever it ends a path component.
///
/// A trailing separator on `prefix` is ignored. The match must not run on into
/// a longer name, so `/home/alice` leaves `/home/alice2` alone, while quotes,
/// brackets, `:`, whitespace and either path separator end it.
fn redact_path_prefix(text: &str, prefix: &str) -> String {
    let prefix = prefix.trim_end_matches(['/', '\\']);
    if prefix.is_empty() {
        return text.to_string();
    }
    let mut redacted = String::with_capacity(text.len());
    let mut remaining = text;

    while let Some(index) = remaining.find(prefix) {
        let (before_match, match_and_after) = remaining.split_at(index);
        let after_match = &match_and_after[prefix.len()..];

        redacted.push_str(before_match);
        if after_match.chars().next().is_none_or(ends_path_component) {
            redacted.push('~');
        } else {
            redacted.push_str(prefix);
        }
        remaining = after_match;
    }

    redacted.push_str(remaining);
    redacted
}

/// Whether `next` can follow a directory name without continuing it.
fn ends_path_component(next: char) -> bool {
    !(next.is_alphanumeric() || matches!(next, '_' | '-' | '.'))
}

/// Scrub an [`OrbitError`]'s string payloads with the full [`redact_all`]
/// pipeline (live env values **plus** the HTTP header / bearer / provider-key
/// patterns), not just live env values.
/// [ORB-00417] Apply at the error persistence/log boundary so an error message
/// embedding a `Bearer <token>` or `sk-*` key in a URL is never written out
/// un-redacted. Idempotent: `redact_all` placeholders never re-match the secret
/// patterns.
pub fn redact_all_error(error: OrbitError) -> OrbitError {
    redact_error_with(error, redact_all)
}

/// [`redact_all`] then [`redact_home_dir`]: the display form for text an
/// operator-facing surface may echo, free of secrets and the private `$HOME`.
pub fn redact_all_and_home(text: &str) -> String {
    redact_home_dir(&redact_all(text))
}

/// [`redact_all_error`] that also replaces the private `$HOME` with `~`,
/// keeping the error's variant.
pub fn redact_all_and_home_error(error: OrbitError) -> OrbitError {
    redact_error_with(error, redact_all_and_home)
}

/// Apply `redact` to every string payload of `error`, keeping its variant.
fn redact_error_with(error: OrbitError, redact: fn(&str) -> String) -> OrbitError {
    match error {
        OrbitError::PolicyDenied(m) => OrbitError::PolicyDenied(redact(&m)),
        OrbitError::GitObjectLinkEscape(m) => OrbitError::GitObjectLinkEscape(redact(&m)),
        OrbitError::CallbackWorkspaceOutsideSandbox(m) => {
            OrbitError::CallbackWorkspaceOutsideSandbox(redact(&m))
        }
        OrbitError::NoJobRuns => OrbitError::NoJobRuns,
        OrbitError::GitDeadlineExhausted => OrbitError::GitDeadlineExhausted,
        OrbitError::PrReaderStatusOnly => OrbitError::PrReaderStatusOnly,
        OrbitError::RequeueReasonRequired => OrbitError::RequeueReasonRequired,
        OrbitError::TaskDeliveryUnavailable(task_id) => {
            OrbitError::TaskDeliveryUnavailable(redact(&task_id))
        }
        OrbitError::NotFound { kind, id, guidance } => OrbitError::NotFound {
            kind,
            id: redact(&id),
            guidance: guidance.map(|guidance| redact(&guidance)),
        },
        OrbitError::CapabilityDenied(m) => OrbitError::CapabilityDenied(redact(&m)),
        // A decision's fields are capability labels and a governed operation,
        // never caller text, and the dashboard renders its 403 body from them.
        denial @ OrbitError::AuthorizationDenied(_) => denial,
        OrbitError::UnknownSelector(m) => OrbitError::UnknownSelector(redact(&m)),
        OrbitError::AmbiguousDestination(m) => OrbitError::AmbiguousDestination(redact(&m)),
        OrbitError::UnreachableDestination(m) => OrbitError::UnreachableDestination(redact(&m)),
        OrbitError::StaleRoute(m) => OrbitError::StaleRoute(redact(&m)),
        OrbitError::UnhealthyCheckout(m) => OrbitError::UnhealthyCheckout(redact(&m)),
        OrbitError::ToolNotOnThisHost(m) => OrbitError::ToolNotOnThisHost(redact(&m)),
        // A role token Orbit wrote, never caller text.
        refusal @ OrbitError::NotReplicaCheckout { .. } => refusal,
        OrbitError::PluginDisabledInWorkspace { plugin, workspace } => {
            OrbitError::PluginDisabledInWorkspace {
                plugin: redact(&plugin),
                workspace: redact(&workspace),
            }
        }
        OrbitError::PluginDisabledOnHost { plugin } => OrbitError::PluginDisabledOnHost {
            plugin: redact(&plugin),
        },
        OrbitError::CapabilityRefused(m) => OrbitError::CapabilityRefused(redact(&m)),
        OrbitError::ProtocolSkew(m) => OrbitError::ProtocolSkew(redact(&m)),
        OrbitError::HostRegistry { code, message } => OrbitError::HostRegistry {
            code,
            message: redact(&message),
        },
        OrbitError::PluginBuildConsentRequired(m) => {
            OrbitError::PluginBuildConsentRequired(redact(&m))
        }
        OrbitError::PluginBuildConsentUnavailable(m) => {
            OrbitError::PluginBuildConsentUnavailable(redact(&m))
        }
        OrbitError::PluginBuildFetchUnsupported(m) => {
            OrbitError::PluginBuildFetchUnsupported(redact(&m))
        }
        OrbitError::RemoteArtifactUnavailable {
            kind,
            id,
            artifact_origin,
        } => OrbitError::RemoteArtifactUnavailable {
            kind,
            id: redact(&id),
            artifact_origin: redact_artifact_origin(artifact_origin, redact),
        },
        OrbitError::ArtifactNotLocal {
            kind,
            id,
            artifact_origin,
        } => OrbitError::ArtifactNotLocal {
            kind,
            id: redact(&id),
            artifact_origin: redact_artifact_origin(artifact_origin, redact),
        },
        OrbitError::FrictionNotLocal(details) => {
            OrbitError::FrictionNotLocal(redact_friction_not_local(*details, redact))
        }
        OrbitError::HostConfiguration {
            host,
            path,
            message,
        } => OrbitError::HostConfiguration {
            host: redact(&host),
            path: redact(&path),
            message: redact(&message),
        },
        OrbitError::InvalidInput(m) => OrbitError::InvalidInput(redact(&m)),
        OrbitError::InspectionCrewUnavailable(m) => {
            OrbitError::InspectionCrewUnavailable(redact(&m))
        }
        OrbitError::ResidentCheckpointRefused(mut refusal) => {
            refusal.field = refusal.field.map(|field| redact(&field));
            refusal.message = redact(&refusal.message);
            OrbitError::ResidentCheckpointRefused(refusal)
        }
        OrbitError::UnknownWorkspaceSelector(mut unknown) => {
            unknown.selector = redact(&unknown.selector);
            if let Some(bound) = unknown.bound.as_mut() {
                bound.name = redact(&bound.name);
            }
            OrbitError::UnknownWorkspaceSelector(unknown)
        }
        OrbitError::DecisionRefused { code, message } => OrbitError::DecisionRefused {
            code,
            message: redact(&message),
        },
        OrbitError::NoticeRefused { code, message } => OrbitError::NoticeRefused {
            code,
            message: redact(&message),
        },
        OrbitError::TaskPilotRefused { code, message } => OrbitError::TaskPilotRefused {
            code,
            message: redact(&message),
        },
        OrbitError::RunBindingRefused { code, message } => OrbitError::RunBindingRefused {
            code,
            message: redact(&message),
        },
        OrbitError::CallKeyClaimed {
            reused,
            execution_id,
            message,
        } => OrbitError::CallKeyClaimed {
            reused,
            execution_id,
            message: redact(&message),
        },
        OrbitError::ClaimRefused { kind, message } => OrbitError::ClaimRefused {
            kind,
            message: redact(&message),
        },
        OrbitError::ForceOverridable(mut refusal) => {
            refusal.message = redact(&refusal.message);
            refusal.run_id = refusal.run_id.map(|id| redact(&id));
            refusal.run_state = refusal.run_state.map(|state| redact(&state));
            refusal.task_status = refusal.task_status.map(|status| redact(&status));
            OrbitError::ForceOverridable(refusal)
        }
        OrbitError::SensitiveInput { field, reason } => OrbitError::SensitiveInput {
            field: redact(&field),
            reason: redact(&reason),
        },
        OrbitError::InvalidInputDiagnostic {
            message,
            did_you_mean,
            unknown_config_key,
            unknown_crew,
        } => OrbitError::InvalidInputDiagnostic {
            unknown_config_key,
            unknown_crew: unknown_crew.map(|name| redact(&name)),
            message: redact(&message),
            did_you_mean: did_you_mean
                .into_iter()
                .map(|suggestion| redact(&suggestion))
                .collect(),
        },
        OrbitError::SkillValidation(m) => OrbitError::SkillValidation(redact(&m)),
        OrbitError::JobValidation(m) => OrbitError::JobValidation(redact(&m)),
        OrbitError::AgentProtocolViolation(m) => OrbitError::AgentProtocolViolation(redact(&m)),
        OrbitError::UnsupportedAgentProvider(m) => OrbitError::UnsupportedAgentProvider(redact(&m)),
        OrbitError::OwnerUnavailable(m) => OrbitError::OwnerUnavailable(redact(&m)),
        OrbitError::OwnerNegotiation(m) => OrbitError::OwnerNegotiation(redact(&m)),
        OrbitError::OutcomeUnknown {
            mcp_call_id,
            message,
        } => OrbitError::OutcomeUnknown {
            mcp_call_id: redact(&mcp_call_id),
            message: redact(&message),
        },
        OrbitError::RemoteTool {
            code,
            message,
            payload,
        } => OrbitError::RemoteTool {
            code: redact(code.as_str()).into(),
            message: redact(&message),
            payload: redact_json_with(payload, redact),
        },
        OrbitError::DeliveryRefused {
            cause,
            refusal,
            message,
        } => OrbitError::DeliveryRefused {
            cause,
            refusal,
            message: redact(&message),
        },
        OrbitError::Execution(m) => OrbitError::Execution(redact(&m)),
        OrbitError::WorktreeMetadataUnavailable(m) => {
            OrbitError::WorktreeMetadataUnavailable(redact(&m))
        }
        OrbitError::ProviderModelAccessHold(m) => OrbitError::ProviderModelAccessHold(redact(&m)),
        OrbitError::FootprintUnavailable(m) => OrbitError::FootprintUnavailable(redact(&m)),
        OrbitError::SourceInspectionFetchTimeout(m) => {
            OrbitError::SourceInspectionFetchTimeout(redact(&m))
        }
        OrbitError::UpgradeAdmissionRefused(mut refusal) => {
            refusal.message = redact(&refusal.message);
            OrbitError::UpgradeAdmissionRefused(refusal)
        }
        OrbitError::WorkflowEvidenceUnavailable(mut evidence) => {
            evidence.reason = redact(&evidence.reason);
            OrbitError::WorkflowEvidenceUnavailable(evidence)
        }
        OrbitError::CandidateAbsorbed(mut candidate) => {
            candidate.head = redact(&candidate.head);
            candidate.base_sha = redact(&candidate.base_sha);
            candidate.base_ref = redact(&candidate.base_ref);
            candidate.covering_commit = redact(&candidate.covering_commit);
            OrbitError::CandidateAbsorbed(candidate)
        }
        OrbitError::PrivateVcs(mut failure) => {
            failure.operation = redact(&failure.operation);
            failure.message = redact(&failure.message);
            OrbitError::PrivateVcs(failure)
        }
        OrbitError::ForgeUnavailable(mut failure) => {
            failure.hold.target_ref = redact(&failure.hold.target_ref);
            failure.hold.head_sha = redact(&failure.hold.head_sha);
            failure.hold.diagnostic = redact(&failure.hold.diagnostic);
            failure.hold.step_id = redact(&failure.hold.step_id);
            failure.message = redact(&failure.message);
            OrbitError::ForgeUnavailable(failure)
        }
        OrbitError::ExecutionTimeout {
            timeout_ms,
            message,
        } => OrbitError::ExecutionTimeout {
            timeout_ms,
            message: redact(&message),
        },
        OrbitError::ProcessTimeout { timeout_ms, detail } => OrbitError::ProcessTimeout {
            timeout_ms,
            detail: redact(&detail),
        },
        OrbitError::WorkerContainmentUnavailable { reason } => {
            OrbitError::WorkerContainmentUnavailable {
                reason: redact(&reason),
            }
        }
        OrbitError::RecoverableVcsConflict(conflict) => {
            OrbitError::RecoverableVcsConflict(redact_recoverable_vcs_conflict(*conflict, redact))
        }
        OrbitError::RunCancellationIncomplete {
            pid,
            pgid,
            term_sent,
            kill_sent,
            leader_alive,
            group_alive,
        } => OrbitError::RunCancellationIncomplete {
            pid,
            pgid,
            term_sent,
            kill_sent,
            leader_alive,
            group_alive,
        },
        OrbitError::RunProviderTeardownUnconfirmed { pid, reason } => {
            OrbitError::RunProviderTeardownUnconfirmed {
                pid,
                reason: redact(&reason),
            }
        }
        OrbitError::TaskBundleCorrupt {
            task_id,
            path,
            reason,
            payload_fault,
        } => OrbitError::TaskBundleCorrupt {
            task_id: redact(&task_id),
            path: redact(&path),
            reason: redact(&reason),
            payload_fault,
        },
        OrbitError::PreAdmissionSetupFailed(mut failure) => {
            failure.error = redact_error_with(failure.error, redact);
            failure.unreadable_task_id = failure.unreadable_task_id.as_deref().map(redact);
            OrbitError::PreAdmissionSetupFailed(failure)
        }
        OrbitError::FileLockTimeout(timeout) => {
            OrbitError::FileLockTimeout(redact_file_lock_timeout(*timeout, redact))
        }
        OrbitError::Store(m) => OrbitError::Store(redact(&m)),
        OrbitError::ArtifactPayloadAcknowledgedLost(m) => {
            OrbitError::ArtifactPayloadAcknowledgedLost(redact(&m))
        }
        OrbitError::StoreWritableOpenOwed(m) => OrbitError::StoreWritableOpenOwed(redact(&m)),
        OrbitError::SqliteContention(contention) => {
            OrbitError::SqliteContention(redact_sqlite_contention(*contention, redact))
        }
        OrbitError::SystemIdentityTagDropped { tag } => {
            OrbitError::SystemIdentityTagDropped { tag: redact(&tag) }
        }
        OrbitError::DependencyNotDelivered(diagnostic) => {
            OrbitError::DependencyNotDelivered(redact_dependency_not_delivered(*diagnostic, redact))
        }
        OrbitError::ShipRunInFlight { task_id, run_id } => OrbitError::ShipRunInFlight {
            task_id: redact(&task_id),
            run_id: redact(&run_id),
        },
        OrbitError::PrForgeRemoteMissing { remotes } => OrbitError::PrForgeRemoteMissing {
            remotes: redact(&remotes),
        },
        OrbitError::TaskScheduled {
            task_id,
            not_before,
        } => OrbitError::TaskScheduled {
            task_id: redact(&task_id),
            not_before,
        },
        OrbitError::PullRequestMergeabilityUnknown { number } => {
            OrbitError::PullRequestMergeabilityUnknown { number }
        }
        OrbitError::TaskCompletionLiveRun { task_id, run_id } => {
            OrbitError::TaskCompletionLiveRun {
                task_id: redact(&task_id),
                run_id: redact(&run_id),
            }
        }
        OrbitError::TaskRevisionConflict { task_id } => OrbitError::TaskRevisionConflict {
            task_id: redact(&task_id),
        },
        OrbitError::DesktopWriteAccepted { task_id, reason } => OrbitError::DesktopWriteAccepted {
            task_id: redact(&task_id),
            reason: redact(&reason),
        },
        OrbitError::ResumeRunInFlight {
            source_run_id,
            run_id,
        } => OrbitError::ResumeRunInFlight {
            source_run_id: redact(&source_run_id),
            run_id: redact(&run_id),
        },
        OrbitError::WorkspaceClaimHeld(claim) => {
            OrbitError::WorkspaceClaimHeld(redact_workspace_claim_held(*claim, redact))
        }
        OrbitError::TmpGcActiveRuns { run_ids } => OrbitError::TmpGcActiveRuns {
            run_ids: run_ids.iter().map(|id| redact(id)).collect(),
        },
        OrbitError::JobRunStateTransition(m) => OrbitError::JobRunStateTransition(redact(&m)),
        OrbitError::JobRunStartConflict(m) => OrbitError::JobRunStartConflict(redact(&m)),
        OrbitError::JobRunControlConflict(m) => OrbitError::JobRunControlConflict(redact(&m)),
        OrbitError::Io(m) => OrbitError::Io(redact(&m)),
        OrbitError::WorkspaceError(m) => OrbitError::WorkspaceError(redact(&m)),
        OrbitError::WorkspaceRebindHostStoreRequired { path } => {
            OrbitError::WorkspaceRebindHostStoreRequired {
                path: redact(&path.to_string_lossy()).into(),
            }
        }
        OrbitError::Migration(m) => OrbitError::Migration(redact(&m)),
        OrbitError::StorageAccessDenied { layer, message } => OrbitError::StorageAccessDenied {
            layer,
            message: redact(&message),
        },
        OrbitError::StorageLockBusy { layer, message } => OrbitError::StorageLockBusy {
            layer,
            message: redact(&message),
        },
        OrbitError::SourceRepairRunStateRefused { reason, message } => {
            OrbitError::SourceRepairRunStateRefused {
                reason,
                message: redact(&message),
            }
        }
        OrbitError::SourceRepairOperatorDecisionRefused { message } => {
            OrbitError::SourceRepairOperatorDecisionRefused {
                message: redact(&message),
            }
        }
        // A static code: its text is fixed and carries no caller input.
        refusal @ OrbitError::SourceRepairAuthorityRefused(_) => refusal,
    }
}

fn redact_file_lock_timeout(
    mut timeout: FileLockTimeout,
    redact: fn(&str) -> String,
) -> Box<FileLockTimeout> {
    timeout.lock_path = redact(&timeout.lock_path.to_string_lossy()).into();
    timeout.label = redact(&timeout.label);
    for holder in timeout.holder.iter_mut().chain(&mut timeout.shared_holders) {
        holder.acquired_at = redact(&holder.acquired_at);
        holder.label = redact(&holder.label);
    }
    Box::new(timeout)
}

fn redact_sqlite_contention(
    mut contention: crate::SqliteContention,
    redact: fn(&str) -> String,
) -> Box<crate::SqliteContention> {
    contention.path = redact(&contention.path);
    contention.phase = redact(&contention.phase);
    contention.detail = redact(&contention.detail);
    Box::new(contention)
}

fn redact_friction_not_local(
    details: FrictionNotLocal,
    redact: fn(&str) -> String,
) -> Box<FrictionNotLocal> {
    Box::new(FrictionNotLocal {
        friction_id: redact(&details.friction_id),
        task_id: redact(&details.task_id),
        workspace_id: redact(&details.workspace_id),
        found_in: details
            .found_in
            .into_iter()
            .map(|workspace_id| redact(&workspace_id))
            .collect(),
    })
}

fn redact_workspace_claim_held(
    claim: WorkspaceClaimHeld,
    redact: fn(&str) -> String,
) -> Box<WorkspaceClaimHeld> {
    Box::new(WorkspaceClaimHeld {
        operation: redact(&claim.operation),
        holder: redact(&claim.holder),
        claim_id: redact(&claim.claim_id),
        expires_at: redact(&claim.expires_at),
    })
}

fn redact_dependency_not_delivered(
    diagnostic: DependencyNotDelivered,
    redact: fn(&str) -> String,
) -> Box<DependencyNotDelivered> {
    Box::new(DependencyNotDelivered {
        task_id: redact(&diagnostic.task_id),
        dependency_id: redact(&diagnostic.dependency_id),
        base_ref: redact(&diagnostic.base_ref),
        base_sha: redact(&diagnostic.base_sha),
        detail: redact(&diagnostic.detail),
    })
}

fn redact_recoverable_vcs_conflict(
    conflict: RecoverableVcsConflict,
    redact: fn(&str) -> String,
) -> Box<RecoverableVcsConflict> {
    Box::new(RecoverableVcsConflict {
        operation: redact(&conflict.operation),
        original_base_sha: redact(&conflict.original_base_sha),
        target_base_sha: redact(&conflict.target_base_sha),
        conflicting_paths: conflict
            .conflicting_paths
            .into_iter()
            .map(|path| redact(&path))
            .collect(),
        conflicting_files: conflict
            .conflicting_files
            .into_iter()
            .map(|file| crate::ConflictedFile {
                path: redact(&file.path),
                deterministically_resolvable: file.deterministically_resolvable,
            })
            .collect(),
        diagnostic: redact(&conflict.diagnostic),
    })
}

pub(super) fn redact_json_with(value: Value, redact: fn(&str) -> String) -> Value {
    redact_json_walk(value, redact, false, is_credential_json_key)
}

/// [`redact_json_with`] for a tool response, which returns the caller its own
/// credentials. The `claim_token` a workspace claim grants is handed back once
/// to the holder, who presents it on later calls, so the response keeps that
/// member. Audit rows, logs and every other walk still mask it through
/// [`is_credential_json_key`].
pub(super) fn redact_json_with_response_keys(value: Value, redact: fn(&str) -> String) -> Value {
    redact_json_walk(value, redact, false, is_response_credential_json_key)
}

/// [`is_credential_json_key`] minus the holder's own `claim_token`, for
/// [`redact_json_with_response_keys`] only.
fn is_response_credential_json_key(key: &str) -> bool {
    !key.eq_ignore_ascii_case("claim_token") && is_credential_json_key(key)
}

/// [`redact_all_json`] that also redacts object member names.
///
/// Property names are caller-controlled text, so a recognizable credential
/// used as a name survives [`redact_all_json`], which keeps keys verbatim so
/// stored documents stay readable. Use this for a record that keeps
/// untrusted objects whole. Names that redact to the same text are kept apart
/// with a numeric suffix so no member's value is dropped.
pub fn redact_all_json_with_keys(value: Value) -> Value {
    redact_json_walk(value, redact_all, true, is_credential_json_key)
}

fn redact_json_walk(
    value: Value,
    redact: fn(&str) -> String,
    redact_keys: bool,
    is_credential: fn(&str) -> bool,
) -> Value {
    match value {
        Value::String(raw) => Value::String(redact(&raw)),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| redact_json_walk(item, redact, redact_keys, is_credential))
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            let mut next_suffix = HashMap::new();
            for (key, value) in map {
                let redacted = if is_credential(&key) {
                    redact_credential_json_value(value, redact, redact_keys, is_credential)
                } else {
                    redact_json_walk(value, redact, redact_keys, is_credential)
                };
                let name = if redact_keys {
                    unique_member_name(&out, &mut next_suffix, redact(&key))
                } else {
                    key
                };
                out.insert(name, redacted);
            }
            Value::Object(out)
        }
        other => other,
    }
}

/// `name`, or `name` with a `#n` suffix when `taken` already holds it.
///
/// Tracks the next untaken suffix per redacted base name so colliding groups
/// advance without rescanning previously assigned suffixes while still
/// checking `taken` to preserve literal `#n` member names.
fn unique_member_name(
    taken: &serde_json::Map<String, Value>,
    next_suffix: &mut HashMap<String, usize>,
    name: String,
) -> String {
    if !taken.contains_key(&name) {
        return name;
    }
    let start = next_suffix.get(&name).copied().unwrap_or(2);
    for n in start.. {
        let candidate = format!("{name}#{n}");
        if !taken.contains_key(&candidate) {
            next_suffix.insert(name, n.saturating_add(1));
            return candidate;
        }
    }
    name
}

/// Mask the string value of a credential-labelled key.
///
/// The key-context patterns in `redact_all` need the key and value in one
/// string, so a bare leaf value (a `Basic …` token, a 20-char key) matches
/// nothing on its own. Masking by key keeps the placeholder the
/// whole-document pass would have produced. Those patterns match only a
/// string value, so an object under the key (a plugin secret record of
/// `value` and `version`) is redacted field by field as usual rather than
/// masked whole. Empty strings carry no secret and stay empty; non-string
/// scalars keep their type.
fn redact_credential_json_value(
    value: Value,
    redact: fn(&str) -> String,
    redact_keys: bool,
    is_credential: fn(&str) -> bool,
) -> Value {
    match value {
        Value::String(raw) => {
            if raw.is_empty() {
                Value::String(raw)
            } else {
                Value::String("[REDACTED_AUTH]".to_string())
            }
        }
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| redact_credential_json_value(item, redact, redact_keys, is_credential))
                .collect(),
        ),
        object @ Value::Object(_) => redact_json_walk(object, redact, redact_keys, is_credential),
        other => other,
    }
}

/// Whether a JSON object key labels its value as a credential, mirroring
/// the quoted key-context patterns in `compile_http_default`:
/// `authorization`, `x-api-key`, `x-orbit-press-token`, `claim_token`,
/// `cookie`, `set-cookie`, the `api[_-]?key` family (bare,
/// `*_api_key` / `*-api-key` prefixed and `*ApiKey` camel-case) and
/// `aws_secret_access_key`. Lookalikes the patterns deliberately spare
/// (`api_keyboard`, `serviceApiKeyboard`, `capiKey`) return false.
pub(crate) fn is_credential_json_key(key: &str) -> bool {
    if key.eq_ignore_ascii_case("authorization")
        || key.eq_ignore_ascii_case("x-api-key")
        || key.eq_ignore_ascii_case("x-orbit-press-token")
        || key.eq_ignore_ascii_case("claim_token")
        || key.eq_ignore_ascii_case("cookie")
        || key.eq_ignore_ascii_case("set-cookie")
    {
        return true;
    }
    let lower = key.to_ascii_lowercase();
    if lower
        .chars()
        .filter(|c| *c != '_' && *c != '-')
        .collect::<String>()
        == "awssecretaccesskey"
    {
        return true;
    }
    // Snake/kebab `api[_-]?key`, bare or behind a `_`/`-` separated prefix.
    if lower == "apikey" || lower == "api_key" || lower == "api-key" {
        return true;
    }
    for suffix in ["api_key", "api-key", "apikey"] {
        if let Some(prefix) = lower.strip_suffix(suffix)
            && (prefix.ends_with('_') || prefix.ends_with('-'))
        {
            return true;
        }
    }
    // Camel-case `*ApiKey` / `*APIKey`: the six-char suffix must start with
    // a capital `A`, so `capiKey` (lowercase `a`) stays readable.
    let chars: Vec<char> = key.chars().collect();
    if chars.len() > 6 {
        let suffix: String = chars[chars.len() - 6..].iter().collect();
        if suffix.eq_ignore_ascii_case("apikey") && suffix.starts_with('A') {
            return true;
        }
    }
    false
}

fn redact_artifact_origin(
    artifact_origin: ArtifactOrigin,
    redact: fn(&str) -> String,
) -> ArtifactOrigin {
    ArtifactOrigin {
        mode: artifact_origin.mode,
        worktree_root: credential_safe_location_with(&artifact_origin.worktree_root, redact),
        branch: artifact_origin
            .branch
            .map(|branch| credential_safe_location_with(&branch, redact)),
    }
}

/// Return a public-safe worktree or branch location. URI-shaped values are
/// rejected wholesale so allocation metadata can never expose a credentialed
/// transport target; ordinary filesystem paths retain their useful location
/// while the standard credential patterns are scrubbed.
pub fn credential_safe_location(raw: &str) -> String {
    credential_safe_location_with(raw, redact_all)
}

fn credential_safe_location_with(raw: &str, redact: fn(&str) -> String) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.contains("://") || lower.starts_with("bearer ") || lower.contains("authorization:") {
        "[REDACTED_LOCATION]".to_string()
    } else {
        redact(raw)
    }
}

pub(super) fn home_dir_string(env: &crate::Env) -> Option<&str> {
    env.home()
        .and_then(std::ffi::OsStr::to_str)
        .or_else(|| env.userprofile().and_then(std::ffi::OsStr::to_str))
        .filter(|home| {
            let path = Path::new(home);
            path.is_absolute()
                && path
                    .components()
                    .any(|component| matches!(component, Component::Normal(_)))
        })
}
