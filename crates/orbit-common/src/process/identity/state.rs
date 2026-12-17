/// Where the observer stands relative to the PID namespace a token was
/// written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PidNamespaceScope {
    /// Observer and writer share a PID namespace: PIDs mean the same thing on
    /// both sides, so liveness probes are authoritative.
    Same,
    /// Observer is in a different PID namespace than the writer, or on a host
    /// without PID namespaces reading a token that records one. The recorded
    /// PID names a different process here, or none at all; no probe run from
    /// this side can say anything about the recorded process.
    Foreign,
    /// One side did not record a namespace (v1/legacy token, no token, or a
    /// Linux host that cannot report one). Probes are treated as
    /// authoritative, as they were before [ORB-10594].
    Unknown,
}

/// Outcome of a single process-start identity probe.
///
/// Readers must distinguish a *probe failure* (`Unavailable`) from a
/// *process-not-found* result (`NoProcess`): the former indicates we cannot
/// tell whether the PID is alive (unreadable kernel data, spawn error, etc.)
/// and must not be enough to terminalize a still-running worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// The probe succeeded and produced a non-empty versioned token.
    Token(String),
    /// The process record was absent (`ps` exited non-zero or returned an
    /// empty token on hosts using that fallback).
    NoProcess,
    /// Kernel data could not be read or parsed, or the fallback command
    /// failed to spawn. Identity cannot be probed; defer to other liveness
    /// signals.
    Unavailable,
}

/// Liveness of a PID recorded earlier in a run, judged against the identity
/// token captured when the PID was recorded [ORB-10496].
///
/// The distinction that matters to an operator is `Alive` vs `Exited`: a
/// long-running agent subprocess and a dead one otherwise look identical from
/// outside the process tree. `Unknown` means the host cannot answer (non-Unix),
/// and must never be read as "dead".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessLiveness {
    /// The PID exists and is not a zombie. A recorded identity token either
    /// matches or could not be checked. This conservative observation is not
    /// proof of identity and must not authorize signalling the process.
    Alive,
    /// The PID is gone, is an unreaped zombie, or is now held by a different
    /// process (recorded identity token no longer matches).
    Exited,
    /// Liveness cannot be probed on this platform.
    Unknown,
}

impl ProcessLiveness {
    /// Stable wire token for JSON/table surfaces.
    pub fn as_str(self) -> &'static str {
        match self {
            ProcessLiveness::Alive => "alive",
            ProcessLiveness::Exited => "exited",
            ProcessLiveness::Unknown => "unknown",
        }
    }
}

/// Kernel-level activity state for a PID or process group.
///
/// `Unknown` is deliberately distinct from `Exited`: callers which make a
/// safety decision must preserve the possibility that work is still running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KernelLiveness {
    /// The kernel evidence confirms the target is still present.
    Alive,
    /// The kernel evidence confirms the target is gone.
    Exited,
    /// The probe could not establish presence or exit. Preserve the possibility that the target is
    /// alive.
    Unknown,
}

#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::process) enum SignalPresence {
    Present,
    Missing,
    Unknown,
}
