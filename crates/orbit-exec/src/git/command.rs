use orbit_common::security::child_env::AGENT_SUBPROCESS_BASELINE_VARS;
use orbit_common::{Env, OrbitError, env_vars};
use std::io::Read;
use std::path::Path;
use std::process::Child;

use crate::{
    EnvironmentMode, ExecRequest, NoSandbox, ProcessStopCause, Sandbox, StdinMode, run_process,
    run_process_streaming_stdout, run_process_supervised_bytes,
};

/// A Git invocation with the caller's resolved process inputs and time budget.
pub struct Command<'a> {
    env: &'a Env,
    dir: &'a Path,
    args: &'a [&'a str],
    timeout_ms: u64,
}

impl<'a> Command<'a> {
    pub fn new(env: &'a Env, dir: &'a Path, args: &'a [&'a str], timeout_ms: u64) -> Self {
        Self {
            env,
            dir,
            args,
            timeout_ms,
        }
    }

    /// Build the same supervised request for callers with their own retry loop.
    pub fn request(&self) -> Result<ExecRequest, OrbitError> {
        self.request_with_env(&[])
    }

    /// Capture text without trimming whitespace.
    pub fn run(&self, extra_env: &[(&str, &str)]) -> Result<Outcome<String>, OrbitError> {
        let request = self.request_with_env(extra_env)?;
        self.capture_text(&request, &NoSandbox)
    }

    /// Run with a caller-owned scratch index, preserving the native path in
    /// the child's environment. Capture text without trimming whitespace.
    pub fn run_with_index(
        &self,
        index: &Path,
        stdin: Option<&[u8]>,
    ) -> Result<Outcome<String>, OrbitError> {
        let mut request = self.request()?;
        if let Some(bytes) = stdin {
            request.stdin_mode = StdinMode::Bytes(bytes.to_vec());
        }
        self.capture_text(&request, &GitIndex(index))
    }

    /// Stream exact bytes for Git paths, patches and fingerprints.
    pub fn run_bytes(
        &self,
        stdin: Option<&[u8]>,
        extra_env: &[(&str, &str)],
    ) -> Result<Outcome<Vec<u8>>, OrbitError> {
        let mut request = self.request_with_env(extra_env)?;
        if let Some(bytes) = stdin {
            request.stdin_mode = StdinMode::Bytes(bytes.to_vec());
        }
        let (result, stdout) =
            run_process_streaming_stdout(self.env, &request, &NoSandbox, |mut pipe| {
                let mut bytes = Vec::new();
                pipe.read_to_end(&mut bytes)
                    .map_err(|error| OrbitError::Execution(format!("read Git stdout: {error}")))?;
                Ok(bytes)
            })?;
        Ok(Outcome {
            stdout,
            stderr: result.stderr,
            success: result.success,
            timed_out: result.timed_out,
            timeout_ms: self.timeout_ms,
            exit_code: result.exit_code,
        })
    }

    /// Capture a bounded worktree inventory. Only a Git version without
    /// `worktree list -z` support can request the caller's fallback format.
    pub fn worktree_output(&self) -> Result<Option<Vec<u8>>, OrbitError> {
        let output = run_process_supervised_bytes(self.env, &self.request()?, &NoSandbox)?;
        if output.timed_out {
            return Err(timeout_error(
                self.dir,
                self.args,
                self.timeout_ms,
                &output.stderr,
            ));
        }
        if output.stop_causes.iter().any(is_output_capture_limit) {
            return Err(OrbitError::Execution(format!(
                "git {} output exceeded the capture limit in '{}'; worktree inventory is inconclusive: {}",
                self.args.join(" "),
                self.dir.display(),
                output.stderr.trim()
            )));
        }
        if output.success {
            Ok(Some(output.stdout))
        } else if self.args.last() == Some(&"-z")
            && orbit_common::fs::git::unsupported_worktree_z(output.stderr.as_bytes())
        {
            Ok(None)
        } else {
            Err(failure_error(
                self.dir,
                self.args,
                output.exit_code,
                &output.stderr,
            ))
        }
    }

    fn capture_text(
        &self,
        request: &ExecRequest,
        sandbox: &dyn Sandbox,
    ) -> Result<Outcome<String>, OrbitError> {
        let result = run_process(self.env, request, sandbox)?;
        Ok(Outcome {
            stdout: result.stdout,
            stderr: result.stderr,
            success: result.success,
            timed_out: result.timed_out,
            timeout_ms: self.timeout_ms,
            exit_code: result.exit_code,
        })
    }

    fn request_with_env(&self, extra_env: &[(&str, &str)]) -> Result<ExecRequest, OrbitError> {
        orbit_common::fs::git::require_network_auth(self.env, self.args)?;
        let mut environment = git_environment(self.env);
        environment.extend(
            extra_env
                .iter()
                .map(|(key, value)| ((*key).to_string(), (*value).to_string())),
        );
        Ok(ExecRequest {
            program: "git".to_string(),
            args: git_args(self.args),
            current_dir: Some(self.dir.to_string_lossy().into_owned()),
            timeout_ms: Some(self.timeout_ms),
            stdin_mode: StdinMode::Null,
            environment_mode: EnvironmentMode::ClearAndSet(environment),
            debug: false,
        })
    }
}

struct GitIndex<'a>(&'a Path);

impl Sandbox for GitIndex<'_> {
    fn validate(&self, req: &ExecRequest) -> Result<(), OrbitError> {
        NoSandbox.validate(req)
    }

    fn spawn(&self, req: &ExecRequest) -> Result<Child, OrbitError> {
        // Add the native path to the same cleared environment used by other
        // Git children. ExecRequest's text environment cannot carry it.
        crate::process::command(req)
            .env("GIT_INDEX_FILE", self.0)
            .spawn()
            .map_err(|error| {
                OrbitError::Execution(format!("failed to spawn `{}`: {error}", req.program))
            })
    }
}

/// Git child result with a separate supervisor timeout verdict.
#[derive(Debug, Clone)]
pub struct Outcome<T> {
    pub stdout: T,
    pub stderr: String,
    pub success: bool,
    pub timed_out: bool,
    pub timeout_ms: u64,
    pub exit_code: Option<i32>,
}

impl<T> Outcome<T> {
    /// Require success and preserve the diagnostic for a timeout or failed exit.
    pub fn checked(self, dir: &Path, args: &[&str]) -> Result<T, OrbitError> {
        if self.timed_out {
            return Err(timeout_error(dir, args, self.timeout_ms, &self.stderr));
        }
        if !self.success {
            return Err(failure_error(dir, args, self.exit_code, &self.stderr));
        }
        Ok(self.stdout)
    }
}

/// Describe a failed Git exit, including any supervisor diagnostic.
pub fn failure_error(
    current_dir: &Path,
    args: &[&str],
    exit_code: Option<i32>,
    stderr: &str,
) -> OrbitError {
    // Signal termination is reported by the process supervisor on stderr.
    // An absent code alone must not be guessed to mean a signal: cancellation
    // and output-capture limits also return no exit code.
    let status = exit_code
        .map(|code| format!("exit status: {code}"))
        .unwrap_or_else(|| "no exit code".to_string());
    OrbitError::Execution(format!(
        "git {} failed in '{}' ({status}): {}",
        args.join(" "),
        current_dir.display(),
        stderr.trim()
    ))
}

/// Preserve the typed deadline verdict used by delivery recovery.
pub fn timeout_error(
    current_dir: &Path,
    args: &[&str],
    timeout_ms: u64,
    stderr: &str,
) -> OrbitError {
    OrbitError::ExecutionTimeout {
        timeout_ms,
        message: format!(
            "git {} timed out after {timeout_ms}ms in '{}': {}",
            args.join(" "),
            current_dir.display(),
            stderr.trim()
        ),
    }
}

fn is_output_capture_limit(cause: &ProcessStopCause) -> bool {
    match cause {
        ProcessStopCause::OutputCaptureLimit { .. } => true,
        ProcessStopCause::Requested { .. }
        | ProcessStopCause::InterruptedSignal { .. }
        | ProcessStopCause::TerminationStatus { .. }
        | ProcessStopCause::Periodic => false,
    }
}

/// Git needs the SSH agent socket for authenticated remotes. Only the
/// allowlisted baseline and socket enter the default child environment.
fn git_environment(process_env: &Env) -> Vec<(String, String)> {
    let mut environment: Vec<_> = AGENT_SUBPROCESS_BASELINE_VARS
        .iter()
        .copied()
        .chain([env_vars::SSH_AUTH_SOCK])
        .filter_map(|name| {
            process_env
                .var(name)
                .and_then(std::ffi::OsStr::to_str)
                .map(|value| (name.to_owned(), value.to_owned()))
        })
        .collect();
    // Git stderr drives retry classification. LANGUAGE can override gettext's
    // locale selection, so never admit it and replace the parent's LC_ALL.
    environment.retain(|(name, _)| name != env_vars::LC_ALL && name != "LANGUAGE");
    environment.push((env_vars::LC_ALL.to_string(), "C".to_string()));
    environment.push(("GIT_OPTIONAL_LOCKS".to_string(), "0".to_string()));
    environment
}

fn git_args(args: &[&str]) -> Vec<String> {
    // Command-line configuration wins over tracked hooksPath configuration.
    // Disable automatic maintenance too: it may launch additional Git children.
    // Porcelain status and diff never recurse into a gitlink's checkout, whose
    // own repository config (a filter, fsmonitor or hook) an agent could plant.
    let mut secured = vec![
        "-c".to_string(),
        "core.hooksPath=/dev/null".to_string(),
        "-c".to_string(),
        "core.fsmonitor=false".to_string(),
        "-c".to_string(),
        "gc.auto=0".to_string(),
        "-c".to_string(),
        "diff.ignoreSubmodules=all".to_string(),
    ];
    if let Some((command, rest)) = args.split_first()
        && matches!(*command, "commit" | "push")
    {
        secured.extend([(*command).to_string(), "--no-verify".to_string()]);
        secured.extend(rest.iter().map(|arg| (*arg).to_string()));
    } else {
        secured.extend(args.iter().map(|arg| (*arg).to_string()));
    }
    secured
}
