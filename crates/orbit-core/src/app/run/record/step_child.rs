//! Stopping the agent processes and shell/script step processes that a run
//! left running.
//!
//! Each of them leads a process group of its own. The leader may end on
//! SIGTERM while a program it started ignores it. Once the leader is gone,
//! nothing proves whose group the number names, so every open process and its
//! group are bound before the worker is signalled.

use orbit_common::OrbitError;
use orbit_common::process::identity::{
    PidNamespaceScope, ProcessLiveness, pid_namespace_scope, probe_process_liveness,
    process_is_alive, token_is_from_another_boot,
};
use orbit_common::process::signal::{BoundProcess, process_group_members};
use std::io;
use std::thread;
use std::time::Instant;

use super::owner::{
    RUN_OWNER_TERMINATION_GRACE, RUN_OWNER_TERMINATION_POLL, process_group_is_alive,
};
use crate::runtime::Stored;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChildKind {
    Provider,
    Step,
}

impl ChildKind {
    fn unverified_reason(self) -> &'static str {
        match self {
            Self::Provider => "provider liveness or identity could not be verified; no signal sent",
            Self::Step => {
                "liveness or identity of a shell or script step's process could not be \
                 verified; no signal sent"
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RecordedChild {
    kind: ChildKind,
    pid: u32,
    pid_start_time: Option<String>,
}

/// The open agent processes and shell/script step children of one run, bound
/// while their leaders can be verified.
pub(super) struct RunChildren<'a> {
    stored: &'a Stored,
    run_id: &'a str,
    bound: Vec<(RecordedChild, ChildGroup)>,
}

impl<'a> RunChildren<'a> {
    /// Bind the agent and step children `run_id` has open. One that cannot be
    /// bound now is looked at again by [`stop`](Self::stop), which reports it.
    pub(super) fn bind(stored: &'a Stored, run_id: &'a str) -> Self {
        let providers = open_provider_children(stored, run_id).unwrap_or_default();
        let steps = open_step_children(stored, run_id).unwrap_or_default();
        let bound = providers
            .into_iter()
            .chain(steps)
            .filter_map(|child| {
                let group = ChildGroup::bind(&child).ok().flatten()?;
                Some((child, group))
            })
            .collect();
        Self {
            stored,
            run_id,
            bound,
        }
    }

    /// Stop the bound children, then those that were recorded since, returning
    /// how many agent processes were stopped. All are tried before the first
    /// failure is reported.
    pub(super) fn stop(self) -> Result<usize, OrbitError> {
        let mut outcome: Result<usize, OrbitError> = Ok(0);
        let mut known = Vec::new();
        for (child, group) in self.bound {
            outcome = combine(outcome, group.stop(), child.kind);
            known.push(child);
        }
        // Read both sources before failing so both kinds are still tried even
        // when one audit read fails.
        let providers = open_provider_children(self.stored, self.run_id);
        let steps = open_step_children(self.stored, self.run_id);
        for open in [providers, steps] {
            match open {
                Ok(children) => {
                    for child in children {
                        if known.contains(&child) {
                            continue;
                        }
                        let stopped = match ChildGroup::bind(&child) {
                            Ok(Some(group)) => group.stop(),
                            Ok(None) => Ok(false),
                            Err(error) => Err(error),
                        };
                        outcome = combine(outcome, stopped, child.kind);
                        known.push(child);
                    }
                }
                Err(error) => {
                    if outcome.is_ok() {
                        outcome = Err(error);
                    }
                }
            }
        }
        outcome
    }
}

/// One child's process group: its leader and every member seen in it, each
/// bound to its identity.
struct ChildGroup {
    leader: u32,
    members: Vec<(u32, BoundProcess)>,
}

impl ChildGroup {
    /// `None` when nothing of the child is left.
    ///
    /// # Errors
    /// Fails when the leader cannot be verified, or is gone while its group
    /// still runs.
    fn bind(process: &RecordedChild) -> Result<Option<Self>, OrbitError> {
        let pid = process.pid;
        let token = process.pid_start_time.as_deref();
        let unverified = || OrbitError::RunProviderTeardownUnconfirmed {
            pid: Some(pid),
            reason: process.kind.unverified_reason().to_string(),
        };
        // SAFETY: `getpgrp` takes no arguments and only reads this process's
        // group id.
        let own_group = unsafe { libc::getpgrp() };
        if pid <= 1
            || pid > i32::MAX as u32
            || pid == std::process::id()
            || pid as libc::pid_t == own_group
            || pid_namespace_scope(token) == PidNamespaceScope::Foreign
        {
            return Err(unverified());
        }
        // A missing token verifies nothing, as an unversioned one does.
        match BoundProcess::bind(pid, Some(token.unwrap_or_default())) {
            Ok(Some(leader)) => {
                let mut group = Self {
                    leader: pid,
                    members: vec![(pid, leader)],
                };
                group.adopt()?;
                if group.members.len() == 1 && !group.members[0].1.is_alive()? {
                    return if group_left_behind(pid, token) {
                        Err(incomplete(pid, false, false))
                    } else {
                        Ok(None)
                    };
                }
                Ok(Some(group))
            }
            // A process of another user cannot be bound, but its start time may
            // still prove that it is not the child.
            Err(_) if probe_process_liveness(pid, token) != ProcessLiveness::Exited => {
                Err(unverified())
            }
            _ if group_left_behind(pid, token) => Err(incomplete(pid, false, false)),
            _ => Ok(None),
        }
    }

    /// Whether a known member is still in the group.
    fn is_held(&self) -> io::Result<bool> {
        for (_, member) in &self.members {
            if member.process_group()? == Some(self.pgid()) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn knows(&self, pid: u32) -> io::Result<bool> {
        for (known, member) in &self.members {
            if *known == pid && member.is_alive()? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether every known member is gone and none is left that is not known.
    fn exited(&self) -> bool {
        self.members
            .iter()
            .all(|(_, member)| matches!(member.is_alive(), Ok(false)))
            && !group_left_behind(self.leader, None)
    }

    /// The leader last, so that it can still reap its children. Returns whether
    /// at least one live member received the signal.
    fn signal(&self, signal: libc::c_int) -> bool {
        let (leader, others): (Vec<_>, Vec<_>) = self
            .members
            .iter()
            .partition(|(pid, _)| *pid == self.leader);
        let mut signalled = false;
        for (pid, member) in others.into_iter().chain(leader) {
            match member.signal(signal) {
                Ok(sent) => signalled |= sent,
                Err(error) => {
                    tracing::debug!(pid, signal, %error, "child process not signalled");
                }
            }
        }
        signalled
    }

    fn pgid(&self) -> libc::pid_t {
        self.leader as libc::pid_t
    }

    /// Bind the processes that joined the group since it was last read.
    ///
    /// The number names this group for as long as one known member is in it:
    /// the kernel gives it to no other group before the last one has left.
    fn adopt(&mut self) -> io::Result<()> {
        if !self.is_held()? {
            return Ok(());
        }
        let mut joined = Vec::new();
        for pid in process_group_members(self.pgid())? {
            if self.knows(pid)? {
                continue;
            }
            if let Some(process) = BoundProcess::bind(pid, None)?
                && process.process_group()? == Some(self.pgid())
            {
                joined.push((pid, process));
            }
        }
        if self.is_held()? {
            self.members.append(&mut joined);
        }
        Ok(())
    }

    /// SIGTERM, a grace, then SIGKILL until nothing of the group is left.
    /// Returns whether any live member was signalled by this stop.
    fn stop(mut self) -> Result<bool, OrbitError> {
        let mut signalled = false;
        for signal in [libc::SIGTERM, libc::SIGKILL] {
            let deadline = Instant::now() + RUN_OWNER_TERMINATION_GRACE;
            let mut due = true;
            while Instant::now() < deadline {
                // A process missed or not signalled here is still running
                // when the group is checked, so it cannot pass for stopped.
                if let Err(error) = self.adopt() {
                    tracing::debug!(leader = self.leader, %error, "child group not read");
                }
                if self.exited() {
                    return Ok(signalled);
                }
                if due {
                    signalled |= self.signal(signal);
                }
                // What a member starts to clean up gets no SIGTERM of its own.
                due = signal == libc::SIGKILL;
                thread::sleep(RUN_OWNER_TERMINATION_POLL);
            }
        }
        if self.exited() {
            return Ok(signalled);
        }
        let leader_alive = self
            .members
            .iter()
            .any(|(pid, member)| *pid == self.leader && member.is_alive().unwrap_or(true));
        Err(incomplete(self.leader, true, leader_alive))
    }
}

/// Whether the group that `leader` led still runs. The caller knows that the
/// leader is gone; `token` is its recorded start identity.
///
/// A group from another boot is gone. So is one whose number a living process
/// has: the kernel gives out no number that a group still uses.
pub(super) fn group_left_behind(leader: u32, token: Option<&str>) -> bool {
    !token.is_some_and(token_is_from_another_boot)
        && process_group_is_alive(leader as libc::pid_t)
        && !process_is_alive(leader)
}

fn open_provider_children(stored: &Stored, run_id: &str) -> Result<Vec<RecordedChild>, OrbitError> {
    let processes = stored
        .collect_run_provider_processes_with(run_id, |_, _| ProcessLiveness::Unknown)
        .map_err(|error| OrbitError::RunProviderTeardownUnconfirmed {
            pid: None,
            reason: format!("could not read provider process evidence: {error}"),
        })?;
    Ok(processes
        .into_iter()
        .filter(|process| !process.finished)
        .map(|process| RecordedChild {
            kind: ChildKind::Provider,
            pid: process.pid,
            pid_start_time: process.pid_start_time,
        })
        .collect())
}

fn open_step_children(stored: &Stored, run_id: &str) -> Result<Vec<RecordedChild>, OrbitError> {
    let processes = stored.open_step_processes(run_id).map_err(|error| {
        OrbitError::RunProviderTeardownUnconfirmed {
            pid: None,
            reason: format!("could not read step process evidence: {error}"),
        }
    })?;
    Ok(processes
        .into_iter()
        .map(|process| RecordedChild {
            kind: ChildKind::Step,
            pid: process.pid,
            pid_start_time: process.pid_start_time,
        })
        .collect())
}

fn combine(
    outcome: Result<usize, OrbitError>,
    stopped: Result<bool, OrbitError>,
    kind: ChildKind,
) -> Result<usize, OrbitError> {
    match (outcome, stopped) {
        (Ok(count), Ok(true)) if kind == ChildKind::Provider => Ok(count + 1),
        (Ok(count), Ok(_)) => Ok(count),
        (Err(first), _) => Err(first),
        (Ok(_), Err(error)) => Err(error),
    }
}

fn incomplete(leader: u32, signalled: bool, leader_alive: bool) -> OrbitError {
    OrbitError::RunCancellationIncomplete {
        pid: leader,
        pgid: Some(leader as libc::pid_t),
        term_sent: signalled,
        kill_sent: signalled,
        leader_alive,
        group_alive: true,
    }
}
