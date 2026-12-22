//! Bounded MCP session I/O, request deadlines, and lost-answer classification.

mod child;
mod lifecycle;
mod rpc;

use orbit_common::process::{OwnedChild, wait_child_exit};
use orbit_common::{LOCK_BUSY_ERROR_CODE, OrbitError, RemoteToolCode};
use orbit_types::tool::mcp_advertised_tool_name;
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStderr, ExitStatus};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, sync_channel};
use std::time::{Duration, Instant};

use super::contracts::DestinationSnapshot;
use super::diagnostics::{OversizedContext, known_version};
use super::discovery::{remote_tool_error, snapshot_from_discovery_content, unreachable};
use crate::federated::config::Destination;
use crate::remote::SshConnection;
use child::{BoundedLine, LineTooLong, RequestWriter, SessionChild, StderrTail, read_bounded_line};

pub(in crate::federated) use lifecycle::DestinationSession;
pub(super) use lifecycle::HandshakeProvenance;

/// Lines the probe reader may queue ahead of the consumer before it blocks.
const PROBE_LINE_QUEUE: usize = 64;

/// Longest line the reader accepts while the session is only probing: the
/// `initialize` answer, workspace discovery, and `tools/list`. Those replies are
/// small by construction (the whole advertised tool surface is a few hundred
/// KiB), so a destination that streams megabytes without a newline is not
/// answering, and buffering up to the tool-result ceiling first would let a
/// hostile host pin that much memory per probe.
const MAX_PROBE_LINE_BYTES: u64 = 4 * 1024 * 1024;

/// Longest line the reader accepts once a routed `tools/call` is in flight.
/// Tool results can legitimately be large, so delivery keeps the ceiling the
/// reader had before probes were tightened.
const MAX_TOOL_RESULT_LINE_BYTES: u64 = 64 * 1024 * 1024;

/// How long a write that outlived its budget gets to settle once the session
/// is killed. Killing the child closes the pipe, so the blocked write fails at
/// once; this only bounds a transport whose pipe some other process still
/// holds open.
const WRITE_SETTLE_GRACE: Duration = Duration::from_secs(1);

/// A dedicated readiness connection gets a short TERM grace before its
/// process group is killed and the SSH leader is reaped.
const OWNER_PROBE_TERM_GRACE: Duration = Duration::from_millis(100);

/// Ceiling on the `ping` a parked session must answer before it is reused.
/// A live remote server answers at once; the bound exists so a wedged one
/// costs the call seconds, not a whole probe budget, before it is replaced.
const REUSE_HEALTH_TIMEOUT: Duration = Duration::from_secs(10);

/// Bytes of the session's stderr kept for a failure message. The stream is
/// drained to its end so the destination never blocks on a full pipe, but
/// only this much of its end is held.
const STDERR_TAIL_BYTES: usize = 4096;

/// Lines of that tail a failure message quotes, and their total length.
const STDERR_TAIL_LINES: usize = 3;

const STDERR_TAIL_CHARS: usize = 400;

/// How long a session whose output ended waits for its stderr to close too.
/// ssh writes its reason and exits, so this only bounds a stream some other
/// process still holds open.
const STDERR_SETTLE_GRACE: Duration = Duration::from_millis(500);

/// The MCP protocol revision this client negotiates. Pinned to the revision
/// Orbit's own server answers with, so a probe fails loudly on a real protocol
/// change rather than silently degrading.
const PROTOCOL_VERSION: &str = "2025-06-18";

/// ssh's exit status for its own failure — a refused or dropped connection,
/// an authentication failure — as opposed to the remote command's.
const SSH_FAILURE_EXIT: i32 = 255;

/// How a failed `orbit` command reports its error on stderr, as its last line.
const ORBIT_ERROR_PREFIX: &str = "error: ";
