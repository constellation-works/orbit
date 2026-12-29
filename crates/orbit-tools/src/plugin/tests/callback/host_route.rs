//! The host route's transport, driven by a host whose calls the test holds
//! and releases, so each interleaving and each lost answer is forced and
//! never waited for.

use orbit_common::OrbitError;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use super::{present_descriptor, provenance};
use crate::plugin::callback::{
    CallbackHolder, Exchange, HostRouteCall, HostRouteEntryPoint, HostRouteOutcome, HostRoutedCall,
    PluginCallbackSession, Replies, call_outcome, callback_holder, read_exchange, report_outcome,
    send_call, send_report, with_teardown_grace,
};
use crate::{
    OrbitBuiltinAction, OrbitTaskScope, OrbitToolHost, ReservationOwnerContext, ToolContext,
};

/// The workspace the fixture host serves.
const SERVED: &str = "ws-served";

/// A granted tool the host holds until the test releases it.
const SLOW: &str = "fixture.slow";

/// A granted tool the host answers at once.
const FAST: &str = "fixture.fast";

/// A decision-channel callback, which every backend's child hands its host.
const DECISION: &str = "orbit.decision.digest";

/// The key the fixture's calls are sent under.
const KEY: &str = "fixture-key-1";

/// Long enough that only a call the route never answers reaches it.
const WAIT: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Calls {
    /// Every call the host dispatched, in order.
    dispatched: Vec<String>,
    /// Whether held calls may finish.
    released: bool,
    /// What the dispatching thread saw of the inherited credential.
    holder: Vec<Option<CallbackHolder>>,
    /// What each dispatched call's child said about it.
    said: Vec<HostRoutedCall>,
    /// Every report the host stored.
    reports: Vec<Value>,
    /// Whether the host loses its answer to the next report it stores.
    lose_next_report_answer: bool,
}

/// A host that serves [`SERVED`], holds [`SLOW`] until released and records
/// what it dispatched.
#[derive(Default)]
struct GatedHost {
    calls: Mutex<Calls>,
    changed: Condvar,
    /// The environment and root a dispatching thread reads its credential
    /// from, when the test presents one.
    credential: Option<(orbit_common::Env, PathBuf)>,
}

impl GatedHost {
    fn calls(&self) -> std::sync::MutexGuard<'_, Calls> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn dispatched(&self) -> Vec<String> {
        self.calls().dispatched.clone()
    }

    /// Block until the host is running `count` calls or more.
    fn wait_for_dispatched(&self, count: usize) {
        let mut calls = self.calls();
        while calls.dispatched.len() < count {
            calls = self
                .changed
                .wait(calls)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn release(&self) {
        self.calls().released = true;
        self.changed.notify_all();
    }
}

impl OrbitToolHost for GatedHost {
    fn execute(
        &self,
        _action: OrbitBuiltinAction,
        _input: Value,
        _agent: Option<String>,
        _model: Option<String>,
        _reservation_owner: Option<ReservationOwnerContext>,
    ) -> Result<Value, OrbitError> {
        Err(OrbitError::Execution("not a builtin host".into()))
    }

    fn task_scope(&self) -> OrbitTaskScope {
        OrbitTaskScope::default()
    }

    fn admit_host_routed_callback(
        &self,
        tool: &str,
        workspace: Option<&str>,
        _plugin: &str,
    ) -> Result<(), OrbitError> {
        if workspace == Some(SERVED) {
            Ok(())
        } else {
            Err(OrbitError::PolicyDenied(format!(
                "'{tool}' is not this host's workspace's to run"
            )))
        }
    }

    fn execute_host_routed_callback(
        &self,
        tool: &str,
        input: Value,
        call: &HostRoutedCall,
    ) -> Result<Value, OrbitError> {
        let holder = self
            .credential
            .as_ref()
            .map(|(env, root)| callback_holder(env, root));
        let mut calls = self.calls();
        calls.dispatched.push(tool.to_string());
        calls.holder.extend(holder);
        calls.said.push(call.clone());
        self.changed.notify_all();
        while tool == SLOW && !calls.released {
            calls = self
                .changed
                .wait(calls)
                .unwrap_or_else(PoisonError::into_inner);
        }
        Ok(json!({ "ran": tool, "input": input }))
    }

    fn store_host_routed_report(&self, report: Value) -> Result<Value, OrbitError> {
        let mut calls = self.calls();
        // One report per key, as the host's report store keeps them.
        if calls
            .reports
            .iter()
            .any(|stored| stored["key"] == report["key"])
        {
            return Ok(json!({ "stored": "already_stored" }));
        }
        calls.reports.push(report);
        let lose = std::mem::take(&mut calls.lose_next_report_answer);
        drop(calls);
        if lose {
            // Stored, and the answer never leaves: the route's worker ends
            // without replying, as when the host dies after its commit.
            std::panic::resume_unwind(Box::new("the host's answer to this report is lost"));
        }
        Ok(json!({ "stored": "stored" }))
    }
}

/// Releases the host's held calls when the test ends, however it ends, so
/// the route's teardown never waits on one.
struct ReleaseOnDrop(Arc<GatedHost>);

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// A live session whose route `host` answers, and the descriptor a child
/// would hold on that route.
struct Route {
    _release: ReleaseOnDrop,
    session: PluginCallbackSession,
    _root: tempfile::TempDir,
}

impl Route {
    fn open(host: &Arc<GatedHost>) -> Self {
        let root = tempfile::tempdir().expect("global root");
        Self::open_in(root, host)
    }

    fn open_in(root: tempfile::TempDir, host: &Arc<GatedHost>) -> Self {
        Self::open_as(root, host, &[SLOW, FAST], false)
    }

    /// A session with the ceiling `tools`, for a backend its host spawned
    /// `unconfined` or confined.
    fn open_as(
        root: tempfile::TempDir,
        host: &Arc<GatedHost>,
        tools: &[&str],
        unconfined: bool,
    ) -> Self {
        let tools: Vec<String> = tools.iter().map(ToString::to_string).collect();
        let mut session =
            PluginCallbackSession::mint(root.path(), &provenance("routed"), &tools).expect("mint");
        session
            .bind_spawn_context(&ToolContext::default(), unconfined)
            .expect("bind the spawn");
        let tool_host: Arc<dyn OrbitToolHost> = host.clone();
        session
            .open_host_route(Some(&tool_host))
            .expect("open the route");
        Self {
            _release: ReleaseOnDrop(Arc::clone(host)),
            session,
            _root: root,
        }
    }

    fn fd(&self) -> i32 {
        self.session
            .host_route_fd()
            .expect("the route is open")
            .as_raw_fd()
    }
}

/// What the host's side of an exchange gives, one read at a time.
type Steps = Vec<io::Result<Vec<u8>>>;

/// A stream that gives one step to each read and then ends cleanly.
struct Script(VecDeque<io::Result<Vec<u8>>>);

impl Script {
    fn new(steps: impl IntoIterator<Item = io::Result<Vec<u8>>>) -> Self {
        Self(steps.into_iter().collect())
    }
}

impl Read for Script {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.0.pop_front() {
            None => Ok(0),
            Some(Err(error)) => Err(error),
            Some(Ok(mut bytes)) => {
                let count = bytes.len().min(buf.len());
                buf[..count].copy_from_slice(&bytes[..count]);
                let rest = bytes.split_off(count);
                if !rest.is_empty() {
                    self.0.push_front(Ok(rest));
                }
                Ok(count)
            }
        }
    }
}

/// What a caller was told about its request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Told {
    Answered,
    NothingRan,
    Unknown,
}

/// One call of `tool` made from the workspace the host serves.
fn call(tool: &'static str) -> HostRouteCall<'static> {
    static INPUT: std::sync::LazyLock<Value> = std::sync::LazyLock::new(|| json!({}));
    HostRouteCall {
        tool,
        input: &INPUT,
        workspace: Some(SERVED),
        entry_point: HostRouteEntryPoint::Mcp,
        key: KEY,
        wait: WAIT,
    }
}

fn answered(outcome: HostRouteOutcome, tool: &str) {
    match outcome {
        HostRouteOutcome::Answered(Ok(output)) => assert_eq!(output["ran"], tool),
        other => panic!("'{tool}' must be answered by the host: {other:?}"),
    }
}

/// Invariant: a call the host is still running does not keep the next one
/// from being answered. One thread answering in turn would hold the second
/// call until the first ended.
#[test]
fn a_running_call_does_not_hold_the_next_call() {
    let host = Arc::new(GatedHost::default());
    let route = Route::open(&host);

    let slow = send_call(route.fd(), &call(SLOW));
    host.wait_for_dispatched(1);
    answered(send_call(route.fd(), &call(FAST)).outcome(), FAST);
    assert_eq!(
        host.dispatched(),
        [SLOW, FAST],
        "the second call ran while the first was held"
    );

    host.release();
    answered(slow.outcome(), SLOW);
}

/// Invariant: once the host has accepted a call, an answer that does not
/// come back is an unknown outcome. The caller is not told the call failed,
/// the call is not sent again, and the route still answers the next call.
#[test]
fn an_accepted_call_whose_answer_is_lost_is_unknown_and_is_not_replayed() {
    let host = Arc::new(GatedHost::default());
    let route = Route::open(&host);

    let lost = send_call(
        route.fd(),
        &HostRouteCall {
            wait: Duration::from_millis(200),
            ..call(SLOW)
        },
    );
    host.wait_for_dispatched(1);
    match lost.outcome() {
        HostRouteOutcome::OutcomeUnknown(OrbitError::OutcomeUnknown {
            mcp_call_id,
            message,
        }) => {
            assert!(
                message.contains("may already have made the change"),
                "{message}"
            );
            assert_eq!(mcp_call_id, KEY, "the unknown outcome names the call's key");
        }
        other => panic!("a lost answer must be an unknown outcome: {other:?}"),
    }
    assert_eq!(
        host.calls().said,
        [HostRoutedCall {
            entry_point: HostRouteEntryPoint::Mcp,
            key: Some(KEY.to_string()),
        }],
        "the host was handed the key the caller names and the entry point it was called at"
    );

    answered(send_call(route.fd(), &call(FAST)).outcome(), FAST);
    host.release();
    assert_eq!(
        host.dispatched(),
        [SLOW, FAST],
        "the call whose answer was lost ran once and was never sent again"
    );
}

/// Invariant: the route runs four calls and queues sixteen; the next one is
/// refused as busy and retryable without being dispatched, and every call
/// already taken is still answered.
#[test]
fn a_call_over_the_bound_is_refused_busy_and_never_dispatched() {
    let host = Arc::new(GatedHost::default());
    let route = Route::open(&host);

    let taken: Vec<_> = (0..20)
        .map(|_| send_call(route.fd(), &call(SLOW)))
        .collect();
    match send_call(route.fd(), &call(FAST)).outcome() {
        HostRouteOutcome::Unanswered(OrbitError::RemoteTool { code, payload, .. }) => {
            assert_eq!(code.as_str(), "plugin_host_route_busy");
            assert_eq!(payload["retryable"], true, "{payload}");
        }
        other => panic!("the call over the bound must be refused as busy: {other:?}"),
    }
    assert!(
        !host.dispatched().iter().any(|tool| tool == FAST),
        "the refused call was dispatched"
    );

    host.release();
    for call in taken {
        answered(call.outcome(), SLOW);
    }
    assert_eq!(host.dispatched(), vec![SLOW; 20]);
}

/// Invariant: a call the host does not admit is refused unanswered and never
/// dispatched: a tool outside the session ceiling, a call made from another
/// workspace or from none, and a call with no route to send it on.
#[test]
fn a_call_the_host_does_not_admit_is_never_dispatched() {
    let host = Arc::new(GatedHost::default());
    let route = Route::open(&host);
    let not_a_route = tempfile::tempfile().expect("a file that is no route");

    let cases = [
        ("outside the ceiling", route.fd(), call("fixture.ungranted")),
        (
            "another workspace",
            route.fd(),
            HostRouteCall {
                workspace: Some("ws-elsewhere"),
                ..call(FAST)
            },
        ),
        (
            "no workspace",
            route.fd(),
            HostRouteCall {
                workspace: None,
                ..call(FAST)
            },
        ),
        ("no route", not_a_route.as_raw_fd(), call(FAST)),
    ];
    for (case, fd, call) in cases {
        match send_call(fd, &call).outcome() {
            HostRouteOutcome::Unanswered(OrbitError::PolicyDenied(_)) => {}
            other => panic!("{case}: the call must be refused unanswered: {other:?}"),
        }
    }
    assert_eq!(
        host.dispatched(),
        Vec::<String>::new(),
        "a refused call reached the host's dispatch"
    );
}

/// Invariant: the host thread answering a routed call is not a backend
/// descendant, even in a process that holds a live credential on the
/// credential descriptor, so it runs the call and never forwards it again.
#[test]
fn the_host_answering_a_routed_call_holds_no_inherited_credential() {
    let root = tempfile::tempdir().expect("global root");
    let other =
        PluginCallbackSession::mint(root.path(), &provenance("descendant"), &[FAST.to_string()])
            .expect("mint");
    let (_credential, _env) = present_descriptor(other.path());
    let env = orbit_common::Env::capture();
    assert_eq!(
        callback_holder(&env, root.path()),
        Some(CallbackHolder::Confined),
        "the fixture presents a live credential to this process"
    );

    let host = Arc::new(GatedHost {
        credential: Some((env, root.path().to_path_buf())),
        ..GatedHost::default()
    });
    let route = Route::open_in(root, &host);
    answered(send_call(route.fd(), &call(FAST)).outcome(), FAST);
    assert_eq!(
        host.calls().holder,
        [None],
        "the answering thread must resolve the routed session, not the descriptor"
    );
}

/// Invariant: a process holding a confined backend's credential hands its
/// host every host-run tool and keeps the caller-side ones, and a process
/// holding an unconfined backend's credential runs an ordinary tool itself.
#[test]
fn a_confined_holder_forwards_host_run_tools_and_an_unconfined_one_runs_them_itself() {
    for (unconfined, holder, forwards_fast) in [
        (false, CallbackHolder::Confined, true),
        (true, CallbackHolder::Unconfined, false),
    ] {
        let root = tempfile::tempdir().expect("global root");
        let mut session =
            PluginCallbackSession::mint(root.path(), &provenance("holder"), &[FAST.to_string()])
                .expect("mint");
        session
            .bind_spawn_context(&ToolContext::default(), unconfined)
            .expect("bind the spawn");
        let (_credential, _env) = present_descriptor(session.path());
        let found = callback_holder(&orbit_common::Env::capture(), root.path());
        assert_eq!(found, Some(holder), "unconfined: {unconfined}");
        assert_eq!(
            holder.forwards(FAST, false),
            forwards_fast,
            "{holder:?} and a host-run tool"
        );
        assert!(
            !holder.forwards("proc.spawn", true),
            "{holder:?} keeps a caller-side tool"
        );
    }
}

/// Invariant: the host of an unconfined backend answers its decision-channel
/// callbacks and nothing else: an ordinary tool inside the ceiling is
/// refused unanswered and never dispatched, and so is a report. A ceiling
/// with no decision callback opens no route at all.
#[test]
fn an_unconfined_backends_host_answers_only_its_decision_callbacks() {
    let host = Arc::new(GatedHost::default());
    let route = Route::open_as(
        tempfile::tempdir().expect("global root"),
        &host,
        &[FAST, DECISION],
        true,
    );

    match send_call(route.fd(), &call(FAST)).outcome() {
        HostRouteOutcome::Unanswered(OrbitError::PolicyDenied(message)) => {
            assert!(message.contains("runs unconfined"), "{message}");
        }
        other => panic!("an unconfined backend's ordinary call must be refused: {other:?}"),
    }
    match send_report(route.fd(), &json!({ "key": KEY }), WAIT) {
        Err(OrbitError::PolicyDenied(message)) => {
            assert!(message.contains("records its own invocations"), "{message}");
        }
        other => panic!("an unconfined backend's report must be refused: {other:?}"),
    }
    answered(send_call(route.fd(), &call(DECISION)).outcome(), DECISION);
    assert_eq!(host.dispatched(), [DECISION]);
    assert!(
        host.calls().reports.is_empty(),
        "the refused report was stored"
    );

    let without = Route::open_as(
        tempfile::tempdir().expect("global root"),
        &host,
        &[FAST],
        true,
    );
    assert!(
        without.session.host_route_fd().is_none(),
        "an unconfined backend with no decision callback has no call for its host"
    );
}

/// Invariant: a confined child's invocation report is stored by its host as
/// sent, and dispatches nothing.
#[test]
fn a_confined_childs_report_is_stored_by_its_host() {
    let host = Arc::new(GatedHost::default());
    let route = Route::open(&host);
    let report = json!({ "key": KEY, "command": "tool", "status": "denied" });

    send_report(route.fd(), &report, WAIT).expect("the host stores the report");
    assert_eq!(host.calls().reports, [report]);
    assert_eq!(host.dispatched(), Vec::<String>::new());
}

/// Invariant: a report the host stored before its answer was lost is an
/// unknown delivery named by the report's key, never a report that did not
/// reach the host, and sending it again under that key stores nothing more.
#[test]
fn a_report_stored_before_its_answer_was_lost_is_unknown_and_kept_once() {
    let host = Arc::new(GatedHost::default());
    let route = Route::open(&host);
    let report = json!({ "key": KEY, "command": "tool", "status": "success" });
    host.calls().lose_next_report_answer = true;

    match send_report(route.fd(), &report, WAIT) {
        Err(OrbitError::OutcomeUnknown {
            mcp_call_id,
            message,
        }) => {
            assert_eq!(
                mcp_call_id, KEY,
                "the unknown delivery names the report's key"
            );
            assert!(message.contains("the host may hold it"), "{message}");
        }
        other => panic!("a stored report whose answer was lost must be unknown: {other:?}"),
    }
    assert_eq!(host.calls().reports, std::slice::from_ref(&report));

    send_report(route.fd(), &report, WAIT).expect("the host answers the report sent again");
    assert_eq!(
        host.calls().reports,
        [report],
        "the report sent again under its key was stored once"
    );
}

/// `body` framed as the route writes it.
fn frame(body: &Value) -> io::Result<Vec<u8>> {
    let body = body.to_string().into_bytes();
    let mut framed = u32::try_from(body.len())
        .expect("a small frame")
        .to_be_bytes()
        .to_vec();
    framed.extend(body);
    Ok(framed)
}

fn accepted() -> io::Result<Vec<u8>> {
    frame(&json!({ "accepted": true }))
}

fn answer() -> io::Result<Vec<u8>> {
    frame(&json!({ "answered": true, "ok": true, "output": { "ran": FAST } }))
}

fn failed(kind: io::ErrorKind) -> io::Result<Vec<u8>> {
    Err(kind.into())
}

/// Why a request did not fully leave, where it did not.
fn unsent(whole: bool) -> Option<io::Error> {
    (!whole).then(|| io::ErrorKind::BrokenPipe.into())
}

/// Read `steps` as the host's side of an exchange, checking that the first
/// read's end is seen once, as the passed end's release needs.
fn exchange(steps: Steps, whole: bool, replies: Replies) -> Exchange {
    let mut first_read_over = 0;
    let exchange = read_exchange(
        &mut Script::new(steps),
        unsent(whole).as_ref(),
        replies,
        || first_read_over += 1,
    );
    assert_eq!(first_read_over, 1, "the first read's end is seen once");
    exchange
}

/// Invariant: a tool call's caller is told nothing ran only when its request
/// did not fully leave or the host ended the stream cleanly before
/// `accepted`. A read that fails, a wait that runs out, a frame cut short or
/// an `accepted` with no answer after it is an unknown outcome named by the
/// call's key, because the host may have run the call.
#[test]
fn a_call_is_said_not_to_have_run_only_when_the_host_cannot_have_run_it() {
    use io::ErrorKind::{ConnectionReset, InvalidInput, TimedOut};
    let cases: Vec<(&str, bool, Steps, Told)> = vec![
        ("clean end before any frame", true, vec![], Told::NothingRan),
        (
            "read failed before any byte",
            true,
            vec![failed(ConnectionReset)],
            Told::Unknown,
        ),
        (
            "stream setup failed before any byte",
            true,
            vec![failed(InvalidInput)],
            Told::Unknown,
        ),
        (
            "wait ran out before any byte",
            true,
            vec![failed(TimedOut)],
            Told::Unknown,
        ),
        (
            "part of a header, then the end",
            true,
            vec![Ok(vec![0, 0])],
            Told::Unknown,
        ),
        (
            "accepted, then a clean end",
            true,
            vec![accepted()],
            Told::Unknown,
        ),
        (
            "accepted, then a failed read",
            true,
            vec![accepted(), failed(ConnectionReset)],
            Told::Unknown,
        ),
        (
            "accepted, then the answer",
            true,
            vec![accepted(), answer()],
            Told::Answered,
        ),
        (
            "partial request, clean end",
            false,
            vec![],
            Told::NothingRan,
        ),
        (
            "partial request, failed read",
            false,
            vec![failed(ConnectionReset)],
            Told::NothingRan,
        ),
        (
            "partial request, wait ran out",
            false,
            vec![failed(TimedOut)],
            Told::NothingRan,
        ),
    ];
    for (case, whole, steps, expected) in cases {
        let told = match call_outcome(FAST, KEY, exchange(steps, whole, Replies::AcceptedFirst)) {
            HostRouteOutcome::Answered(Ok(output)) => {
                assert_eq!(output["ran"], FAST, "{case}");
                Told::Answered
            }
            HostRouteOutcome::Unanswered(OrbitError::Execution(message))
                if message.contains("nothing ran") =>
            {
                Told::NothingRan
            }
            HostRouteOutcome::OutcomeUnknown(OrbitError::OutcomeUnknown {
                mcp_call_id,
                message,
            }) => {
                assert_eq!(
                    mcp_call_id, KEY,
                    "{case}: the unknown outcome names the key"
                );
                assert!(!message.contains("nothing ran"), "{case}: {message}");
                Told::Unknown
            }
            other => panic!("{case}: unexpected outcome {other:?}"),
        };
        assert_eq!(told, expected, "{case}");
    }
}

/// Invariant: an invocation report that left whole is said not to have
/// reached the host only when the host refused it. With no answer, the host
/// stores before it answers, so any loss, a clean end included, is an
/// unknown delivery named by the report's key.
#[test]
fn a_whole_report_with_no_answer_is_unknown_and_never_said_undelivered() {
    use io::ErrorKind::{ConnectionReset, TimedOut};
    let report = json!({ "key": KEY });
    let cases: Vec<(&str, bool, Steps, Told)> = vec![
        ("the answer", true, vec![answer()], Told::Answered),
        ("clean end before the answer", true, vec![], Told::Unknown),
        (
            "read failed before the answer",
            true,
            vec![failed(ConnectionReset)],
            Told::Unknown,
        ),
        (
            "wait ran out before the answer",
            true,
            vec![failed(TimedOut)],
            Told::Unknown,
        ),
        ("partial report, clean end", false, vec![], Told::NothingRan),
    ];
    for (case, whole, steps, expected) in cases {
        let told = match report_outcome(&report, exchange(steps, whole, Replies::AnswerOnly)) {
            Ok(()) => Told::Answered,
            Err(OrbitError::Execution(message)) if message.contains("did not reach") => {
                Told::NothingRan
            }
            Err(OrbitError::OutcomeUnknown {
                mcp_call_id,
                message,
            }) => {
                assert_eq!(
                    mcp_call_id, KEY,
                    "{case}: the unknown delivery names the key"
                );
                assert!(
                    message.contains("the host may hold it"),
                    "{case}: {message}"
                );
                Told::Unknown
            }
            Err(other) => panic!("{case}: unexpected error {other:?}"),
        };
        assert_eq!(told, expected, "{case}");
    }
}

/// Invariant: a route that stops while its host is still running a call
/// lets go of the call after its grace instead of waiting for it. The call
/// finishes on the host and its caller still reads the answer.
#[test]
fn a_stopping_route_lets_go_of_a_call_still_running() {
    let host = Arc::new(GatedHost::default());
    let Route {
        _release,
        session,
        _root,
    } = with_teardown_grace(Duration::from_millis(50), || Route::open(&host));
    let route = session
        .host_route_fd()
        .expect("the route is open")
        .as_raw_fd();

    let slow = send_call(route, &call(SLOW));
    host.wait_for_dispatched(1);
    // Returns while the host still holds the call: nothing has released it.
    drop(session);
    assert_eq!(host.dispatched(), [SLOW]);

    host.release();
    answered(slow.outcome(), SLOW);
}
