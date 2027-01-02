//! Checkout scratch collection. Run observation deliberately does not reconcile.

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) mod filesystem {
    use orbit_common::fs::io::dir_at;
    use std::ffi::{CStr, CString};
    use std::io;
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    use super::{OrbitError, TmpGcReport, TmpGcResult};

    /// How [`open_scratch_dir`] handles a missing `tmp` directory beneath an
    /// existing `.orbit` directory.
    #[derive(Clone, Copy)]
    pub(in crate::app::gc) enum MissingTmp {
        /// Treat a missing `tmp` directory as an empty sweep.
        Skip,
        /// Create `tmp` inside `.orbit` with mode `0700` and open it.
        Create,
    }

    /// What one no-follow walk of an entry saw.
    #[derive(Clone, Copy, Default)]
    pub(in crate::app::gc) struct Tally {
        pub bytes: u64,
        /// Newest `(seconds, nanoseconds)` mtime of the entry or anything
        /// beneath it, read from the link itself for a symlink.
        pub newest: (i64, i64),
    }

    pub(super) fn collect(
        checkout: &Path,
        result: &mut TmpGcResult,
        check_runs: impl FnOnce() -> Result<(), OrbitError>,
    ) -> Result<(), OrbitError> {
        collect_inner(checkout, result, check_runs, || {})
    }

    #[cfg(test)]
    pub(in crate::app::gc) fn collect_with_after_listing(
        checkout: &Path,
        result: &mut TmpGcResult,
        check_runs: impl FnOnce() -> Result<(), OrbitError>,
        after_listing: impl FnMut(),
    ) -> Result<(), OrbitError> {
        collect_inner(checkout, result, check_runs, after_listing)
    }

    fn collect_inner(
        checkout: &Path,
        result: &mut TmpGcResult,
        check_runs: impl FnOnce() -> Result<(), OrbitError>,
        mut after_listing: impl FnMut(),
    ) -> Result<(), OrbitError> {
        let missing_tmp = if result.dry_run {
            MissingTmp::Skip
        } else {
            MissingTmp::Create
        };
        let Some(tmp) = open_scratch_dir(checkout, missing_tmp)? else {
            return Ok(());
        };
        let mut names = names(&tmp)?;
        names.sort();
        after_listing();
        // Finish the entire no-follow measurement before removing anything.
        for name in &names {
            let tally = if result.dry_run {
                let Some(tally) = measure(&tmp, name, &mut after_listing)? else {
                    continue;
                };
                tally
            } else {
                walk(&tmp, name, false)?
            };
            let bytes = tally.bytes;
            result.bytes_reclaimable = result.bytes_reclaimable.saturating_add(bytes);
            result.reports.push(TmpGcReport {
                path: result
                    .path
                    .join(std::ffi::OsStr::from_bytes(name.to_bytes())),
                action: "would_remove",
                bytes_reclaimable: bytes,
                bytes_reclaimed: 0,
            });
        }
        if !result.dry_run {
            // Measurement can take time; observe admission again immediately
            // before deletion. Never reconcile or cancel a run to make room.
            check_runs()?;
            for (name, report) in names.iter().zip(&mut result.reports) {
                report.bytes_reclaimed = walk(&tmp, name, true)?.bytes;
                report.action = "removed";
                result.entries_removed += 1;
                result.bytes_reclaimed = result
                    .bytes_reclaimed
                    .saturating_add(report.bytes_reclaimed);
            }
        }
        Ok(())
    }

    /// Open `checkout/.orbit/tmp` component by component without following
    /// symlinks. Returns `Ok(None)` when `.orbit` is missing, or when `tmp` is
    /// missing under [`MissingTmp::Skip`].
    pub(in crate::app::gc) fn open_scratch_dir(
        checkout: &Path,
        missing_tmp: MissingTmp,
    ) -> Result<Option<OwnedFd>, OrbitError> {
        // Pin each directory separately. Neither `.orbit`, `tmp`, nor any
        // descendant can redirect a traversal through a symlink after a check.
        let root_name = CString::new(checkout.as_os_str().as_bytes())
            .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
        let root = open_directory(libc::AT_FDCWD, &root_name)?;
        let orbit = match open_directory(root.as_raw_fd(), c".orbit") {
            Ok(orbit) => orbit,
            // No `.orbit` means no scratch to measure or remove, in any mode.
            // Confirm must not create it as a side effect of GC.
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let tmp = match open_directory(orbit.as_raw_fd(), c"tmp") {
            Ok(tmp) => tmp,
            Err(error) if error.kind() == io::ErrorKind::NotFound => match missing_tmp {
                MissingTmp::Skip => return Ok(None),
                MissingTmp::Create => {
                    // SAFETY: orbit is an owned directory descriptor; name is a
                    // single NUL-terminated component. No path traversal occurs.
                    if unsafe { libc::mkdirat(orbit.as_raw_fd(), c"tmp".as_ptr(), 0o700) } < 0 {
                        return Err(io::Error::last_os_error().into());
                    }
                    open_directory(orbit.as_raw_fd(), c"tmp")?
                }
            },
            Err(error) => return Err(error.into()),
        };
        Ok(Some(tmp))
    }

    pub(in crate::app::gc) fn open_directory(
        parent: libc::c_int,
        name: &CStr,
    ) -> io::Result<OwnedFd> {
        dir_at::open_dir_no_follow(parent, name)
    }

    pub(in crate::app::gc) fn names(directory: &OwnedFd) -> io::Result<Vec<CString>> {
        // Opening `.` gives the read its own offset, so subsequent walks
        // enumerate independently of earlier preview/measurement walks.
        dir_at::read_dir_names_at(
            directory.as_raw_fd(),
            c".",
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    }

    pub(in crate::app::gc) fn walk(
        parent: &OwnedFd,
        name: &CStr,
        delete: bool,
    ) -> io::Result<Tally> {
        let Some(tally) = walk_inner(parent, name, delete, false, &mut || {})? else {
            return Err(io::Error::other(
                "strict scratch walk unexpectedly skipped a missing entry",
            ));
        };
        Ok(tally)
    }

    /// Measure one preview entry, ignoring it if it disappears at any point
    /// in its no-follow traversal. Strict walks used by deletion and age-based
    /// collection keep reporting the I/O error.
    fn measure(
        parent: &OwnedFd,
        name: &CStr,
        after_listing: &mut impl FnMut(),
    ) -> io::Result<Option<Tally>> {
        walk_inner(parent, name, false, true, after_listing)
    }

    fn walk_inner(
        parent: &OwnedFd,
        name: &CStr,
        delete: bool,
        skip_vanished: bool,
        after_listing: &mut impl FnMut(),
    ) -> io::Result<Option<Tally>> {
        let metadata = match dir_at::fstat_at_no_follow(parent.as_raw_fd(), name) {
            Ok(metadata) => metadata,
            Err(error) if skip_vanished && error.kind() == io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let is_directory = metadata.st_mode & libc::S_IFMT == libc::S_IFDIR;
        // The stat time fields are `i64` on 64-bit targets and narrower on
        // 32-bit ones; widen them without a cast either way.
        #[allow(clippy::useless_conversion)]
        let newest = (
            i64::from(metadata.st_mtime),
            i64::from(metadata.st_mtime_nsec),
        );
        let mut tally = Tally { bytes: 0, newest };
        if is_directory {
            let directory = match open_directory(parent.as_raw_fd(), name) {
                Ok(directory) => directory,
                Err(error) if skip_vanished && error.kind() == io::ErrorKind::NotFound => {
                    return Ok(None);
                }
                Err(error) => return Err(error),
            };
            let children = match names(&directory) {
                Ok(children) => children,
                Err(error) if skip_vanished && error.kind() == io::ErrorKind::NotFound => {
                    return Ok(None);
                }
                Err(error) => return Err(error),
            };
            after_listing();
            for child_name in children {
                let Some(child) = walk_inner(
                    &directory,
                    &child_name,
                    delete,
                    skip_vanished,
                    after_listing,
                )?
                else {
                    continue;
                };
                tally.bytes = tally.bytes.saturating_add(child.bytes);
                tally.newest = tally.newest.max(child.newest);
            }
        } else if matches!(
            metadata.st_mode & libc::S_IFMT,
            libc::S_IFREG | libc::S_IFLNK
        ) {
            tally.bytes = u64::try_from(metadata.st_size).unwrap_or(0);
        }
        if delete {
            let flags = if is_directory { libc::AT_REMOVEDIR } else { 0 };
            // Removal addresses one entry of the pinned parent. A symlink is
            // removed itself, never its target. A type swap fails rather than
            // switching between file and directory removal.
            dir_at::unlink_at(parent.as_raw_fd(), name, flags)?;
        }
        Ok(Some(tally))
    }
}

use orbit_common::fs::path::orbit_scratch_dir;
use orbit_runtime::JobRuns;
use orbit_store::contract::JobRunQuery;
use orbit_types::workflow::{JobRun, JobRunState};
use serde::Serialize;
use std::path::PathBuf;

use crate::OrbitError;
use crate::runtime::Stored;

#[derive(Debug, Serialize)]
pub struct TmpGcReport {
    #[serde(serialize_with = "display_path")]
    pub path: PathBuf,
    pub action: &'static str,
    pub bytes_reclaimable: u64,
    pub bytes_reclaimed: u64,
}

#[derive(Debug, Serialize)]
pub struct TmpGcResult {
    #[serde(serialize_with = "display_path")]
    pub path: PathBuf,
    pub dry_run: bool,
    /// Number of top-level entries removed, including whole directory trees.
    pub entries_removed: usize,
    pub bytes_reclaimable: u64,
    pub bytes_reclaimed: u64,
    pub reports: Vec<TmpGcReport>,
}

/// Preview or empty this workspace checkout's `.orbit/tmp`, retaining the
/// directory. Pending, running, and retrying runs refuse deletion even with
/// stale owners.
pub fn gc_tmp(rt: &Stored, delete: bool) -> Result<TmpGcResult, OrbitError> {
    if delete {
        refuse_active_tmp_gc(rt)?;
    }
    let checkout = rt.base().paths().repo_root.canonicalize()?;
    let mut result = TmpGcResult {
        path: orbit_scratch_dir(&checkout),
        dry_run: !delete,
        entries_removed: 0,
        bytes_reclaimable: 0,
        bytes_reclaimed: 0,
        reports: Vec::new(),
    };
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    filesystem::collect(&checkout, &mut result, || refuse_active_tmp_gc(rt))?;
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    return Err(OrbitError::InvalidInput(
        "tmp collection requires Linux or macOS directory-relative filesystem operations".into(),
    ));
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Ok(result)
}

fn refuse_active_tmp_gc(rt: &Stored) -> Result<(), OrbitError> {
    let mut run_ids: Vec<_> = active_scratch_runs(rt.stores().jobs())?
        .into_iter()
        .map(|run| run.run_id)
        .collect();
    run_ids.sort();
    if run_ids.is_empty() {
        Ok(())
    } else {
        Err(OrbitError::TmpGcActiveRuns { run_ids })
    }
}

/// Query runs whose scratch paths are still in use (`pending`, `running`, or
/// `retrying`), excluding steps. Observed without reconciling so a stale owner
/// still counts as active.
pub(super) fn active_scratch_runs(jobs: &JobRuns) -> Result<Vec<JobRun>, OrbitError> {
    let mut runs = jobs.list_job_runs_filtered(&JobRunQuery {
        active_only: true,
        include_steps: false,
        ..JobRunQuery::default()
    })?;
    // `active_only` is pending/running only. A retrying run sleeps between
    // attempts and then executes again, so its scratch is still in use.
    runs.extend(jobs.list_job_runs_filtered(&JobRunQuery {
        state: Some(JobRunState::Retrying),
        include_steps: false,
        ..JobRunQuery::default()
    })?);
    Ok(runs)
}

// Reports use the same lossy display as human output, while traversal retains
// the original byte names. A non-UTF-8 entry must not fail JSON after deletion.
fn display_path<S: serde::Serializer>(
    path: &std::path::Path,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&path.to_string_lossy())
}
