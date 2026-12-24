//! Supervised local Git writes. Callers select exact paths and identities and
//! decide how to recover from a failed rebase.

use orbit_common::{EnvSnapshot, OrbitError};
use std::path::Path;

use super::{Command, Outcome};

/// A change to the current index, or a commit of its selected paths.
pub enum IndexChange<'a> {
    Add(&'a [String]),
    Remove(&'a [Vec<u8>]),
    Commit {
        author_name: &'a str,
        author_email: &'a str,
        committer_name: &'a str,
        committer_email: &'a str,
        message: &'a str,
        paths: Option<&'a [String]>,
    },
}

impl IndexChange<'_> {
    /// Select the applicable Git timeout before starting a child.
    pub fn command_name(&self) -> &'static str {
        match self {
            Self::Add(_) => "add",
            Self::Remove(_) => "rm",
            Self::Commit { .. } => "commit",
        }
    }

    pub fn execute(self, env: &EnvSnapshot, dir: &Path, timeout_ms: u64) -> Result<(), OrbitError> {
        match self {
            Self::Remove(paths) => return remove_cached(env, dir, paths, timeout_ms, &[]),
            Self::Add(paths) => {
                if paths.is_empty() {
                    return Ok(());
                }
                let literals = paths
                    .iter()
                    .map(|p| literal_pathspec(p))
                    .collect::<Vec<_>>();
                let mut args = vec!["add", "-A", "--"];
                args.extend(literals.iter().map(String::as_str));
                Command::new(env, dir, &args, timeout_ms)
                    .run(&[])?
                    .checked(dir, &args)?;
            }
            Self::Commit {
                author_name,
                author_email,
                committer_name,
                committer_email,
                message,
                paths,
            } => {
                let author = format!("{author_name} <{author_email}>");
                let mut args = vec!["commit"];
                if paths.is_some() {
                    args.push("--only");
                }
                args.extend(["--author", &author, "-m", message]);
                let literals;
                if let Some(paths) = paths {
                    args.push("--");
                    literals = paths
                        .iter()
                        .map(|p| literal_pathspec(p))
                        .collect::<Vec<_>>();
                    args.extend(literals.iter().map(String::as_str));
                }
                let overrides = [
                    ("GIT_AUTHOR_NAME", author_name),
                    ("GIT_AUTHOR_EMAIL", author_email),
                    ("GIT_COMMITTER_NAME", committer_name),
                    ("GIT_COMMITTER_EMAIL", committer_email),
                ];
                Command::new(env, dir, &args, timeout_ms)
                    .run(&overrides)?
                    .checked(dir, &args)?;
            }
        }
        Ok(())
    }
}

/// A branch rewrite or the recovery step selected by the engine.
#[derive(Clone, Copy)]
pub enum Rewrite<'a> {
    Onto(&'a str),
    Abort,
    Reset(&'a str),
}

impl Rewrite<'_> {
    pub fn args(&self) -> Vec<&str> {
        match self {
            Self::Onto(base) => vec!["rebase", base],
            Self::Abort => vec!["rebase", "--abort"],
            Self::Reset(head) => vec!["reset", "--hard", head],
        }
    }

    /// Run the rewrite. `committer` is `(name, email)` for [`Self::Onto`], which
    /// records that committer on each rewritten commit and leaves the author
    /// to Git's rebase. Abort and reset ignore it. The pair is process-scoped
    /// and does not change repository Git identity.
    pub fn execute(
        self,
        env: &EnvSnapshot,
        dir: &Path,
        timeout_ms: u64,
        committer: Option<(&str, &str)>,
    ) -> Result<Outcome<String>, OrbitError> {
        let overrides;
        let extra: &[(&str, &str)] = if matches!(self, Self::Onto(_)) {
            let Some((name, email)) = committer else {
                return Err(OrbitError::Execution(
                    "rebasing a delivery candidate requires the workspace committer identity"
                        .to_string(),
                ));
            };
            overrides = [("GIT_COMMITTER_NAME", name), ("GIT_COMMITTER_EMAIL", email)];
            &overrides
        } else {
            &[]
        };
        Command::new(env, dir, &self.args(), timeout_ms).run(extra)
    }
}

/// Protect exact names such as `*` and `app/[id]` from Git path patterns.
/// Keep the command first so commit still receives the shared Git flags.
pub fn literal_pathspec(path: &str) -> String {
    format!(":(literal){path}")
}

/// Remove literal byte paths from the real or scratch index. Patch capture
/// selects its isolated index with the supplied environment overrides.
pub fn remove_cached(
    env: &EnvSnapshot,
    dir: &Path,
    paths: &[Vec<u8>],
    timeout_ms: u64,
    extra_env: &[(&str, &str)],
) -> Result<(), OrbitError> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut stdin = Vec::new();
    for path in paths {
        stdin.extend_from_slice(b":(literal)");
        stdin.extend_from_slice(path);
        stdin.push(0);
    }
    let args = [
        "rm",
        "--cached",
        "--quiet",
        "--ignore-unmatch",
        "--pathspec-from-file=-",
        "--pathspec-file-nul",
    ];
    Command::new(env, dir, &args, timeout_ms)
        .run_bytes(Some(&stdin), extra_env)?
        .checked(dir, &args)?;
    Ok(())
}
