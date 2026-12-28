//! One approved command line run with the `host` capability: `/bin/sh -c
//! <line>` under no profile (`docs/design/operator-act/2_design.md` §4.2),
//! or, for a line a pre-approved entry matched (§5.1), its words run
//! directly with no shell.
//!
//! It is the script run without its sandbox wrapper, and nothing else is
//! taken away: the same supervisor starts the shell in its own session, so
//! it has no controlling terminal, with a cleared environment set from the
//! request alone, no stdin, one capped log for stdout and stderr, and a
//! wall-clock bound that kills the whole process group. There is no scratch
//! directory to bound and no `RLIMIT_CPU` or `RLIMIT_NOFILE`: the line is
//! the operator's own command, as they would have pasted it.
//!
//! Only the act step calls this, for a line the operator approved. A
//! catalogue script runs through [`super::run_script_sandboxed`], which has
//! no unconfined mode.

use orbit_common::OrbitError;
use orbit_common::process::Launch;
use std::path::Path;
use std::time::Duration;

use super::{SCRIPT_LOG_CAP_BYTES, SCRIPT_TERMINATION_GRACE};

/// What a host line runs.
#[derive(Debug, Clone, Copy)]
pub enum HostLine<'a> {
    /// A line handed whole to the shell as `-c <line>`.
    Shell(&'a str),
    /// A program and its arguments, run directly. No shell reads them, so
    /// no word is expanded, split or joined to another command. The program
    /// is looked up on the request's `PATH`.
    Words(&'a [String]),
}

/// One line to run on the host.
#[derive(Debug, Clone, Copy)]
pub struct HostLineRequest<'a> {
    /// What runs.
    pub line: HostLine<'a>,
    /// The directory the shell starts in: absolute and physical.
    pub cwd: &'a Path,
    /// The shell's complete environment.
    pub env: &'a [(String, String)],
    /// The line's wall-clock limit.
    pub timeout: Duration,
    /// How the shell or program is started.
    pub launch: Launch<'a>,
}

/// How a line ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostLineEnd {
    Exited(i32),
    Signaled(i32),
    /// The timeout expired; the process group was killed.
    TimedOut,
}

/// What one line's run produced.
#[derive(Debug, Clone)]
pub struct HostLineRun {
    pub end: HostLineEnd,
    /// Stdout and stderr interleaved, capped at [`SCRIPT_LOG_CAP_BYTES`].
    /// Not redacted: the caller redacts before storing it.
    pub log: Vec<u8>,
    pub duration: Duration,
}

/// Run `request.line` and wait for it: a [`HostLine::Shell`] line through
/// [`orbit_types::workflow::activity_job::FREE_FORM_SHELL`], which is not a
/// login shell, so no profile file is read; [`HostLine::Words`] as its own
/// program.
pub fn run_host_line(request: HostLineRequest<'_>) -> Result<HostLineRun, OrbitError> {
    if !request.cwd.is_absolute() {
        return Err(OrbitError::InvalidInput(
            "a command line needs an absolute directory to run in".to_string(),
        ));
    }
    #[cfg(unix)]
    {
        let (command, launch_subject) = match request.line {
            HostLine::Shell(line) => {
                let mut command = std::process::Command::new(
                    orbit_types::workflow::activity_job::FREE_FORM_SHELL,
                );
                command.arg("-c").arg(line);
                (command, "the host shell")
            }
            HostLine::Words(words) => {
                let Some((program, args)) = words.split_first() else {
                    return Err(OrbitError::InvalidInput(
                        "a command line with no words has nothing to run".to_string(),
                    ));
                };
                let mut command = std::process::Command::new(program);
                command.args(args);
                (command, "the host program")
            }
        };
        let phase = super::supervise::Phase {
            launch_subject,
            env: request.env,
            cwd: request.cwd,
            timeout: request.timeout,
            size: None,
            stdin: None,
            stdout_cap: None,
            grace: SCRIPT_TERMINATION_GRACE,
            limits: None,
            launch: request.launch,
        };
        let mut log = super::supervise::BuildLog::with_cap(SCRIPT_LOG_CAP_BYTES);
        let started = std::time::Instant::now();
        let run = super::supervise::run_phase(command, (), &phase, &mut log)?;
        let end = match run.end {
            super::BuildPhaseEnd::Exited(code) => HostLineEnd::Exited(code),
            super::BuildPhaseEnd::Signaled(signal) => HostLineEnd::Signaled(signal),
            super::BuildPhaseEnd::TimedOut => HostLineEnd::TimedOut,
            super::BuildPhaseEnd::BuildDirCapExceeded => {
                return Err(OrbitError::Execution(
                    "a command line has no directory cap, yet its run ended on one".to_string(),
                ));
            }
        };
        Ok(HostLineRun {
            end,
            log: log.render(),
            duration: started.elapsed(),
        })
    }
    #[cfg(not(unix))]
    {
        Err(OrbitError::PolicyDenied(
            "a command line runs only on a Unix host".to_string(),
        ))
    }
}
