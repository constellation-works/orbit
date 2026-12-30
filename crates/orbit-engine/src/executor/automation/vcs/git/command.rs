use orbit_common::OrbitError;
use orbit_common::fs::git::GitAncestry;
use orbit_exec::git::{Command, Outcome};
use serde_json::Value;
use std::path::Path;

use super::timeout::{command_timeout, git_timeout_error};
use crate::context::VcsEnvironment;

pub(crate) use orbit_exec::git::failure_error as git_failure_error;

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

/// The supervisor keeps text and byte captures distinct.
pub(crate) type GitOutcome = Outcome<String>;

pub(crate) type GitBytesOutcome = Outcome<Vec<u8>>;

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

pub(super) fn record_git_run() {
    tracing::trace!(target: "orbit.engine.git", "run Git command");
    #[cfg(test)]
    GIT_RUNS.with(|runs| runs.set(runs.get() + 1));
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
    record_git_run();
    Command::new(process_env.command_inputs(), current_dir, args, timeout_ms).run(&[])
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
        Command::new(process_env.command_inputs(), current_dir, args, timeout_ms).worktree_output()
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

/// [`git_run_bytes`] with process-scoped environment added for that command.
pub(crate) fn git_run_bytes_with_env(
    process_env: &dyn VcsEnvironment,
    current_dir: &Path,
    args: &[&str],
    stdin: Option<&[u8]>,
    env: &[(&str, &str)],
) -> Result<GitBytesOutcome, OrbitError> {
    let timeout_ms = command_timeout(args)?;
    Command::new(process_env.command_inputs(), current_dir, args, timeout_ms).run_bytes(stdin, env)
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
    git_run(process_env, current_dir, args)?.checked(current_dir, args)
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
    let timeout_ms = command_timeout(args)?;
    Command::new(process_env.command_inputs(), current_dir, args, timeout_ms)
        .run_bytes(stdin, env)?
        .checked(current_dir, args)
}

/// Run Git with `env` added to its secured environment; its raw stdout.
pub(crate) fn git_output_raw_with_env(
    process_env: &dyn VcsEnvironment,
    current_dir: &Path,
    args: &[&str],
    env: &[(&str, &str)],
) -> Result<String, OrbitError> {
    let timeout_ms = command_timeout(args)?;
    Command::new(process_env.command_inputs(), current_dir, args, timeout_ms)
        .run(env)?
        .checked(current_dir, args)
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
    Ok(matches!(
        git_ancestry(process_env, dir, ancestor, descendant)?,
        GitAncestry::Ancestor
    ))
}

fn ancestry_args<'a>(ancestor: &'a str, descendant: &'a str) -> [&'a str; 5] {
    [
        "merge-base",
        "--is-ancestor",
        "--end-of-options",
        ancestor,
        descendant,
    ]
}

/// Run the shared ancestry probe under this engine's Git supervision policy.
fn git_ancestry(
    process_env: &dyn VcsEnvironment,
    dir: &Path,
    ancestor: &str,
    descendant: &str,
) -> Result<GitAncestry, OrbitError> {
    let args = ancestry_args(ancestor, descendant);
    let outcome = git_run(process_env, dir, &args)?;
    if outcome.timed_out {
        return Err(git_timeout_error(
            dir,
            &args,
            outcome.timeout_ms,
            &outcome.stderr,
        ));
    }
    Ok(if outcome.success {
        GitAncestry::Ancestor
    } else if outcome.exit_code == Some(1) {
        GitAncestry::NotAncestor
    } else {
        GitAncestry::Unanswered {
            code: outcome.exit_code,
            stderr: outcome.stderr,
        }
    })
}

/// Return an error when Git could not answer the ancestry question.
pub(crate) fn is_ancestor_checked(
    process_env: &dyn VcsEnvironment,
    dir: &Path,
    ancestor: &str,
    descendant: &str,
) -> Result<bool, OrbitError> {
    match git_ancestry(process_env, dir, ancestor, descendant)? {
        GitAncestry::Ancestor => Ok(true),
        GitAncestry::NotAncestor => Ok(false),
        GitAncestry::Unanswered { code, stderr } => {
            let args = ancestry_args(ancestor, descendant);
            Err(git_failure_error(dir, &args, code, &stderr))
        }
    }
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
