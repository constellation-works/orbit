//! The trace context of one action: its ID, where it entered Orbit and what it
//! is about.
//!
//! An entry point opens one [`TraceContext`] for each action it takes in. While
//! code runs inside it, every log line this process writes carries the trace ID,
//! the source and the known IDs, and audit rows that bring no trace of their own
//! take this one. The context belongs to the running thread, so work handed to
//! another thread has to take it along with [`carry`].
//!
//! A trace ID grants nothing and deduplicates nothing. It only joins records.

use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};

use super::audit_id::audit_execution_id;
use crate::security::token::random_hex;

/// HTTP header that carries a trace ID between the page, the dashboard and the
/// host a request is forwarded to.
pub const TRACE_ID_HEADER: &str = "x-orbit-trace-id";

const TRACE_ID_PREFIX: &str = "tr_";

const TRACE_ID_RANDOM_BYTES: usize = 12;

thread_local! {
    static CURRENT: RefCell<Option<TraceContext>> = const { RefCell::new(None) };
}

/// `tr_` and 24 lowercase hex digits, from 96 random bits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceId(String);

impl TraceId {
    /// Draw a new ID.
    pub fn mint() -> Self {
        let digits = random_hex(TRACE_ID_RANDOM_BYTES).unwrap_or_else(|_| {
            // Without a random source an ID only has to stay unique.
            let digest = Sha256::digest(audit_execution_id("trace").as_bytes());
            orbit_types::identity::lower_hex(&digest[..TRACE_ID_RANDOM_BYTES])
        });
        Self(format!("{TRACE_ID_PREFIX}{digits}"))
    }

    /// Accept exactly the form [`TraceId::mint`] produces. Anything else is
    /// `None`, and the caller must not repeat the refused text.
    pub fn parse(raw: &str) -> Option<Self> {
        let digits = raw.strip_prefix(TRACE_ID_PREFIX)?;
        (digits.len() == TRACE_ID_RANDOM_BYTES * 2
            && digits
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
        .then(|| Self(raw.to_string()))
    }

    /// The ID as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TraceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// How an action entered Orbit. The entry point sets it from what it is, never
/// from what the caller says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogSource {
    /// A request to the dashboard, also when another host's dashboard sent it on.
    Dashboard,
    /// The entry point cannot be told.
    Unknown,
}

impl LogSource {
    /// The value written to a log line.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dashboard => "dashboard",
            Self::Unknown => "unknown",
        }
    }
}

/// One action's trace ID, source and known IDs. Clones share the same context.
#[derive(Clone, Debug)]
pub struct TraceContext(Arc<Inner>);

impl TraceContext {
    /// Open a context. Nothing carries it until [`TraceContext::in_scope`] or
    /// [`TraceContext::wrap`] runs code in it.
    pub fn new(trace_id: TraceId, source: LogSource) -> Self {
        // At ERROR so that no level filter drops the span and with it the ID
        // on the lines below.
        let span = tracing::error_span!("action", trace_id = %trace_id);
        Self(Arc::new(Inner {
            trace_id,
            source,
            span,
            workspace_id: OnceLock::new(),
            task_id: OnceLock::new(),
            run_id: OnceLock::new(),
        }))
    }

    /// The context this thread runs in.
    pub fn current() -> Option<Self> {
        CURRENT.with(|current| current.borrow().clone())
    }

    /// The action's trace ID.
    pub fn trace_id(&self) -> &TraceId {
        &self.0.trace_id
    }

    /// How the action entered Orbit.
    pub fn source(&self) -> LogSource {
        self.0.source
    }

    /// The workspace the action works in, once known.
    pub fn workspace_id(&self) -> Option<&str> {
        self.0.workspace_id.get().map(String::as_str)
    }

    /// The task the action is about, once known.
    pub fn task_id(&self) -> Option<&str> {
        self.0.task_id.get().map(String::as_str)
    }

    /// The run the action is about, once known.
    pub fn run_id(&self) -> Option<&str> {
        self.0.run_id.get().map(String::as_str)
    }

    /// Name the workspace. The first name given stays.
    pub fn note_workspace(&self, id: &str) {
        let _ = self.0.workspace_id.set(id.to_string());
    }

    /// Name the task. The first name given stays.
    pub fn note_task(&self, id: &str) {
        let _ = self.0.task_id.set(id.to_string());
    }

    /// Name the run. The first name given stays.
    pub fn note_run(&self, id: &str) {
        let _ = self.0.run_id.set(id.to_string());
    }

    /// Run `work` in this context.
    pub fn in_scope<T>(&self, work: impl FnOnce() -> T) -> T {
        let _restore = Restore(CURRENT.with(|current| current.replace(Some(self.clone()))));
        self.0.span.in_scope(work)
    }

    /// Run `future` in this context, on whichever thread polls it.
    pub fn wrap<F: Future>(&self, future: F) -> InTrace<F> {
        InTrace {
            context: self.clone(),
            future: Box::pin(future),
        }
    }
}

#[derive(Debug)]
struct Inner {
    trace_id: TraceId,
    source: LogSource,
    span: tracing::Span,
    workspace_id: OnceLock<String>,
    task_id: OnceLock<String>,
    run_id: OnceLock<String>,
}

/// Puts the surrounding context back, also when the work panics.
struct Restore(Option<TraceContext>);

impl Drop for Restore {
    fn drop(&mut self) {
        let previous = self.0.take();
        CURRENT.with(|current| *current.borrow_mut() = previous);
    }
}

/// A future that runs in a [`TraceContext`]. See [`TraceContext::wrap`].
pub struct InTrace<F> {
    context: TraceContext,
    future: Pin<Box<F>>,
}

impl<F: Future> Future for InTrace<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        let future = this.future.as_mut();
        this.context.in_scope(|| future.poll(cx))
    }
}

/// Take this thread's context along to the thread that runs `work`.
pub fn carry<T>(work: impl FnOnce() -> T) -> impl FnOnce() -> T {
    let context = TraceContext::current();
    move || match context {
        Some(context) => context.in_scope(work),
        None => work(),
    }
}

/// [`carry`] for a future that another task runs.
pub fn carry_future<F>(future: F) -> impl Future<Output = F::Output> + use<F>
where
    F: Future,
{
    let context = TraceContext::current();
    async move {
        match context {
            Some(context) => context.wrap(future).await,
            None => future.await,
        }
    }
}
