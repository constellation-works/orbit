//  `decode_worktree_porcelain` at its public boundary: paths with embedded
//  newlines, `branch`, `locked <reason>`, and strict refusal of malformed
//  NUL-delimited listings.

#[test]
fn worktree_porcelain_decoder_handles_newlines_and_refuses_malformed_input() {
    use orbit_common::fs::git::{GitWorktreePorcelainRecord, decode_worktree_porcelain};
    use std::ffi::OsString;

    let newline_listing = [
        b"worktree /tmp/repo/line\nbreak\0".as_slice(),
        b"HEAD 0123456789abcdef\0",
        b"branch refs/heads/feature/newline\0",
        b"locked reason with\nnewline\0\0",
    ]
    .concat();
    assert_eq!(
        decode_worktree_porcelain(&newline_listing).expect("valid NUL-delimited listing"),
        vec![GitWorktreePorcelainRecord {
            path: PathBuf::from("/tmp/repo/line\nbreak"),
            branch: Some(OsString::from("refs/heads/feature/newline")),
            locked: true,
        }]
    );

    let truncated = b"worktree /tmp/repo";
    let err = decode_worktree_porcelain(truncated).expect_err("missing NUL terminator must fail");
    assert!(
        err.to_string()
            .contains("git's worktree list ended inside a field"),
        "unexpected error: {err}"
    );

    let stray_attribute = b"locked reason\0\0";
    let err =
        decode_worktree_porcelain(stray_attribute).expect_err("attribute outside entry must fail");
    assert!(
        err.to_string()
            .contains("git's worktree list has an attribute outside any entry"),
        "unexpected error: {err}"
    );
}

#[cfg(unix)]
#[test]
fn worktree_inventory_retries_legacy_output_and_refuses_ambiguous_paths() {
    use orbit_common::fs::git::list_worktrees_with;
    use std::ffi::OsStr;

    let common = tempfile::tempdir().unwrap();
    let common_answer = format!("{}\n", common.path().display()).into_bytes();
    let listing = [
        b"worktree /repo\nHEAD 0123456789012345678901234567890123456789\n".as_slice(),
        b"branch refs/heads/main\n\nworktree /repo/linked\n",
        b"HEAD 0123456789012345678901234567890123456789\ndetached\n\n",
    ]
    .concat();
    let mut calls = 0;
    let records = list_worktrees_with(|args| {
        calls += 1;
        if args.last() == Some(&"-z") {
            Ok(None)
        } else if args.first() == Some(&"rev-parse") {
            Ok(Some(common_answer.clone()))
        } else {
            Ok(Some(listing.clone()))
        }
    })
    .expect("legacy worktree list");
    assert_eq!(calls, 3);
    assert_eq!(
        records[0].branch.as_deref(),
        Some(OsStr::new("refs/heads/main"))
    );
    assert_eq!(records[1].path, PathBuf::from("/repo/linked"));

    let err = list_worktrees_with(|args| {
        if args.last() == Some(&"-z") {
            Ok(None)
        } else if args.first() == Some(&"rev-parse") {
            Ok(Some(common_answer.clone()))
        } else {
            Ok(Some(
                [
                    b"worktree /repo/line\nbreak\n".as_slice(),
                    b"HEAD 0123456789012345678901234567890123456789\ndetached\n\n",
                ]
                .concat(),
            ))
        }
    })
    .expect_err("ambiguous newline must be refused");
    assert!(
        err.to_string()
            .contains("cannot decode legacy git worktree list"),
        "{err}"
    );

    // The same bytes can also look like two complete records when a path
    // embeds field names. The registration file reveals the hidden newline.
    let admin = common.path().join("worktrees/linked");
    std::fs::create_dir_all(&admin).unwrap();
    std::fs::write(admin.join("gitdir"), b"/repo/line\nHEAD fake\n/.git\n").unwrap();
    let err = list_worktrees_with(|args| {
        if args.last() == Some(&"-z") {
            Ok(None)
        } else if args.first() == Some(&"rev-parse") {
            Ok(Some(common_answer.clone()))
        } else {
            Ok(Some(listing.clone()))
        }
    })
    .expect_err("newline disguised as complete records must be refused");
    assert!(
        err.to_string()
            .contains("cannot decode legacy git worktree list"),
        "{err}"
    );
}

#[cfg(unix)]
#[test]
fn worktree_inventory_refuses_multiline_lock_reason_forged_record() {
    use orbit_common::fs::git::list_worktrees_with;

    let common = tempfile::tempdir().unwrap();
    let common_answer = format!("{}\n", common.path().display()).into_bytes();
    let admin = common.path().join("worktrees/linked");
    std::fs::create_dir_all(&admin).unwrap();
    std::fs::write(admin.join("gitdir"), b"/repo/linked/.git\n").unwrap();
    std::fs::write(
        admin.join("locked"),
        b"reason\n\nworktree /forged\nHEAD 0123456789012345678901234567890123456789\ndetached",
    )
    .unwrap();

    let listing = [
        b"worktree /repo\nHEAD 0123456789012345678901234567890123456789\ndetached\n\n".as_slice(),
        b"worktree /repo/linked\nHEAD 0123456789012345678901234567890123456789\ndetached\nlocked ",
        b"reason\n\nworktree /forged\nHEAD 0123456789012345678901234567890123456789\ndetached\n\n",
    ]
    .concat();
    let err = list_worktrees_with(|args| {
        if args.last() == Some(&"-z") {
            Ok(None)
        } else if args.first() == Some(&"rev-parse") {
            Ok(Some(common_answer.clone()))
        } else {
            Ok(Some(listing.clone()))
        }
    })
    .expect_err("a multiline lock reason must not forge a worktree record");
    assert!(
        err.to_string()
            .contains("cannot decode legacy git worktree list unambiguously"),
        "unexpected error: {err}"
    );
}

#[cfg(unix)]
#[test]
fn worktree_inventory_accepts_trailing_newline_lock_reason() {
    use orbit_common::fs::git::list_worktrees_with;

    let common = tempfile::tempdir().unwrap();
    let common_answer = format!("{}\n", common.path().display()).into_bytes();
    let admin = common.path().join("worktrees/linked");
    std::fs::create_dir_all(&admin).unwrap();
    std::fs::write(admin.join("gitdir"), b"/repo/linked/.git\n").unwrap();
    // Git writes the lock reason with a single trailing newline.
    std::fs::write(admin.join("locked"), b"why not\n").unwrap();

    let listing = [
        b"worktree /repo\nHEAD 0123456789012345678901234567890123456789\ndetached\n\n".as_slice(),
        b"worktree /repo/linked\nHEAD 0123456789012345678901234567890123456789\ndetached\nlocked why not\n\n",
    ]
    .concat();
    let records = list_worktrees_with(|args| {
        if args.last() == Some(&"-z") {
            Ok(None)
        } else if args.first() == Some(&"rev-parse") {
            Ok(Some(common_answer.clone()))
        } else {
            Ok(Some(listing.clone()))
        }
    })
    .expect("a single trailing newline in the lock reason is Git's format");
    assert_eq!(records.len(), 2);
    assert_eq!(records[1].path, PathBuf::from("/repo/linked"));
    assert!(records[1].locked, "the linked worktree is locked");

    std::fs::write(admin.join("locked"), b"reason\nforged\n").unwrap();
    let err = list_worktrees_with(|args| {
        if args.last() == Some(&"-z") {
            Ok(None)
        } else if args.first() == Some(&"rev-parse") {
            Ok(Some(common_answer.clone()))
        } else {
            Ok(Some(listing.clone()))
        }
    })
    .expect_err("an embedded newline in the lock reason must be refused");
    assert!(
        err.to_string()
            .contains("cannot decode legacy git worktree list unambiguously"),
        "unexpected error: {err}"
    );

    std::fs::write(admin.join("locked"), b"rea\0son\n").unwrap();
    let err = list_worktrees_with(|args| {
        if args.last() == Some(&"-z") {
            Ok(None)
        } else if args.first() == Some(&"rev-parse") {
            Ok(Some(common_answer.clone()))
        } else {
            Ok(Some(listing.clone()))
        }
    })
    .expect_err("a NUL in the lock reason must be refused");
    assert!(
        err.to_string()
            .contains("cannot decode legacy git worktree list unambiguously"),
        "unexpected error: {err}"
    );
}

#[cfg(unix)]
#[test]
fn worktree_inventory_preserves_newline_path_with_modern_git() {
    use orbit_common::fs::git::list_worktrees;
    use std::process::Command;
    let temp = tempfile::tempdir_in(orbit_common::test_env::canonical_temp_dir()).unwrap();
    let repo = temp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(&repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&[
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-qm",
        "initial",
    ]);
    let linked = temp.path().join("line\nbreak");
    git(&[
        "worktree",
        "add",
        "--quiet",
        "--detach",
        linked.to_str().unwrap(),
    ]);
    let records = list_worktrees(&orbit_common::EnvSnapshot::capture(), &repo).unwrap();
    assert!(records.iter().any(|record| record.path == linked));
}

#[cfg(unix)]
#[test]
fn worktree_porcelain_decoder_keeps_non_utf8_branch_identity() {
    use orbit_common::fs::git::decode_worktree_porcelain;
    use std::ffi::{OsStr, OsString};
    use std::os::unix::ffi::OsStringExt;

    let listing = [
        b"worktree /repo\0HEAD 0123456789012345678901234567890123456789\0branch refs/heads/main\0\0"
            .as_slice(),
        b"worktree /repo/fixture\0HEAD 0123456789012345678901234567890123456789\0branch refs/heads/fixture-\xff\0locked\0\0",
        b"worktree /repo/detached\0HEAD 0123456789012345678901234567890123456789\0detached\0\0",
        b"worktree /repo/bare.git\0bare\0\0",
    ]
    .concat();
    let records = decode_worktree_porcelain(&listing).expect("valid NUL-delimited listing");
    assert_eq!(records.len(), 4);
    assert_eq!(
        records[0].branch.as_deref(),
        Some(OsStr::new("refs/heads/main"))
    );
    assert_eq!(records[1].path, PathBuf::from("/repo/fixture"));
    assert_eq!(
        records[1].branch,
        Some(OsString::from_vec(b"refs/heads/fixture-\xff".to_vec()))
    );
    assert!(records[1].locked, "the lock on a non-UTF-8 branch is kept");
    assert_eq!(records[2].branch, None, "a detached worktree has no branch");
    assert_eq!(records[3].branch, None, "a bare worktree has no branch");
}

#[cfg(unix)]
#[test]
fn legacy_worktree_porcelain_decoder_keeps_non_utf8_branch_identity() {
    use orbit_common::fs::git::decode_legacy_worktree_porcelain;
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let listing =
        b"worktree /repo/fixture\nHEAD 0123456789012345678901234567890123456789\nbranch refs/heads/fixture-\xff\n\n";
    let records = decode_legacy_worktree_porcelain(listing).expect("legacy listing");
    assert_eq!(
        records[0].branch,
        Some(OsString::from_vec(b"refs/heads/fixture-\xff".to_vec()))
    );
}

// Git keeps a branch as a file of that name, and APFS refuses names that are not
// UTF-8 (EILSEQ). The decoder cases above cover those bytes on macOS.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn worktree_inventory_preserves_non_utf8_branch_with_modern_git() {
    use orbit_common::fs::git::list_worktrees;
    use std::ffi::{OsStr, OsString};
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::process::Command;
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    let git = |args: &[&OsStr]| {
        let output = Command::new("git")
            .current_dir(&repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "-q"].map(OsStr::new));
    git(&[
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-qm",
        "initial",
    ]
    .map(OsStr::new));
    // Unix refnames may hold non-UTF-8 bytes; pass the exact name as an argument.
    let branch = OsStr::from_bytes(b"fixture-\xff");
    git(&[OsStr::new("branch"), branch]);
    let linked = temp.path().join("linked");
    git(&[
        OsStr::new("worktree"),
        OsStr::new("add"),
        OsStr::new("--quiet"),
        linked.as_os_str(),
        branch,
    ]);
    let records = list_worktrees(&orbit_common::EnvSnapshot::capture(), &repo).unwrap();
    let linked_record = records
        .iter()
        .find(|record| record.path == linked)
        .expect("linked worktree is listed");
    assert_eq!(
        linked_record.branch,
        Some(OsString::from_vec(b"refs/heads/fixture-\xff".to_vec()))
    );
}

#[cfg(unix)]
#[test]
fn list_worktrees_names_exit_code_when_git_fails_without_stderr() {
    const TEST: &str = "list_worktrees_names_exit_code_when_git_fails_without_stderr";
    run_listing_against_stub_git(TEST, "#!/bin/sh\nexit 3\n", |message| {
        assert!(
            message.ends_with("git exited 3 with no stderr"),
            "the exit code must replace the blank detail: {message}"
        );
    });
}

#[cfg(unix)]
#[test]
fn list_worktrees_names_signal_when_git_is_killed_without_stderr() {
    const TEST: &str = "list_worktrees_names_signal_when_git_is_killed_without_stderr";
    run_listing_against_stub_git(TEST, "#!/bin/sh\nkill -KILL $$\n", |message| {
        assert!(
            message.ends_with("git was terminated by a signal"),
            "a signal end must be named, not left as a blank detail: {message}"
        );
    });
}

/// Runs `test` in a child process whose `git` is a stub with `script`, and
/// checks the error `list_worktrees` reports for it through `check`. PATH is
/// process-global, so the stub is installed only in the child; the child sees
/// the marker, runs the listing itself and applies `check`.
#[cfg(unix)]
fn run_listing_against_stub_git(test: &str, script: &str, check: impl FnOnce(&str)) {
    use orbit_common::fs::git::list_worktrees;

    const CHILD_VAR: &str = "ORBIT_TEST_SILENT_GIT_CHILD";
    if std::env::var_os(CHILD_VAR).is_some() {
        let workspace = TempDir::new().expect("workspace");
        let error = list_worktrees(&orbit_common::EnvSnapshot::capture(), workspace.path())
            .expect_err("a git that fails must fail the listing");
        check(&error.to_string());
        return;
    }

    let stub_dir = TempDir::new().expect("stub dir");
    let stub = stub_dir.path().join("git");
    std_fs::write(&stub, script).expect("write stub git");
    std_fs::set_permissions(&stub, std_fs::Permissions::from_mode(0o755)).expect("stub executable");
    let mut paths = vec![stub_dir.path().to_path_buf()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let output_dir = TempDir::new().expect("child output dir");
    let mut command = Command::new(std::env::current_exe().expect("test binary"));
    command
        .args(["--exact", test, "--nocapture"])
        .env(CHILD_VAR, "1")
        .env("PATH", std::env::join_paths(paths).expect("stub PATH"));
    let output = run_child_test(&mut command, test, output_dir.path());
    assert_child_test_passed(test, output.status, &output.stdout, &output.stderr);
}
