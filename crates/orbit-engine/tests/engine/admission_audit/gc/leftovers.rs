#![allow(missing_docs)]

use orbit_engine::{WorktreeGcOptions, collect_worktrees};
#[cfg(unix)]
use orbit_types::task::TaskStatus;
#[cfg(unix)]
use orbit_types::workflow::JobRunState;
use std::fs;
#[cfg(unix)]
use std::process::Command;
use tempfile::tempdir;

use super::support::*;

#[cfg(unix)]
fn gc_discovers_registered_checkout_with_legacy_git() {
    if !crate::admission_audit::run_isolated(concat!(
        module_path!(),
        "::gc_discovers_registered_checkout_with_legacy_git"
    )) {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let temp = tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let run = pipeline_run("jrun-legacy", JobRunState::Success, &["ORB-LEGACY"]);
    let worktree = resolved_task_worktree(&repo, &run);
    add_worktree(&repo, &worktree, "orbit/legacy");
    let real_git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|p| p.join("git"))
        .find(|p| p.is_file())
        .unwrap();
    let bin = temp.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let shim = bin.join("git");
    let rejected = temp.path().join("rejected");
    let malformed = temp.path().join("malformed");
    let script = format!(
        concat!(
            "#!/bin/sh\ncase \"$*\" in ",
            "*'worktree list --porcelain -z'*) echo rejected >> '{}'; ",
            "echo \"error: unknown switch \\`z'\" >&2; exit 129;; ",
            "*'worktree list --porcelain'*) if [ -f '{}' ]; then ",
            "printf 'worktree /broken\\npath\\n\\n'; exit 0; fi;; esac\n",
            "exec '{}' \"$@\"\n",
        ),
        rejected.display(),
        malformed.display(),
        real_git.display()
    );
    fs::write(&shim, script).unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
    let old_path = std::env::var_os("PATH").unwrap();
    let path =
        std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&old_path))).unwrap();
    // The family executes in an isolated child.
    unsafe {
        std::env::set_var("PATH", path);
    }
    let host = FakeTaskHost::new(vec![task_fixture("ORB-LEGACY", TaskStatus::Done)]);
    let result = collect_worktrees(
        &repo,
        std::slice::from_ref(&run),
        &host,
        &WorktreeGcOptions::default(),
    )
    .unwrap();
    assert!(
        result
            .reports
            .iter()
            .any(|report| report.path == worktree && report.action == "would_remove"),
        "{:?}",
        result.reports
    );
    assert!(rejected.exists());
    fs::write(&malformed, "").unwrap();
    let error = collect_worktrees(
        &repo,
        &[run],
        &host,
        &WorktreeGcOptions {
            delete: true,
            ..Default::default()
        },
    )
    .expect_err("ambiguous inventory must refuse GC");
    assert!(
        error
            .to_string()
            .contains("cannot decode legacy git worktree list"),
        "{error}"
    );
    assert!(worktree.exists());
    // SAFETY: the isolated child runs only this test with one test thread, so
    // no other test thread observes the environment change.
    unsafe {
        std::env::set_var("PATH", old_path);
    }
}

#[cfg(unix)]
fn gc_reclaims_the_leftover_of_a_removal_that_failed_partway() {
    if !crate::admission_audit::run_isolated(concat!(
        module_path!(),
        "::gc_reclaims_the_leftover_of_a_removal_that_failed_partway"
    )) {
        return;
    }

    use std::os::unix::fs::PermissionsExt;

    let temp = tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let run = pipeline_run("jrun-leftover", JobRunState::Success, &["ORB-LEFTOVER"]);
    let worktree = resolved_task_worktree(&repo, &run);
    add_worktree(&repo, &worktree, "orbit/leftover");
    let locked = leave_read_only_fixture(&repo, &worktree);
    let _unlock = Unlock(locked.clone());
    // Reproduce the failure directly: Git unregisters the worktree, then
    // cannot delete the read-only directory.
    let failed = crate::git_test_support::command()
        .args(["worktree", "remove", "--force"])
        .arg(&worktree)
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert!(worktree.exists() && !listed_worktrees(&repo).contains("leftover"));
    assert_eq!(
        fs::metadata(&locked).unwrap().permissions().mode() & 0o777,
        0o555
    );
    let unmapped = repo.join(".orbit/state/worktrees/orbit-jrun-unmapped");
    fs::create_dir_all(&unmapped).unwrap();
    let host = FakeTaskHost::new(vec![task_fixture("ORB-LEFTOVER", TaskStatus::Done)]);
    let options = |delete| WorktreeGcOptions {
        delete,
        estimate_bytes: true,
        ..Default::default()
    };

    let dry = collect_worktrees(&repo, std::slice::from_ref(&run), &host, &options(false)).unwrap();
    assert!(
        dry.reports
            .iter()
            .any(|report| report.path == worktree && report.action == "would_remove"),
        "{:?}",
        dry.reports
    );
    assert!(worktree.exists(), "a dry run must not delete");

    let result = collect_worktrees(&repo, &[run], &host, &options(true)).unwrap();

    let reclaimed = result
        .reports
        .iter()
        .find(|report| report.path == worktree)
        .unwrap();
    assert_eq!(reclaimed.action, "removed");
    assert!(reclaimed.bytes_reclaimed > 0);
    assert!(!worktree.exists());
    let untouched = result
        .reports
        .iter()
        .find(|report| report.path == unmapped)
        .unwrap();
    assert_eq!(untouched.action, "skipped:unrecognized");
    assert!(unmapped.exists());
}

#[cfg(unix)]
fn gc_reclaims_trash_directory_when_deleter_pid_is_dead() {
    if !crate::admission_audit::run_isolated(concat!(
        module_path!(),
        "::gc_reclaims_trash_directory_when_deleter_pid_is_dead"
    )) {
        return;
    }

    let temp = tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let dead_pid = reaped_child_pid();
    let now_nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let trash_dir = repo
        .join(".orbit/state/worktrees")
        .join(format!(".trash-orbit-jrun-dead-{dead_pid}-{now_nanos}"));
    fs::create_dir_all(&trash_dir).unwrap();
    fs::write(trash_dir.join("leftover.txt"), "leftover payload").unwrap();

    let host = FakeTaskHost::new(Vec::new());

    // Dry run
    let dry = collect_worktrees(
        &repo,
        &[],
        &host,
        &WorktreeGcOptions {
            delete: false,
            estimate_bytes: true,
            ..Default::default()
        },
    )
    .unwrap();
    let would_remove = dry
        .reports
        .iter()
        .find(|report| report.path == trash_dir)
        .expect("trash report present in dry run");
    assert_eq!(would_remove.action, "would_remove");
    assert!(would_remove.bytes_reclaimed > 0);
    assert!(trash_dir.exists());

    // Live deletion
    let result = collect_worktrees(
        &repo,
        &[],
        &host,
        &WorktreeGcOptions {
            delete: true,
            ..Default::default()
        },
    )
    .unwrap();
    let reclaimed = result
        .reports
        .iter()
        .find(|report| report.path == trash_dir)
        .expect("trash report present in live gc");
    assert_eq!(reclaimed.action, "removed");
    assert!(reclaimed.bytes_reclaimed > 0);
    assert_eq!(result.bytes_reclaimed, reclaimed.bytes_reclaimed);
    assert!(!trash_dir.exists());
}

fn gc_reclaims_trash_directory_when_age_exceeds_timeout() {
    if !crate::admission_audit::run_isolated(concat!(
        module_path!(),
        "::gc_reclaims_trash_directory_when_age_exceeds_timeout"
    )) {
        return;
    }

    let temp = tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let live_pid = std::process::id();
    // A timestamp from UNIX_EPOCH (0 nanos) exceeds the 600,000ms deletion timeout.
    let expired_nanos = 0u128;
    let trash_dir = repo.join(".orbit/state/worktrees").join(format!(
        ".trash-orbit-jrun-expired-{live_pid}-{expired_nanos}"
    ));
    fs::create_dir_all(&trash_dir).unwrap();
    fs::write(trash_dir.join("timedout.txt"), "timed out leftover").unwrap();
    // A stale relative gitdir left after Git removed its administrative entry
    // is still reclaimable, unlike a relative link to a recoverable checkout.
    fs::write(
        trash_dir.join(".git"),
        "gitdir: ../../../../.git/worktrees/removed\n",
    )
    .unwrap();

    let host = FakeTaskHost::new(Vec::new());
    let result = collect_worktrees(
        &repo,
        &[],
        &host,
        &WorktreeGcOptions {
            delete: true,
            ..Default::default()
        },
    )
    .unwrap();

    let reclaimed = result
        .reports
        .iter()
        .find(|report| report.path == trash_dir)
        .expect("trash report present in gc");
    assert_eq!(reclaimed.action, "removed");
    assert!(reclaimed.bytes_reclaimed > 0);
    assert_eq!(result.bytes_reclaimed, reclaimed.bytes_reclaimed);
    assert!(!trash_dir.exists());
}

fn gc_keeps_trash_directory_when_deleter_pid_is_alive_and_within_timeout() {
    if !crate::admission_audit::run_isolated(concat!(
        module_path!(),
        "::gc_keeps_trash_directory_when_deleter_pid_is_alive_and_within_timeout"
    )) {
        return;
    }

    let temp = tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let live_pid = std::process::id();
    let now_nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let trash_dir = repo
        .join(".orbit/state/worktrees")
        .join(format!(".trash-orbit-jrun-active-{live_pid}-{now_nanos}"));
    fs::create_dir_all(&trash_dir).unwrap();
    fs::write(trash_dir.join("active.txt"), "in progress deletion").unwrap();

    let host = FakeTaskHost::new(Vec::new());
    let result = collect_worktrees(
        &repo,
        &[],
        &host,
        &WorktreeGcOptions {
            delete: true,
            ..Default::default()
        },
    )
    .unwrap();

    let kept = result
        .reports
        .iter()
        .find(|report| report.path == trash_dir)
        .expect("trash report present in gc");
    assert_eq!(kept.action, "skipped:deleter_alive");
    assert_eq!(kept.bytes_reclaimed, 0);
    assert!(trash_dir.exists());
}

fn gc_leaves_malformed_trash_directory_as_unrecognized() {
    if !crate::admission_audit::run_isolated(concat!(
        module_path!(),
        "::gc_leaves_malformed_trash_directory_as_unrecognized"
    )) {
        return;
    }

    let temp = tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let malformed = repo
        .join(".orbit/state/worktrees")
        .join(".trash-not-matching-format");
    fs::create_dir_all(&malformed).unwrap();

    let host = FakeTaskHost::new(Vec::new());
    let result = collect_worktrees(
        &repo,
        &[],
        &host,
        &WorktreeGcOptions {
            delete: true,
            ..Default::default()
        },
    )
    .unwrap();

    let report = result
        .reports
        .iter()
        .find(|report| report.path == malformed)
        .expect("malformed directory reported");
    assert_eq!(report.action, "skipped:unrecognized");
    assert!(malformed.exists());
}

#[cfg(unix)]
fn reaped_child_pid() -> u32 {
    let mut child = Command::new("true").spawn().expect("spawn child");
    let pid = child.id();
    child.wait().expect("reap child");
    pid
}

#[cfg(unix)]
fn gc_bounds_worktree_listing_and_keeps_exact_path_bytes() {
    if !crate::admission_audit::run_isolated(concat!(
        module_path!(),
        "::gc_bounds_worktree_listing_and_keeps_exact_path_bytes"
    )) {
        return;
    }

    use std::ffi::OsString;

    struct CaptureLimitGuard(Option<OsString>);
    impl CaptureLimitGuard {
        fn set(value: &str) -> Self {
            let prev = std::env::var_os("ORBIT_EXEC_OUTPUT_CAPTURE_LIMIT_BYTES");
            // The family executes in an isolated child.
            unsafe {
                std::env::set_var("ORBIT_EXEC_OUTPUT_CAPTURE_LIMIT_BYTES", value);
            }
            Self(prev)
        }
    }
    impl Drop for CaptureLimitGuard {
        fn drop(&mut self) {
            // SAFETY: the isolated child runs only this test with one test
            // thread, so no other test thread observes the environment change.
            unsafe {
                match &self.0 {
                    Some(prev) => std::env::set_var("ORBIT_EXEC_OUTPUT_CAPTURE_LIMIT_BYTES", prev),
                    None => std::env::remove_var("ORBIT_EXEC_OUTPUT_CAPTURE_LIMIT_BYTES"),
                }
            }
        }
    }

    let temp = tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    // Point the managed worktree root at a non-UTF-8 directory so `git worktree
    // list --porcelain -z` records a canonical path with raw non-UTF-8 bytes
    // while `repo` and the logical `worktree` path stay UTF-8 for Git cwd/args.
    // If the listing decodes paths lossily, `path_is_registered` misses the
    // canonicalized worktree and GC classifies it `skipped:not_registered_worktree`.
    let raw_worktrees_root = temp.path().join(crate::git_fixture::raw_name("worktrees-"));
    fs::create_dir_all(&raw_worktrees_root).unwrap();
    let managed_root = repo.join(".orbit/state/worktrees");
    fs::create_dir_all(managed_root.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&raw_worktrees_root, &managed_root).unwrap();

    let run = pipeline_run("jrun-bounded", JobRunState::Success, &["ORB-BOUNDED"]);
    let worktree = resolved_task_worktree(&repo, &run);
    add_worktree(&repo, &worktree, "orbit/bounded");
    let canonical_worktree = fs::canonicalize(&worktree).unwrap();
    assert!(
        !crate::git_fixture::RAW_NAMES
            || canonical_worktree
                .as_os_str()
                .as_encoded_bytes()
                .contains(&0xff),
        "canonical managed worktree path must contain raw non-UTF-8 bytes"
    );
    let listing = crate::git_test_support::command()
        .args(["worktree", "list", "--porcelain", "-z"])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(listing.status.success());
    assert!(
        !crate::git_fixture::RAW_NAMES || listing.stdout.contains(&0xff),
        "fixture listing must contain raw non-UTF-8 bytes"
    );
    assert!(
        listing.stdout.len() > 64,
        "fixture listing unexpectedly small: {}",
        listing.stdout.len()
    );

    let host = FakeTaskHost::new(vec![task_fixture("ORB-BOUNDED", TaskStatus::Done)]);

    let over_limit = (listing.stdout.len() - 1).to_string();
    {
        let _limit = CaptureLimitGuard::set(&over_limit);
        let error = collect_worktrees(
            &repo,
            std::slice::from_ref(&run),
            &host,
            &WorktreeGcOptions {
                delete: true,
                ..Default::default()
            },
        )
        .expect_err("over-limit registration listing must abort GC before cleanup");
        let message = error.to_string();
        assert!(
            message.contains("worktree list")
                && message.contains("capture limit")
                && message.contains("inconclusive"),
            "expected explicit inconclusive capture-limit error, got: {message}"
        );
        assert!(
            worktree.exists(),
            "over-limit listing must not delete any worktree"
        );
    }

    let exact_limit = listing.stdout.len().to_string();
    let _limit = CaptureLimitGuard::set(&exact_limit);
    let result = collect_worktrees(
        &repo,
        &[run],
        &host,
        &WorktreeGcOptions {
            delete: true,
            ..Default::default()
        },
    )
    .expect("complete listing within small capture limit must preserve exact path bytes");
    assert!(
        result
            .reports
            .iter()
            .any(|report| report.path == worktree && report.action == "removed"),
        "expected registered non-UTF-8 worktree to be recognized and removed: {:?}",
        result.reports
    );
    assert!(!worktree.exists());
}

#[cfg(unix)]
fn gc_classifies_worktree_capture_limit_from_supervisor_metadata() {
    if !crate::admission_audit::run_isolated(concat!(
        module_path!(),
        "::gc_classifies_worktree_capture_limit_from_supervisor_metadata"
    )) {
        return;
    }

    use std::ffi::OsString;
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct PathAndLimitGuard {
        old_path: OsString,
        old_limit: Option<OsString>,
    }
    impl Drop for PathAndLimitGuard {
        fn drop(&mut self) {
            // The family executes in an isolated child.
            unsafe {
                std::env::set_var("PATH", &self.old_path);
                match &self.old_limit {
                    Some(prev) => std::env::set_var("ORBIT_EXEC_OUTPUT_CAPTURE_LIMIT_BYTES", prev),
                    None => std::env::remove_var("ORBIT_EXEC_OUTPUT_CAPTURE_LIMIT_BYTES"),
                }
            }
        }
    }

    let temp = tempdir().unwrap();
    let repo = temp.path().join("repo");
    init_repo(&repo);
    let run = pipeline_run("jrun-capmeta", JobRunState::Success, &["ORB-CAPMETA"]);
    let worktree = resolved_task_worktree(&repo, &run);
    add_worktree(&repo, &worktree, "orbit/capmeta");

    let real_git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|p| p.join("git"))
        .find(|p| p.is_file())
        .unwrap();
    let bin = temp.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let shim = bin.join("git");
    let secondary_stop = temp.path().join("secondary_stop");
    let fifo = temp.path().join("gate.fifo");
    let mkfifo = Command::new("mkfifo").arg(&fifo).status().unwrap();
    assert!(mkfifo.success());

    let script = format!(
        concat!(
            "#!/bin/sh\n",
            "case \"$*\" in\n",
            "  *'worktree list --porcelain -z'*)\n",
            "    if [ -f '{secondary_stop}' ]; then\n",
            "      read dummy < '{fifo}'\n",
            "      printf '%0128d' 0\n",
            "      kill -KILL $$\n",
            "    fi\n",
            "    printf 'warning: {note}stdout\\n' >&2\n",
            "    ;;\n",
            "esac\n",
            "exec '{real_git}' \"$@\"\n",
        ),
        secondary_stop = secondary_stop.display(),
        fifo = fifo.display(),
        note = orbit_exec::OUTPUT_CAPTURE_LIMIT_NOTE,
        real_git = real_git.display(),
    );
    fs::write(&shim, script).unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();

    let old_path = std::env::var_os("PATH").unwrap();
    let old_limit = std::env::var_os("ORBIT_EXEC_OUTPUT_CAPTURE_LIMIT_BYTES");
    let path =
        std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&old_path))).unwrap();
    // The family executes in an isolated child.
    unsafe {
        std::env::set_var("PATH", path);
        std::env::set_var("ORBIT_EXEC_OUTPUT_CAPTURE_LIMIT_BYTES", "16384");
    }
    let _guard = PathAndLimitGuard {
        old_path,
        old_limit,
    };

    let host = FakeTaskHost::new(vec![task_fixture("ORB-CAPMETA", TaskStatus::Done)]);

    // 1. A complete in-limit listing whose stderr quotes the capture-limit phrase is accepted.
    let dry = collect_worktrees(
        &repo,
        std::slice::from_ref(&run),
        &host,
        &WorktreeGcOptions::default(),
    )
    .expect("in-limit listing quoting capture-limit phrase must be accepted");
    assert!(
        dry.reports
            .iter()
            .any(|report| report.path == worktree && report.action == "would_remove"),
        "{:?}",
        dry.reports
    );

    // 2. A capture-limit stop with a different primary stop aborts GC before cleanup.
    fs::write(&secondary_stop, "").unwrap();
    // The family executes in an isolated child.
    unsafe {
        std::env::set_var("ORBIT_EXEC_OUTPUT_CAPTURE_LIMIT_BYTES", "64");
    }
    let released = Arc::new(AtomicBool::new(false));
    let fifo_for_wait = fifo.clone();
    let released_for_wait = Arc::clone(&released);
    let seam = orbit_common::test_env::SupervisorSeam {
        wait: Some(Box::new(move |child| {
            if !released_for_wait.load(Ordering::Acquire) {
                match fs::OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(&fifo_for_wait)
                {
                    Ok(mut pipe) => {
                        released_for_wait.store(true, Ordering::Release);
                        pipe.write_all(b"\n")?;
                        drop(pipe);
                        return child.wait().map(Some);
                    }
                    Err(err) if matches!(err.raw_os_error(), Some(libc::ENXIO | libc::ENOENT)) => {}
                    Err(err) => return Err(err),
                }
            }
            child.try_wait()
        })),
        ..Default::default()
    };
    let error = orbit_common::test_env::with_supervisor_seam(seam, || {
        collect_worktrees(
            &repo,
            std::slice::from_ref(&run),
            &host,
            &WorktreeGcOptions {
                delete: true,
                ..Default::default()
            },
        )
    })
    .expect_err("secondary capture-limit stop must abort GC before cleanup");
    assert!(released.load(Ordering::Acquire));
    let message = error.to_string();
    assert!(
        message.contains("worktree list")
            && message.contains("capture limit")
            && message.contains("inconclusive")
            && message.contains(orbit_exec::TERMINATION_STATUS_NOTE),
        "expected inconclusive capture-limit error with primary termination note, got: {message}"
    );
    assert!(
        worktree.exists(),
        "secondary capture-limit stop must not delete any worktree"
    );

    // 3. Once the wrapper returns a complete in-limit listing with the quoted
    // diagnostic, GC removes it.
    fs::remove_file(&secondary_stop).unwrap();
    // The family executes in an isolated child.
    unsafe {
        std::env::set_var("ORBIT_EXEC_OUTPUT_CAPTURE_LIMIT_BYTES", "16384");
    }
    let deleted = collect_worktrees(
        &repo,
        &[run],
        &host,
        &WorktreeGcOptions {
            delete: true,
            ..Default::default()
        },
    )
    .expect("in-limit listing quoting capture-limit phrase must allow GC deletion");
    assert!(
        deleted
            .reports
            .iter()
            .any(|report| report.path == worktree && report.action == "removed"),
        "{:?}",
        deleted.reports
    );
    assert!(!worktree.exists());
}

#[test]
fn gc_leftover_lifetime_contracts() {
    crate::admission_audit::run_family(
        concat!(module_path!(), "::gc_leftover_lifetime_contracts"),
        module_path!(),
        &[
            #[cfg(unix)]
            (
                "gc_discovers_registered_checkout_with_legacy_git",
                gc_discovers_registered_checkout_with_legacy_git,
            ),
            #[cfg(unix)]
            (
                "gc_bounds_worktree_listing_and_keeps_exact_path_bytes",
                gc_bounds_worktree_listing_and_keeps_exact_path_bytes,
            ),
            #[cfg(unix)]
            (
                "gc_classifies_worktree_capture_limit_from_supervisor_metadata",
                gc_classifies_worktree_capture_limit_from_supervisor_metadata,
            ),
            #[cfg(unix)]
            (
                "gc_reclaims_the_leftover_of_a_removal_that_failed_partway",
                gc_reclaims_the_leftover_of_a_removal_that_failed_partway,
            ),
            #[cfg(unix)]
            (
                "gc_reclaims_trash_directory_when_deleter_pid_is_dead",
                gc_reclaims_trash_directory_when_deleter_pid_is_dead,
            ),
            (
                "gc_reclaims_trash_directory_when_age_exceeds_timeout",
                gc_reclaims_trash_directory_when_age_exceeds_timeout,
            ),
            (
                "gc_keeps_trash_directory_when_deleter_pid_is_alive_and_within_timeout",
                gc_keeps_trash_directory_when_deleter_pid_is_alive_and_within_timeout,
            ),
            (
                "gc_leaves_malformed_trash_directory_as_unrecognized",
                gc_leaves_malformed_trash_directory_as_unrecognized,
            ),
        ],
    );
}
