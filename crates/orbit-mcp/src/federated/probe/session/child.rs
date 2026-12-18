use super::{
    AtomicU64, BufRead, Child, ChildStderr, Duration, ExitStatus, OWNER_PROBE_TERM_GRACE, Ordering,
    OwnedChild, Read, Receiver, STDERR_SETTLE_GRACE, STDERR_TAIL_BYTES, STDERR_TAIL_CHARS,
    STDERR_TAIL_LINES, SshConnection, SyncSender, Write, io, sync_channel, wait_child_exit,
};

/// What a session's cleanup path may signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CleanupTarget {
    /// The child has already been reaped; send no signals and do not wait.
    NoneAlreadyReaped,
    /// Shared SSH (or test fixture): kill and reap only the direct child.
    DirectChildOnly,
    /// Dedicated owner readiness session (`process_group(0)`): terminate and
    /// drain the owned process group.
    OwnedProcessGroup,
}

enum SessionChildKind {
    Direct { child: Child, reaped: bool },
    Group(OwnedChild),
}

/// Child process ownership guard matching how the SSH transport spawned it.
pub(super) struct SessionChild {
    machine_id: String,
    kind: SessionChildKind,
}

impl SessionChild {
    pub(super) fn from_connection(
        child: Child,
        connection: SshConnection,
        machine_id: String,
    ) -> Self {
        let kind = match connection {
            SshConnection::Shared => SessionChildKind::Direct {
                child,
                reaped: false,
            },
            SshConnection::Dedicated => SessionChildKind::Group(OwnedChild::from_spawned(child)),
        };
        Self { machine_id, kind }
    }

    fn cleanup_target(&self) -> CleanupTarget {
        match &self.kind {
            SessionChildKind::Direct { reaped: true, .. } => CleanupTarget::NoneAlreadyReaped,
            SessionChildKind::Direct { reaped: false, .. } => CleanupTarget::DirectChildOnly,
            SessionChildKind::Group(owned) if owned.is_reaped() => CleanupTarget::NoneAlreadyReaped,
            SessionChildKind::Group(_) => CleanupTarget::OwnedProcessGroup,
        }
    }

    pub(super) fn child_mut(&mut self) -> &mut Child {
        match &mut self.kind {
            SessionChildKind::Direct { child, .. } => child,
            SessionChildKind::Group(owned) => owned.child_mut(),
        }
    }

    pub(super) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match &mut self.kind {
            SessionChildKind::Direct { child, reaped } => {
                let status = child.try_wait()?;
                if status.is_some() {
                    *reaped = true;
                }
                Ok(status)
            }
            SessionChildKind::Group(owned) => owned.try_wait(),
        }
    }

    pub(super) fn wait_exit(
        &mut self,
        timeout: Duration,
        poll_interval: Duration,
    ) -> io::Result<Option<ExitStatus>> {
        match &mut self.kind {
            SessionChildKind::Direct { child, reaped } => {
                let status = wait_child_exit(child, timeout, poll_interval)?;
                if status.is_some() {
                    *reaped = true;
                }
                Ok(status)
            }
            SessionChildKind::Group(owned) => owned.wait_exit(timeout, poll_interval),
        }
    }

    pub(super) fn kill_on_write_timeout(&mut self) {
        match self.cleanup_target() {
            CleanupTarget::NoneAlreadyReaped => {}
            CleanupTarget::DirectChildOnly => {
                if let SessionChildKind::Direct { child, .. } = &mut self.kind
                    && let Err(error) = child.kill()
                {
                    tracing::debug!(
                        machine_id = %self.machine_id,
                        %error,
                        "federated probe session was already gone"
                    );
                }
            }
            CleanupTarget::OwnedProcessGroup => self.close_group(),
        }
    }

    pub(super) fn close(&mut self) {
        match self.cleanup_target() {
            CleanupTarget::NoneAlreadyReaped => {}
            CleanupTarget::DirectChildOnly => {
                if let SessionChildKind::Direct { child, reaped } = &mut self.kind {
                    if let Err(error) = child.kill() {
                        tracing::debug!(
                            machine_id = %self.machine_id,
                            %error,
                            "federated probe session was already gone"
                        );
                    }
                    // Reap it: an unwaited SSH child would linger as a zombie for
                    // the life of this long-running server process, once per
                    // destination per call.
                    let _ = child.wait();
                    *reaped = true;
                }
            }
            CleanupTarget::OwnedProcessGroup => self.close_group(),
        }
    }

    fn close_group(&mut self) {
        if let SessionChildKind::Group(owned) = &mut self.kind
            && let Err(error) =
                owned.terminate_with_signal(15, OWNER_PROBE_TERM_GRACE, Duration::from_millis(10))
        {
            tracing::debug!(%error, "could not wait for the readiness SSH session");
            owned.kill_and_reap();
        }
    }
}

impl Drop for SessionChild {
    fn drop(&mut self) {
        self.close();
    }
}

/// The reader refused a line that outgrew the cap of the phase in flight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LineTooLong {
    pub(super) limit: u64,
    pub(super) observed_bytes_lower_bound: u64,
}

/// What one bounded read produced.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum BoundedLine {
    /// One line, including its trailing newline when the stream had one.
    Line(String),
    /// The line exceeded the cap before its newline arrived.
    TooLong {
        limit: u64,
        observed_bytes_lower_bound: u64,
    },
    /// The stream ended with nothing pending.
    Eof,
}

/// The end of the session's stderr, drained by a thread so the destination
/// never blocks writing it, and read only once the session has ended.
pub(super) struct StderrTail {
    /// The kept bytes, delivered once the stream closes.
    pending: Option<Receiver<Vec<u8>>>,
    tail: String,
    /// The stream's last non-empty line, whole.
    last_line: String,
}

impl StderrTail {
    pub(super) fn spawn(stderr: Option<ChildStderr>) -> Self {
        let Some(mut stderr) = stderr else {
            return Self {
                pending: None,
                tail: String::new(),
                last_line: String::new(),
            };
        };
        let (sender, pending) = sync_channel(1);
        std::thread::spawn(move || {
            let mut kept = Vec::new();
            let mut chunk = [0_u8; 1024];
            loop {
                match stderr.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(read) => {
                        kept.extend_from_slice(&chunk[..read]);
                        let excess = kept.len().saturating_sub(STDERR_TAIL_BYTES);
                        kept.drain(..excess);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            let _ = sender.send(kept);
        });
        Self {
            pending: Some(pending),
            tail: String::new(),
            last_line: String::new(),
        }
    }

    /// The last lines the stream carried, waiting briefly for it to close;
    /// empty when there were none or it stayed open. Control characters are
    /// dropped, because the text came from another host and ends up on a
    /// terminal.
    pub(super) fn settled(&mut self) -> &str {
        if let Some(pending) = self.pending.take()
            && let Ok(bytes) = pending.recv_timeout(STDERR_SETTLE_GRACE)
        {
            self.tail = quote_tail(&bytes);
            self.last_line = stderr_lines(&bytes).pop().unwrap_or_default();
        }
        &self.tail
    }

    /// The stream's last non-empty line, control characters dropped; empty
    /// when it carried none or stayed open.
    pub(super) fn last_line(&mut self) -> &str {
        self.settled();
        &self.last_line
    }
}

/// The session's stdin, owned by a thread so a write the destination never
/// drains cannot hold the caller past its deadline.
///
/// Each line is acknowledged once fully written and flushed; the thread ends
/// after the first failed write or when the session drops its sender, and a
/// write blocked on a killed child fails as soon as the pipe closes.
pub(super) struct RequestWriter {
    pub(super) outbox: SyncSender<Vec<u8>>,
    pub(super) acks: Receiver<std::io::Result<()>>,
}

impl RequestWriter {
    pub(super) fn spawn(mut stdin: std::process::ChildStdin) -> Self {
        let (outbox, pending) = sync_channel::<Vec<u8>>(1);
        let (acknowledge, acks) = sync_channel(1);
        std::thread::spawn(move || {
            for line in pending {
                let written = stdin.write_all(&line).and_then(|()| stdin.flush());
                let failed = written.is_err();
                if acknowledge.send(written).is_err() || failed {
                    break;
                }
            }
        });
        Self { outbox, acks }
    }
}

/// Read one line without ever holding more than the current cap.
///
/// The cap is re-read on every buffer refill rather than fixed per line, so a
/// phase change that raises it takes effect for a line the reader is already
/// blocked on. Invalid UTF-8 is an error, as it was for `read_line`.
pub(super) fn read_bounded_line(
    reader: &mut impl BufRead,
    cap: &AtomicU64,
) -> std::io::Result<BoundedLine> {
    let mut line: Vec<u8> = Vec::new();
    loop {
        let limit = cap.load(Ordering::Acquire);
        let chunk = match reader.fill_buf() {
            Ok(chunk) => chunk,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if chunk.is_empty() {
            if line.is_empty() {
                return Ok(BoundedLine::Eof);
            }
            break;
        }
        let (take, complete) = match chunk.iter().position(|byte| *byte == b'\n') {
            Some(newline) => (newline + 1, true),
            None => (chunk.len(), false),
        };
        if (line.len() + take) as u64 > limit {
            // Count only the current line bytes already visible in the fixed-size
            // read buffer. Never consume/drain further to find its end.
            return Ok(BoundedLine::TooLong {
                limit,
                observed_bytes_lower_bound: line.len() as u64 + take as u64,
            });
        }
        line.extend_from_slice(&chunk[..take]);
        reader.consume(take);
        if complete {
            break;
        }
    }
    String::from_utf8(line)
        .map(BoundedLine::Line)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

/// A stderr stream's non-empty lines, trimmed and with control characters
/// dropped, because the text came from another host and ends up on a
/// terminal.
fn stderr_lines(bytes: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(|line| {
            line.chars()
                .filter(|character| !character.is_control())
                .collect::<String>()
                .trim()
                .to_string()
        })
        .filter(|line| !line.is_empty())
        .collect()
}

fn quote_tail(bytes: &[u8]) -> String {
    let lines = stderr_lines(bytes);
    let quoted = lines[lines.len().saturating_sub(STDERR_TAIL_LINES)..].join(" | ");
    let skip = quoted.chars().count().saturating_sub(STDERR_TAIL_CHARS);
    quoted.chars().skip(skip).collect()
}
