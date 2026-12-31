//! Path normalization, tilde/token expansion, and Git-root path helpers; imports `orbit-common` only.

use orbit_common::OrbitError;
use orbit_common::fs::git::{list_worktrees, run_git};
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

pub const ORBIT_ROOT_TOKEN: &str = "{{ORBIT_ROOT}}";

pub(crate) fn home_dir(env: &orbit_common::Env) -> Option<PathBuf> {
    orbit_common::fs::path::home_dir(env).ok()
}

pub(crate) fn cwd_orbit_root(cwd: &Path) -> PathBuf {
    normalize_path_components(&cwd.join(".orbit"))
}

pub(crate) fn resolve_path_value(
    env: &orbit_common::Env,
    raw: &str,
    base_dir: &Path,
    field_name: &str,
) -> Result<PathBuf, OrbitError> {
    let value = raw.trim();
    if value.is_empty() {
        return Err(OrbitError::InvalidInput(format!(
            "{field_name} must not be empty"
        )));
    }
    if value == "~" || value.starts_with("~/") {
        let home = home_dir(env).ok_or_else(|| {
            OrbitError::InvalidInput(
                "cannot expand '~' because HOME/USERPROFILE is not set".to_string(),
            )
        })?;
        let suffix = value.strip_prefix("~/").unwrap_or("");
        // A second slash belongs to the suffix, but must not make `join`
        // replace the home directory with an absolute path.
        let suffix = suffix.trim_start_matches('/');
        return Ok(normalize_path_components(&home.join(suffix)));
    }
    let path = PathBuf::from(value);
    if path.is_relative() {
        return Ok(normalize_path_components(&base_dir.join(path)));
    }
    Ok(normalize_path_components(&path))
}

/// Resolve a `Path` input without lossy UTF-8 conversion on Unix.
///
/// UTF-8 paths delegate directly to [`resolve_path_value`]; non-UTF-8 Unix
/// paths keep their raw bytes through `~/`, relative-path anchoring, and
/// component normalization.
pub(crate) fn resolve_path_os(
    env: &orbit_common::Env,
    raw: &Path,
    base_dir: &Path,
    field_name: &str,
) -> Result<PathBuf, OrbitError> {
    if let Some(value) = raw.to_str() {
        return resolve_path_value(env, value, base_dir, field_name);
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let value = raw.as_os_str().as_bytes().trim_ascii();
        if let Some(suffix) = value.strip_prefix(b"~/") {
            let home = home_dir(env).ok_or_else(|| {
                OrbitError::InvalidInput(
                    "cannot expand '~' because HOME/USERPROFILE is not set".to_string(),
                )
            })?;
            let mut suffix = suffix;
            while let Some(rest) = suffix.strip_prefix(b"/") {
                suffix = rest;
            }
            return Ok(normalize_path_components(
                &home.join(OsStr::from_bytes(suffix)),
            ));
        }
        let path = Path::new(OsStr::from_bytes(value));
        if path.is_relative() {
            Ok(normalize_path_components(&base_dir.join(path)))
        } else {
            Ok(normalize_path_components(path))
        }
    }
    #[cfg(not(unix))]
    {
        resolve_path_value(env, &raw.to_string_lossy(), base_dir, field_name)
    }
}

pub(crate) fn find_git_repo_root(start: &Path) -> Option<PathBuf> {
    for ancestor in start.ancestors() {
        let git_path = ancestor.join(".git");
        if git_path.is_dir() {
            return Some(ancestor.to_path_buf());
        }
        if git_path.is_file() {
            // Only linked worktrees share their main checkout's state. Other
            // gitfiles (including submodules) mark an independent repository
            // boundary; never continue into an enclosing superproject.
            return Some(
                resolve_main_repo_from_worktree_gitfile(&git_path)
                    .unwrap_or_else(|| ancestor.to_path_buf()),
            );
        }
    }
    None
}

pub(crate) fn find_git_worktree_root(env: &orbit_common::Env, start: &Path) -> Option<PathBuf> {
    if !git_location_override_set(env)
        && let Some(root) = linked_worktree_root_from_gitfile(start)
    {
        return Some(root);
    }
    git_rev_parse_path(env, start, "--show-toplevel").or_else(|| {
        start
            .ancestors()
            .find(|ancestor| {
                let git_path = ancestor.join(".git");
                git_path.is_dir() || git_path.is_file()
            })
            .map(normalize_path_components)
    })
}

/// Filesystem answer for the standard linked-worktree layout, without git.
///
/// Returns the worktree root (the ancestor carrying the `.git` file) when the
/// nearest `.git` entry is a gitfile that resolves as a standard linked
/// worktree (see [`resolve_main_repo_from_worktree_gitfile`]). Every other
/// shape — a `.git` directory, a submodule gitfile, a worktree of another
/// repository, or no `.git` entry at all — returns `None` so the caller falls
/// back to the git probes and stays identical to them. The ancestor is
/// canonicalized so the spelling matches git's `--show-toplevel`.
fn linked_worktree_root_from_gitfile(start: &Path) -> Option<PathBuf> {
    for ancestor in start.ancestors() {
        let git_path = ancestor.join(".git");
        if git_path.is_file() {
            resolve_main_repo_from_worktree_gitfile(&git_path)?;
            return Some(
                ancestor
                    .canonicalize()
                    .unwrap_or_else(|_| normalize_path_components(ancestor)),
            );
        }
        if git_path.is_dir() {
            return None;
        }
    }
    None
}

pub(crate) fn git_location_override_set(env: &orbit_common::Env) -> bool {
    env.git_dir().is_some() || env.git_common_dir().is_some() || env.git_work_tree().is_some()
}

/// Resolve the linked worktree a call is running in, when that worktree is a
/// *different* checkout of the repository rooted at `canonical_repo_root`.
///
/// Returns `None` when the caller stands in the registered checkout itself,
/// outside any Git checkout, or in a checkout of another repository. A path
/// prefix test cannot answer this: managed job-run worktrees live under
/// `<repo>/.orbit/state/worktrees/**`, so they sit inside the registered
/// checkout's directory tree while being separate checkouts. Git's shared
/// directory is the identity that actually distinguishes the two.
pub fn find_linked_worktree_root(
    env: &orbit_common::Env,
    start: &Path,
    canonical_repo_root: &Path,
) -> Option<PathBuf> {
    let checkout = find_git_worktree_root(env, start)?.canonicalize().ok()?;
    if checkout == canonical_repo_root {
        return None;
    }

    let caller_git_dir = shared_git_dir(env, &checkout)?;
    let registered_git_dir = shared_git_dir(env, canonical_repo_root)?;
    (caller_git_dir == registered_git_dir).then_some(checkout)
}

fn shared_git_dir(env: &orbit_common::Env, checkout: &Path) -> Option<PathBuf> {
    let common_dir = orbit_common::fs::git::git_common_dir(env, checkout).ok()?;
    Some(common_dir.canonicalize().unwrap_or(common_dir))
}

pub(crate) fn find_git_main_worktree_root(
    env: &orbit_common::Env,
    start: &Path,
) -> Option<PathBuf> {
    // Every short command resolves its roots here; two `git rev-parse`
    // processes to learn that an ordinary checkout is not a linked worktree
    // cost more than the rest of root resolution, so the standard
    // linked-worktree layout is answered from the gitfile without spawning
    // git. Git stays the authority for every other layout and whenever a
    // location override is set.
    if !may_be_linked_worktree(env, start) {
        return None;
    }
    if !git_location_override_set(env)
        && let Some(main_root) = find_git_main_worktree_root_from_gitfile(start)
    {
        return Some(main_root);
    }
    match find_git_main_worktree_root_with_git(env, start) {
        Some(main_root) => main_root,
        None => find_git_main_worktree_root_from_gitfile(start),
    }
}

/// Whether `start` could sit in a linked worktree, judged from the nearest
/// `.git` entry alone. A linked worktree's `.git` is a file, and only a
/// directory carrying a `commondir` pointer can name a separate shared
/// directory, so a plain `.git` directory or no `.git` at all rules it out.
/// Git's own overrides (`GIT_DIR` and friends) can relocate the answer, so
/// with one set only git can say.
fn may_be_linked_worktree(env: &orbit_common::Env, start: &Path) -> bool {
    if git_location_override_set(env) {
        return true;
    }
    start
        .ancestors()
        .map(|ancestor| ancestor.join(".git"))
        .find_map(|git_path| {
            git_path
                .symlink_metadata()
                .ok()
                .map(|meta| (git_path, meta))
        })
        .is_some_and(|(git_path, meta)| {
            !meta.is_dir() || git_path.join("commondir").symlink_metadata().is_ok()
        })
}

/// `Some(None)` is Git's conclusive answer that this is not linked. Only an
/// unavailable answer (`None`) permits the filesystem fallback.
fn find_git_main_worktree_root_with_git(
    env: &orbit_common::Env,
    start: &Path,
) -> Option<Option<PathBuf>> {
    let git_dir = git_rev_parse_path(env, start, "--git-dir")?;
    let common_dir = git_rev_parse_path(env, start, "--git-common-dir")?;
    if git_dir == common_dir {
        return Some(None);
    }

    main_root_from_common_git_dir(&common_dir)
        .or_else(|| git_worktree_list_main_root(env, start))
        .map(Some)
}

/// `None` when Git cannot answer, including when it could not run or timed
/// out (a timeout is logged); root resolution then falls back to reading the
/// gitfile.
fn git_rev_parse_path(env: &orbit_common::Env, start: &Path, flag: &str) -> Option<PathBuf> {
    let output = run_git(env, start, &["rev-parse", "--path-format=absolute", flag])
        .inspect_err(|error| {
            if matches!(error, OrbitError::ProcessTimeout { .. }) {
                tracing::warn!("cannot resolve Git {flag}: {error}");
            }
        })
        .ok()?;
    if !output.success {
        return None;
    }

    let raw_path = output.stdout.lines().next()?.trim();
    if raw_path.is_empty() {
        return None;
    }

    Some(normalize_path_components(Path::new(raw_path)))
}

fn main_root_from_common_git_dir(common_dir: &Path) -> Option<PathBuf> {
    if common_dir.file_name() == Some(OsStr::new(".git")) {
        return common_dir.parent().map(normalize_path_components);
    }
    None
}

fn git_worktree_list_main_root(env: &orbit_common::Env, start: &Path) -> Option<PathBuf> {
    let records = list_worktrees(env, start)
        .inspect_err(|error| tracing::warn!("cannot list Git worktrees: {error}"))
        .ok()?;
    let first = records.first()?;
    if first.path.to_str().is_some_and(|raw| raw.trim().is_empty()) {
        return None;
    }

    Some(normalize_path_components(&first.path))
}

fn find_git_main_worktree_root_from_gitfile(start: &Path) -> Option<PathBuf> {
    for ancestor in start.ancestors() {
        let git_path = ancestor.join(".git");
        if git_path.is_file() {
            return resolve_main_repo_from_worktree_gitfile(&git_path);
        }
        if git_path.is_dir() {
            return None;
        }
    }
    None
}

/// Parses a worktree `.git` file to find the main repository root.
///
/// A worktree `.git` file contains a single line:
///   `gitdir: /path/to/main/repo/.git/worktrees/<name>`
///
/// Its `commondir` must resolve to the enclosing `.git` directory. Submodule
/// gitfiles point into `modules/` and do not imply a shared main checkout.
pub(crate) fn resolve_main_repo_from_worktree_gitfile(git_file: &Path) -> Option<PathBuf> {
    let content = std::fs::read_to_string(git_file).ok()?;
    let raw_path = content.strip_prefix("gitdir:")?.trim();
    if raw_path.is_empty() {
        return None;
    }
    let gitdir = if Path::new(raw_path).is_absolute() {
        PathBuf::from(raw_path)
    } else {
        git_file.parent()?.join(raw_path)
    };
    let gitdir = gitdir.canonicalize().ok()?;
    let worktrees_dir = gitdir.parent()?;
    if worktrees_dir.file_name() != Some(OsStr::new("worktrees")) {
        return None;
    }
    let common_path = std::fs::read_to_string(gitdir.join("commondir")).ok()?;
    let common_path = common_path.trim();
    if common_path.is_empty() {
        return None;
    }
    let common_dir = gitdir.join(common_path).canonicalize().ok()?;
    if common_dir != worktrees_dir.parent()? || !common_dir.is_dir() {
        return None;
    }
    main_root_from_common_git_dir(&common_dir)
}

pub(crate) fn normalize_path_components(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        if matches!(component, Component::CurDir) {
            continue;
        }
        normalized.push(component.as_os_str());
    }
    if normalized.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        normalized
    }
}
