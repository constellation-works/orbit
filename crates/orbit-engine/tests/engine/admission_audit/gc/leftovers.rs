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

    use std::ffi::{OsStr, OsString};
    use std::os::unix::ffi::OsStrExt;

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
    let non_utf8_worktree = temp.path().join(OsStr::from_bytes(b"wt-\xff"));
    let non_utf8_add = crate::git_test_support::command()
        .arg("worktree")
        .arg("add")
        .arg("--detach")
        .arg(&non_utf8_worktree)
        .arg("HEAD")
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(
        non_utf8_add.status.success(),
        "git worktree add non-UTF-8 failed: {}",
        String::from_utf8_lossy(&non_utf8_add.stderr)
    );
    let run = pipeline_run("jrun-bounded", JobRunState::Success, &["ORB-BOUNDED"]);
    let worktree = resolved_task_worktree(&repo, &run);
    add_worktree(&repo, &worktree, "orbit/bounded");
    let listing = crate::git_test_support::command()
        .args(["worktree", "list", "--porcelain", "-z"])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(listing.status.success());
    assert!(
        listing.stdout.windows(1).any(|b| b == [0xff]),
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
