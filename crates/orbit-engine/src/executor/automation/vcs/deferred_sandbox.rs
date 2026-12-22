//! The implementer's deferred-sandbox handoff, as the engine enforces it
//! [ORB-15287]: Bubblewrap deferrals on Linux, Seatbelt ones on macOS
//! [ORB-15409], and ps-denied ones on a macOS claimed leaf [ORB-15587].
//!
//! [`accept_implementer_deferral`] runs at the implement step boundary. The
//! implementer names only the validation summary its gate wrote; Orbit derives
//! the [`DeferredSandboxValidation`] from it, checks it against the gates this
//! host names ([`crate::HostEnvironment::validation_gates`]: on a claimed leaf, the
//! owner's gates its claim captured [ORB-15622]) and the step's pinned base,
//! and runs each deferring sandbox's probe in the implementer's lane itself
//! [ORB-15516]: one per kind the notices name, all of which must refuse
//! [ORB-15692]. Whether the step is claimed and the host's OS
//! ([`crate::RunSettings::host_os`]) decide which kinds it may defer. The derived
//! record replaces the handoff in the step's output, and an owner run keeps
//! it on the task as [`DEFERRED_SANDBOX_ARTIFACT`]: a resumed candidate skips
//! the implementer, so the obligation must outlive the run that created it.
//! A later implementation that deferred nothing clears it. Claimed validation
//! reads the current implementer output; claims do not carry the prior record.

use orbit_common::OrbitError;
use orbit_types::workflow::{
    CONTRACT_REFUSAL_MARKER, DEFERRED_SANDBOX_ARTIFACT, DeferredSandboxArtifact,
    DeferredSandboxValidation, deferral_handoff, is_claimed_run,
};
use serde_json::Value;
use std::io::Read;
use std::path::{Path, PathBuf};

use super::candidate::kept_deferral;
use super::review::deferral::Deferral;
use crate::context::{Dispatch, HostEnvironment, ReviewGate, RunLifecycle};

/// The checkout directory a handed-off gate summary must be in: the
/// implementer's scratch.
const SUMMARY_DIR: &str = ".orbit/tmp";

/// Larger than any summary a gate writes; a bigger file is not one.
const MAX_SUMMARY_BYTES: u64 = 1024 * 1024;

/// The lane the implementer ran in, where Orbit runs the deferral's probe.
pub(crate) struct ImplementerLane<'a> {
    /// The provider that ran the implementer; `None` for a deterministic one.
    pub(crate) provider: Option<&'a str>,
    /// The step's filesystem profile.
    pub(crate) fs_profile: Option<&'a str>,
}

/// Derive a successful implementer step's deferred sandbox validation from
/// the gate summary it names and, on an owner run, keep it on the task.
/// `Ok(Some)` is the derived record, which replaces the handoff in the step's
/// output; `Err` is the step's failure message.
pub(crate) fn accept_implementer_deferral<
    H: Dispatch + HostEnvironment + ReviewGate + RunLifecycle + ?Sized,
>(
    host: &H,
    run_id: &str,
    input: &Value,
    output: &Value,
    lane: &ImplementerLane<'_>,
) -> Result<Option<DeferredSandboxValidation>, String> {
    let deferral = Deferral {
        claimed: is_claimed_run(input),
        task_id: input.get("task_id").and_then(Value::as_str),
        pinned_base: input.get("base_sha").and_then(Value::as_str),
    };
    let record = derive(host, input, output, lane, &deferral).map_err(|reason| {
        format!(
            "{CONTRACT_REFUSAL_MARKER}: `deferred_sandbox_validation` \
             {reason}. Hand off only `{{\"summary\": \"<path>\"}}` for a passing \
             affected-test gate whose sole gap is deferral notices for sandboxes the agent \
             lane cannot nest: Bubblewrap `DEFERRED: agent lane sandbox cannot nest Bubblewrap:` \
             notices on Linux, which the Linux owner runs natively as host sandbox tests; \
             Seatbelt `SKIP: sandbox-exec cannot apply a profile:` notices on macOS; and \
             `DEFERRED: ps denied:` notices on a macOS claimed leaf. Otherwise fix the gate \
             or report the validation blocker."
        )
    })?;
    let Some(task_id) = deferral.replay_task(record.as_ref())? else {
        return Ok(record);
    };
    keep(host, run_id, task_id, record.clone()).map_err(|error| {
        format!(
            "could not keep {task_id}'s deferred sandbox validation for the native replay: \
             {error}"
        )
    })?;
    Ok(record)
}

/// The record the handoff's gate summary and Orbit's own probe derive, or
/// `None` when the implementer deferred nothing.
fn derive<H: Dispatch + HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
    output: &Value,
    lane: &ImplementerLane<'_>,
    deferral: &Deferral<'_>,
) -> Result<Option<DeferredSandboxValidation>, String> {
    let Some(handoff) = deferral_handoff(output)? else {
        return Ok(None);
    };
    let checkout = input
        .get("workspace_path")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .ok_or_else(|| {
            "cannot be derived: the step names no `workspace_path` to read the gate summary \
             from"
                .to_string()
        })?;
    let pending = read_summary(&checkout, &handoff.summary)
        .and_then(|summary| {
            deferral.probe(
                &handoff,
                &summary,
                host.run_settings().host_os,
                &host.validation_gates(),
            )
        })
        .map_err(|reason| {
            format!(
                "names the gate summary `{}`, which {reason}",
                handoff.summary
            )
        })?;
    let probes = pending
        .probes()
        .iter()
        .map(|probe| host.run_deferral_probe(probe, lane.provider, lane.fs_profile, &checkout))
        .collect();
    pending.complete(probes).map(Some)
}

/// The summary at checkout-relative `path`, which must resolve inside the
/// checkout's [`SUMMARY_DIR`].
fn read_summary(checkout: &Path, path: &str) -> Result<Vec<u8>, String> {
    let scratch = checkout
        .join(SUMMARY_DIR)
        .canonicalize()
        .map_err(|error| format!("cannot be read: the checkout has no `{SUMMARY_DIR}`: {error}"))?;
    let resolved = checkout
        .join(path)
        .canonicalize()
        .map_err(|error| format!("cannot be read: {error}"))?;
    if !resolved.starts_with(&scratch) || !resolved.is_file() {
        return Err(format!("is not a file in the checkout's `{SUMMARY_DIR}`"));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&resolved)
        .and_then(|file| file.take(MAX_SUMMARY_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|error| format!("cannot be read: {error}"))?;
    if bytes.len() as u64 > MAX_SUMMARY_BYTES {
        return Err(format!("is larger than {MAX_SUMMARY_BYTES} bytes"));
    }
    Ok(bytes)
}

/// Write the task's [`DEFERRED_SANDBOX_ARTIFACT`], or clear one an earlier
/// implementation left when this one deferred nothing.
fn keep<H: ReviewGate + RunLifecycle + ?Sized>(
    host: &H,
    run_id: &str,
    task_id: &str,
    deferred: Option<DeferredSandboxValidation>,
) -> Result<(), OrbitError> {
    if deferred.is_none() && kept_deferral(host, task_id)?.is_none() {
        return Ok(());
    }
    let content = serde_json::to_vec(&DeferredSandboxArtifact {
        schema_version: 1,
        run_id: run_id.to_string(),
        deferred,
    })
    .map_err(|error| {
        OrbitError::Execution(format!("encode {DEFERRED_SANDBOX_ARTIFACT}: {error}"))
    })?;
    host.attach_task_validation_log(task_id, run_id, DEFERRED_SANDBOX_ARTIFACT, content)
}
