//! Stopping the processes that the shell and script steps of a run left
//! running.
//!
//! Each of them leads a process group of its own. The worker passes a SIGTERM
//! on to that group, and the leader may end on it while a program it started
//! does not. Once the leader is gone, nothing proves whose group the number
//! names, so the group is bound before the worker is signalled.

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
use crate::runtime::audit::run::OpenStepProcess;

/// The step children of one run, bound while their leaders can be verified.
pub(super) struct StepChildren<'a> {
    stored: &'a Stored,
    run_id: &'a str,
    bound: Vec<(OpenStepProcess, StepGroup)>,
}

impl<'a> StepChildren<'a> {
    /// Bind the step children `run_id` has open. One that cannot be bound now
    /// is looked at again by [`stop`](Self::stop), which reports it.
    pub(super) fn bind(stored: &'a Stored, run_id: &'a str) -> Self {
        let bound = stored
            .open_step_processes(run_id)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|process| {
                let group = StepGroup::bind(&process).ok().flatten()?;
                Some((process, group))
            })
            .collect();
        Self {
            stored,
            run_id,
            bound,
        }
    }

    /// Stop the bound children, then those that were recorded since. All are
    /// tried before the first failure is reported.
    pub(super) fn stop(self) -> Result<(), OrbitError> {
        let mut outcome = Ok(());
        let mut known = Vec::new();
        for (process, group) in self.bound {
            outcome = outcome.and(group.stop());
            known.push(process);
        }
        let open = self
            .stored
            .open_step_processes(self.run_id)
            .map_err(|error| OrbitError::RunProviderTeardownUnconfirmed {
                pid: None,
                reason: format!("could not read step process evidence: {error}"),
            })?;
        for process in open.iter().filter(|process| !known.contains(process)) {
            outcome = outcome.and(match StepGroup::bind(process) {
                Ok(Some(group)) => group.stop(),
                Ok(None) => Ok(()),
                Err(error) => Err(error),
            });
        }
        outcome
    }
}

/// One step child's process group: its leader and every member seen in it,
/// each bound to its identity.
struct StepGroup {
    leader: u32,
    members: Vec<(u32, BoundProcess)>,
}

impl StepGroup {
    /// `None` when nothing of the child is left.
    ///
    /// # Errors
    /// Fails when the leader cannot be verified, or is gone while its group
    /// still runs.
    fn bind(process: &OpenStepProcess) -> Result<Option<Self>, OrbitError> {
        let pid = process.pid;
        let token = process.pid_start_time.as_deref();
        let unverified = || OrbitError::RunProviderTeardownUnconfirmed {
            pid: Some(pid),
            reason: "liveness or identity of a shell or script step's process could not be \
                     verified; no signal sent"
                .to_string(),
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

    /// The leader last, so that it can still reap its children.
    fn signal(&self, signal: libc::c_int) {
        let (leader, others): (Vec<_>, Vec<_>) = self
            .members
            .iter()
            .partition(|(pid, _)| *pid == self.leader);
        for (pid, member) in others.into_iter().chain(leader) {
            if let Err(error) = member.signal(signal) {
                tracing::debug!(pid, signal, %error, "step process not signalled");
            }
        }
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
    fn stop(mut self) -> Result<(), OrbitError> {
        for signal in [libc::SIGTERM, libc::SIGKILL] {
            let deadline = Instant::now() + RUN_OWNER_TERMINATION_GRACE;
            let mut due = true;
            while Instant::now() < deadline {
                // A process missed or not signalled here is still running
                // when the group is checked, so it cannot pass for stopped.
                if let Err(error) = self.adopt() {
                    tracing::debug!(leader = self.leader, %error, "step group not read");
                }
                if self.exited() {
                    return Ok(());
                }
                if due {
                    self.signal(signal);
                }
                // What a member starts to clean up gets no SIGTERM of its own.
                due = signal == libc::SIGKILL;
                thread::sleep(RUN_OWNER_TERMINATION_POLL);
            }
        }
        if self.exited() {
            return Ok(());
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
