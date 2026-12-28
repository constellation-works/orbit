use serde::Deserialize;
#[cfg(all(debug_assertions, any(test, feature = "test-support")))]
#[cfg(all(debug_assertions, any(test, feature = "test-support")))]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};

use super::*;
use crate::app::run::get_job_run_backend;
use crate::app::run::get_job_run_state_backend;
use crate::app::run::read_run_state;
use crate::app::run::reconcile_stale_job_runs;
use crate::app::run::record_pipeline_audit;
use crate::app::run::show::collect_delivery_holds;
use crate::runtime::Run;
use crate::runtime::Stored;

const PIPELINE_WAIT_DEFAULT_TIMEOUT_SECONDS: u64 = 3600;

const PIPELINE_WAIT_MAX_TIMEOUT_SECONDS: u64 = 86400;

const PIPELINE_WAIT_DEFAULT_POLL_SECONDS: u64 = 5;

pub(super) const PIPELINE_WAIT_MIN_POLL_SECONDS: u64 = 1;

/// Worker processes this process's startup observers have reaped [ORB-16033].
///
/// A worker exits only after it has written its run's outcome, and the
/// observer counts it only after reaping it and settling a run the exit left
/// non-terminal (a cancelled run is the canceller's to settle, so its waits
/// keep polling). The CLI or tool call that submitted a run owns that observer,
/// so its wait sleeps here instead of on a bare timer and rereads durable
/// state as soon as the worker is gone. A cancelled run with a local observer
/// remains pending until the observer finishes or the wait deadline expires.
/// A count change certifies nothing: the
/// wait only rereads, and any exit wakes every wait in the process. A wait
/// whose worker another process launched gets no wake and keeps its poll.
static WORKER_EXITS: (Mutex<u64>, Condvar) = (Mutex::new(0), Condvar::new());

// Only observers owned by this process can be lost when its waiter exits.
// Entries live until the observer has finished its post-reap audit work.
static LOCAL_WORKER_OBSERVERS: Mutex<Vec<(PathBuf, String)>> = Mutex::new(Vec::new());

#[cfg(feature = "test-support")]
static OBSERVED_WORKER_EXITS: Mutex<Vec<(PathBuf, String, u32)>> = Mutex::new(Vec::new());

#[cfg(feature = "test-support")]
static SPAWNED_WORKERS: Mutex<Vec<(PathBuf, String, u32)>> = Mutex::new(Vec::new());

pub(super) struct LocalWorkerObserver {
    workspace: PathBuf,
    run_id: String,
}

impl LocalWorkerObserver {
    pub(super) fn register(workspace: &Path, run_id: &str) -> Self {
        let observer = Self {
            workspace: workspace.to_path_buf(),
            run_id: run_id.to_string(),
        };
        LOCAL_WORKER_OBSERVERS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((observer.workspace.clone(), observer.run_id.clone()));
        observer
    }
}

impl Drop for LocalWorkerObserver {
    fn drop(&mut self) {
        let mut observers = LOCAL_WORKER_OBSERVERS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(index) = observers
            .iter()
            .position(|(workspace, run_id)| *workspace == self.workspace && *run_id == self.run_id)
        {
            observers.swap_remove(index);
        }
        drop(observers);
        announce_worker_exit();
    }
}

pub(crate) trait PipelineWaitClock {
    fn elapsed(&self) -> Duration;
    /// Sleep for up to `duration`, ending early once this process reaps a
    /// worker after the `exits_seen` count of `worker_exits_seen`.
    fn sleep(&self, duration: Duration, exits_seen: u64);
}

struct SystemPipelineWaitClock {
    started_at: Instant,
    /// Milliseconds the virtual clock has advanced. Absent unless
    /// `ORBIT_TEST_PIPELINE_WAIT_VIRTUAL` is `1` in a debug build with the
    /// `test-support` feature or in a unit-test binary.
    #[cfg(all(debug_assertions, any(test, feature = "test-support")))]
    virtual_millis: Option<AtomicU64>,
}

impl PipelineWaitClock for SystemPipelineWaitClock {
    fn elapsed(&self) -> Duration {
        #[cfg(all(debug_assertions, any(test, feature = "test-support")))]
        if let Some(virtual_millis) = &self.virtual_millis {
            return Duration::from_millis(virtual_millis.load(Ordering::Relaxed));
        }
        self.started_at.elapsed()
    }

    fn sleep(&self, duration: Duration, exits_seen: u64) {
        #[cfg(feature = "test-support")]
        if let Some(wait) = crate::runtime::pipeline_poll_wait_override() {
            wait(duration);
            return;
        }
        #[cfg(all(debug_assertions, any(test, feature = "test-support")))]
        if let Some(virtual_millis) = &self.virtual_millis {
            let added = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
            virtual_millis.fetch_add(added, Ordering::Relaxed);
            return;
        }
        sleep_until_worker_exit(exits_seen, duration);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineWaitResult {
    pub results: Vec<PipelineWaitEntry>,
}

impl From<PipelineWaitReadout> for PipelineWaitResult {
    fn from(readout: PipelineWaitReadout) -> Self {
        Self {
            results: readout
                .results
                .into_iter()
                .map(|readout| readout.entry)
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineWaitEntry {
    pub run_id: String,
    /// An entry written without a status reads as `unknown`.
    #[serde(default)]
    pub status: PipelineWaitStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pipeline: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delivery_holds: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delivery_hold_scan_errors: Vec<Value>,
}

/// A wait answer with the typed state its public [`PipelineWaitResult`]
/// reduces to display text. Internal to the runtime: the public wait JSON
/// keeps its shape.
#[derive(Debug, Clone)]
pub(crate) struct PipelineWaitReadout {
    pub(crate) results: Vec<PipelineWaitReadoutEntry>,
}

/// One run of a [`PipelineWaitReadout`].
#[derive(Debug, Clone)]
pub(crate) struct PipelineWaitReadoutEntry {
    pub(crate) entry: PipelineWaitEntry,
}

/// The status of one run in a pipeline wait answer.
///
/// Every [`JobRunState`], plus the wait's `timeout` projection onto a run its
/// deadline left active and the readings a waiting parent records itself:
/// `unknown` for an entry without a status and `unobserved` for a wait that
/// failed outright. Each variant serializes to its own spelling, so a parsed
/// answer reserializes unchanged. Any other text stays in [`Self::Other`] as
/// written: a persisted entry is never coerced into a known status.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum PipelineWaitStatus {
    Pending,
    Running,
    Success,
    /// Legacy spelling of [`Self::Success`], still read from synthetic skip
    /// results and older wait JSON [ORB-12255].
    Succeeded,
    Failed,
    Timeout,
    Skipped,
    Retrying,
    Cancelled,
    Interrupted,
    Held,
    #[default]
    Unknown,
    Unobserved,
    Other(String),
}

impl PipelineWaitStatus {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Success => "success",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Timeout => "timeout",
            Self::Skipped => "skipped",
            Self::Retrying => "retrying",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
            Self::Held => "held",
            Self::Unknown => "unknown",
            Self::Unobserved => "unobserved",
            Self::Other(status) => status,
        }
    }

    /// The run succeeded, in either spelling.
    pub fn is_success(&self) -> bool {
        matches!(self, Self::Success | Self::Succeeded)
    }

    /// A child that ended `held` awaiting named evidence or a forge. It is
    /// settled but neither a success nor a failure [ORB-14748].
    pub fn is_held(&self) -> bool {
        matches!(self, Self::Held)
    }

    /// The wait has a final answer for this run.
    pub fn is_settled(&self) -> bool {
        self.is_success()
            || self.is_held()
            || matches!(
                self,
                Self::Failed | Self::Timeout | Self::Cancelled | Self::Interrupted
            )
    }
}

impl From<&str> for PipelineWaitStatus {
    fn from(status: &str) -> Self {
        match status {
            "pending" => Self::Pending,
            "running" => Self::Running,
            "success" => Self::Success,
            "succeeded" => Self::Succeeded,
            "failed" => Self::Failed,
            "timeout" => Self::Timeout,
            "skipped" => Self::Skipped,
            "retrying" => Self::Retrying,
            "cancelled" => Self::Cancelled,
            "interrupted" => Self::Interrupted,
            "held" => Self::Held,
            "unknown" => Self::Unknown,
            "unobserved" => Self::Unobserved,
            other => Self::Other(other.to_string()),
        }
    }
}

impl From<JobRunState> for PipelineWaitStatus {
    fn from(state: JobRunState) -> Self {
        match state {
            JobRunState::Pending => Self::Pending,
            JobRunState::Running => Self::Running,
            JobRunState::Success => Self::Success,
            JobRunState::Failed => Self::Failed,
            JobRunState::Timeout => Self::Timeout,
            JobRunState::Skipped => Self::Skipped,
            JobRunState::Retrying => Self::Retrying,
            JobRunState::Cancelled => Self::Cancelled,
            JobRunState::Interrupted => Self::Interrupted,
            JobRunState::Held => Self::Held,
        }
    }
}

impl std::fmt::Display for PipelineWaitStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for PipelineWaitStatus {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for PipelineWaitStatus {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let status = String::deserialize(deserializer)?;
        Ok(Self::from(status.as_str()))
    }
}

pub fn wait_pipeline_runs(
    rt: &Run,
    run_ids: &[String],
    timeout_seconds: u64,
    poll_interval_seconds: u64,
    actor: Option<&str>,
) -> Result<PipelineWaitResult, OrbitError> {
    wait_pipeline_runs_readout(
        rt,
        run_ids,
        timeout_seconds,
        poll_interval_seconds,
        actor,
        None,
    )
    .map(PipelineWaitResult::from)
}

/// [`wait_pipeline_runs`], returning the typed [`PipelineWaitReadout`]:
/// each entry carries its display [`PipelineWaitEntry`]. For a known
/// run, `error` is the optional stored-step diagnostic, formatted
/// from the latest failed step's error code and message when
/// available. For an absent run, the synthetic entry is failed with
/// `error` set to `unknown run`. `clock` replaces the system clock;
/// `None` uses it.
pub(crate) fn wait_pipeline_runs_readout(
    rt: &Run,
    run_ids: &[String],
    timeout_seconds: u64,
    poll_interval_seconds: u64,
    actor: Option<&str>,
    clock: Option<&dyn PipelineWaitClock>,
) -> Result<PipelineWaitReadout, OrbitError> {
    let system_clock;
    let clock = match clock {
        Some(clock) => clock,
        None => {
            system_clock =
                system_pipeline_wait_clock(rt.base().environment().virtual_pipeline_wait);
            &system_clock
        }
    };
    record_pipeline_wait_started(rt.stored(), actor, run_ids, timeout_seconds)?;

    let timeout = Duration::from_secs(timeout_seconds);
    let poll = Duration::from_secs(poll_interval_seconds.max(PIPELINE_WAIT_MIN_POLL_SECONDS));

    loop {
        let exits_seen = worker_exits_seen();
        if let Some(result) = check_pipeline_wait(rt, run_ids, false, actor)? {
            return Ok(result);
        }
        let elapsed = clock.elapsed();
        if elapsed >= timeout
            && let Some(result) = check_pipeline_wait(rt, run_ids, true, actor)?
        {
            return Ok(result);
        }
        clock.sleep(poll.min(timeout.saturating_sub(elapsed)), exits_seen);
    }
}

/// One status check of an in-process wait: a stale-run pass, then
/// [`settle_pipeline_wait`]. A wait run in a sandboxed caller has the host
/// make each check ([`wait_pipeline_runs_through_broker`]), including its own
/// local observers.
pub(crate) fn check_pipeline_wait(
    rt: &Run,
    run_ids: &[String],
    deadline_passed: bool,
    actor: Option<&str>,
) -> Result<Option<PipelineWaitReadout>, OrbitError> {
    // One stale-run pass per check; the cheap check then reads awaited states
    // without repeating per-run owner probes.
    reconcile_stale_job_runs(rt, None)?;
    settle_pipeline_wait(rt.stored(), run_ids, deadline_passed, actor)
}

/// Whether every awaited run and its local cancellation observer are settled. A
/// settled wait, or one whose deadline has passed, gets its answer and its
/// `pipeline.wait.finished` record; any other check answers `None` and
/// writes nothing.
pub(crate) fn settle_pipeline_wait(
    rt: &Stored,
    run_ids: &[String],
    deadline_passed: bool,
    actor: Option<&str>,
) -> Result<Option<PipelineWaitReadout>, OrbitError> {
    let settled = pipeline_wait_runs_settled(rt, run_ids)?;
    if !settled && !deadline_passed {
        return Ok(None);
    }
    let result = PipelineWaitReadout {
        results: collect_pipeline_wait_entries(rt, run_ids, !settled)?,
    };
    record_pipeline_wait_finished(rt, actor, &result)?;
    Ok(Some(result))
}

/// A wait whose every status check the run's broker makes on the host. Only
/// the sleeping loop runs here: this process writes nothing and decides
/// nothing from its own reading of the stores. A busy broker is retried at the
/// next poll; a broker that is gone ends the wait with its error, and so does
/// one still busy at the deadline.
#[cfg(unix)]
pub(crate) fn wait_pipeline_runs_through_broker(
    rt: &Run,
    socket: &Path,
    run_ids: &[String],
    timeout_seconds: u64,
    poll_interval_seconds: u64,
) -> Result<PipelineWaitResult, OrbitError> {
    use crate::runtime::plugin::broker::{PipelineWaitCheck, pipeline_wait_check};
    let clock = system_pipeline_wait_clock(rt.base().environment().virtual_pipeline_wait);
    let timeout = Duration::from_secs(timeout_seconds);
    let poll = Duration::from_secs(poll_interval_seconds.max(PIPELINE_WAIT_MIN_POLL_SECONDS));
    let cwd = std::env::current_dir()?;
    // The broker serves only the run's own workspace; naming this one lets it
    // refuse a wait opened anywhere else instead of answering for the run's.
    let workspace = rt.base().workspace_id()?;
    let mut first = true;
    loop {
        let exits_seen = worker_exits_seen();
        let elapsed = clock.elapsed();
        let deadline_passed = elapsed >= timeout;
        let input = json!({
            "run_ids": run_ids,
            "timeout_seconds": timeout_seconds,
            "first": first,
            "deadline_passed": deadline_passed,
        });
        let remaining = timeout.saturating_sub(elapsed);
        match pipeline_wait_check(socket, input, &cwd, &workspace, remaining)? {
            PipelineWaitCheck::Busy(error) if deadline_passed => return Err(error),
            PipelineWaitCheck::Busy(_) => {}
            PipelineWaitCheck::Answer(answer) => {
                first = false;
                if let Some(result) = brokered_wait_answer(answer)? {
                    return Ok(result);
                }
                if deadline_passed {
                    return Err(OrbitError::Execution(
                        "the run's broker answered a wait past its deadline as unsettled"
                            .to_string(),
                    ));
                }
            }
        }
        // The check itself took time: sleep only what is left of the poll
        // and of the wait, measured now.
        let checked = clock.elapsed();
        let poll_left = poll.saturating_sub(checked.saturating_sub(elapsed));
        clock.sleep(poll_left.min(timeout.saturating_sub(checked)), exits_seen);
    }
}

/// The host's answer to one status check: the wait's result once it settled.
#[cfg(unix)]
fn brokered_wait_answer(answer: Value) -> Result<Option<PipelineWaitResult>, OrbitError> {
    let malformed = |detail: &str| {
        OrbitError::Execution(format!(
            "the run's broker answered a wait status check without {detail}"
        ))
    };
    match answer.get("settled").and_then(Value::as_bool) {
        Some(false) => Ok(None),
        Some(true) => {
            let result = answer
                .get("result")
                .cloned()
                .ok_or_else(|| malformed("its result"))?;
            serde_json::from_value(result)
                .map(Some)
                .map_err(|_| malformed("a readable result"))
        }
        None => Err(malformed("`settled`")),
    }
}

pub fn normalize_pipeline_wait_timeout(raw: Option<u64>) -> Result<u64, OrbitError> {
    let timeout_seconds = raw.unwrap_or(PIPELINE_WAIT_DEFAULT_TIMEOUT_SECONDS);
    if timeout_seconds > PIPELINE_WAIT_MAX_TIMEOUT_SECONDS {
        return Err(OrbitError::InvalidInput(format!(
            "`timeout_seconds` must be <= {PIPELINE_WAIT_MAX_TIMEOUT_SECONDS}"
        )));
    }
    Ok(timeout_seconds)
}

pub fn normalize_pipeline_wait_poll_interval(raw: Option<u64>) -> u64 {
    raw.unwrap_or(PIPELINE_WAIT_DEFAULT_POLL_SECONDS)
        .max(PIPELINE_WAIT_MIN_POLL_SECONDS)
}

/// The cheap poll: whether every awaited run is settled and any local
/// observer of a cancelled run has finished. A missing run hydrates as `failed` in
/// [`collect_pipeline_wait_entries`], so it counts as settled.
/// The full entry list is built once by the caller, when this returns
/// true or the deadline passes.
pub(crate) fn pipeline_wait_runs_settled(
    rt: &Stored,
    run_ids: &[String],
) -> Result<bool, OrbitError> {
    for run_id in run_ids {
        let Some(state) = get_job_run_state_backend(rt, run_id)? else {
            continue;
        };
        if !PipelineWaitStatus::from(state).is_settled() {
            return Ok(false);
        }
        if state == JobRunState::Cancelled
            && local_worker_observer_pending(&rt.base().paths().repo_root, run_id)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn local_worker_observer_pending(workspace: &Path, run_id: &str) -> bool {
    LOCAL_WORKER_OBSERVERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|(root, run)| root == workspace && run == run_id)
}

fn collect_pipeline_wait_entries(
    rt: &Stored,
    run_ids: &[String],
    timeout_incomplete: bool,
) -> Result<Vec<PipelineWaitReadoutEntry>, OrbitError> {
    run_ids
        .iter()
        .map(|run_id| {
            let run = match get_job_run_backend(rt, run_id) {
                Ok(Some(run)) => run,
                Ok(None) => {
                    return Ok(PipelineWaitReadoutEntry {
                        entry: PipelineWaitEntry {
                            run_id: run_id.clone(),
                            status: PipelineWaitStatus::Failed,
                            finished_at: None,
                            duration_ms: None,
                            pipeline: None,
                            error: Some("unknown run".to_string()),
                            delivery_holds: Vec::new(),
                            delivery_hold_scan_errors: Vec::new(),
                        },
                    });
                }
                Err(error) => return Err(error),
            };

            // A caller deadline projects an active run as timeout without
            // changing its durable state. A durably timed-out run retains
            // its own terminal evidence even when the deadline has passed.
            let wait_incomplete = timeout_incomplete && !run.state.is_terminal();
            let status = if wait_incomplete {
                PipelineWaitStatus::Timeout
            } else {
                run.state.into()
            };
            let state = if wait_incomplete {
                None
            } else {
                read_run_state(rt, run_id)?
            };
            let (delivery_holds, delivery_hold_scan_errors) = if wait_incomplete {
                (Vec::new(), Vec::new())
            } else {
                collect_delivery_holds(rt, &run, state.as_ref())
            };
            let pipeline = state.map(|state| state.pipeline);
            let failed_step = matches!(
                run.state,
                JobRunState::Failed
                    | JobRunState::Timeout
                    | JobRunState::Cancelled
                    | JobRunState::Interrupted
            )
            .then(|| {
                run.steps
                    .iter()
                    .rev()
                    .find(|step| step.error_code.is_some() || step.error_message.is_some())
            })
            .flatten();
            let error = failed_step.and_then(|step| {
                match (step.error_code.clone(), step.error_message.clone()) {
                    (Some(code), Some(message)) => Some(format!("{code}: {message}")),
                    (Some(code), None) => Some(code),
                    (None, Some(message)) => Some(message),
                    (None, None) => None,
                }
            });
            Ok(PipelineWaitReadoutEntry {
                entry: PipelineWaitEntry {
                    run_id: run_id.clone(),
                    status,
                    finished_at: run.finished_at.map(|value| value.to_rfc3339()),
                    duration_ms: run.duration_ms,
                    pipeline,
                    error,
                    delivery_holds,
                    delivery_hold_scan_errors,
                },
            })
        })
        .collect()
}

/// The `pipeline.wait.started` record a wait writes once, before its first
/// status check.
pub(crate) fn record_pipeline_wait_started(
    rt: &Stored,
    actor: Option<&str>,
    run_ids: &[String],
    timeout_seconds: u64,
) -> Result<(), OrbitError> {
    record_pipeline_audit(
        rt,
        "pipeline.wait.started",
        None,
        actor,
        AuditEventStatus::Success,
        json!({
            "actor": actor,
            "run_ids": run_ids,
            "timeout_seconds": timeout_seconds,
        }),
        None,
    )
}

fn record_pipeline_wait_finished(
    rt: &Stored,
    actor: Option<&str>,
    result: &PipelineWaitReadout,
) -> Result<(), OrbitError> {
    let mut succeeded = 0usize;
    let mut failed = 0usize;
    let mut cancelled = 0usize;
    let mut timeout = 0usize;
    for readout in &result.results {
        match readout.entry.status {
            PipelineWaitStatus::Success | PipelineWaitStatus::Succeeded => succeeded += 1,
            PipelineWaitStatus::Failed => failed += 1,
            PipelineWaitStatus::Cancelled => cancelled += 1,
            PipelineWaitStatus::Timeout => timeout += 1,
            _ => {}
        }
    }

    record_pipeline_audit(
        rt,
        "pipeline.wait.finished",
        None,
        actor,
        AuditEventStatus::Success,
        json!({
            "actor": actor,
            "results_summary": {
                "succeeded": succeeded,
                "failed": failed,
                "cancelled": cancelled,
                "timeout": timeout,
            },
        }),
        None,
    )
}

fn system_pipeline_wait_clock(virtual_wait: bool) -> SystemPipelineWaitClock {
    #[cfg(not(all(debug_assertions, any(test, feature = "test-support"))))]
    let _ = virtual_wait;
    SystemPipelineWaitClock {
        started_at: Instant::now(),
        #[cfg(all(debug_assertions, any(test, feature = "test-support")))]
        virtual_millis: virtual_wait.then(|| AtomicU64::new(0)),
    }
}

/// The reaped-worker count. A wait reads it before each snapshot, so an exit
/// announced after that read, even before the sleep starts, cuts the sleep short.
pub(super) fn worker_exits_seen() -> u64 {
    *WORKER_EXITS
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Wake every wait in this process to reread durable run state.
pub(super) fn announce_worker_exit() {
    let (exits, changed) = &WORKER_EXITS;
    let mut count = exits.lock().unwrap_or_else(PoisonError::into_inner);
    *count = count.wrapping_add(1);
    drop(count);
    changed.notify_all();
}

/// Record that the startup observer for `run_id` finished all of its
/// post-reap work (test support only; production builds keep no record).
#[cfg(feature = "test-support")]
pub(super) fn record_worker_exit(workspace: &Path, run_id: &str, worker_pid: u32) {
    OBSERVED_WORKER_EXITS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push((workspace.to_path_buf(), run_id.to_string(), worker_pid));
}

/// Whether this workspace's startup observer for `run_id` and `worker_pid`
/// has finished all of its post-reap work in this process. Run IDs are
/// workspace-local, and two observers of the same run can own different
/// workers. Only recorded under `test-support`.
#[cfg(feature = "test-support")]
pub fn pipeline_worker_observer_completed(workspace: &Path, run_id: &str, worker_pid: u32) -> bool {
    OBSERVED_WORKER_EXITS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|(observed_workspace, observed_run, observed_pid)| {
            observed_workspace == workspace && observed_run == run_id && *observed_pid == worker_pid
        })
}

/// Record that a worker for `run_id` was launched and handed to its startup
/// observer (test support only). The parent publishes the record once the
/// observer owns the child. The child runs independently of that publication,
/// so its identity handshake may land before or after it; the record does not
/// wait for the handshake. The observer reaps the worker, so a fixture that
/// owns the launch can wait for its exit.
#[cfg(feature = "test-support")]
pub(super) fn record_worker_spawn(workspace: &Path, run_id: &str, worker_pid: u32) {
    SPAWNED_WORKERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push((workspace.to_path_buf(), run_id.to_string(), worker_pid));
}

/// Every `(run_id, worker_pid)` launched for this workspace in this process,
/// including launches whose worker has not yet identified itself. Only
/// recorded under `test-support`.
#[cfg(feature = "test-support")]
pub fn pipeline_workers_spawned(workspace: &Path) -> Vec<(String, u32)> {
    SPAWNED_WORKERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter(|(observed_workspace, _, _)| observed_workspace == workspace)
        .map(|(_, run, pid)| (run.clone(), *pid))
        .collect()
}

/// Sleep for up to `duration` while the count still equals `exits_seen`.
/// Spurious condvar wakeups resume the sleep; only a count change or the
/// timeout ends it, so a missed wake costs at most the poll interval.
pub(super) fn sleep_until_worker_exit(exits_seen: u64, duration: Duration) {
    let (exits, changed) = &WORKER_EXITS;
    let count = exits.lock().unwrap_or_else(PoisonError::into_inner);
    drop(
        changed
            .wait_timeout_while(count, duration, |count| *count == exits_seen)
            .unwrap_or_else(PoisonError::into_inner),
    );
}
