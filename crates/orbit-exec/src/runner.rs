//! Subprocess execution request (`ExecRequest`), environment/stdin modes, and `run_process` entry points; imports `process`, `sandbox`, `supervision`, `orbit-common`, and `orbit-types`.

use orbit_common::OrbitError;
use orbit_common::process::supervisor::{Outcome, SupervisedChild};
use orbit_common::security::redaction::is_sensitive_env_name;
use orbit_types::tool::ExecutionResult;
use std::io::PipeWriter;
#[cfg(unix)]
use std::os::fd::OwnedFd;
use std::process::{Child, ChildStdout};
use std::thread;
use std::time::Instant;

use crate::sandbox::Sandbox;
use crate::supervision::{ExecSupervision, supervise};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum StdinMode {
    #[default]
    Inherit,
    Null,
    Bytes(Vec<u8>),
}

#[derive(Clone, PartialEq, Eq, Default)]
pub enum EnvironmentMode {
    #[default]
    Inherit,
    ClearAndSet(Vec<(String, String)>),
}

impl std::fmt::Debug for EnvironmentMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Inherit => write!(f, "Inherit"),
            Self::ClearAndSet(pairs) => {
                let redacted: Vec<(&str, &str)> = pairs
                    .iter()
                    .map(|(k, v)| {
                        if is_sensitive_env_name(k) {
                            (k.as_str(), "[REDACTED]")
                        } else {
                            (k.as_str(), v.as_str())
                        }
                    })
                    .collect();
                f.debug_tuple("ClearAndSet").field(&redacted).finish()
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExecRequest {
    pub program: String,
    pub args: Vec<String>,
    pub current_dir: Option<String>,
    pub timeout_ms: Option<u64>,
    pub stdin_mode: StdinMode,
    pub environment_mode: EnvironmentMode,
    /// When `true`, tee redaction-aware child stdout/stderr to the terminal
    /// while preserving captured stdout for downstream parsing.
    pub debug: bool,
}

/// Outcome of supervising a process, including trusted stop metadata.
///
/// The deadline verdict is retained separately for callers that need it
/// alongside the complete process result.
#[derive(Debug, Clone)]
pub struct SupervisedOutcome {
    pub result: ExecutionResult,
    /// The wall-clock deadline elapsed and the supervisor terminated the
    /// child's process group.
    pub timed_out: bool,
    /// A capture stop, incoming signal, or child termination without an exit
    /// code observed by supervision, never inferred from child output.
    pub stop_cause: Option<crate::ProcessStopCause>,
}

/// Outcome of supervising a process with raw stdout bytes preserved,
/// including trusted stop metadata.
#[derive(Debug, Clone)]
pub struct SupervisedBytesOutcome {
    pub success: bool,
    pub timed_out: bool,
    pub stdout: Vec<u8>,
    pub stderr: String,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    /// A capture stop, incoming signal, or child termination without an exit
    /// code observed by supervision, never inferred from child output.
    pub stop_cause: Option<crate::ProcessStopCause>,
    /// Every stop observed by supervision, in supervisor order, never inferred
    /// from child output.
    pub stop_causes: Vec<crate::ProcessStopCause>,
}

/// Run a process after applying the supplied Orbit sandbox strategy.
///
/// The strategy can add validation or containment before spawning the child.
/// Passing [`NoSandbox`](crate::NoSandbox) applies no additional Orbit sandbox,
/// but does not disable or escape any sandbox already imposed on this process.
/// In particular, children inherit macOS Seatbelt restrictions and Linux
/// descendants inherit the Bubblewrap mount namespace of an outer provider
/// sandbox.
///
/// On Unix, termination signals are intercepted before spawning and forwarded
/// to the previous disposition after the child's process group is cleaned up.
pub fn run_process(
    env: &orbit_common::EnvSnapshot,
    req: &ExecRequest,
    sandbox: &dyn Sandbox,
) -> Result<ExecutionResult, OrbitError> {
    Ok(run_process_supervised(env, req, sandbox)?.result)
}

/// Run a process like [`run_process`], retaining the supervisor's structured
/// stop cause alongside the captured result. Use this when classifying an
/// inconclusive run: child output may contain any supervision diagnostic.
pub fn run_process_supervised(
    env: &orbit_common::EnvSnapshot,
    req: &ExecRequest,
    sandbox: &dyn Sandbox,
) -> Result<SupervisedOutcome, OrbitError> {
    run_supervised(env, req, sandbox, false)
}

/// Run a process like [`run_process_supervised`], keeping raw stdout bytes
/// up to `ORBIT_EXEC_OUTPUT_CAPTURE_LIMIT_BYTES` without lossy UTF-8 decoding.
pub fn run_process_supervised_bytes(
    env: &orbit_common::EnvSnapshot,
    req: &ExecRequest,
    sandbox: &dyn Sandbox,
) -> Result<SupervisedBytesOutcome, OrbitError> {
    let (outcome, started) = run_supervised_outcome(env, req, sandbox, false)?;
    Ok(supervised_bytes_outcome(outcome, started))
}

/// Run a probe: like [`run_process`], but a child the supervisor stops — at
/// `timeout_ms`, at the capture limit or on an intercepted signal — has its
/// process group killed at once rather than signalled and given the
/// termination grace period.
///
/// A probe only reports what it printed, so there is nothing for a grace
/// period to protect, and its caller's time bound must hold even when the
/// child ignores the termination signal (an interactive shell does until it
/// execs).
pub(crate) fn run_probe_process(
    env: &orbit_common::EnvSnapshot,
    req: &ExecRequest,
) -> Result<ExecutionResult, OrbitError> {
    struct ProbeSandbox;
    impl Sandbox for ProbeSandbox {
        fn validate(&self, _req: &ExecRequest) -> Result<(), OrbitError> {
            Ok(())
        }
        fn spawn(&self, req: &ExecRequest) -> Result<Child, OrbitError> {
            crate::process::spawn_probe(req)
        }
    }
    Ok(run_supervised(env, req, &ProbeSandbox, true)?.result)
}

/// Run a process like [`run_process`], but a child the supervisor stops (at
/// `timeout_ms`, at the capture limit or on an intercepted signal) has its
/// process group killed at once rather than signalled and given the
/// termination grace period.
///
/// For a budgeted read whose caller must return by its own deadline even when
/// the child ignores the termination signal. A child that may need the grace
/// period to clean up stays on [`run_process`].
pub fn run_process_kill_at_once(
    env: &orbit_common::EnvSnapshot,
    req: &ExecRequest,
    sandbox: &dyn Sandbox,
) -> Result<ExecutionResult, OrbitError> {
    Ok(run_supervised(env, req, sandbox, true)?.result)
}

fn run_supervised(
    env: &orbit_common::EnvSnapshot,
    req: &ExecRequest,
    sandbox: &dyn Sandbox,
    kill_at_once: bool,
) -> Result<SupervisedOutcome, OrbitError> {
    let (outcome, started) = run_supervised_outcome(env, req, sandbox, kill_at_once)?;
    Ok(supervised_outcome(outcome, started))
}

fn run_supervised_outcome(
    env: &orbit_common::EnvSnapshot,
    req: &ExecRequest,
    sandbox: &dyn Sandbox,
    kill_at_once: bool,
) -> Result<(Outcome, Instant), OrbitError> {
    sandbox.validate(req)?;

    let started = Instant::now();
    let child = SupervisedChild::spawn_guarded(|| sandbox.spawn(req))?;
    let outcome = supervise(
        env,
        child,
        ExecSupervision {
            timeout_ms: req.timeout_ms,
            debug: req.debug,
            stdin_payload: stdin_payload(req),
            stdout_relay: None,
            cancelled: None,
            kill_at_once,
        },
    )?;

    Ok((outcome, started))
}

fn stdin_payload(req: &ExecRequest) -> Option<Vec<u8>> {
    match &req.stdin_mode {
        StdinMode::Bytes(bytes) => Some(bytes.clone()),
        StdinMode::Inherit | StdinMode::Null => None,
    }
}

/// Supervise a child that the caller already spawned.
///
/// [`run_process`] is the entry point when Orbit creates the child itself.
/// Callers that must build the child through a sandbox wrapper — the
/// `spawn_under_linux_bwrap` / `spawn_under_macos_sandbox` helpers in this
/// crate — hand the spawned child here so output draining, the wall-clock
/// deadline, signal-driven cancellation, and process-group cleanup stay
/// byte-identical to the unsandboxed path instead of being reimplemented per
/// call site.
///
/// `stdin_payload` is written to the child's stdin pipe and then closed.
/// Passing `Some(Vec::new())` closes stdin immediately, which is what a
/// non-interactive step wants: a piped-but-never-closed stdin leaves a reader
/// blocked until the deadline.
///
/// If pipe or signal-handler setup, or the supervised wait, fails, supervision
/// kills the child's process group and reaps the child before returning the error.
/// The caller owns the interval before this function receives the child;
/// [`run_process`] and [`spawn_supervised_cancellable`] also protect their own spawn
/// operation from termination signals; prefer the latter when post-spawn work follows.
pub fn supervise_child(
    env: &orbit_common::EnvSnapshot,
    child: Child,
    timeout_ms: Option<u64>,
    stdin_payload: Option<Vec<u8>>,
) -> Result<SupervisedOutcome, OrbitError> {
    supervise_child_cancellable(env, child, timeout_ms, stdin_payload, None)
}

/// Supervise a child with host-requested cancellation. Cancellation kills the
/// whole process group from the owning wait loop, before reaping the child.
pub fn supervise_child_cancellable(
    env: &orbit_common::EnvSnapshot,
    child: Child,
    timeout_ms: Option<u64>,
    stdin_payload: Option<Vec<u8>>,
    cancelled: Option<&std::sync::atomic::AtomicBool>,
) -> Result<SupervisedOutcome, OrbitError> {
    let started = Instant::now();
    let outcome = supervise(
        env,
        SupervisedChild::adopt(child),
        ExecSupervision {
            timeout_ms,
            debug: false,
            stdin_payload,
            stdout_relay: None,
            cancelled,
            kill_at_once: false,
        },
    )?;
    Ok(supervised_outcome(outcome, started))
}

/// Spawn and supervise a child, intercepting termination signals before
/// `spawn` runs.
///
/// [`supervise_child_cancellable`] only protects a child once it receives it,
/// so a SIGTERM that lands between the caller's spawn and that call takes the
/// previous disposition (`SIG_DFL` for `orbit mcp listen`) and exits the
/// process without touching the child's process group. Use this entry point
/// when the caller does any work after spawning: `spawn` runs with the
/// intercept installed, a signal during it stays pending, and supervision then
/// terminates and reaps the child's group before the signal is re-raised.
/// An error from `spawn` after it created a child must kill and reap that
/// child itself, as the child never reaches supervision. For fallible
/// post-spawn setup, use [`spawn_owned_supervised_cancellable`] to retain
/// cleanup ownership throughout the closure.
pub fn spawn_supervised_cancellable(
    env: &orbit_common::EnvSnapshot,
    spawn: impl FnOnce() -> Result<Child, OrbitError>,
    timeout_ms: Option<u64>,
    stdin_payload: Option<Vec<u8>>,
    cancelled: Option<&std::sync::atomic::AtomicBool>,
) -> Result<SupervisedOutcome, OrbitError> {
    spawn_owned_supervised_cancellable(
        env,
        || spawn().map(orbit_common::process::OwnedChild::from_spawned),
        timeout_ms,
        stdin_payload,
        cancelled,
    )
}

/// Spawn with cleanup ownership retained during setup and supervision.
///
/// Like [`spawn_supervised_cancellable`], installs signal interception before
/// the closure runs. Hold the child in an
/// [`OwnedChild`](orbit_common::process::OwnedChild) during fallible post-spawn
/// setup and return the same handle; errors and panics then kill and reap its
/// group without an unguarded transfer into supervision.
pub fn spawn_owned_supervised_cancellable(
    env: &orbit_common::EnvSnapshot,
    spawn: impl FnOnce() -> Result<orbit_common::process::OwnedChild, OrbitError>,
    timeout_ms: Option<u64>,
    stdin_payload: Option<Vec<u8>>,
    cancelled: Option<&std::sync::atomic::AtomicBool>,
) -> Result<SupervisedOutcome, OrbitError> {
    let started = Instant::now();
    let child = SupervisedChild::spawn_guarded(spawn)?;
    let outcome = supervise(
        env,
        child,
        ExecSupervision {
            timeout_ms,
            debug: false,
            stdin_payload,
            stdout_relay: None,
            cancelled,
            kill_at_once: false,
        },
    )?;
    Ok(supervised_outcome(outcome, started))
}

fn supervised_outcome(outcome: Outcome, started: Instant) -> SupervisedOutcome {
    let stop_cause = outcome.stop_cause();
    SupervisedOutcome {
        result: ExecutionResult {
            success: outcome.success,
            timed_out: outcome.timed_out,
            stdout: String::from_utf8_lossy(&outcome.stdout).to_string(),
            stderr: String::from_utf8_lossy(&outcome.stderr).to_string(),
            exit_code: outcome.exit_code,
            duration_ms: started.elapsed().as_millis() as u64,
            output: None,
        },
        timed_out: outcome.timed_out,
        stop_cause,
    }
}

fn supervised_bytes_outcome(outcome: Outcome, started: Instant) -> SupervisedBytesOutcome {
    let stop_cause = outcome.stop_cause();
    SupervisedBytesOutcome {
        success: outcome.success,
        timed_out: outcome.timed_out,
        stdout: outcome.stdout,
        stderr: String::from_utf8_lossy(&outcome.stderr).to_string(),
        exit_code: outcome.exit_code,
        duration_ms: started.elapsed().as_millis() as u64,
        stop_cause,
        stop_causes: outcome.stop_causes,
    }
}

/// Run a process while consuming stdout incrementally instead of retaining it.
///
/// Callers that need to inspect a potentially large stream should keep their
/// own accumulator bounded in `consume`. Stderr remains subject to Orbit's
/// normal output-capture limit, and the returned `stdout` is intentionally
/// empty because the stream was handed to the consumer.
///
/// On Unix `consume` reads a relay of the child's stdout rather than the pipe
/// itself, so the stream it sees ends under the same drain bound as captured
/// output: at the child's EOF, or once the drain budget has elapsed after the
/// child is gone while a descendant outside its process group still holds
/// stdout. `consume` should read to EOF or drop the stream.
///
/// If stdout relay setup or supervision fails after spawning, the runner
/// kills the child's process group and reaps the child before returning the error.
/// As with [`run_process`], termination signals are intercepted before spawning.
pub fn run_process_streaming_stdout<T, F>(
    env: &orbit_common::EnvSnapshot,
    req: &ExecRequest,
    sandbox: &dyn Sandbox,
    consume: F,
) -> Result<(ExecutionResult, T), OrbitError>
where
    T: Send + 'static,
    F: FnOnce(ChildStdout) -> Result<T, OrbitError> + Send + 'static,
{
    sandbox.validate(req)?;

    let started = Instant::now();
    // Own cleanup before allocating the relay, and transfer the same guard
    // into supervision so no fallible setup operation can strand the child.
    let mut child = SupervisedChild::spawn_guarded(|| sandbox.spawn(req))?;
    let (stdout, relay) = stdout_relay(child.child_mut())?;
    let stdout_thread = thread::spawn(move || consume(stdout));
    // The supervisor forwards stdout into the relay and closes it within its
    // drain bound, besides draining stderr, enforcing timeouts, and cleaning
    // up the child process group.
    let result = supervise(
        env,
        child,
        ExecSupervision {
            timeout_ms: req.timeout_ms,
            debug: req.debug,
            stdin_payload: stdin_payload(req),
            stdout_relay: relay,
            cancelled: None,
            kill_at_once: false,
        },
    )?;
    let consumed = stdout_thread
        .join()
        .map_err(|_| OrbitError::Execution("stdout consumer thread panicked".to_string()))??;

    Ok((
        ExecutionResult {
            success: result.success,
            timed_out: result.timed_out,
            stdout: String::new(),
            stderr: String::from_utf8_lossy(&result.stderr).to_string(),
            exit_code: result.exit_code,
            duration_ms: started.elapsed().as_millis() as u64,
            output: None,
        },
        consumed,
    ))
}

/// The stream a streaming consumer reads, and the relay the supervisor
/// forwards the child's stdout into.
#[cfg(unix)]
fn stdout_relay(child: &mut Child) -> Result<(ChildStdout, Option<PipeWriter>), OrbitError> {
    if child.stdout.is_none() {
        return Err(OrbitError::Execution(
            "process stdout was not piped".to_string(),
        ));
    }
    let (reader, writer) = std::io::pipe()
        .map_err(|err| OrbitError::Execution(format!("failed to create stdout relay: {err}")))?;
    Ok((ChildStdout::from(OwnedFd::from(reader)), Some(writer)))
}

/// Without descriptor-level control the consumer reads the pipe directly.
#[cfg(not(unix))]
fn stdout_relay(child: &mut Child) -> Result<(ChildStdout, Option<PipeWriter>), OrbitError> {
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| OrbitError::Execution("process stdout was not piped".to_string()))?;
    Ok((stdout, None))
}
