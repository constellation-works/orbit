use orbit_common::OrbitError;
use orbit_common::env_vars;
use orbit_common::security::child_env::AGENT_SUBPROCESS_BASELINE_VARS;
use orbit_exec::{
    EnvironmentMode, ExecRequest, NoSandbox, ProcessStopCause, StdinMode, run_process,
    run_process_streaming_stdout, run_process_supervised_bytes,
};
use serde_json::Value;
use std::io::Read;
use std::path::Path;

use super::timeout::{command_timeout, git_timeout_error};
use crate::context::VcsEnvironment;

/// Git diff flags for producing self-contained patches that recreate binary
/// changes and exact text lines regardless of user diff configuration.
pub(crate) const BINARY_PATCH_DIFF_ARGS: &[&str] = &[
    "--binary",
    "--full-index",
    "--no-renames",
    "--no-color",
    "--src-prefix=a/",
    "--dst-prefix=b/",
    "--no-ext-diff",
    "--no-textconv",
];

/// Captured Git child result, including timeout vs ordinary failure.
#[derive(Debug, Clone)]
pub(crate) struct GitOutcome {
    pub stdout: String,
    pub stderr: String,
    pub success: bool,
    pub timed_out: bool,
    pub timeout_ms: u64,
    pub exit_code: Option<i32>,
}

/// Raw stdout for Git commands whose output is a fingerprint input. The
/// timeout verdict is structural; stderr remains diagnostic text only.
pub(crate) struct GitBytesOutcome {
    pub stdout: Vec<u8>,
    pub stderr: String,
    pub success: bool,
    pub timed_out: bool,
    pub timeout_ms: u64,
    pub exit_code: Option<i32>,
}

/// How a run resolves its configured base branch.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BaseSyncMode {
    /// Read the checkout's local branch.
    Local,
    /// Fetch and read the remote-tracking branch.
    #[default]
    Remote,
}

impl BaseSyncMode {
    /// Parse the job input's base sync mode. Missing, non-string and empty
    /// values use remote sync, matching the delivery input contract.
    pub fn from_input(input: &Value) -> Result<Self, OrbitError> {
        input
            .get("base_sync")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .parse()
    }
}

impl std::str::FromStr for BaseSyncMode {
    type Err = OrbitError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim() {
            "" | "remote" => Ok(Self::Remote),
            "local" => Ok(Self::Local),
            other => Err(OrbitError::InvalidInput(format!(
                "input.base_sync must be 'local' or 'remote', got '{other}'"
            ))),
        }
    }
}

impl<'de> serde::Deserialize<'de> for BaseSyncMode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = <String as serde::Deserialize>::deserialize(deserializer)?;
        value.parse().map_err(serde::de::Error::custom)
    }
}

/// NUL-delimited Git path records read from raw stdout bytes, split by
/// whether each name is exact UTF-8 text.
#[derive(Debug, Default)]
pub(crate) struct ExactPaths {
    /// Records whose bytes are valid UTF-8, unchanged.
    pub paths: Vec<String>,
    /// Records whose bytes are not UTF-8, rendered with
    /// [`slice::escape_ascii`] for diagnostics only (for example
    /// `loose-\xff.pyc`). Such a rendering never names the native path.
    pub unrepresentable: Vec<String>,
}

/// A URL argument that reaches `push_url` itself, without Git applying
/// `url.*.insteadOf` to the already-resolved push URL a second time.
///
/// `git remote get-url --push` resolves `pushInsteadOf` (and, when no
/// push-specific rule matches, `insteadOf`) exactly once, as `git push
/// origin` does. Passing that resolved URL to `ls-remote` or `fetch`
/// would apply `insteadOf` again and can name a different repository
/// [ORB-17686]. The probe URL appends a suffix segment so an ephemeral
/// identity rewrite for it is strictly longer — and therefore wins —
/// over every `insteadOf` rule whose value is a prefix of `push_url`.
/// The identity rewrite maps the probe URL back to `push_url`, so the
/// transport still addresses exactly `push_url`. This adds only a
/// command-line `-c` value; it never writes the user's Git config.
#[derive(Debug, Clone)]
pub(crate) struct DirectRemoteTarget {
    pub probe_url: String,
    pub config_arg: Option<String>,
}

impl DirectRemoteTarget {
    pub(crate) fn prefix_args(&self) -> Vec<String> {
        match &self.config_arg {
            Some(config) => vec!["-c".to_string(), config.clone()],
            None => Vec::new(),
        }
    }
}

pub(crate) fn git_failure_error(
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

#[cfg(test)]
thread_local! {
    /// Git children this thread has started through [`git_run`]. Per thread,
    /// so parallel tests never see each other's runs.
    static GIT_RUNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Git children this thread has started through [`git_run`]. Tests take a
/// delta around one call: the scan runs its Git child on the calling thread.
/// Unlike a tracing-event count, this does not depend on tracing's
/// process-wide callsite interest cache.
#[cfg(test)]
pub(crate) fn git_run_count() -> usize {
    GIT_RUNS.with(std::cell::Cell::get)
}

/// Run Git under the current budget. Callers that recover from timeout must
/// inspect [`GitOutcome::timed_out`] instead of treating it as a Git exit.
/// That flag is the supervisor's deadline verdict, not a match against
/// captured stderr.
pub(crate) fn git_run(
    process_env: &dyn VcsEnvironment,
    current_dir: &Path,
    args: &[&str],
) -> Result<GitOutcome, OrbitError> {
    let timeout_ms = command_timeout(args)?;
    tracing::trace!(target: "orbit.engine.git", "run Git command");
    #[cfg(test)]
    GIT_RUNS.with(|runs| runs.set(runs.get() + 1));
    let result = run_process(
        process_env.command_inputs(),
        &git_request(process_env, current_dir, args, timeout_ms)?,
        &NoSandbox,
    )?;
    Ok(GitOutcome {
        stdout: result.stdout,
        stderr: result.stderr,
        success: result.success,
        timed_out: result.timed_out,
        timeout_ms,
        exit_code: result.exit_code,
    })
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

/// Read worktree registration with this engine's Git supervision policy,
/// bounding stdout capture under `ORBIT_EXEC_OUTPUT_CAPTURE_LIMIT_BYTES`
/// while preserving exact raw path bytes.
pub(crate) fn git_worktrees(
    process_env: &dyn VcsEnvironment,
    current_dir: &Path,
) -> Result<Vec<orbit_common::fs::git::GitWorktreePorcelainRecord>, OrbitError> {
    orbit_common::fs::git::list_worktrees_with(|args| {
        let timeout_ms = command_timeout(args)?;
        tracing::trace!(target: "orbit.engine.git", "run bounded-bytes Git command");
        let output = run_process_supervised_bytes(
            process_env.command_inputs(),
            &git_request(process_env, current_dir, args, timeout_ms)?,
            &NoSandbox,
        )?;
        if output.timed_out {
            return Err(git_timeout_error(
                current_dir,
                args,
                timeout_ms,
                &output.stderr,
            ));
        }
        if output.stop_causes.iter().any(is_output_capture_limit) {
            return Err(OrbitError::Execution(format!(
                "git {} output exceeded the capture limit in '{}'; worktree inventory is inconclusive: {}",
                args.join(" "),
                current_dir.display(),
                output.stderr.trim()
            )));
        }
        if output.success {
            Ok(Some(output.stdout))
        } else if args.last() == Some(&"-z")
            && orbit_common::fs::git::unsupported_worktree_z(output.stderr.as_bytes())
        {
            Ok(None)
        } else {
            Err(git_failure_error(
                current_dir,
                args,
                output.exit_code,
                &output.stderr,
            ))
        }
    })
}

/// Supervise host Git with the same secured environment and process-group
/// cleanup as `git_run`, retaining stdout bytes and optional stdin bytes.
pub(crate) fn git_run_bytes(
    process_env: &dyn VcsEnvironment,
    current_dir: &Path,
    args: &[&str],
    stdin: Option<&[u8]>,
) -> Result<GitBytesOutcome, OrbitError> {
    git_run_bytes_with_env(process_env, current_dir, args, stdin, &[])
}

/// Supervise host Git with `env` added to its secured environment, retaining
/// raw stdout bytes and optional stdin bytes.
pub(crate) fn git_run_bytes_with_env(
    process_env: &dyn VcsEnvironment,
    current_dir: &Path,
    args: &[&str],
    stdin: Option<&[u8]>,
    env: &[(&str, &str)],
) -> Result<GitBytesOutcome, OrbitError> {
    let timeout_ms = command_timeout(args)?;
    let mut request = git_request(process_env, current_dir, args, timeout_ms)?;
    if !env.is_empty()
        && let EnvironmentMode::ClearAndSet(environment) = &mut request.environment_mode
    {
        environment.extend(
            env.iter()
                .map(|(key, value)| ((*key).to_string(), (*value).to_string())),
        );
    }
    if let Some(bytes) = stdin {
        request.stdin_mode = StdinMode::Bytes(bytes.to_vec());
    }
    let (result, stdout) = run_process_streaming_stdout(
        process_env.command_inputs(),
        &request,
        &NoSandbox,
        |mut pipe| {
            let mut bytes = Vec::new();
            pipe.read_to_end(&mut bytes)
                .map_err(|error| OrbitError::Execution(format!("read Git stdout: {error}")))?;
            Ok(bytes)
        },
    )?;
    Ok(GitBytesOutcome {
        stdout,
        stderr: result.stderr,
        success: result.success,
        timed_out: result.timed_out,
        timeout_ms,
        exit_code: result.exit_code,
    })
}

/// Compose host VCS environments by name. Git needs the SSH agent socket for
/// authenticated remotes, but never the provider's credentials or ORBIT_* envelope.
/// GitHub CLI callers take `orbit_tools::github_auth::gh_environment`.
fn vcs_environment(process_env: &orbit_common::Env, extras: &[&str]) -> Vec<(String, String)> {
    AGENT_SUBPROCESS_BASELINE_VARS
        .iter()
        .copied()
        .chain(extras.iter().copied())
        .filter_map(|name| {
            process_env
                .var(name)
                .and_then(std::ffi::OsStr::to_str)
                .map(|value| (name.to_owned(), value.to_owned()))
        })
        .collect()
}

fn git_environment(process_env: &dyn VcsEnvironment) -> Vec<(String, String)> {
    let mut environment = vcs_environment(process_env.command_inputs(), &[env_vars::SSH_AUTH_SOCK]);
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

/// The host Git policy shared by deterministic delivery and workspace recovery.
pub(crate) fn git_request(
    process_env: &dyn VcsEnvironment,
    current_dir: &Path,
    args: &[&str],
    timeout_ms: u64,
) -> Result<ExecRequest, OrbitError> {
    orbit_common::fs::git::require_network_auth(process_env.command_inputs(), args)?;
    Ok(ExecRequest {
        program: "git".to_string(),
        args: git_args(args),
        current_dir: Some(current_dir.to_string_lossy().into_owned()),
        timeout_ms: Some(timeout_ms),
        stdin_mode: StdinMode::Null,
        environment_mode: EnvironmentMode::ClearAndSet(git_environment(process_env)),
        debug: false,
    })
}

pub(in crate::executor::automation) fn base_sync_mode_from_input(
    input: &Value,
) -> Result<BaseSyncMode, OrbitError> {
    BaseSyncMode::from_input(input)
}

/// NUL-delimited Git path records, decoded lossily: bytes that are not UTF-8
/// become U+FFFD, so two native names can share one result and a listed name
/// may not exist. Callers that stage, commit or otherwise act on the exact
/// names must use [`git_output_exact_paths`].
pub(crate) fn git_output_paths(
    process_env: &dyn VcsEnvironment,
    current_dir: &Path,
    args: &[&str],
) -> Result<Vec<String>, OrbitError> {
    let raw = git_output_raw(process_env, current_dir, args)?;
    Ok(raw
        .split('\0')
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}

/// Run Git and split its NUL-delimited path output without lossy decoding.
/// A record that is not UTF-8 is kept apart in
/// [`ExactPaths::unrepresentable`] instead of being renamed with U+FFFD.
pub(crate) fn git_output_exact_paths(
    process_env: &dyn VcsEnvironment,
    current_dir: &Path,
    args: &[&str],
) -> Result<ExactPaths, OrbitError> {
    let stdout = git_output_bytes(process_env, current_dir, args)?;
    Ok(split_exact_paths(&stdout))
}

fn split_exact_paths(stdout: &[u8]) -> ExactPaths {
    let mut exact = ExactPaths::default();
    for record in stdout.split(|byte| *byte == 0) {
        if record.is_empty() {
            continue;
        }
        match std::str::from_utf8(record) {
            Ok(path) => exact.paths.push(path.to_owned()),
            Err(_) => exact
                .unrepresentable
                .push(record.escape_ascii().to_string()),
        }
    }
    exact
}

/// Runs Git and trims the *entire* stdout string as one unit.
///
/// Safe for single-value output (`rev-parse`, `remote get-url`,
/// `symbolic-ref`, and the like). Do not use this for `git status
/// --porcelain` or any other fixed-width, column-oriented format: trimming
/// the whole string eats the leading status column whenever the result is a
/// single line (` M path` becomes `M path`), misaligning every column-offset
/// read by one byte. Column-offset porcelain readers must use
/// [`git_output_raw`] instead, which preserves each line's leading bytes.
pub(crate) fn git_output(
    process_env: &dyn VcsEnvironment,
    current_dir: &Path,
    args: &[&str],
) -> Result<String, OrbitError> {
    Ok(git_output_raw(process_env, current_dir, args)?
        .trim()
        .to_string())
}

/// The commit a revision names, verified to be a commit.
pub(crate) fn commit_sha(
    process_env: &dyn VcsEnvironment,
    repo_root: &Path,
    reference: &str,
) -> Result<String, OrbitError> {
    git_output(
        process_env,
        repo_root,
        &["rev-parse", "--verify", &format!("{reference}^{{commit}}")],
    )
}

/// The `owner/name` a Git remote URL names, when it names one.
pub(crate) fn slug(remote_url: &str) -> Option<String> {
    let trimmed = remote_url.trim().trim_end_matches('/');
    let trimmed = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let tail = trimmed.rsplit_once(':').map_or(trimmed, |(_, tail)| tail);
    let mut segments = tail.rsplitn(3, '/');
    let name = segments.next()?;
    let owner = segments.next()?;
    (!name.is_empty() && !owner.is_empty()).then(|| format!("{owner}/{name}"))
}

pub(crate) fn git_output_raw(
    process_env: &dyn VcsEnvironment,
    current_dir: &Path,
    args: &[&str],
) -> Result<String, OrbitError> {
    let outcome = git_run(process_env, current_dir, args)?;
    if outcome.timed_out {
        return Err(git_timeout_error(
            current_dir,
            args,
            outcome.timeout_ms,
            &outcome.stderr,
        ));
    }
    if !outcome.success {
        return Err(git_failure_error(
            current_dir,
            args,
            outcome.exit_code,
            &outcome.stderr,
        ));
    }

    Ok(outcome.stdout)
}

/// Run Git and return its raw stdout bytes without UTF-8 lossy decoding or trimming.
pub(crate) fn git_output_bytes(
    process_env: &dyn VcsEnvironment,
    current_dir: &Path,
    args: &[&str],
) -> Result<Vec<u8>, OrbitError> {
    git_output_bytes_with_env(process_env, current_dir, args, &[])
}

/// Run Git with `env` added to its secured environment; its raw stdout bytes
/// without UTF-8 lossy decoding or trimming.
pub(crate) fn git_output_bytes_with_env(
    process_env: &dyn VcsEnvironment,
    current_dir: &Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> Result<Vec<u8>, OrbitError> {
    git_checked_bytes_with_env(process_env, current_dir, args, None, env)
}

/// Run Git with `env` and `stdin` bytes added to its secured environment; its
/// raw stdout bytes without UTF-8 lossy decoding or trimming.
pub(crate) fn git_output_bytes_with_env_and_stdin(
    process_env: &dyn VcsEnvironment,
    current_dir: &Path,
    args: &[&str],
    stdin: &[u8],
    env: &[(&str, &str)],
) -> Result<Vec<u8>, OrbitError> {
    git_checked_bytes_with_env(process_env, current_dir, args, Some(stdin), env)
}

fn git_checked_bytes_with_env(
    process_env: &dyn VcsEnvironment,
    current_dir: &Path,
    args: &[&str],
    stdin: Option<&[u8]>,
    env: &[(&str, &str)],
) -> Result<Vec<u8>, OrbitError> {
    let outcome = git_run_bytes_with_env(process_env, current_dir, args, stdin, env)?;
    if outcome.timed_out {
        return Err(git_timeout_error(
            current_dir,
            args,
            outcome.timeout_ms,
            &outcome.stderr,
        ));
    }
    if !outcome.success {
        return Err(git_failure_error(
            current_dir,
            args,
            outcome.exit_code,
            &outcome.stderr,
        ));
    }
    Ok(outcome.stdout)
}

/// Run Git with `env` added to its secured environment; its raw stdout.
pub(crate) fn git_output_raw_with_env(
    process_env: &dyn VcsEnvironment,
    current_dir: &Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> Result<String, OrbitError> {
    let timeout_ms = command_timeout(args)?;
    let mut request = git_request(process_env, current_dir, args, timeout_ms)?;
    if let EnvironmentMode::ClearAndSet(environment) = &mut request.environment_mode {
        environment.extend(
            env.iter()
                .map(|(key, value)| ((*key).to_string(), (*value).to_string())),
        );
    }
    let result = run_process(process_env.command_inputs(), &request, &NoSandbox)?;
    if result.timed_out {
        return Err(git_timeout_error(
            current_dir,
            args,
            timeout_ms,
            &result.stderr,
        ));
    }
    if !result.success {
        return Err(git_failure_error(
            current_dir,
            args,
            result.exit_code,
            &result.stderr,
        ));
    }
    Ok(result.stdout)
}

/// Run Git with `env` added to its secured environment; its trimmed stdout.
pub(crate) fn git_output_with_env(
    process_env: &dyn VcsEnvironment,
    current_dir: &Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> Result<String, OrbitError> {
    Ok(
        git_output_raw_with_env(process_env, current_dir, args, env)?
            .trim()
            .to_string(),
    )
}

pub(crate) fn git_success(
    process_env: &dyn VcsEnvironment,
    current_dir: &Path,
    args: &[&str],
) -> Result<(), OrbitError> {
    git_output_raw(process_env, current_dir, args).map(|_| ())
}

pub(crate) fn direct_remote_target(push_url: &str) -> DirectRemoteTarget {
    // A `-c url.<push_url>.insteadOf=...` key cannot carry these bytes:
    // `=` would end the config name early and the rest corrupt parsing.
    // Such URLs fall back to a plain probe, which
    // `verify_direct_remote_target` then refuses if it would rewrite.
    if push_url.is_empty() || push_url.contains(['=', '\n', '\r', '\\', '"']) {
        return DirectRemoteTarget {
            probe_url: push_url.to_string(),
            config_arg: None,
        };
    }
    let separator = if push_url.ends_with('/') { "" } else { "/" };
    let probe_url = format!("{push_url}{separator}.orbit-publication-probe");
    let config_arg = Some(format!("url.{push_url}.insteadOf={probe_url}"));
    DirectRemoteTarget {
        probe_url,
        config_arg,
    }
}

/// Fail closed when Git would still rewrite `target` away from
/// `push_url` (for example a rule matching the probe URL itself at the
/// same length). Probing or fetching the rewritten repository could
/// report publication at a destination `git push origin` never wrote.
pub(crate) fn verify_direct_remote_target(
    process_env: &dyn VcsEnvironment,
    current_dir: &Path,
    push_url: &str,
    target: &DirectRemoteTarget,
) -> Result<(), OrbitError> {
    let mut args: Vec<&str> = Vec::new();
    if let Some(config) = target.config_arg.as_deref() {
        args.extend(["-c", config]);
    }
    args.extend(["ls-remote", "--get-url", target.probe_url.as_str()]);
    let expanded = git_output(process_env, current_dir, &args)?;
    if expanded != push_url {
        return Err(OrbitError::Execution(format!(
            "git_push: effective push URL '{push_url}' would be rewritten to '{expanded}' \
             when probed or fetched by URL, so it does not name the repository \
             'git push origin' writes; refusing to probe or fetch a different repository"
        )));
    }
    Ok(())
}

pub(crate) fn is_ancestor(
    process_env: &dyn VcsEnvironment,
    dir: &Path,
    ancestor: &str,
    descendant: &str,
) -> Result<bool, OrbitError> {
    git_command_success(
        process_env,
        dir,
        &[
            "merge-base",
            "--is-ancestor",
            "--end-of-options",
            ancestor,
            descendant,
        ],
    )
}

pub(crate) fn git_command_success(
    process_env: &dyn VcsEnvironment,
    current_dir: &Path,
    args: &[&str],
) -> Result<bool, OrbitError> {
    let outcome = git_run(process_env, current_dir, args)?;
    if outcome.timed_out {
        return Err(git_timeout_error(
            current_dir,
            args,
            outcome.timeout_ms,
            &outcome.stderr,
        ));
    }
    Ok(outcome.success)
}
