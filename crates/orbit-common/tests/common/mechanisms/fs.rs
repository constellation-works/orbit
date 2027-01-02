//! Workspace confinement, symlink-safe removal and advisory file locks.

use orbit_common::fs::io::with_exclusive_file_lock;
use std::io;
use tempfile::TempDir;

#[cfg(unix)]
#[test]
fn remove_path_if_exists_unlinks_a_directory_symlink_without_removing_its_target() {
    use orbit_common::fs::io::remove_path_if_exists;

    let temp = TempDir::new().expect("tempdir");
    let target = temp.path().join("target");
    std::fs::create_dir(&target).expect("target directory");
    let target_file = target.join("keep");
    std::fs::write(&target_file, b"preserved").expect("target file");
    let link = temp.path().join("link");
    std::os::unix::fs::symlink(&target, &link).expect("symlink");

    remove_path_if_exists(&link).expect("remove directory symlink");

    let error = std::fs::symlink_metadata(&link).expect_err("link must be removed");
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    assert_eq!(
        std::fs::read(target_file).expect("target preserved"),
        b"preserved"
    );
}

/// A file opened beneath a root is the one at that path below the root: a
/// plain nested file reads, and a directory component that is a link is
/// refused rather than followed.
#[cfg(unix)]
#[test]
fn a_file_opens_beneath_its_root_only_through_plain_directories() {
    use orbit_common::fs::io::open_read_only_beneath;
    use std::io::Read;
    use std::path::Path;

    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    std::fs::create_dir_all(root.join("a/b")).expect("nested directories");
    std::fs::write(root.join("a/b/file"), b"inside").expect("nested file");
    let elsewhere = temp.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("other directory");
    std::fs::write(elsewhere.join("file"), b"other").expect("other file");
    std::os::unix::fs::symlink(&elsewhere, root.join("link")).expect("directory link");

    let mut content = String::new();
    open_read_only_beneath(&root, Path::new("a/b/file"))
        .expect("a plain nested file opens")
        .read_to_string(&mut content)
        .expect("read nested file");
    assert_eq!(content, "inside");

    let error = open_read_only_beneath(&root, Path::new("link/file"))
        .expect_err("a linked directory component is refused");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
    assert!(error.to_string().contains("symbolic link"), "{error}");
    let error = open_read_only_beneath(&root, Path::new("a/../a/b/file"))
        .expect_err("only plain names are walked");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{error}");
}

#[cfg(unix)]
#[test]
fn symlink_that_escapes_is_refused() {
    use orbit_common::OrbitError;
    use orbit_common::fs::cwd::confine_workspace_cwd;

    let root = TempDir::new().expect("tempdir");
    let checkout = root.path().join("repo");
    std::fs::create_dir_all(&checkout).expect("checkout");
    let checkout = checkout.canonicalize().expect("canonicalize checkout");
    let outside = root.path().join("outside");
    std::fs::create_dir_all(&outside).expect("outside dir");
    let link = checkout.join("escape");
    std::os::unix::fs::symlink(&outside, &link).expect("symlink that escapes");

    let error = confine_workspace_cwd(
        "working_directory",
        &link.display().to_string(),
        "ws_fixture",
        &checkout,
        &[],
    )
    .expect_err("a symlink resolving outside the checkout is refused");
    let message = match error {
        OrbitError::InvalidInput(message) => message,
        other => panic!("expected invalid input, got {other:?}"),
    };
    assert!(message.contains("outside workspace"), "{message}");
}

/// Lock files are opened through the private-file open with create, read and
/// write, so a lock file left permissive by an older binary or another tool is
/// restricted to its owner when it is next opened.
#[cfg(unix)]
#[test]
fn private_open_repairs_a_permissive_existing_file() {
    use std::os::unix::fs::PermissionsExt;

    use orbit_common::fs::io::try_acquire_exclusive_file_lock;

    let temp = TempDir::new().expect("tempdir");
    let path = temp.path().join("shared.lock");
    std::fs::write(&path, b"").expect("create lock file");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
        .expect("make the file permissive");

    let _guard = try_acquire_exclusive_file_lock(&path, "shared")
        .expect("open private")
        .expect("lock is free");

    let mode = std::fs::metadata(&path)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o7777;
    assert_eq!(mode, 0o600, "a permissive file is restricted to its owner");
}

/// ORB-10988: nesting the same lock path on one thread must re-enter, not
/// deadlock. `flock(2)` belongs to the open file description, so the inner
/// call's fresh descriptor would otherwise block on the outer call's lock
/// forever. The runtime relies on this to hold a task lock across a
/// read-modify-write whose inner store writes lock the same file.
#[test]
fn exclusive_lock_is_reentrant_within_a_thread() {
    let temp = TempDir::new().expect("tempdir");
    let target = temp.path().join("bundle").join("task.yaml");

    let depth = with_exclusive_file_lock::<usize, io::Error, _>(&target, "outer", || {
        with_exclusive_file_lock::<usize, io::Error, _>(&target, "inner", || {
            with_exclusive_file_lock::<usize, io::Error, _>(&target, "innermost", || Ok(3))
        })
    })
    .expect("nested locks must re-enter");

    assert_eq!(depth, 3);
}

/// The outer call is the one that creates the parent directory, so the key
/// re-entrancy is tracked under must not depend on whether the parent existed
/// when the call started. Reaching the target through a symlink is what makes
/// the resolved and literal paths differ, and that difference used to leave a
/// nested call unable to see the lock it already held — it opened a second
/// descriptor to the same file and blocked forever.
///
/// The work runs on its own thread so a regression fails on the timeout rather
/// than hanging the suite. macOS reproduces this without the explicit symlink,
/// because its temp directories already sit under one; the symlink here is what
/// makes the case reproduce on Linux too.
#[cfg(unix)]
#[test]
fn exclusive_lock_re_enters_when_the_outer_call_creates_the_parent_under_a_symlink() {
    use std::sync::mpsc;
    use std::time::Duration;

    let temp = TempDir::new().expect("tempdir");
    let real_root = temp.path().join("real");
    std::fs::create_dir_all(&real_root).expect("real root");
    let link_root = temp.path().join("link");
    std::os::unix::fs::symlink(&real_root, &link_root).expect("symlink to the real root");

    // `bundle` deliberately does not exist yet.
    let target = link_root.join("bundle").join("task.yaml");

    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let depth = with_exclusive_file_lock::<usize, io::Error, _>(&target, "outer", || {
            with_exclusive_file_lock::<usize, io::Error, _>(&target, "inner", || Ok(2))
        });
        let _ = tx.send(depth);
    });

    let depth = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("nested lock deadlocked instead of re-entering")
        .expect("nested locks must re-enter");
    assert_eq!(depth, 2);
}

/// Criterion: a descriptor a forked child inherited is not a holder.
///
/// `flock` locks belong to the open file description, and `fork` copies the
/// descriptor table, so a child forked while the lock was held keeps holding it
/// after the parent drops its guard — until `execve` closes the `O_CLOEXEC`
/// descriptor. Before [ORB-12532] the next acquisition read that as contention,
/// which is how the routine sweep intermittently skipped a whole pass and
/// returned an empty `SweepOutcome` under a loaded parallel test suite.
///
/// The child here never execs, so it holds the inherited descriptor for the
/// whole window deterministically rather than only under load.
#[cfg(unix)]
#[test]
fn a_descriptor_inherited_by_a_forked_child_is_not_read_as_contention() {
    use orbit_common::fs::io::{read_file_lock_holder, try_acquire_exclusive_file_lock};

    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("state/routine-sweep.lock");

    let held = try_acquire_exclusive_file_lock(&path, "routine sweep")
        .expect("first acquisition")
        .expect("lock is free");

    // SAFETY: the child only calls async-signal-safe functions before `_exit`.
    let child = unsafe { libc::fork() };
    assert!(
        child >= 0,
        "fork failed: {}",
        std::io::Error::last_os_error()
    );
    if child == 0 {
        // The inherited descriptor keeps the lock held for this long.
        unsafe {
            libc::usleep(300_000);
            libc::_exit(0);
        }
    }

    // The pass finished: nothing claims the lock, only the inherited copy
    // still refers to the locked open file description.
    drop(held);
    assert!(
        read_file_lock_holder(&path).is_none(),
        "dropping the guard clears the holder record"
    );

    let regained = try_acquire_exclusive_file_lock(&path, "routine sweep")
        .expect("re-acquisition")
        .expect("an inherited descriptor no holder claims is not contention");
    drop(regained);

    let mut status = 0;
    // SAFETY: `child` is this process's direct child; `status` outlives the call.
    assert!(
        unsafe { libc::waitpid(child, &mut status, 0) } == child,
        "reap the child"
    );
}

#[test]
fn missing_tail_parent_dirs_are_applied_not_dropped_when_resolving_physical_paths() {
    use orbit_common::fs::physical::{canonicalize_existing_prefix, resolve_symlinks};

    let temp = TempDir::new().expect("tempdir");
    let base = temp.path().canonicalize().expect("canonical base");
    let workspace = base.join("workspace");
    std::fs::create_dir(&workspace).expect("workspace");

    let escaping = workspace.join("missing_dir/../../outside/secret");
    assert_eq!(
        canonicalize_existing_prefix(&escaping),
        base.join("outside/secret"),
        "`..` below a missing directory must climb out of the workspace"
    );
    assert_eq!(
        resolve_symlinks(&workspace.join("missing_dir/../file")).expect("resolves"),
        workspace.join("file"),
        "`..` after a missing directory cancels it"
    );
}

#[cfg(unix)]
#[test]
fn symlinks_after_cancelled_missing_parent_are_resolved_and_bounded() {
    use orbit_common::OrbitError;
    use orbit_common::fs::physical::{canonicalize_existing_prefix, resolve_symlinks};

    let temp = TempDir::new().expect("tempdir");
    let base = temp.path().canonicalize().expect("canonical base");
    let workspace = base.join("workspace");
    let outside = base.join("outside");
    std::fs::create_dir(&workspace).expect("workspace");
    std::fs::create_dir(&outside).expect("outside");
    let secret = outside.join("secret");
    std::fs::write(&secret, b"top-secret").expect("outside secret");

    // Directory symlink reached after cancelling `nonexistent/..`.
    let dir_link = workspace.join("link");
    std::os::unix::fs::symlink(&outside, &dir_link).expect("directory symlink");
    let via_dir_link = workspace.join("nonexistent/../link/secret");
    assert_eq!(
        resolve_symlinks(&via_dir_link).expect("resolve through dir symlink"),
        secret,
        "resolve_symlinks must resolve a directory symlink after missing/.. cancellation"
    );
    assert_eq!(
        canonicalize_existing_prefix(&via_dir_link),
        secret,
        "canonicalize_existing_prefix must resolve a directory symlink after missing/.. cancellation"
    );

    // Dangling symlink reached after cancelling `missing_dir/..`.
    let dangling_target = outside.join("not_yet_created");
    let dangling_link = workspace.join("dangling");
    std::os::unix::fs::symlink(&dangling_target, &dangling_link).expect("dangling symlink");
    let via_dangling = workspace.join("missing_dir/../dangling/secret");
    let expected_dangling = dangling_target.join("secret");
    assert_eq!(
        resolve_symlinks(&via_dangling).expect("resolve through dangling symlink"),
        expected_dangling,
        "resolve_symlinks must resolve a dangling symlink after missing/.. cancellation"
    );
    assert_eq!(
        canonicalize_existing_prefix(&via_dangling),
        expected_dangling,
        "canonicalize_existing_prefix must resolve a dangling symlink after missing/.. cancellation"
    );

    // Multi-hop symlink chain with an intermediate cancelled `missing/..`.
    let hop_two = workspace.join("hop_two");
    let hop_one = workspace.join("hop_one");
    std::os::unix::fs::symlink(&outside, &hop_two).expect("hop two symlink");
    std::os::unix::fs::symlink("missing_inner/../hop_two", &hop_one).expect("hop one symlink");
    let via_chain = workspace.join("nonexistent/../hop_one/secret");
    assert_eq!(
        resolve_symlinks(&via_chain).expect("resolve multi-hop chain"),
        secret,
        "resolve_symlinks must follow multi-hop symlink chains after missing/.. cancellation"
    );
    assert_eq!(
        canonicalize_existing_prefix(&via_chain),
        secret,
        "canonicalize_existing_prefix must follow multi-hop symlink chains after missing/.. cancellation"
    );

    // Symlink cycle reached after cancelling `nonexistent/..` stays bounded.
    let loop_one = workspace.join("loop_one");
    let loop_two = workspace.join("loop_two");
    std::os::unix::fs::symlink(&loop_two, &loop_one).expect("loop one");
    std::os::unix::fs::symlink(&loop_one, &loop_two).expect("loop two");
    let via_cycle = workspace.join("nonexistent/../loop_one/secret");
    let error = resolve_symlinks(&via_cycle).expect_err("symlink cycle must fail closed");
    assert!(
        matches!(
            error,
            OrbitError::InvalidInput(ref message)
                if message.contains("too many levels of symbolic links")
        ),
        "expected symlink-depth refusal, got {error:?}"
    );
    assert_eq!(
        canonicalize_existing_prefix(&via_cycle),
        via_cycle,
        "canonicalize_existing_prefix must fall back on symlink-depth exhaustion"
    );
}

#[test]
fn resolve_symlinks_anchors_relative_paths_with_missing_first_component() {
    use orbit_common::fs::physical::resolve_symlinks;
    use std::path::Path;

    let cwd = std::env::current_dir()
        .expect("current_dir")
        .canonicalize()
        .expect("canonical current_dir");
    let relative = Path::new("orbit_missing_first_component_probe/file");
    assert!(
        !cwd.join("orbit_missing_first_component_probe").exists(),
        "probe directory must not exist"
    );
    assert_eq!(
        resolve_symlinks(relative).expect("relative missing path resolves against cwd"),
        cwd.join(relative)
    );
    assert!(
        resolve_symlinks(Path::new("")).is_err(),
        "empty path must still fail closed"
    );
}

#[cfg(unix)]
#[test]
fn authority_root_is_stable_across_creating_a_missing_root_under_a_symlinked_ancestor() {
    use orbit_common::fs::generation::authority_root;

    let temp = TempDir::new().expect("tempdir");
    let base = temp.path().canonicalize().expect("canonical base");
    let real = base.join("real");
    std::fs::create_dir(&real).expect("real");
    let link = base.join("link");
    std::os::unix::fs::symlink(&real, &link).expect("symlink");

    let root = link.join("new_home/.orbit");
    let before = authority_root(&root).expect("missing root");
    assert_eq!(before, real.join("new_home/.orbit"));
    std::fs::create_dir_all(&root).expect("create root");
    assert_eq!(authority_root(&root).expect("existing root"), before);
}

#[cfg(unix)]
#[test]
fn probe_file_lock_refuses_a_symlink_target_and_probes_through_a_symlinked_parent() {
    use orbit_common::fs::io::{FileLockProbe, probe_file_lock, try_acquire_exclusive_file_lock};

    const TEST: &str =
        "fs::probe_file_lock_refuses_a_symlink_target_and_probes_through_a_symlinked_parent";
    const CHILD_ENV: &str = "ORBIT_PROBE_FILE_LOCK_CHILD";
    // The lock is held in a process that runs only this case. A sibling test in
    // this target may fork while the guard is live; a forked child that never
    // execs keeps the inherited descriptor, and with it the lock, after the
    // guard drops. Isolation keeps the release assertion independent of siblings.
    if std::env::var_os(CHILD_ENV).is_none() {
        let output_dir = TempDir::new().expect("isolated test output");
        let mut command =
            std::process::Command::new(std::env::current_exe().expect("test executable"));
        command
            .args(["--exact", TEST, "--nocapture"])
            .env(CHILD_ENV, "1");
        let output = orbit_common::test_env::run_child_test(&mut command, TEST, output_dir.path());
        orbit_common::test_env::assert_child_test_passed(
            TEST,
            output.status,
            output.stdout,
            output.stderr,
        );
        return;
    }

    let temp = TempDir::new().expect("tempdir");
    let real_dir = temp.path().join("real");
    let outside_dir = temp.path().join("outside");
    std::fs::create_dir_all(&real_dir).expect("real dir");
    std::fs::create_dir_all(&outside_dir).expect("outside dir");
    let link_dir = temp.path().join("link");
    std::os::unix::fs::symlink(&real_dir, &link_dir).expect("symlink parent");

    // Missing parent and missing file both report Absent.
    assert_eq!(
        probe_file_lock(&temp.path().join("missing/absent.lock")).expect("missing parent"),
        FileLockProbe::Absent
    );
    assert_eq!(
        probe_file_lock(&link_dir.join("absent.lock")).expect("missing file"),
        FileLockProbe::Absent
    );

    // Symlinked leaf pointing outside the parent is refused rather than followed.
    let outside_file = outside_dir.join("target.lock");
    std::fs::write(&outside_file, b"").expect("outside target");
    let leaf_link = real_dir.join("redirect.lock");
    std::os::unix::fs::symlink(&outside_file, &leaf_link).expect("leaf symlink");
    let err = probe_file_lock(&leaf_link).expect_err("symlinked lock leaf must be refused");
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

    // Regular lock file reached through a symlinked parent reports Held then Free.
    let via_link = link_dir.join("live.lock");
    let guard = try_acquire_exclusive_file_lock(&via_link, "probe-test")
        .expect("acquire")
        .expect("lock free");
    assert_eq!(
        probe_file_lock(&via_link).expect("probe while held"),
        FileLockProbe::Held
    );
    drop(guard);
    assert_eq!(
        probe_file_lock(&via_link).expect("probe after release"),
        FileLockProbe::Free,
        "a single probe right after the guard drops must find the lock free"
    );
}

#[cfg(unix)]
#[test]
fn with_shared_file_lock_skips_missing_or_file_parent_and_coordinates_under_symlink_parent() {
    use orbit_common::fs::io::with_shared_file_lock;

    let temp = TempDir::new().expect("tempdir");
    let missing_target = temp.path().join("does-not-exist/task.yaml");
    let ran: bool =
        with_shared_file_lock::<_, io::Error, _>(&missing_target, "missing", || Ok(true))
            .expect("missing parent runs unlocked");
    assert!(ran);
    assert!(
        !temp.path().join("does-not-exist").exists(),
        "shared lock must not create a missing parent directory"
    );

    let file_parent = temp.path().join("not-a-dir");
    std::fs::write(&file_parent, b"").expect("file parent");
    let ran: bool = with_shared_file_lock::<_, io::Error, _>(
        &file_parent.join("task.yaml"),
        "non-dir parent",
        || Ok(true),
    )
    .expect("non-directory parent runs unlocked");
    assert!(ran);

    let real_dir = temp.path().join("real");
    std::fs::create_dir_all(&real_dir).expect("real dir");
    let link_dir = temp.path().join("link");
    std::os::unix::fs::symlink(&real_dir, &link_dir).expect("symlink parent");
    let via_link = link_dir.join("task.yaml");
    let nested: usize = with_shared_file_lock::<_, io::Error, _>(&via_link, "outer", || {
        with_shared_file_lock::<_, io::Error, _>(&real_dir.join("task.yaml"), "inner", || Ok(2))
    })
    .expect("re-entrant shared lock across symlinked parent");
    assert_eq!(nested, 2);
}

#[test]
fn bounded_reader_handles_empty_buffers_and_rejects_limit_plus_one_immediately() {
    use orbit_common::fs::archive::BoundedReader;
    use std::io::{Cursor, Read};

    let msg = "archive exceeds byte limit".to_string();

    // Exact-limit stream allows zero-length reads and hits EOF cleanly.
    let mut exact = BoundedReader::new(Cursor::new(b"12345".to_vec()), 5, msg.clone());
    assert_eq!(exact.read(&mut []).expect("empty read before data"), 0);
    let mut buf = [0u8; 10];
    assert_eq!(exact.read(&mut buf).expect("exact limit read"), 5);
    assert_eq!(&buf[..5], b"12345");
    assert_eq!(exact.read(&mut []).expect("empty read at exact limit"), 0);
    assert_eq!(exact.read(&mut buf).expect("eof at exact limit"), 0);

    // A single read reaching byte `limit + 1` must fail immediately instead of
    // returning `Ok(limit + 1)`.
    let mut single_over = BoundedReader::new(Cursor::new(b"123456".to_vec()), 5, msg.clone());
    assert_eq!(
        single_over
            .read(&mut [])
            .expect("empty read while remaining > 0"),
        0
    );
    let err = single_over
        .read(&mut buf)
        .expect_err("single read reaching limit + 1 must fail");
    assert_eq!(err.kind(), io::ErrorKind::Other);
    assert_eq!(err.to_string(), msg);
    let empty_after_err = single_over
        .read(&mut [])
        .expect_err("empty read after exceeding limit must still fail");
    assert_eq!(empty_after_err.to_string(), msg);

    // `read_exact` for `limit + 1` bytes must fail rather than succeeding with the extra byte.
    let mut exact_over = BoundedReader::new(Cursor::new(b"123456".to_vec()), 5, msg.clone());
    let mut exact_buf = [0u8; 6];
    let err = exact_over
        .read_exact(&mut exact_buf)
        .expect_err("read_exact at limit + 1 must fail");
    assert_eq!(err.to_string(), msg);

    // `io::copy` must fail before writing the `(limit + 1)`-th byte to the sink.
    let mut copy_over = BoundedReader::new(Cursor::new(b"123456".to_vec()), 5, msg.clone());
    let mut copied = Vec::new();
    let err = io::copy(&mut copy_over, &mut copied).expect_err("io::copy over limit must fail");
    assert_eq!(err.to_string(), msg);
    assert!(
        copied.len() <= 5,
        "sink must never receive more than limit bytes, got {}",
        copied.len()
    );

    // Chunked reads stop before writing the `(limit + 1)`-th byte too.
    struct TwoChunkReader<'a>(&'a [u8], usize);
    impl Read for TwoChunkReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let chunk = match self.1 {
                0 => self.0.len().saturating_sub(1),
                _ => self.0.len(),
            };
            self.1 += 1;
            let n = chunk.min(buf.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }
    let mut chunked_over = BoundedReader::new(TwoChunkReader(b"123456", 0), 5, msg.clone());
    let mut chunked_out = Vec::new();
    let err = io::copy(&mut chunked_over, &mut chunked_out)
        .expect_err("chunked io::copy reaching limit + 1 must fail");
    assert_eq!(err.to_string(), msg);
    assert_eq!(chunked_out, b"12345");

    // Zero limit allows empty streams and empty reads, and rejects 1 byte immediately.
    let mut zero_empty = BoundedReader::new(Cursor::new(Vec::<u8>::new()), 0, msg.clone());
    assert_eq!(zero_empty.read(&mut []).expect("zero limit empty buf"), 0);
    assert_eq!(
        zero_empty.read(&mut buf).expect("zero limit empty stream"),
        0
    );

    let mut zero_over = BoundedReader::new(Cursor::new(b"x".to_vec()), 0, msg.clone());
    assert_eq!(
        zero_over
            .read(&mut [])
            .expect("zero limit empty buf before read"),
        0
    );
    let err = zero_over
        .read(&mut buf)
        .expect_err("zero limit with 1 byte must fail immediately");
    assert_eq!(err.to_string(), msg);
}

#[test]
fn staged_atomic_temp_path_includes_process_pid_and_unique_counter() {
    use orbit_common::fs::io::StagedTextFile;

    let temp = TempDir::new().expect("tempdir");
    let target = temp.path().join("record.json");
    let mut staged_a = StagedTextFile::new(&target, "first").expect("stage first");
    let staged_b = StagedTextFile::new(&target, "second").expect("stage second");

    let mut staged_names: Vec<String> = std::fs::read_dir(temp.path())
        .expect("read tempdir")
        .map(|entry| {
            entry
                .expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    staged_names.sort();
    assert_eq!(staged_names.len(), 2, "{staged_names:?}");
    assert_ne!(staged_names[0], staged_names[1]);

    let expected_pid = std::process::id().to_string();
    let mut counters = Vec::new();
    for name in &staged_names {
        let middle = name
            .strip_prefix(".record.json.")
            .and_then(|rest| rest.strip_suffix(".tmp"))
            .unwrap_or_else(|| panic!("unexpected staging filename: {name}"));
        let parts: Vec<&str> = middle.split('.').collect();
        assert_eq!(
            parts.len(),
            3,
            "expected .<pid>.<nanos>.<counter>.tmp, got {name}"
        );
        assert_eq!(parts[0], expected_pid, "staging name missing PID: {name}");
        assert!(
            parts[1].parse::<u128>().is_ok(),
            "expected nanos component in {name}"
        );
        counters.push(
            parts[2]
                .parse::<u64>()
                .unwrap_or_else(|_| panic!("expected counter component in {name}")),
        );
    }
    assert_ne!(counters[0], counters[1]);

    staged_a.commit().expect("commit first");
    drop(staged_b);

    assert_eq!(
        std::fs::read_to_string(&target).expect("read committed target"),
        "first"
    );
    let remaining: Vec<String> = std::fs::read_dir(temp.path())
        .expect("read tempdir after commit")
        .map(|entry| {
            entry
                .expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(remaining, vec!["record.json".to_string()]);
}

/// ORB-34234: a permission step refused after a successful exclusive mkdir.
///
/// The directory's mode before the refused step is whatever mkdir produced
/// under the process umask, and the umask is process-wide, so the cases run in
/// a re-executed child that is the only test in its process.
#[cfg(unix)]
#[test]
fn refused_private_dir_mode_rolls_back_unless_mkdir_reached_0700() {
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use orbit_common::fs::io::{create_private_dir, fail_next_private_dir_mode};

    const TEST: &str = "fs::refused_private_dir_mode_rolls_back_unless_mkdir_reached_0700";
    const CHILD_ENV: &str = "ORBIT_PRIVATE_DIR_MODE_TEST_CHILD";
    if std::env::var_os(CHILD_ENV).is_none() {
        let output_dir = TempDir::new().expect("isolated test output");
        let mut command =
            std::process::Command::new(std::env::current_exe().expect("test executable"));
        command
            .args(["--exact", TEST, "--nocapture"])
            .env(CHILD_ENV, "1");
        let output = orbit_common::test_env::run_child_test(&mut command, TEST, output_dir.path());
        orbit_common::test_env::assert_child_test_passed(
            TEST,
            output.status,
            output.stdout,
            output.stderr,
        );
        return;
    }

    fn mode_of(path: &Path) -> u32 {
        std::fs::symlink_metadata(path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o7777
    }

    let temp = TempDir::new().expect("tempdir");

    // umask 022: mkdir already produces 0700, so the refused chmod is redundant.
    // SAFETY: this re-executed test is the only test in its process; the umask
    // change cannot reach another test's directories.
    unsafe { libc::umask(0o022) };
    let reached = temp.path().join("reached");
    fail_next_private_dir_mode(reached.clone());
    create_private_dir(&reached).expect("mkdir at 0700 makes the refused chmod redundant");
    assert_eq!(mode_of(&reached), 0o700);

    // umask 0277: mkdir produces 0500, short of 0700. The refusal must surface
    // and the directory this call created must not remain.
    // SAFETY: as above, this process runs no other test.
    unsafe { libc::umask(0o277) };
    let short = temp.path().join("short");
    fail_next_private_dir_mode(short.clone());
    let error = create_private_dir(&short).expect_err("a refused chmod short of 0700 must fail");
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(
        std::fs::symlink_metadata(&short)
            .expect_err("the failed create must not leave its directory")
            .kind(),
        io::ErrorKind::NotFound
    );

    // An existing entry still returns AlreadyExists and keeps its mode: the
    // permission step is never reached, so the mode stays 0755.
    let existing = temp.path().join("existing");
    std::fs::create_dir(&existing).expect("existing directory");
    std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o755))
        .expect("set existing mode");
    let error = create_private_dir(&existing).expect_err("an existing entry is not recreated");
    assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(mode_of(&existing), 0o755);
}

/// A descriptor shortage reaches the dashboard and review health only as
/// wrapped text, so it is recognised anywhere in a chain, and a chain that
/// merely names a failed database open is not one while descriptors remain.
#[cfg(unix)]
#[test]
fn a_descriptor_shortage_is_recognised_through_any_error_chain() {
    use orbit_common::fs::descriptor::{exhausted_in, exhausted_now};

    // EMFILE and ENFILE share these values on Linux and macOS.
    let emfile = io::Error::from_raw_os_error(24).to_string();
    let enfile = io::Error::from_raw_os_error(23).to_string();
    assert!(!exhausted_now(), "the test process still has descriptors");
    for (chain, shortage) in [
        (format!("io error: {emfile}"), true),
        (
            format!(
                "branch agent-main does not resolve: execution failed: wait timeout error: {emfile}"
            ),
            true,
        ),
        (format!("store: open reader connection: {enfile}"), true),
        ("store: unable to open database file".to_string(), false),
        ("io error: permission denied".to_string(), false),
    ] {
        assert_eq!(exhausted_in(&chain), shortage, "{chain}");
    }
}

/// Which selectors an unlocked list frees, decided by the shape of its patterns.
#[test]
fn an_unlocked_pattern_frees_a_folder_only_when_it_covers_it() {
    use orbit_common::fs::unlocked_path::UnlockedContextPaths;
    for (pattern, selector, frees) in [
        ("docs", "file:docs", true),
        ("docs", "docs", true),
        ("docs", "symbol:docs#a:function", true),
        ("docs", "dir:docs", false),
        ("docs", "docs/", false),
        ("docs/**", "dir:docs", true),
        ("docs/**", "docs/", true),
        ("docs/**/*", "dir:docs", true),
        ("docs/**", "dir:docs/design", true),
        ("docs/**", "dir:docsets", false),
        ("docs/design/**", "dir:docs", false),
        ("docs/*", "dir:docs", false),
        ("docs/*", "dir:docs/design", false),
        ("docs/**/*.md", "dir:docs", false),
        ("**/docs/**", "dir:web/docs/design", true),
        ("*/**", "dir:docs", true),
        ("*/**", "dir:.", false),
        ("**/*", "dir:.", true),
        ("**/*", "dir:/outside", false),
        ("**/*.md", "dir:notes.md", false),
    ] {
        let pattern = pattern.to_string();
        let listed = UnlockedContextPaths::new(std::slice::from_ref(&pattern), []).unwrap();
        let generated = UnlockedContextPaths::new(&[], [&pattern]).unwrap();
        for unlocked in [listed, generated] {
            assert_eq!(unlocked.unlocks(selector), frees, "{pattern} on {selector}");
        }
    }
    let every = UnlockedContextPaths::new(&["**".to_string()], []).unwrap();
    assert!(every.unlocks("dir:.") && every.unlocks("dir:docs"));
}
