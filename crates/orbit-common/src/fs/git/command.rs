//! Bounded Git subprocess execution, argv admission, and network auth checks.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use super::reference::git_common_dir;
use crate::OrbitError;
use crate::env_vars;
use crate::process::run_bounded_capped;

/// Deadline [`run_git`] gives a local command. Local plumbing on Orbit's own
/// repository finishes in milliseconds, so only a wedged process reaches it.
/// It stays below [`GIT_REMOTE_TIMEOUT`]: a network command always gets the
/// longer bound.
pub const GIT_LOCAL_TIMEOUT: Duration = Duration::from_secs(10);

/// Deadline for a command that materializes or deletes a whole checkout
/// (`worktree add`, `worktree remove`, `checkout`), as the engine gives
/// `worktree add`.
pub const GIT_CHECKOUT_TIMEOUT: Duration = Duration::from_secs(120);

/// Deadline for a bulk object copy into an empty repository: the full-ancestry
/// fetch that seeds a source-inspection slot. A cold copy of Orbit's own
/// history took about 2 s on an idle 32-core host. The same copy overran
/// [`GIT_LOCAL_TIMEOUT`] under drain load, so this bound sits far above the
/// idle time and still caps how long a wedged copy can hold its slot.
pub const GIT_BULK_COPY_TIMEOUT: Duration = Duration::from_secs(120);

/// Deadline for a command that talks to a remote (`fetch`, `ls-remote`,
/// `push`, `clone`). A single-branch fetch from the forge takes well under a
/// second. A fetch usually runs under [`with_git_fetch_lock`](super::with_git_fetch_lock),
/// whose waiters give up after
/// [`DEFAULT_FILE_LOCK_TIMEOUT`](crate::fs::file_lock::DEFAULT_FILE_LOCK_TIMEOUT),
/// so a stalled holder is killed while the next caller is still waiting.
pub const GIT_REMOTE_TIMEOUT: Duration = Duration::from_secs(15);

/// Bytes [`run_git`] keeps of each output stream. Callers parse ref lists,
/// commit headers and worktree lists, all far smaller.
pub const GIT_OUTPUT_LIMIT: usize = 8 * 1024 * 1024;

/// `-c` overrides `run_git` accepts, as `(key, required value)`. Keys compare
/// case-insensitively, as Git's do. None of them names a program for Git to
/// run, and `core.hooksPath` is admitted only when it disables hooks.
const ADMITTED_CONFIG_OVERRIDES: &[(&str, Option<&str>)] = &[
    ("core.hooksPath", Some("/dev/null")),
    ("core.fsmonitor", Some("false")),
    // An integer worker count for parallel checkout; it names no program.
    ("checkout.workers", None),
    ("gc.auto", None),
    ("protocol.file.allow", None),
    ("user.name", None),
    ("user.email", None),
];

/// The read, checkout and history plumbing `run_git` drives. Commands that
/// exist to run caller-named programs (`rebase -x`, `bisect run`,
/// `submodule foreach`, `difftool -x`, `archive --exec`) and aliases stay out.
const ADMITTED_SUBCOMMANDS: &[&str] = &[
    "add",
    "branch",
    "cat-file",
    "checkout",
    "commit",
    "fetch",
    "for-each-ref",
    "init",
    "log",
    "ls-tree",
    "ls-remote",
    "merge-base",
    "merge-tree",
    "remote",
    "rev-parse",
    "status",
    "symbolic-ref",
    "update-ref",
    "worktree",
];

/// Long options that hand Git a program to execute. Git accepts any unique
/// prefix of a long option, so a prefix of these is refused too.
const PROGRAM_OPTIONS: &[&str] = &[
    "upload-pack",
    "receive-pack",
    "exec",
    "ext-diff",
    "textconv",
];

/// A completed Git subprocess. Nonzero exit is available to callers as data.
pub struct GitCommandOutput {
    /// Whether Git exited normally with status zero.
    pub success: bool,
    /// Git's exit status; `None` when a signal ended the process.
    pub code: Option<i32>,
    /// Captured standard output decoded with lossy UTF-8.
    pub stdout: String,
    /// Captured diagnostic output decoded with lossy UTF-8.
    pub stderr: String,
}

/// The native child environment admitted for common Git commands.
///
/// The child receives the existing passthrough policy, including non-Unicode
/// entries and settings used by Git itself. Consumers can run the repository
/// operation without taking ownership of the launching process's environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitCommandEnvironment(crate::EnvSnapshot);

impl GitCommandEnvironment {
    /// Resolve the child environment from the startup snapshot.
    pub fn from_startup(env: &crate::EnvSnapshot) -> Self {
        Self(
            crate::EnvSnapshot::from_vars(
                env.vars()
                    .filter(|(name, value)| git_child_inherits(name, value))
                    .chain([
                        (
                            std::ffi::OsStr::new(env_vars::LC_ALL),
                            std::ffi::OsStr::new("C"),
                        ),
                        (
                            std::ffi::OsStr::new("GIT_TERMINAL_PROMPT"),
                            std::ffi::OsStr::new("0"),
                        ),
                    ]),
            )
            .inherit_github(env),
        )
    }

    /// Find the common directory using this command environment.
    pub fn common_dir(&self, workspace: &Path) -> Result<PathBuf, OrbitError> {
        git_common_dir(&self.0, workspace)
    }

    /// Run a bounded child with this command environment.
    pub fn run_git_within(
        &self,
        workspace: &Path,
        args: &[&str],
        deadline: Duration,
    ) -> Result<GitCommandOutput, OrbitError> {
        run_git_within(&self.0, workspace, args, deadline)
    }
}

fn git_child_inherits(name: &std::ffi::OsStr, value: &std::ffi::OsStr) -> bool {
    if name == "GIT_CONFIG_NOSYSTEM" && value == "1" {
        return true;
    }
    name != env_vars::GIT_DIR
        && name != env_vars::GIT_COMMON_DIR
        && name != env_vars::GIT_WORK_TREE
        && name != "GIT_CONFIG"
        && !name.to_string_lossy().starts_with("GIT_CONFIG_")
        && name != "LANGUAGE"
}

/// Admit an argv for `git` before it reaches the process boundary.
///
/// `run_git` never goes through a shell, so an argument can only become a
/// command by asking Git to run one. This refuses every argv-borne way to do
/// that: a NUL byte, a global option other than an admitted `-c` override,
/// `--git-dir`, `--work-tree=` or `--no-optional-locks`, a subcommand
/// outside [`ADMITTED_SUBCOMMANDS`], a long option
/// naming a program, and an `init` from a non-empty `--template`, whose hooks
/// later commands would run.
fn admitted_git_args<'a>(args: &[&'a str]) -> Result<Vec<&'a str>, OrbitError> {
    let refuse = |reason: String| {
        Err(OrbitError::InvalidInput(format!(
            "refusing to run git: {reason}"
        )))
    };
    if args.iter().any(|arg| arg.contains('\0')) {
        return refuse("an argument contains a NUL byte".to_string());
    }

    let mut index = 0;
    while let Some(&arg) = args.get(index) {
        if !arg.starts_with('-') {
            break;
        }
        if arg == "-c" {
            let Some(&setting) = args.get(index + 1) else {
                return refuse("`-c` has no setting".to_string());
            };
            if !is_admitted_config_override(setting) {
                return refuse(format!("config override `{setting}` is not admitted"));
            }
            index += 2;
        } else if arg == "--git-dir" {
            if args.get(index + 1).is_none_or(|value| value.is_empty()) {
                return refuse("`--git-dir` has no path".to_string());
            }
            index += 2;
        } else if let Some(value) = arg.strip_prefix("--git-dir=") {
            if value.is_empty() {
                return refuse("`--git-dir=` has no path".to_string());
            }
            index += 1;
        } else if let Some(value) = arg.strip_prefix("--work-tree=") {
            if value.is_empty() {
                return refuse("`--work-tree=` has no path".to_string());
            }
            index += 1;
        } else if arg == "--no-optional-locks" {
            index += 1;
        } else {
            return refuse(format!("global option `{arg}` is not admitted"));
        }
    }

    let Some(&subcommand) = args.get(index) else {
        return refuse("no subcommand".to_string());
    };
    if !ADMITTED_SUBCOMMANDS.contains(&subcommand) {
        return refuse(format!("subcommand `{subcommand}` is not admitted"));
    }

    for &arg in &args[index + 1..] {
        let Some(option) = arg.strip_prefix("--").filter(|option| !option.is_empty()) else {
            continue;
        };
        let (name, value) = match option.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (option, None),
        };
        if PROGRAM_OPTIONS
            .iter()
            .any(|program_option| program_option.starts_with(name))
        {
            return refuse(format!("option `{arg}` names a program for git to run"));
        }
        if subcommand == "init" && "template".starts_with(name) && value != Some("") {
            return refuse(format!("option `{arg}` installs hooks from a template"));
        }
    }

    Ok(args.to_vec())
}

fn is_admitted_config_override(setting: &str) -> bool {
    let (key, value) = match setting.split_once('=') {
        Some((key, value)) => (key, Some(value)),
        None => (setting, None),
    };
    ADMITTED_CONFIG_OVERRIDES
        .iter()
        .any(|(admitted_key, required_value)| {
            admitted_key.eq_ignore_ascii_case(key)
                && required_value.is_none_or(|required| value == Some(required))
        })
}

/// Run `git` with `args` in `workspace_path` within [`GIT_LOCAL_TIMEOUT`].
/// An argv the admission above refuses fails with [`OrbitError::InvalidInput`]
/// before any process starts. A network or whole-checkout command passes its
/// own deadline through [`run_git_within`].
pub fn run_git(
    env: &crate::EnvSnapshot,
    workspace_path: &Path,
    args: &[&str],
) -> Result<GitCommandOutput, OrbitError> {
    run_git_within(env, workspace_path, args, GIT_LOCAL_TIMEOUT)
}

/// Until network Git has its own installation credential route, forbid
/// switching silently to an operator helper or SSH agent in App mode.
pub fn require_network_auth(env: &crate::EnvSnapshot, args: &[&str]) -> Result<(), OrbitError> {
    if env.github_app().is_none() {
        return Ok(());
    }
    let mut iter = args.iter().copied();
    while let Some(arg) = iter.next() {
        match arg {
            "-C" | "-c" | "--git-dir" | "--work-tree" => {
                iter.next();
            }
            option if option.starts_with('-') => {}
            "ls-remote" if iter.clone().any(|flag| flag == "--get-url") => break,
            "clone" | "fetch" | "push" | "pull" | "ls-remote" | "send-pack" | "fetch-pack"
            | "submodule" => {
                return Err(OrbitError::InvalidInput(
                    "Network Git is unavailable in GitHub App mode. Select github.auth = gh \
                     explicitly to use personal Git credentials."
                        .into(),
                ));
            }
            _ => break,
        }
    }
    Ok(())
}

/// Build a sanitized `git` [`Command`] rooted at `workspace_path` after
/// validating `args` through the same argv admission rules as [`run_git`].
///
/// The child environment is that of [`sanitized_git_command`].
pub fn git_command(
    env: &crate::EnvSnapshot,
    workspace_path: &Path,
    args: &[&str],
) -> Result<Command, OrbitError> {
    require_network_auth(env, args)?;
    let admitted = admitted_git_args(args)?;
    let mut command = sanitized_git_command(env, workspace_path);
    command.args(&admitted);
    Ok(command)
}

/// Build a `git` [`Command`] rooted at `workspace_path` with a sanitized
/// environment and no arguments, for a caller that passes a fixed argv.
///
/// This applies neither argv admission nor [`require_network_auth`]; an argv
/// built from caller input goes through [`git_command`].
///
/// The child gets only the variables in `env`. It runs under the C locale
/// without `LANGUAGE`, so stderr classification is stable, never prompts
/// (`GIT_TERMINAL_PROMPT=0`), and has `GIT_DIR`, `GIT_COMMON_DIR`,
/// `GIT_WORK_TREE` and `GIT_CONFIG*` overrides removed (except
/// `GIT_CONFIG_NOSYSTEM=1`, which opts out of host system config).
pub fn sanitized_git_command(env: &crate::EnvSnapshot, workspace_path: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(workspace_path)
        .env_clear()
        .envs(env.vars())
        .env(env_vars::LC_ALL, "C")
        .env_remove("LANGUAGE")
        .env("GIT_TERMINAL_PROMPT", "0");
    for (name, value) in env.vars() {
        if !git_child_inherits(name, value) {
            command.env_remove(name);
        }
    }
    command
}

/// [`run_git`] with an explicit `deadline`.
///
/// Git runs in its own process group with [`GIT_OUTPUT_LIMIT`] of each stream
/// kept, and never prompts on a terminal. When `deadline` elapses the group is
/// killed and the error is [`OrbitError::ProcessTimeout`] naming the argv and
/// the workspace: a timeout is never an exit status, so a caller cannot read
/// it as Git's answer.
/// Children use the C locale without `LANGUAGE` so stderr classification is
/// stable, and discard inherited `GIT_DIR`, `GIT_COMMON_DIR`, `GIT_WORK_TREE`
/// and `GIT_CONFIG*` overrides (except `GIT_CONFIG_NOSYSTEM=1`, which opts out
/// of host system config).
/// Callers select repositories and admitted configuration explicitly through
/// argv.
pub fn run_git_within(
    env: &crate::EnvSnapshot,
    workspace_path: &Path,
    args: &[&str],
    deadline: Duration,
) -> Result<GitCommandOutput, OrbitError> {
    let output = run_git_bytes_within(env, workspace_path, args, deadline)?;
    Ok(GitCommandOutput {
        success: output.status.success(),
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// [`run_git_within`] that keeps the child's streams as raw bytes.
///
/// A caller decoding NUL-delimited (`-z`) output needs the exact bytes: the
/// lossy text in [`GitCommandOutput`] replaces a byte sequence that is not
/// UTF-8, so a path read from it would no longer name the original entry.
/// The spawn, environment, deadline and output-limit rules are those of
/// [`run_git_within`].
pub fn run_git_bytes_within(
    env: &crate::EnvSnapshot,
    workspace_path: &Path,
    args: &[&str],
    deadline: Duration,
) -> Result<crate::process::CapturedOutput, OrbitError> {
    let mut command = git_command(env, workspace_path, args)?;
    run_bounded_capped(&mut command, deadline, GIT_OUTPUT_LIMIT).map_err(|error| match error {
        OrbitError::ProcessTimeout { timeout_ms, .. } => OrbitError::ProcessTimeout {
            timeout_ms,
            detail: format!("`git {}` in '{}'", args.join(" "), workspace_path.display()),
        },
        other => OrbitError::Execution(format!(
            "failed to run `git {}` in '{}': {other}",
            args.join(" "),
            workspace_path.display()
        )),
    })
}

/// Git's diagnostic for a failed command: its trimmed stderr when non-empty,
/// otherwise the exit code, or the terminating signal when `code` is `None`.
pub fn git_stderr_detail(stderr: &[u8], code: Option<i32>) -> String {
    let detail = String::from_utf8_lossy(stderr);
    let detail = detail.trim();
    if !detail.is_empty() {
        return detail.to_string();
    }
    match code {
        Some(code) => format!("git exited {code} with no stderr"),
        None => "git was terminated by a signal".to_string(),
    }
}
