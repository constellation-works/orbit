//! The persisted worker-exit record format and its readers.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_store::Store;
use orbit_store::contract::AuditEventFilter;
use orbit_types::workflow::{JobRun, JobRunState, WORKER_PROVENANCE_SEPARATOR};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

use super::lifecycle;
use super::stop_evidence::stop_disposition;
use crate::app::run::WorkerScopeCgroup;

/// The audit row a supervisor writes when it reaps its worker.
pub(crate) const WORKER_EXIT_AUDIT: &str = "pipeline.worker.exited";

/// Kernel `comm` of the user or system manager. `systemctl stop` and an
/// operator shutdown deliver the signal through that process. A direct
/// `kill` or `systemctl` comm, and `systemd-oomd`, are not this sender.
const HOST_MANAGER_SENDER: &str = "systemd";

/// The audit row a supervisor writes when its worker claims the run; it
/// carries the worker's scope.
pub(crate) const WORKER_CLAIM_AUDIT: &str = "pipeline.worker.claimed";

/// Prefix of the line the worker's signal handler writes for a terminating
/// signal another process sent it.
pub(crate) const SIGNAL_SENDER_MARKER: &str = "orbit pipeline worker terminating signal:";

/// Maximum byte length of the sanitized sender cgroup written on one line.
#[cfg(any(target_os = "linux", all(unix, test)))]
pub(crate) const SENDER_CGROUP_MAX_BYTES: usize = 512;

/// Maximum byte length of the sender `comm` written on one line.
#[cfg(any(target_os = "linux", all(unix, test)))]
pub(crate) const SENDER_COMM_MAX_BYTES: usize = 64;

/// Reconciliation's clause for a worker nobody was seen reaping.
pub(crate) const NO_EXIT_OBSERVED: &str = "no supervisor observed or recorded its exit status";

/// One reaped worker exit, as its supervisor observed it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WorkerExit {
    pub(crate) worker_pid: u32,
    /// `ExitStatus` as the platform prints it.
    pub(crate) exit_status: String,
    #[serde(default)]
    pub(crate) exit_code: Option<i32>,
    #[serde(default)]
    pub(crate) signal: Option<i32>,
    #[serde(default)]
    pub(crate) signal_name: Option<String>,
    #[serde(default)]
    pub(crate) core_dumped: bool,
    #[serde(default)]
    pub(crate) scope: Option<ScopeEvidence>,
    /// Who sent the terminating `signal`, when the worker captured it.
    #[serde(default)]
    pub(crate) signal_sender: Option<SignalSender>,
    pub(crate) observed_at: DateTime<Utc>,
}

impl WorkerExit {
    /// Who sent a terminating signal, or that nobody is known to have:
    /// `None` for an exit no signal ended.
    pub(crate) fn sender_clause(&self) -> Option<String> {
        self.signal?;
        Some(match &self.signal_sender {
            Some(sender) => format!("sent by {}", sender.describe()),
            None => "sender unknown: the worker captured none".to_string(),
        })
    }

    /// The operator-facing account of this exit.
    pub(crate) fn describe(&self) -> String {
        let how = match (self.signal, self.exit_code) {
            (Some(signal), _) => format!(
                "killed by signal {signal} ({}){}, {}",
                self.signal_name.as_deref().unwrap_or("unknown"),
                if self.core_dumped {
                    ", core dumped"
                } else {
                    ""
                },
                self.sender_clause().unwrap_or_default(),
            ),
            (None, Some(code)) => format!("exited with code {code}"),
            (None, None) => format!("exited with {}", self.exit_status),
        };
        let mut text = format!(
            "its supervisor reaped pid {} at {}: {how}",
            self.worker_pid,
            self.observed_at.to_rfc3339(),
        );
        if let Some(scope) = &self.scope {
            text.push_str("; ");
            text.push_str(&scope.describe());
        }
        text
    }

    /// True when a terminating signal was sent by the host manager.
    ///
    /// `systemd` is the kernel comm of the user or system manager, including
    /// an operator shutdown, a service stop, and a scope stop. A missing or
    /// unreadable sender, any other command (including `orbit`), an exit no
    /// signal ended, and a recorded memory or task-limit breach are not
    /// host-manager stops.
    pub(crate) fn stopped_by_host_manager(&self) -> bool {
        if self.signal.is_none() {
            return false;
        }
        if self.scope.as_ref().is_some_and(ScopeEvidence::breached) {
            return false;
        }
        self.signal_sender
            .as_ref()
            .is_some_and(SignalSender::is_host_manager)
    }
}

/// The process another process's terminating signal came from, as the
/// worker's handler read it from the kernel's `siginfo`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SignalSender {
    pub(crate) pid: u32,
    pub(crate) uid: u32,
    /// `/proc/<pid>/comm` while the handler ran; `None` once it was gone.
    #[serde(default)]
    pub(crate) command: Option<String>,
    /// Unified (`0::`) entry of `/proc/<pid>/cgroup` while the handler ran;
    /// `None` when absent, unreadable, or recorded before this field existed.
    /// Diagnostic only: never feeds host-manager stop decisions.
    #[serde(default)]
    pub(crate) cgroup: Option<String>,
}

impl SignalSender {
    /// Parse one handler line after [`SIGNAL_SENDER_MARKER`]: the signal, the
    /// receiving worker's pid and the sender. `None` for a malformed line.
    ///
    /// Pre-change lines carry no `sender_cgroup=` field and parse with
    /// `cgroup: None`. New lines write a sanitized single-token
    /// `sender_cgroup=` before `sender_comm=`, so splitting at the first
    /// `sender_comm=` preserves spaces and literal field delimiters in the
    /// command while keeping the actual cgroup. When a crafted line carries
    /// unsanitized bytes inside `sender_cgroup=`, splitting from the right
    /// keeps fake delimiters out of the command and fixed numeric fields.
    pub(crate) fn parse_line(line: &str) -> Option<(i32, u32, Self)> {
        let (fields, command) = line.split_once(" sender_comm=").unwrap_or((line, ""));
        let (fields, cgroup, command) = match fields.split_once(" sender_cgroup=") {
            Some((head, cgroup)) if cgroup.bytes().all(is_sanitized_cgroup_byte) => {
                (head, Some(cgroup), command)
            }
            Some(_) => {
                // Crafted/unsanitized cgroup text may contain spaces or fake
                // delimiters; split from the last `sender_comm=` so the cgroup
                // stays contained instead of leaking into `command` or fields.
                let (fields, command) = line.rsplit_once(" sender_comm=").unwrap_or((line, ""));
                match fields.split_once(" sender_cgroup=") {
                    Some((head, cgroup)) => (head, Some(cgroup), command),
                    None => (fields, None, command),
                }
            }
            None => (fields, None, command),
        };
        let mut values = (None, None, None, None);
        for field in fields.split_whitespace() {
            match field.split_once('=') {
                Some(("signal", value)) => values.0 = value.parse::<i32>().ok(),
                Some(("worker_pid", value)) => values.1 = value.parse::<u32>().ok(),
                Some(("sender_pid", value)) => values.2 = value.parse().ok(),
                Some(("sender_uid", value)) => values.3 = value.parse().ok(),
                _ => {}
            }
        }
        let (Some(signal), Some(worker_pid), Some(pid), Some(uid)) = values else {
            return None;
        };
        Some((
            signal,
            worker_pid,
            Self {
                pid,
                uid,
                command: Some(command.trim())
                    .filter(|command| !command.is_empty())
                    .map(str::to_string),
                cgroup: cgroup.and_then(sanitize_cgroup),
            },
        ))
    }

    /// The sender the worker `worker_pid` wrote to its log, if its last such
    /// line names that worker and `signal`.
    pub(crate) fn from_worker_log(log_tail: &str, worker_pid: u32, signal: i32) -> Option<Self> {
        let line = log_tail
            .lines()
            .rev()
            .find_map(|line| line.trim().strip_prefix(SIGNAL_SENDER_MARKER))?;
        let (sent, receiver, sender) = Self::parse_line(line)?;
        (sent == signal && receiver == worker_pid).then_some(sender)
    }

    /// `pid <pid> (uid <uid>, command '<comm>'), cgroup '<path>'` (or `cgroup not recorded`).
    pub(crate) fn describe(&self) -> String {
        let cgroup = self.cgroup.as_deref().map_or_else(
            || "cgroup not recorded".to_string(),
            |cgroup| format!("cgroup '{cgroup}'"),
        );
        format!(
            "pid {} (uid {}, command {}), {cgroup}",
            self.pid,
            self.uid,
            self.command.as_deref().map_or_else(
                || "unreadable".to_string(),
                |command| format!("'{command}'")
            ),
        )
    }

    /// Whether the kernel's `comm` of the sender is the host manager's.
    pub(crate) fn is_host_manager(&self) -> bool {
        self.command.as_deref() == Some(HOST_MANAGER_SENDER)
    }
}

/// What a worker scope reported when it was read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ScopeEvidence {
    pub(crate) unit: String,
    #[serde(default)]
    pub(crate) unit_result: Option<String>,
    #[serde(default)]
    pub(crate) oom_kills: Option<u64>,
    #[serde(default)]
    pub(crate) tasks_refused: Option<u64>,
}

impl ScopeEvidence {
    /// Read `scope` now. The systemd unit result is asked only when
    /// `with_unit_result`: a supervisor reaping its worker would only see a
    /// unit that has not stopped yet.
    pub(crate) fn read(scope: &WorkerScopeCgroup, with_unit_result: bool) -> Self {
        let counters = scope.counters();
        Self {
            unit: scope.unit().to_string(),
            unit_result: with_unit_result.then(|| scope.unit_result()).flatten(),
            oom_kills: counters.and_then(|counters| counters.oom_kills),
            tasks_refused: counters.and_then(|counters| counters.tasks_refused),
        }
    }

    /// Whether the scope recorded a memory or task-limit breach.
    pub(crate) fn breached(&self) -> bool {
        self.oom_kills.is_some_and(|count| count > 0)
            || self.tasks_refused.is_some_and(|count| count > 0)
    }

    pub(crate) fn describe(&self) -> String {
        let mut facts = Vec::new();
        if let Some(result) = &self.unit_result {
            facts.push(format!("unit {result}"));
        }
        if let Some(count) = self.oom_kills {
            facts.push(format!("memory.events oom_kill={count}"));
        }
        if let Some(count) = self.tasks_refused {
            facts.push(format!("pids.events max={count}"));
        }
        if facts.is_empty() {
            return format!(
                "worker scope '{}' was already gone: no unit result or counters remain (see \
                 `journalctl --user -u {}`)",
                self.unit, self.unit
            );
        }
        format!("worker scope '{}': {}", self.unit, facts.join(", "))
    }
}

/// Whether `run`'s recorded exit is a host-manager stop.
///
/// A supervisor's exit row, when one exists, decides alone. Without one, the
/// worker's validated stop evidence ([`stop_disposition`]) decides. False when
/// the run is not running, it has no worker pid, the audit cannot be read, or
/// the evidence is missing or rejected. Callers that cannot prove the stop
/// keep the worker-terminated failure.
pub(crate) fn recorded_host_manager_stop(store: &Store, run: &JobRun, logs_dir: &Path) -> bool {
    let Some(pid) = run.pid else {
        return false;
    };
    if run.state != JobRunState::Running {
        return false;
    }
    match recorded_worker_exit(store, &run.run_id, pid) {
        Ok(Some(exit)) => exit.stopped_by_host_manager(),
        Ok(None) => stop_disposition(store, run, logs_dir).is_host_manager_stop(),
        Err(_) => false,
    }
}

/// The newest exit a supervisor recorded for `worker_pid` running `run_id`.
pub(crate) fn recorded_worker_exit(
    store: &Store,
    run_id: &str,
    worker_pid: u32,
) -> Result<Option<WorkerExit>, OrbitError> {
    Ok(audit_arguments(store, run_id, WORKER_EXIT_AUDIT)?
        .into_iter()
        .filter_map(|arguments| serde_json::from_value::<WorkerExit>(arguments).ok())
        .find(|exit| exit.worker_pid == worker_pid))
}

/// The scope recorded when `worker_pid` claimed `run_id`, if it ran in one.
pub(super) fn recorded_worker_scope(
    store: &Store,
    run_id: &str,
    worker_pid: u32,
) -> Result<Option<WorkerScopeCgroup>, OrbitError> {
    Ok(audit_arguments(store, run_id, WORKER_CLAIM_AUDIT)?
        .into_iter()
        .find(|arguments| {
            arguments.get("worker_pid").and_then(Value::as_u64) == Some(u64::from(worker_pid))
        })
        .and_then(|arguments| {
            let unit = arguments.get("scope_unit")?.as_str()?;
            let directory = arguments.get("scope_cgroup")?.as_str()?;
            WorkerScopeCgroup::from_recorded(unit, directory)
                .filter(|scope| scope.belongs_to_run(run_id))
        }))
}

/// Arguments of `run_id`'s `tool_name` audit rows, newest first.
fn audit_arguments(store: &Store, run_id: &str, tool_name: &str) -> Result<Vec<Value>, OrbitError> {
    Ok(store
        .read()?
        .audit_event()
        .list(&AuditEventFilter {
            tool_name: Some(tool_name.to_string()),
            job_run_id: Some(run_id.to_string()),
            limit: 20,
            ..AuditEventFilter::default()
        })?
        .into_iter()
        .filter_map(|row| serde_json::from_str(row.arguments_json.as_deref()?).ok())
        .collect())
}

/// The clause reconciliation appends when it interrupts `run` because its
/// recorded worker is gone: the exit its supervisor recorded, or that none
/// was observed and what the worker's scope still reports. `None` for a run
/// that never recorded a worker.
pub(crate) fn reconciled_worker_exit_clause(
    store: &Store,
    run: &JobRun,
    logs_dir: &Path,
) -> Option<String> {
    reconciled_worker_exit_clause_at_boot(store, run, logs_dir, current_boot_time())
}

#[cfg(all(target_os = "linux", test))]
thread_local! {
    static TEST_BOOT_TIME: std::cell::Cell<Option<chrono::DateTime<chrono::Utc>>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(all(target_os = "linux", test))]
pub(crate) fn set_test_boot_time(boot: chrono::DateTime<chrono::Utc>) {
    TEST_BOOT_TIME.set(Some(boot));
}

fn current_boot_time() -> Option<chrono::DateTime<chrono::Utc>> {
    #[cfg(all(target_os = "linux", test))]
    if let Some(boot) = TEST_BOOT_TIME.get() {
        return Some(boot);
    }
    #[cfg(target_os = "linux")]
    {
        let stat = std::fs::read_to_string("/proc/stat").ok()?;
        let seconds = stat
            .lines()
            .find_map(|line| line.strip_prefix("btime "))?
            .trim()
            .parse()
            .ok()?;
        chrono::DateTime::from_timestamp(seconds, 0)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

fn reconciled_worker_exit_clause_at_boot(
    store: &Store,
    run: &JobRun,
    logs_dir: &Path,
    boot_time: Option<chrono::DateTime<chrono::Utc>>,
) -> Option<String> {
    let pid = run.pid?;
    let provenance = lifecycle::worker_log_provenance(logs_dir, run);
    let recorded_exit = recorded_worker_exit(store, &run.run_id, pid);
    let recovered_from_log = !matches!(&recorded_exit, Ok(Some(_)));
    let clause = match recorded_exit {
        Ok(Some(exit)) => exit.describe(),
        Ok(None)
            if provenance
                .as_ref()
                .is_some_and(|record| record.reaped.is_some()) =>
        {
            format!(
                "supervisor exit audit unavailable; reaped status retained in worker log; {}",
                stop_disposition(store, run, logs_dir).describe()
            )
        }
        Err(_)
            if provenance
                .as_ref()
                .is_some_and(|record| record.reaped.is_some()) =>
        {
            "supervisor exit audit unavailable; reaped status retained in worker log".to_string()
        }
        Ok(None) => {
            let scope = match recorded_worker_scope(store, &run.run_id, pid) {
                Ok(Some(scope)) => ScopeEvidence::read(&scope, true).describe(),
                Ok(None) => "no worker scope evidence is available".to_string(),
                Err(error) => format!("worker scope evidence unreadable: {error}"),
            };
            format!(
                "{NO_EXIT_OBSERVED}; {scope}; {}",
                stop_disposition(store, run, logs_dir).describe()
            )
        }
        Err(error) => format!("{NO_EXIT_OBSERVED}: exit records unreadable: {error}"),
    };
    let clause = if provenance
        .as_ref()
        .is_some_and(|record| boot_time.is_some_and(|boot| record.entered_at < boot))
    {
        format!("{clause}; host rebooted after the worker started")
    } else {
        clause
    };
    Some(match provenance {
        Some(mut record) => {
            if recovered_from_log && let Some(exit) = record.reaped {
                record.description.push_str(&format!(
                    "; {} (recovered from worker log; exit audit unavailable)",
                    exit.describe()
                ));
            }
            format!(
                "worker exit: {clause}{WORKER_PROVENANCE_SEPARATOR}{}",
                record.description
            )
        }
        None => format!("worker exit: {clause}"),
    })
}

/// True for bytes allowed verbatim in a single sanitized cgroup token.
fn is_sanitized_cgroup_byte(byte: u8) -> bool {
    (0x21..0x7f).contains(&byte)
}

/// Trim surrounding whitespace and replace spaces and non-printable bytes so a
/// parsed cgroup stays one safe diagnostic token.
fn sanitize_cgroup(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(
        trimmed
            .bytes()
            .map(|byte| {
                if is_sanitized_cgroup_byte(byte) {
                    byte as char
                } else {
                    '_'
                }
            })
            .collect(),
    )
}
