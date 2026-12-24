//! Bounded hold gate for CLI stderr tracing output.
//!
//! Machine-mode failures owe stderr exactly one JSON error object (STD-01 R19),
//! while successful invocations still report warnings on stderr (STD-01 R12)
//! and every event reaches any installed JSONL log feed immediately. Processes
//! whose host owns the feed (beside a run's broker without a diverting explicit
//! root, or below a confined plugin backend) install no local JSONL layer, so
//! held lines dropped before a JSON error — or lost to a panic while held, a
//! closed-stdout early exit, or truncation past `MAX_HELD_STDERR_BYTES` — have
//! no local log copy. Starting the stderr writer in
//! [`StderrLogMode::HeldUntilReady`] holds formatted stderr lines until the CLI
//! either releases them (for human modes, long-lived servers, or a succeeding
//! machine-mode command) or discards them before printing a JSON error.

use std::io::{self, Write};
use std::sync::{Arc, Mutex, PoisonError};
use tracing_subscriber::fmt::MakeWriter;

/// Maximum stderr log bytes held while a CLI invocation decides whether stderr
/// will carry a single machine-mode error.
const MAX_HELD_STDERR_BYTES: usize = 256 * 1024;

/// Whether stderr tracing lines wait for the CLI to release or discard them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StderrLogMode {
    /// Write matching events to stderr immediately.
    Direct,
    /// Hold matching events in memory until
    /// [`super::logging::release_stderr_logs`] flushes them to stderr or
    /// [`super::logging::discard_stderr_logs`] drops them before a machine-mode
    /// JSON error. An explicit valid `RUST_LOG` bypasses the hold.
    HeldUntilReady,
}

#[derive(Debug)]
enum GateState {
    Direct,
    Held(Vec<u8>),
    Discarded,
}

pub(super) struct StderrGate {
    state: Mutex<GateState>,
}

impl StderrGate {
    pub(super) fn direct() -> Self {
        Self {
            state: Mutex::new(GateState::Direct),
        }
    }

    pub(super) fn held() -> Self {
        Self {
            state: Mutex::new(GateState::Held(Vec::new())),
        }
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "the subscriber owns its stderr writer"
    )]
    pub(super) fn release(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let GateState::Held(held) = &mut *state {
            if !held.is_empty() {
                let mut stderr = io::stderr().lock();
                let _ = stderr.write_all(held);
                let _ = stderr.flush();
            }
            *state = GateState::Direct;
        }
    }

    pub(super) fn discard(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(*state, GateState::Held(_)) {
            *state = GateState::Discarded;
        }
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "the subscriber owns its stderr writer"
    )]
    fn write_bytes(&self, buf: &[u8]) -> io::Result<usize> {
        let direct = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            match &mut *state {
                GateState::Direct => true,
                GateState::Held(held) => {
                    let remaining = MAX_HELD_STDERR_BYTES.saturating_sub(held.len());
                    let take = buf.len().min(remaining);
                    held.extend_from_slice(&buf[..take]);
                    false
                }
                GateState::Discarded => false,
            }
        };
        if direct {
            io::stderr().write(buf)
        } else {
            Ok(buf.len())
        }
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "the subscriber owns its stderr writer"
    )]
    fn flush_direct(&self) -> io::Result<()> {
        let direct = matches!(
            *self.state.lock().unwrap_or_else(PoisonError::into_inner),
            GateState::Direct
        );
        if direct { io::stderr().flush() } else { Ok(()) }
    }
}

pub(super) struct GatedStderrMakeWriter(pub(super) Arc<StderrGate>);

impl<'a> MakeWriter<'a> for GatedStderrMakeWriter {
    type Writer = GatedStderrWriter;

    fn make_writer(&'a self) -> Self::Writer {
        GatedStderrWriter(Arc::clone(&self.0))
    }
}

pub(super) struct GatedStderrWriter(Arc<StderrGate>);

impl Write for GatedStderrWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write_bytes(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush_direct()
    }
}
