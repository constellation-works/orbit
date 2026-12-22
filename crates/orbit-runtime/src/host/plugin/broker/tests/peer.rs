//! Peer checks against live processes. The same-namespace and ancestry cases
//! run anywhere; a foreign PID namespace needs Bubblewrap and is covered by
//! the real-sandbox tests in `sandbox.rs`.

#[cfg(target_os = "linux")]
mod namespace {}

use orbit_common::process::ancestry::{ProcessStartKey, process_start_key};
use std::process::{Child, Command, Stdio};

use crate::host::plugin::broker::peer::{Peer, descends_from, peer_unchanged};

struct Sleeper(Child);

impl Sleeper {
    fn spawn() -> Self {
        Self(
            Command::new("sleep")
                .arg("30")
                .stdin(Stdio::null())
                .spawn()
                .expect("spawn sleep"),
        )
    }

    fn key(&self) -> ProcessStartKey {
        process_start_key(self.0.id()).expect("sleeper start key")
    }
}

impl Drop for Sleeper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn own_key() -> ProcessStartKey {
    process_start_key(std::process::id()).expect("own start key")
}

#[test]
fn a_process_that_does_not_descend_from_the_anchor_is_refused() {
    let sibling = Sleeper::spawn();

    let refusal = descends_from(std::process::id(), sibling.key()).expect_err("not a descendant");

    assert!(refusal.contains("does not descend"), "{refusal}");
}

#[test]
fn an_anchor_whose_pid_was_reused_is_refused() {
    let mut stale = own_key();
    stale.starttime = stale.starttime.saturating_sub(1);

    let refusal = descends_from(std::process::id(), stale).expect_err("recycled anchor pid");

    assert!(refusal.contains("ended"), "{refusal}");
}

#[test]
fn a_peer_is_current_only_while_it_runs() {
    let mut sleeper = Sleeper::spawn();
    let peer = Peer {
        pid: sleeper.0.id(),
        start: sleeper.key(),
        #[cfg(target_os = "linux")]
        pidfd: None,
    };
    assert!(peer_unchanged(&peer), "a running peer is current");

    sleeper.0.kill().expect("end the sleeper");
    // Wait for the exit without reaping it, so its PID still has a record.
    // SAFETY: `siginfo_t` is plain data; all-zero is a valid value.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is writable for the call and the PID is our own child's.
    let waited = unsafe {
        libc::waitid(
            libc::P_PID,
            sleeper.0.id(),
            &raw mut info,
            libc::WEXITED | libc::WNOWAIT,
        )
    };
    assert_eq!(waited, 0, "{}", std::io::Error::last_os_error());
    assert!(!peer_unchanged(&peer), "an exited peer is not current");

    sleeper.0.wait().expect("reap the sleeper");
    assert!(!peer_unchanged(&peer), "a reaped peer is not current");
}
