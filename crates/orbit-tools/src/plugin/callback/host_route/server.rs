//! The host half of the route: one thread that accepts calls and a bounded
//! set of workers that answer them under the session the host minted.

use orbit_common::OrbitError;
use orbit_types::workflow::RunBindingRecheckDecision;
use serde_json::Value;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixDatagram;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::transport::{CallStream, FRAME_TIMEOUT, read_frame, receive_connection, write_frame};
use super::wire::{
    CALL_SCHEMA_VERSION, MAX_REQUEST_BYTES, PluginHostRouteError, PluginHostRouteReply,
    RouteRequest, accepted_frame, is_invocation_key, parse_request,
};
use super::{
    HostRoutedCall, PLUGIN_HOST_ROUTE_FD, ROUTED_CALLBACK, RoutedCallback,
    is_decision_callback_tool,
};
use crate::plugin::callback::SessionRecord;
use crate::plugin::callback::recheck::{
    BoundInvocationSlot, RUN_BINDING_RECHECK_CALLBACK, RecheckClaim, decision_output,
    parse_recheck_input,
};
use crate::{INVOCATION_REPORT_TOOL, OrbitToolHost};

/// How often the accept thread looks at its stop flag while no call
/// arrives.
const POLL: Duration = Duration::from_millis(100);

/// Calls one session's route runs at once.
const IN_FLIGHT: usize = 4;

/// Calls one session's route holds while every worker is busy.
const QUEUED: usize = 16;

/// How long a stopping route waits for the calls it is running. A host tool
/// cannot be interrupted, so a call that runs past this is left to finish on
/// its own thread: its audit row is already reserved, and the child that
/// asked for it is gone.
const TEARDOWN_GRACE: Duration = Duration::from_secs(5);

/// How often a stopping route looks at the calls it is still running.
const TEARDOWN_POLL: Duration = Duration::from_millis(10);

#[cfg(test)]
thread_local! {
    static TEARDOWN_GRACE_OVERRIDE: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}

/// The host half of one session's route. Dropping it stops the server: a
/// call still queued is closed unaccepted, and a call that is running gets
/// [`TEARDOWN_GRACE`] to finish before the route lets go of it.
pub(in crate::plugin::callback) struct HostRoute {
    child_end: OwnedFd,
    bound_invocation: Arc<Mutex<BoundInvocationSlot>>,
    stop: Arc<AtomicBool>,
    server: Option<JoinHandle<()>>,
}

impl HostRoute {
    /// Start answering calls for `record` through `host`.
    pub(in crate::plugin::callback) fn start(
        record: SessionRecord,
        bound_invocation: Arc<Mutex<BoundInvocationSlot>>,
        host: Arc<dyn OrbitToolHost>,
    ) -> Result<Self, OrbitError> {
        let io = |error: io::Error| OrbitError::Io(format!("open the plugin host route: {error}"));
        let (host_end, child_end) = UnixDatagram::pair().map_err(io)?;
        // Clear of both inherited numbers, so mapping the credential onto
        // its number never overwrites this source before it is mapped.
        let child_end = lift_above(OwnedFd::from(child_end), PLUGIN_HOST_ROUTE_FD).map_err(io)?;
        host_end.set_read_timeout(Some(POLL)).map_err(io)?;
        let stop = Arc::new(AtomicBool::new(false));
        let served = Arc::new(Served {
            routed: RoutedCallback { record },
            bound_invocation: Arc::clone(&bound_invocation),
            host,
            stop: Arc::clone(&stop),
        });
        #[cfg(test)]
        let grace = TEARDOWN_GRACE_OVERRIDE
            .with(std::cell::Cell::get)
            .unwrap_or(TEARDOWN_GRACE);
        #[cfg(not(test))]
        let grace = TEARDOWN_GRACE;
        let server = std::thread::Builder::new()
            .name("orbit-plugin-host-route".to_string())
            .spawn(move || serve(&host_end, &served, grace))
            .map_err(io)?;
        Ok(Self {
            child_end,
            bound_invocation,
            stop,
            server: Some(server),
        })
    }

    /// The descriptor the child must receive as [`PLUGIN_HOST_ROUTE_FD`].
    /// Borrowed: the route owns it and outlives the spawn.
    pub(in crate::plugin::callback) fn child_fd(&self) -> BorrowedFd<'_> {
        self.child_end.as_fd()
    }
}

impl std::fmt::Debug for HostRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostRoute")
            .field("child_end", &self.child_end.as_raw_fd())
            .finish_non_exhaustive()
    }
}

impl Drop for HostRoute {
    fn drop(&mut self) {
        self.bound_invocation
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .end_active();
        self.stop.store(true, Ordering::SeqCst);
        if let Some(server) = self.server.take()
            && server.join().is_err()
        {
            tracing::warn!(
                target: "orbit.tools.plugin",
                "the plugin host route server panicked"
            );
        }
    }
}

/// What every thread of one route answers with: the session the host
/// minted for this child, its recheck slot and the host that runs a call.
struct Served {
    routed: RoutedCallback,
    bound_invocation: Arc<Mutex<BoundInvocationSlot>>,
    host: Arc<dyn OrbitToolHost>,
    stop: Arc<AtomicBool>,
}

/// The workers of one route and the connections waiting for one.
struct Workers {
    queue: SyncSender<CallStream>,
    pending: Arc<Mutex<Receiver<CallStream>>>,
    /// Connections admitted and not yet finished: running or queued.
    admitted: Arc<AtomicUsize>,
    started: Vec<JoinHandle<()>>,
}

impl Workers {
    /// Hand `stream` to a worker, starting one while fewer than
    /// [`IN_FLIGHT`] run and none is idle. Over the bound the connection
    /// is refused as busy without reading its request.
    fn admit(&mut self, stream: CallStream, served: &Arc<Served>) {
        let waiting = self.admitted.fetch_add(1, Ordering::SeqCst) + 1;
        if waiting > IN_FLIGHT + QUEUED {
            self.admitted.fetch_sub(1, Ordering::SeqCst);
            respond(stream, &busy_reply(), served);
            return;
        }
        if self.started.len() < IN_FLIGHT && waiting > self.started.len() {
            let worker = std::thread::Builder::new()
                .name("orbit-plugin-host-route-worker".to_string())
                .spawn({
                    let served = Arc::clone(served);
                    let pending = Arc::clone(&self.pending);
                    let admitted = Arc::clone(&self.admitted);
                    move || work(&served, &pending, &admitted)
                });
            match worker {
                Ok(worker) => self.started.push(worker),
                Err(error) if self.started.is_empty() => {
                    self.admitted.fetch_sub(1, Ordering::SeqCst);
                    let error = OrbitError::Execution(format!(
                        "the plugin host route could not start a worker: {error}"
                    ));
                    respond(stream, &PluginHostRouteReply::unanswered(&error), served);
                    return;
                }
                // A worker already running takes the queued call.
                Err(error) => tracing::warn!(
                    target: "orbit.tools.plugin",
                    plugin = %served.routed.record.plugin,
                    "the plugin host route could not start another worker: {error}"
                ),
            }
        }
        if let Err(TrySendError::Full(stream) | TrySendError::Disconnected(stream)) =
            self.queue.try_send(stream)
        {
            self.admitted.fetch_sub(1, Ordering::SeqCst);
            respond(stream, &busy_reply(), served);
        }
    }
}

/// Duplicate `fd` above `floor`, close-on-exec, when it sits at or below it.
fn lift_above(fd: OwnedFd, floor: RawFd) -> io::Result<OwnedFd> {
    if fd.as_raw_fd() > floor {
        return Ok(fd);
    }
    // SAFETY: `fd` is open and owned here; `F_DUPFD_CLOEXEC` returns a new
    // descriptor at or above `floor + 1`, which this scope then owns.
    let lifted = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, floor + 1) };
    if lifted < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `lifted` is a fresh descriptor nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(lifted) })
}

/// Start routes on this thread with `grace` as their teardown wait.
#[cfg(test)]
pub(in crate::plugin) fn with_teardown_grace<T>(
    grace: Duration,
    operation: impl FnOnce() -> T,
) -> T {
    struct Restore(Option<Duration>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEARDOWN_GRACE_OVERRIDE.with(|slot| slot.set(self.0));
        }
    }
    let _restore = Restore(TEARDOWN_GRACE_OVERRIDE.with(|slot| slot.replace(Some(grace))));
    operation()
}

/// Accept connections until the route stops, then give the calls still
/// running `grace` to finish. This thread only reads the route and hands
/// each connection to a worker, so a call that runs long never keeps the
/// next one from being admitted or refused.
fn serve(socket: &UnixDatagram, served: &Arc<Served>, grace: Duration) {
    let (queue, pending) = mpsc::sync_channel(IN_FLIGHT + QUEUED);
    let mut workers = Workers {
        queue,
        pending: Arc::new(Mutex::new(pending)),
        admitted: Arc::new(AtomicUsize::new(0)),
        started: Vec::new(),
    };
    while !served.stop.load(Ordering::SeqCst) {
        match receive_connection(socket) {
            Ok(Some(stream)) => workers.admit(stream, served),
            Ok(None) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(error) => {
                tracing::warn!(
                    target: "orbit.tools.plugin",
                    plugin = %served.routed.record.plugin,
                    "the plugin host route stopped: {error}"
                );
                break;
            }
        }
    }
    // Closing the queue ends each worker once it has finished its call.
    // A worker drops a connection still queued without accepting it.
    let Workers { queue, started, .. } = workers;
    drop(queue);
    let deadline = Instant::now() + grace;
    while started.iter().any(|worker| !worker.is_finished()) && Instant::now() < deadline {
        std::thread::sleep(TEARDOWN_POLL);
    }
    let mut detached = 0usize;
    for worker in started {
        // A worker still running is left to finish its call unjoined.
        if !worker.is_finished() {
            detached += 1;
        } else if worker.join().is_err() {
            tracing::warn!(
                target: "orbit.tools.plugin",
                plugin = %served.routed.record.plugin,
                "a plugin host route worker panicked"
            );
        }
    }
    if detached > 0 {
        tracing::warn!(
            target: "orbit.tools.plugin",
            plugin = %served.routed.record.plugin,
            calls = detached,
            grace_ms = grace.as_millis() as u64,
            "the plugin host route stopped while calls were still running; they finish \
             unanswered on the host, under the audit rows already reserved for them"
        );
    }
}

/// The refusal a connection over the bound gets: nothing was read or
/// dispatched, and the same call can succeed shortly.
fn busy_reply() -> PluginHostRouteReply {
    PluginHostRouteReply::Unanswered {
        error: PluginHostRouteError::Busy {
            message: format!(
                "the plugin host route is running {IN_FLIGHT} calls and queueing {QUEUED}; \
                 retry shortly"
            ),
        },
    }
}

/// Answer queued connections until the queue closes.
fn work(served: &Served, pending: &Mutex<Receiver<CallStream>>, admitted: &AtomicUsize) {
    struct Release<'a>(&'a AtomicUsize);
    impl Drop for Release<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    loop {
        let next = pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .recv();
        let Ok(stream) = next else {
            return;
        };
        let _release = Release(admitted);
        // A stopping route accepts nothing more and answers nothing: a
        // caller that reads a clean end before `accepted` knows nothing ran,
        // and one whose read fails instead is told the outcome is unknown.
        if served.stop.load(Ordering::SeqCst) {
            continue;
        }
        // A dispatch that panics costs its caller the answer, which the
        // caller reads as an unknown outcome, and never the route a
        // worker.
        let answered =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| answer(stream, served)));
        if answered.is_err() {
            tracing::warn!(
                target: "orbit.tools.plugin",
                plugin = %served.routed.record.plugin,
                "a plugin host route call panicked; its caller gets no answer"
            );
        }
    }
}

/// Answer one call. Every request is decided under `served.routed`, the
/// session the host minted for this child; nothing in the request names
/// one.
fn answer(mut stream: CallStream, served: &Served) {
    let record = &served.routed.record;
    let host = served.host.as_ref();
    let _ = stream.set_read_timeout(Some(FRAME_TIMEOUT));
    let _ = stream.set_write_timeout(Some(FRAME_TIMEOUT));
    let request = read_frame(&mut *stream, MAX_REQUEST_BYTES)
        .map_err(|error| {
            OrbitError::InvalidInput(format!("read plugin host route request: {error}"))
        })
        .and_then(|body| parse_request(&body));
    let reply = match request {
        Err(error) => PluginHostRouteReply::unanswered(&error),
        Ok(request) if request.tool == RUN_BINDING_RECHECK_CALLBACK => {
            answer_run_binding_recheck(request.input, record, &served.bound_invocation, host)
        }
        Ok(request) if request.tool == INVOCATION_REPORT_TOOL => {
            match admit_report(&request, record) {
                Err(error) => PluginHostRouteReply::unanswered(&error),
                Ok(()) => PluginHostRouteReply::answered(run_as(&served.routed, || {
                    host.store_host_routed_report(request.input)
                })),
            }
        }
        Ok(request) => match admit_call(&request, record, host) {
            Err(error) => PluginHostRouteReply::unanswered(&error),
            Ok(call) => {
                // The caller learns the call is about to run before it
                // runs. If it cannot be told, it is not run: a caller
                // that gave up must be able to say nothing happened.
                if let Err(error) = write_frame(&mut *stream, &accepted_frame()) {
                    tracing::warn!(
                        target: "orbit.tools.plugin",
                        plugin = %record.plugin,
                        tool = %request.tool,
                        "the plugin host route could not accept a call, which was not run: \
                         {error}"
                    );
                    return;
                }
                let result = run_as(&served.routed, || {
                    host.execute_host_routed_callback(&request.tool, request.input, &call)
                });
                PluginHostRouteReply::answered(result)
            }
        },
    };
    respond(stream, &reply, served);
}

/// Decide a tool call before it is accepted: inside the session ceiling,
/// one an unconfined backend hands its host at all, stated in the current
/// frame with the workspace it was made from and the caller's key, and one
/// this host runs for that workspace and for the session's own plugin.
fn admit_call(
    request: &RouteRequest,
    record: &SessionRecord,
    host: &dyn OrbitToolHost,
) -> Result<HostRoutedCall, OrbitError> {
    let tool = request.tool.as_str();
    if !orbit_types::workflow::tool_allowed(tool, &record.effective_tools) {
        return Err(OrbitError::PolicyDenied(format!(
            "tool '{tool}' is not in plugin '{}''s callback session ceiling",
            record.plugin
        )));
    }
    if record.unconfined && !is_decision_callback_tool(tool) {
        return Err(OrbitError::PolicyDenied(format!(
            "plugin '{}' runs unconfined and runs '{tool}' itself; its host answers only its \
             decision-channel callbacks",
            record.plugin
        )));
    }
    let Some(workspace) = request
        .workspace
        .as_ref()
        .filter(|_| request.schema_version == CALL_SCHEMA_VERSION)
    else {
        return Err(OrbitError::InvalidInput(format!(
            "a plugin host route call of '{tool}' must carry schema_version \
             {CALL_SCHEMA_VERSION} and the `workspace` it was made from (its logical id, \
             or null outside any workspace)"
        )));
    };
    let Some(key) = request.key.as_deref().filter(|key| is_invocation_key(key)) else {
        return Err(OrbitError::InvalidInput(format!(
            "a plugin host route call of '{tool}' must carry the caller's `key` for it: 1 to \
             128 ASCII letters, digits, '-' or '_'"
        )));
    };
    host.admit_host_routed_callback(tool, workspace.as_deref(), &record.plugin)?;
    Ok(HostRoutedCall {
        entry_point: request.entry_point,
        key: Some(key.to_string()),
    })
}

/// Decide an invocation report before it is stored: stated in the current
/// frame, by a confined backend's child. An unconfined one writes its own
/// audit rows and has nothing to report.
fn admit_report(request: &RouteRequest, record: &SessionRecord) -> Result<(), OrbitError> {
    if request.schema_version != CALL_SCHEMA_VERSION {
        return Err(OrbitError::InvalidInput(format!(
            "a plugin host route invocation report must carry schema_version \
             {CALL_SCHEMA_VERSION}"
        )));
    }
    if record.unconfined {
        return Err(OrbitError::PolicyDenied(format!(
            "plugin '{}' runs unconfined and records its own invocations; its host stores no \
             report for it",
            record.plugin
        )));
    }
    Ok(())
}

fn answer_run_binding_recheck(
    input: Value,
    record: &SessionRecord,
    bound_invocation: &Mutex<BoundInvocationSlot>,
    host: &dyn OrbitToolHost,
) -> PluginHostRouteReply {
    let invocation_id = match parse_recheck_input(input) {
        Ok(id) => id,
        Err(error) => return PluginHostRouteReply::unanswered(&error),
    };
    let claim = bound_invocation
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .claim(&invocation_id, &record.plugin);
    let decision = match claim {
        RecheckClaim::Evaluate(invocation) => host.recheck_run_binding(&invocation),
        RecheckClaim::Refuse(reason) => RunBindingRecheckDecision::refuse(reason),
    };
    PluginHostRouteReply::answered(Ok(decision_output(decision)))
}

/// Run `call` with this thread resolving `routed` as its callback session,
/// and clear it again however `call` ends.
pub(super) fn run_as<T>(routed: &RoutedCallback, call: impl FnOnce() -> T) -> T {
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            ROUTED_CALLBACK.with(|routed| routed.borrow_mut().take());
        }
    }
    ROUTED_CALLBACK.with(|slot| *slot.borrow_mut() = Some(routed.clone()));
    let _clear = Clear;
    call()
}

/// Write `reply` as the stream's last frame.
fn respond(mut stream: CallStream, reply: &PluginHostRouteReply, served: &Served) {
    let _ = stream.set_write_timeout(Some(FRAME_TIMEOUT));
    if let Err(error) = write_frame(&mut *stream, &reply.encode()) {
        tracing::warn!(
            target: "orbit.tools.plugin",
            plugin = %served.routed.record.plugin,
            "the plugin host route could not deliver a response: {error}"
        );
    }
}
