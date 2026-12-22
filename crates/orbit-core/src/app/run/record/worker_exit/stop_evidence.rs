//! Host-manager stop evidence that survives a lost supervisor exit audit.
//!
//! When the host shuts down, the host manager signals the supervisor and its
//! worker together: nobody reaps the worker and no `pipeline.worker.exited`
//! row is written. The worker log still holds the handler's sender line, but
//! that log also carries provider output, so it stays diagnostic.
//!
//! So on Linux a worker also opens `<run_id>.worker-stop` at entry: a private
//! (`0600`) regular file, created without following a link and held through a
//! close-on-exec descriptor no step or provider inherits. Its first line binds
//! the file to the run id, the worker pid and that pid's start identity. Its
//! signal handler appends the same fixed-format sender line it writes to the
//! log. Reconciliation reads the file only when no exit row exists and treats
//! it as a host-manager stop only when every check passes: owner and mode, a
//! header naming this run, pid and start identity, well-formed lines, a
//! captured terminating signal for that pid sent by `systemd` (uid 0 or this
//! user), and no memory or task-limit breach in a still-readable scope.
//! Anything else, including an older run that never wrote the file, is an
//! explicit unknown disposition. The file never supplies an exit time: the
//! finish time stays detection time, labelled unobserved.

use orbit_common::OrbitError;
use orbit_common::process::identity::stable_tokens_match;
use orbit_store::Store;
use orbit_types::workflow::JobRun;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};

use super::record::recorded_worker_scope;
use super::{SIGNAL_SENDER_MARKER, ScopeEvidence, SignalSender};
use crate::app::run::pipeline_worker_file_name;

/// Prefix of the stop-evidence file's binding line.
pub(crate) const STOP_EVIDENCE_HEADER: &str = "orbit pipeline worker stop evidence: ";

/// A worker writes one header and at most a few signal lines.
pub(crate) const STOP_EVIDENCE_MAX_BYTES: u64 = 4096;

/// What binds a stop-evidence file to one worker of one run.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StopEvidenceHeader {
    pub(crate) run_id: String,
    pub(crate) worker_pid: u32,
    pub(crate) pid_start_time: Option<String>,
}

/// How a worker with no recorded exit stopped, as its stop evidence shows.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StopDisposition {
    /// Validated evidence of a terminating signal the host manager sent.
    HostManagerStop { signal: i32, sender: SignalSender },
    /// No evidence, or evidence that failed a check; the reason says which.
    Unknown(String),
}

impl StopDisposition {
    pub(crate) fn is_host_manager_stop(&self) -> bool {
        matches!(self, Self::HostManagerStop { .. })
    }

    /// The clause reconciliation appends to a worker-exit diagnostic.
    pub(crate) fn describe(&self) -> String {
        match self {
            Self::HostManagerStop { signal, sender } => format!(
                "stop evidence: host manager sent signal {signal}, sent by {} (exit time \
                 unobserved)",
                sender.describe()
            ),
            Self::Unknown(reason) => format!("stop disposition unknown: {reason}"),
        }
    }
}

/// Where `run_id`'s worker keeps its stop evidence.
pub(crate) fn stop_evidence_path(logs_dir: &Path, run_id: &str) -> Result<PathBuf, OrbitError> {
    Ok(logs_dir.join(pipeline_worker_file_name(run_id, ".worker-stop")?))
}

fn unknown(reason: impl Into<String>) -> StopDisposition {
    StopDisposition::Unknown(reason.into())
}

/// Validate `run`'s stop evidence. Every failure is [`StopDisposition::Unknown`].
pub(crate) fn stop_disposition(store: &Store, run: &JobRun, logs_dir: &Path) -> StopDisposition {
    let Some(pid) = run.pid else {
        return unknown("the run recorded no worker pid");
    };
    let Ok(path) = stop_evidence_path(logs_dir, &run.run_id) else {
        return unknown("the run id is not a safe file name");
    };
    let text = match read_private_evidence(&path) {
        Ok(Some(text)) => text,
        Ok(None) => return unknown("the worker recorded no stop evidence"),
        Err(reason) => return unknown(reason),
    };
    judge_stop_evidence(&text, run, || {
        recorded_worker_scope(store, &run.run_id, pid)
            .map(|scope| scope.map(|scope| ScopeEvidence::read(&scope, false)))
            .map_err(|error| error.to_string())
    })
}

/// Judge the text of `run`'s stop evidence. `scope` reads the worker scope's
/// counters now, if the scope was recorded; it is asked only for evidence
/// that passes every other check.
pub(crate) fn judge_stop_evidence(
    text: &str,
    run: &JobRun,
    scope: impl FnOnce() -> Result<Option<ScopeEvidence>, String>,
) -> StopDisposition {
    let Some(pid) = run.pid else {
        return unknown("the run recorded no worker pid");
    };
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    let header = lines
        .next()
        .and_then(|line| line.strip_prefix(STOP_EVIDENCE_HEADER))
        .and_then(|json| serde_json::from_str::<StopEvidenceHeader>(json).ok());
    let Some(header) = header else {
        return unknown("stop evidence is malformed");
    };
    if header.run_id != run.run_id {
        return unknown("stop evidence names another run");
    }
    if header.worker_pid != pid {
        return unknown("stop evidence names another worker pid");
    }
    match (
        run.pid_start_time.as_deref(),
        header.pid_start_time.as_deref(),
    ) {
        (Some(expected), Some(observed)) if stable_tokens_match(expected, observed) => {}
        _ => return unknown("stop evidence does not match the worker's start identity"),
    }
    let mut last = None;
    for line in lines {
        let parsed = line
            .trim()
            .strip_prefix(SIGNAL_SENDER_MARKER)
            .and_then(SignalSender::parse_line);
        match parsed {
            Some(entry) => last = Some(entry),
            None => return unknown("stop evidence is malformed"),
        }
    }
    let Some((signal, receiver, sender)) = last else {
        return unknown("the worker captured no terminating signal");
    };
    if receiver != pid {
        return unknown("stop evidence names a signal for another worker pid");
    }
    if !captured_signal(signal) {
        return unknown(format!(
            "signal {signal} is not a captured terminating signal"
        ));
    }
    if !sender.is_host_manager() || !trusted_sender_uid(sender.uid) {
        return unknown(format!(
            "signal {signal} was sent by {}, not the host manager",
            sender.describe()
        ));
    }
    match scope() {
        Ok(Some(scope)) if scope.breached() => {
            unknown("the worker scope recorded a memory or task-limit breach")
        }
        Ok(_) => StopDisposition::HostManagerStop { signal, sender },
        Err(error) => unknown(format!("worker scope evidence unreadable: {error}")),
    }
}

/// The file's text when it exists as a bounded private regular file this
/// user owns. `Ok(None)` when absent; `Err` names a failed check.
fn read_private_evidence(path: &Path) -> Result<Option<String>, String> {
    let file = match orbit_common::fs::io::open_read_only_no_follow(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("stop evidence is unreadable or not a regular file".into()),
    };
    let metadata = file
        .metadata()
        .map_err(|_| "stop evidence is unreadable".to_string())?;
    if !metadata.is_file() || metadata.len() > STOP_EVIDENCE_MAX_BYTES {
        return Err("stop evidence is not a bounded regular file".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid only reads this process's effective user id.
        let uid = unsafe { libc::geteuid() };
        if metadata.uid() != uid || metadata.mode() & 0o077 != 0 {
            return Err("stop evidence is not private to this user".into());
        }
    }
    let mut bytes = Vec::new();
    file.take(STOP_EVIDENCE_MAX_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|_| "stop evidence is unreadable".to_string())?;
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| "stop evidence is malformed".to_string())
}

/// The signals the worker's handler captures.
fn captured_signal(signal: i32) -> bool {
    #[cfg(unix)]
    {
        matches!(signal, libc::SIGTERM | libc::SIGINT | libc::SIGHUP)
    }
    #[cfg(not(unix))]
    {
        let _ = signal;
        false
    }
}

/// The system manager runs as root, a user manager as its user.
fn trusted_sender_uid(uid: u32) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: geteuid only reads this process's effective user id.
        uid == 0 || uid == unsafe { libc::geteuid() }
    }
    #[cfg(not(unix))]
    {
        let _ = uid;
        false
    }
}
