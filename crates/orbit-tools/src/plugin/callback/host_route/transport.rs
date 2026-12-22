//! The route's sockets: passing a call stream over the datagram route,
//! taking one off it, and the length-prefixed frames a stream carries.

use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::ops::{Deref, DerefMut};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::{UnixDatagram, UnixStream};
use std::time::{Duration, Instant};

/// How long the host waits for a connected caller's request frame and for
/// a caller to take a frame, and how long a recheck waits in all.
pub(super) const FRAME_TIMEOUT: Duration = Duration::from_secs(30);

/// Room for a handful of descriptors, aligned for `cmsghdr`.
type ControlBuffer = [u64; 8];

/// A call stream the host took off the route.
///
/// Letting go of it ends the stream for its caller in so many words, by
/// shutting it down, whichever way the host lets go: an answer delivered, a
/// call refused unread, a queue closed or a worker unwinding. A caller that
/// still holds the end it passed ([`PassedEnd`]) would otherwise never read
/// the end of a stream its host only closed.
pub(super) struct CallStream(UnixStream);

impl Deref for CallStream {
    type Target = UnixStream;

    fn deref(&self) -> &UnixStream {
        &self.0
    }
}

impl DerefMut for CallStream {
    fn deref_mut(&mut self) -> &mut UnixStream {
        &mut self.0
    }
}

impl Drop for CallStream {
    fn drop(&mut self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

/// The end of a call stream this process passed to its host, for as long
/// as the host may not have taken it.
///
/// Darwin's collector of unreachable Unix sockets treats a socket whose
/// only reference is a rights message as garbage when it runs while that
/// message is being received, and empties it: the host then reads the end
/// of a stream whose request was written in full. Holding this end until
/// the host's first frame arrives keeps the socket referenced for that
/// whole window. The cost is one this kernel imposes: a host that dies
/// before its first frame is noticed only when the call's wait runs out,
/// since the stream it left is still open here. Other kernels keep an
/// in-flight socket intact, so there the end is closed once it is passed
/// and a lost host is read as the end of the stream at once.
pub(super) struct PassedEnd(Option<UnixStream>);

impl PassedEnd {
    /// Take over `theirs` once the route has it.
    pub(super) fn sent(theirs: UnixStream) -> Self {
        Self(cfg!(target_os = "macos").then_some(theirs))
    }

    /// The host has written on the stream, or the wait for it is over.
    pub(super) fn release(&mut self) {
        self.0 = None;
    }
}

pub(super) fn descriptor_is_datagram_socket(fd: RawFd) -> bool {
    let mut kind: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `kind` and `len` are valid for writes of the sizes passed; a
    // closed number or one that is not a socket fails with `EBADF` or
    // `ENOTSOCK`.
    let status = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            (&raw mut kind).cast(),
            &raw mut len,
        )
    };
    status == 0 && kind == libc::SOCK_DGRAM
}

/// Pass `fd` to the host over the route, waiting until `deadline` for
/// room on it. The route is one socket every descendant shares, so the
/// wait is this call's own: nothing is set on the socket itself.
pub(super) fn send_descriptor(
    route: &UnixDatagram,
    fd: RawFd,
    deadline: Instant,
) -> io::Result<()> {
    let mut byte = [0u8; 1];
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: byte.len(),
    };
    let mut control: ControlBuffer = [0; 8];
    let fd_len = std::mem::size_of::<libc::c_int>() as libc::c_uint;
    loop {
        // SAFETY: the header, iovec and control buffer outlive the call;
        // the control buffer is aligned for `cmsghdr` and larger than
        // `CMSG_SPACE(sizeof(int))`, so the one header written fits.
        let sent = unsafe {
            let mut message: libc::msghdr = std::mem::zeroed();
            message.msg_iov = &raw mut iov;
            message.msg_iovlen = 1;
            message.msg_control = control.as_mut_ptr().cast();
            message.msg_controllen = libc::CMSG_SPACE(fd_len) as _;
            let header = libc::CMSG_FIRSTHDR(&raw const message);
            if header.is_null() {
                return Err(io::Error::other("no room for the descriptor header"));
            }
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(fd_len) as _;
            libc::CMSG_DATA(header)
                .cast::<libc::c_int>()
                .write_unaligned(fd);
            libc::sendmsg(route.as_raw_fd(), &raw const message, libc::MSG_DONTWAIT)
        };
        if sent >= 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        // macOS reports a full datagram queue as `ENOBUFS`.
        let full = error.kind() == io::ErrorKind::WouldBlock
            || error.raw_os_error() == Some(libc::ENOBUFS);
        if !full && error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the host route stayed full",
            ));
        }
        std::thread::sleep(remaining.min(Duration::from_millis(10)));
    }
}

/// One message off the route: the stream the caller passed, if it passed
/// exactly what a caller passes. Any other descriptor is closed.
pub(super) fn receive_connection(socket: &UnixDatagram) -> io::Result<Option<CallStream>> {
    let mut byte = [0u8; 1];
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: byte.len(),
    };
    let mut control: ControlBuffer = [0; 8];
    #[cfg(target_os = "linux")]
    let flags = libc::MSG_CMSG_CLOEXEC;
    #[cfg(not(target_os = "linux"))]
    let flags = 0;
    let mut received = Vec::new();
    // SAFETY: the header, iovec and control buffer outlive the call, and
    // every descriptor the kernel installed is taken into an `OwnedFd`
    // exactly once, so none is leaked or closed twice.
    unsafe {
        let mut message: libc::msghdr = std::mem::zeroed();
        message.msg_iov = &raw mut iov;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen = std::mem::size_of::<ControlBuffer>() as _;
        if libc::recvmsg(socket.as_raw_fd(), &raw mut message, flags) < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut header = libc::CMSG_FIRSTHDR(&raw const message);
        while !header.is_null() {
            if (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS {
                let data = libc::CMSG_DATA(header).cast::<libc::c_int>();
                let payload = (*header).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                for index in 0..payload / std::mem::size_of::<libc::c_int>() {
                    received.push(OwnedFd::from_raw_fd(data.add(index).read_unaligned()));
                }
            }
            header = libc::CMSG_NXTHDR(&raw const message, header);
        }
    }
    if received.len() != 1 {
        return Ok(None);
    }
    let fd = received.remove(0);
    #[cfg(not(target_os = "linux"))]
    {
        // SAFETY: `fd` is open and owned here.
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    if !descriptor_is_stream_socket(fd.as_raw_fd()) {
        return Ok(None);
    }
    Ok(Some(CallStream(UnixStream::from(fd))))
}

fn descriptor_is_stream_socket(fd: RawFd) -> bool {
    let mut kind: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: as in `descriptor_is_datagram_socket`.
    let status = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            (&raw mut kind).cast(),
            &raw mut len,
        )
    };
    status == 0 && kind == libc::SOCK_STREAM
}

pub(super) fn read_frame(reader: &mut impl Read, limit: u32) -> io::Result<Vec<u8>> {
    let mut header = [0u8; 4];
    reader.read_exact(&mut header)?;
    let declared = u32::from_be_bytes(header);
    if declared > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame of {declared} bytes is over the {limit}-byte bound"),
        ));
    }
    let mut body = vec![0u8; declared as usize];
    reader.read_exact(&mut body)?;
    Ok(body)
}

pub(super) fn write_frame(writer: &mut impl Write, body: &[u8]) -> io::Result<()> {
    let declared = u32::try_from(body.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "frame body too large"))?;
    writer.write_all(&declared.to_be_bytes())?;
    writer.write_all(body)?;
    writer.flush()
}
