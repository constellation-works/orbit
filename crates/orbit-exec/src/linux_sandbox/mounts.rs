use orbit_common::OrbitError;
use orbit_common::fs::physical::physical_with_missing_tail;
#[cfg(target_os = "linux")]
use orbit_types::policy::WorkspaceWriteScope;
use std::fs::{File, OpenOptions};
#[cfg(unix)]
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::rules::join_below;
use super::spawn::prepare_mount_source;
#[cfg(target_os = "linux")]
use super::types::LinuxBwrapPlan;
use super::types::{LINUX_STABLE_BUILD_MOUNT, LINUX_STABLE_WORKSPACE_MOUNT};
use super::write_grants::CompiledModifyRules;

pub(super) use crate::credential_paths::{
    CARGO_PACKAGE_CACHE_LOCK_FILES, CARGO_WRITABLE_CACHE_SUBDIRS, profile_grants_write,
};

pub(super) fn cwd_is_writable_root(cwd: &Path, writable_roots: &[PathBuf]) -> bool {
    // A writable descendant cannot justify binding the entire cwd writable
    // through the stable aliases: ungranted siblings would become writable.
    writable_roots.iter().any(|root| cwd.starts_with(root))
}

/// Bind the managed worktree (and its `target/` directory) at stable `/tmp`
/// paths inside this sandbox's private tmpfs. Toolchain wrappers can rewrite
/// absolute paths onto those mounts so compiler caches hit across worktrees
/// without sharing a mutable Cargo target directory. [ORB-11259]
pub(super) fn append_stable_toolchain_mounts(
    out: &mut Vec<String>,
    cwd: &Path,
    rules: &CompiledModifyRules<'_>,
) -> Result<Option<Arc<File>>, OrbitError> {
    let target = cwd.join("target");
    let build_source = if rules.grants_write(&target) {
        open_build_cache(cwd)?
    } else {
        None
    };
    // Bind sources are host paths: a second bind does not inherit the first
    // destination's policy overlays. Replay the ordered mounts through both
    // aliases, clipping a containing restriction to the alias root itself.
    let policy_mounts: Vec<_> = out
        .windows(3)
        .filter(|args| matches!(args[0].as_str(), "--bind" | "--ro-bind"))
        .filter(|args| args[1] == args[2] && args[1] != "/")
        .map(|args| (args[0].clone(), PathBuf::from(&args[1])))
        .collect();
    out.extend([
        "--dir".to_string(),
        LINUX_STABLE_WORKSPACE_MOUNT.to_string(),
        "--bind".to_string(),
        cwd.display().to_string(),
        LINUX_STABLE_WORKSPACE_MOUNT.to_string(),
    ]);
    let workspace_mount = (cwd, Path::new(LINUX_STABLE_WORKSPACE_MOUNT));
    let build_mount = build_source.as_ref().map(|_| {
        out.extend([
            "--dir".to_string(),
            LINUX_STABLE_BUILD_MOUNT.to_string(),
            "--bind".to_string(),
            target.display().to_string(),
            LINUX_STABLE_BUILD_MOUNT.to_string(),
        ]);
        (target.as_path(), Path::new(LINUX_STABLE_BUILD_MOUNT))
    });
    for (root, alias) in std::iter::once(workspace_mount).chain(build_mount) {
        for (option, source) in &policy_mounts {
            let (source, destination) = if let Ok(relative) = source.strip_prefix(root) {
                (source.as_path(), join_below(alias, relative))
            } else if root.starts_with(source) {
                (root, alias.to_path_buf())
            } else {
                continue;
            };
            out.extend([
                option.clone(),
                source.display().to_string(),
                destination.display().to_string(),
            ]);
        }
    }
    Ok(build_source)
}

/// Open the build cache relative to the worktree descriptor. Creating one
/// directory and opening it without following links keeps both operations in
/// the admitted tree. A non-directory entry simply disables the cache alias.
#[cfg(unix)]
fn open_build_cache(cwd: &Path) -> Result<Option<Arc<File>>, OrbitError> {
    use std::os::fd::FromRawFd;
    use std::os::unix::fs::OpenOptionsExt;

    let flags = libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let error = |error| {
        OrbitError::Execution(format!(
            "prepare managed-worktree build cache in `{}`: {error}",
            cwd.display()
        ))
    };
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(cwd)
        .map_err(error)?;
    #[cfg(target_os = "linux")]
    check_mount_object(cwd, &directory)?;
    let name = c"target";
    // SAFETY: directory and name are valid for both relative operations.
    if unsafe { libc::mkdirat(directory.as_raw_fd(), name.as_ptr(), 0o777) } != 0 {
        let cause = std::io::Error::last_os_error();
        if cause.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(error(cause));
        }
    }
    // SAFETY: openat borrows the directory descriptor and returns an owned fd.
    let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), libc::O_RDONLY | flags) };
    if fd < 0 {
        let cause = std::io::Error::last_os_error();
        return match cause.raw_os_error() {
            Some(libc::ENOTDIR | libc::ELOOP) => Ok(None),
            _ => Err(error(cause)),
        };
    }
    // SAFETY: fd is newly opened and is owned by this File.
    let source = unsafe { File::from_raw_fd(fd) };
    prepare_mount_source(Arc::new(source)).map(Some)
}

#[cfg(target_os = "linux")]
pub(super) fn check_mount_object(path: &Path, file: &File) -> Result<(), OrbitError> {
    let physical = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
    if physical != path || file.metadata()?.file_type().is_symlink() {
        return Err(OrbitError::PolicyDenied(format!(
            "workspace mount source `{}` changed during sandbox preparation",
            path.display()
        )));
    }
    Ok(())
}

/// Keep the checked workspace objects live through Bubblewrap setup, including
/// ordered overlays and the mounts replayed at stable toolchain paths.
#[cfg(target_os = "linux")]
pub(super) fn pin_workspace_mounts(
    plan: &mut LinuxBwrapPlan,
    scope: &WorkspaceWriteScope,
) -> Result<(), OrbitError> {
    use std::os::unix::fs::OpenOptionsExt;

    let options_end = plan
        .args
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(plan.args.len());
    for index in 0..options_end.saturating_sub(2) {
        let option = match plan.args[index].as_str() {
            "--bind" => "--bind-fd",
            "--ro-bind" => "--ro-bind-fd",
            _ => continue,
        };
        let path = Path::new(&plan.args[index + 1]);
        if !path.starts_with(scope.root()) {
            continue;
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)?;
        check_mount_object(path, &file)?;
        let source = prepare_mount_source(Arc::new(file))?;
        plan.args[index] = option.to_string();
        plan.args[index + 1] = source.as_raw_fd().to_string();
        plan.mount_sources.push(source);
    }
    Ok(())
}

#[cfg(not(unix))]
fn open_build_cache(_cwd: &Path) -> Result<Option<Arc<File>>, OrbitError> {
    Ok(None)
}

/// Resolve Cargo's home directory the way cargo itself does: `$CARGO_HOME`
/// when set, otherwise the documented `$HOME/.cargo` default.
pub(super) fn cargo_home_dir(env: &orbit_common::EnvSnapshot) -> Option<PathBuf> {
    crate::credential_paths::cargo_home_dir(env.home(), env.cargo_home())
}

/// Bind Cargo's shared download caches writable inside the namespace.
///
/// The backend's read-only mounts make host paths immutable, which
/// is right for the host but wrong for the one tree a build legitimately
/// populates: `cargo fetch` writes the downloaded `.crate` under
/// `$CARGO_HOME/registry/cache`, unpacks it under `registry/src`, refreshes the
/// index sidecar under `registry/index/<registry>/.cache`, and clones a git
/// dependency under `$CARGO_HOME/git`. Without these mounts a worker whose
/// lockfile names a single crate the host has not cached yet fails its build
/// with `failed to open .../registry/cache/<crate>.crate: Read-only file
/// system`, and stays silent until then, because a fully warm cache needs no
/// write at all. The macOS profile grants the same paths, so the two backends
/// answer the question the same way. [ORB-12469]
///
/// The two `.package-cache*` locks are bound for the same reason macOS grants
/// them: cargo treats a lock it cannot open as a read-only registry and
/// proceeds *unlocked*, so leaving them read-only while the registry is
/// writable would let concurrent workers mutate one shared registry with no
/// serialization.
///
/// Deliberately not bound: `$CARGO_HOME` itself, `$CARGO_HOME/bin`, and the
/// credential files beside them, all of which stay under the read-only bind.
/// The caller emits these mounts only for a profile that already grants some
/// write, so a reviewer or other read-only profile keeps a fully immutable
/// host — the same rule the global host cache root follows. [ORB-11259]
/// Bubblewrap cannot bind a source that does not exist, so an absent path is
/// skipped rather than created on the host; cargo then sees the same read-only
/// cache it saw before, which is the pre-existing behavior and not a new
/// failure mode.
pub(super) fn append_cargo_download_cache_mounts(out: &mut Vec<String>, cargo_home: Option<&Path>) {
    let Some(cargo_home) = cargo_home else {
        return;
    };
    for relative in CARGO_WRITABLE_CACHE_SUBDIRS
        .iter()
        .chain(CARGO_PACKAGE_CACHE_LOCK_FILES)
    {
        let path = cargo_home.join(relative);
        if path.exists() {
            push_mount(out, "--bind", &path);
        }
    }
}

pub(super) fn push_mount(args: &mut Vec<String>, option: &str, path: &Path) {
    let rendered = path.display().to_string();
    args.push(option.to_string());
    args.push(rendered.clone());
    args.push(rendered);
}

/// Binds of a path onto itself already in `args`, in application order, by
/// physical path.
pub(super) fn identity_mounts(args: &[String]) -> Vec<(&'static str, PathBuf)> {
    args.windows(3)
        .filter(|args| args[1] == args[2] && (args[1] != "/" || args[0] == "--bind"))
        .filter_map(|args| {
            let option = match args[0].as_str() {
                "--bind" => "--bind",
                "--ro-bind" => "--ro-bind",
                _ => return None,
            };
            Some((option, physical_with_missing_tail(Path::new(&args[1]))))
        })
        .collect()
}

/// Bind each writable directory above `denied` onto itself, parent first,
/// unless it is already the exact target of the last bind that covers it.
///
/// A directory that is a mount point cannot be renamed aside, which keeps
/// `denied` at the path its rule names. A bind covers whatever was mounted
/// below it, so this runs just before the deny, after every mount that could
/// cover these directories.
pub(super) fn anchor_deny_parents(
    args: &mut Vec<String>,
    mounts: &mut Vec<(&'static str, PathBuf)>,
    denied: &Path,
) {
    let mut ancestors: Vec<&Path> = denied.ancestors().skip(1).collect();
    ancestors.reverse();
    for anchor in ancestors {
        let covering = mounts
            .iter()
            .rev()
            .find(|(_, target)| anchor.starts_with(target));
        if !matches!(covering, Some(("--bind", target)) if target != anchor) {
            continue;
        }
        push_mount(args, "--bind", anchor);
        mounts.push(("--bind", anchor.to_path_buf()));
    }
}
