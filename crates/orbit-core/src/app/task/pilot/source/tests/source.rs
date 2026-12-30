//! The pilot's origin fetch takes no fetch lock, so the deadline is what
//! bounds it: a remote that never answers is killed at the fetch deadline and
//! the fetch fails instead of hanging (fault injection, STD-03 §R22), while a
//! single transient timeout retries once before failing.
#![cfg(unix)]

use orbit_common::fs::git::GIT_FETCH_CAS_ATTEMPTS;
#[cfg(target_os = "linux")]
use orbit_common::process::identity::parse_linux_process_stat;
use orbit_common::process::shell::quote_posix_arg;
use orbit_common::test_env::{
    assert_child_test_passed, report_git_feature_deferral, run_child_test,
};
use orbit_engine::{Dispatch, DispatchError};
use orbit_tools::ToolContext;
use orbit_types::task::TaskStatus;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Barrier;
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

use crate::app::task;
use crate::app::task::EngineHostPort;
use crate::app::task::TaskAddParams;
use crate::app::task::pilot::source::{
    fetch_origin_branch, install_fetch_deadline_override,
    install_fetch_deadline_override_with_retry,
};
use crate::composition::tests::fixture::runtime_with_workspace_config;
use crate::git_test_support::run as run_git;
use crate::runtime::Run;

const FETCH_COUNT_FILE: &str = "fetch.count";

const TEST_FETCH_DEADLINE: Duration = Duration::from_millis(300);

// The retry runs a real `git fetch` of a local bare repo, so it gets a
// generous deadline a loaded CI runner still meets (F2026-12-068): the first
// attempt's stub hangs until killed, which always trips the short deadline,
// while the retry must not race host speed.
const TEST_FETCH_RETRY_DEADLINE: Duration = Duration::from_secs(30);

const CONCURRENT_FETCHES: usize = 4;

const DIRECTORY_LOCK_ERROR: &str = concat!(
    "error: cannot lock ref 'refs/orbit/pilot-source/stub': ",
    "unable to create directory for .git/refs/orbit/pilot-source/stub"
);

const LEGACY_NOTE: &str = "\
Orbit keeps this directory so deleting a pilot source ref cannot remove it
while another fetch is creating one.
";

struct PreparedOriginFixture {
    _root: TempDir,
    runtime: Run,
    repo: PathBuf,
    origin_commit: String,
    task_id: String,
}

impl PreparedOriginFixture {
    fn new() -> Self {
        let (root, runtime, repo) = runtime_with_workspace_config(None);
        for args in [
            &["init", "-q", "--template=", "-b", "main"][..],
            &["config", "user.name", "Orbit Test"],
            &["config", "user.email", "orbit-test@example.com"],
            &["config", "commit.gpgsign", "false"],
        ] {
            let output = run_git(&repo, args).expect("git setup");
            assert!(output.success, "git {args:?}: {}", output.stderr);
        }
        fs::write(repo.join(".gitignore"), ".orbit/\n").expect("gitignore");
        fs::write(repo.join("README.md"), "initial\n").expect("readme");
        let add = run_git(&repo, &["add", ".gitignore", "README.md"]).expect("git add");
        assert!(add.success, "git add: {}", add.stderr);
        let commit = run_git(&repo, &["commit", "-m", "initial"]).expect("git commit");
        assert!(commit.success, "git commit: {}", commit.stderr);
        let local = run_git(&repo, &["rev-parse", "HEAD"])
            .expect("rev-parse local")
            .stdout
            .trim()
            .to_string();

        fs::write(repo.join("README.md"), "origin ahead\n").expect("readme ahead");
        let add_ahead = run_git(&repo, &["add", "README.md"]).expect("git add ahead");
        assert!(add_ahead.success, "git add ahead: {}", add_ahead.stderr);
        let commit_ahead =
            run_git(&repo, &["commit", "-m", "origin ahead"]).expect("git commit ahead");
        assert!(
            commit_ahead.success,
            "git commit ahead: {}",
            commit_ahead.stderr
        );
        let origin_commit = run_git(&repo, &["rev-parse", "HEAD"])
            .expect("rev-parse origin")
            .stdout
            .trim()
            .to_string();

        let remote = root.path().join("origin.git");
        let clone = run_git(&repo, &["clone", "--bare", ".", remote.to_str().unwrap()])
            .expect("clone bare origin");
        assert!(clone.success, "git clone --bare: {}", clone.stderr);
        let reset = run_git(&repo, &["reset", "--hard", &local]).expect("reset local");
        assert!(reset.success, "git reset: {}", reset.stderr);
        let add_remote = run_git(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        )
        .expect("add origin");
        assert!(add_remote.success, "git remote add: {}", add_remote.stderr);

        let task = task::add_task(
            &runtime,
            TaskAddParams {
                title: "Origin fetch retry fixture".to_string(),
                description: "Verify pilot source snapshot origin fetch retry.".to_string(),
                acceptance_criteria: vec!["Pilot resolves origin snapshot.".to_string()],
                plan: "Inspect README.md.".to_string(),
                status: Some(TaskStatus::Proposed),
                ..Default::default()
            },
        )
        .expect("add proposed task");

        Self {
            _root: root,
            runtime,
            repo,
            origin_commit,
            task_id: task.id,
        }
    }

    fn prepare(&self, base_branch: &str) -> Result<Value, DispatchError> {
        let _deadline = install_fetch_deadline_override(TEST_FETCH_DEADLINE);
        self.prepare_inner(base_branch)
    }

    fn prepare_with_retry(
        &self,
        base_branch: &str,
        first: Duration,
        retry: Duration,
    ) -> Result<Value, DispatchError> {
        let _deadline = install_fetch_deadline_override_with_retry(first, retry);
        self.prepare_inner(base_branch)
    }

    fn prepare_inner(&self, base_branch: &str) -> Result<Value, DispatchError> {
        let path = self.repo.canonicalize().expect("canonicalize repo");
        self.runtime.engine_host().run_deterministic(
            "prepare_task_pilot",
            &json!({}),
            &json!({
                "workspace_path": path,
                "task_ids": [self.task_id],
                "base_branch": base_branch,
            }),
            ToolContext::default(),
        )
    }
}

struct LocalBareOrigin {
    _root: TempDir,
    repo: PathBuf,
    origin_commit: String,
}

impl LocalBareOrigin {
    fn new() -> Self {
        let root = TempDir::new().expect("root");
        let repo = root.path().join("repo");
        fs::create_dir(&repo).expect("repo dir");
        for args in [
            &["init", "-q", "--template=", "-b", "main"][..],
            &["config", "user.name", "Orbit Test"],
            &["config", "user.email", "orbit-test@example.com"],
            &["config", "commit.gpgsign", "false"],
        ] {
            assert_git(&repo, args);
        }
        fs::write(repo.join("README.md"), "origin\n").expect("readme");
        assert_git(&repo, &["add", "README.md"]);
        assert_git(&repo, &["commit", "-m", "origin"]);
        let origin_commit = git_stdout(&repo, &["rev-parse", "HEAD"]);
        let remote = root.path().join("origin.git");
        assert_git(&repo, &["clone", "--bare", ".", remote.to_str().unwrap()]);
        assert_git(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        Self {
            _root: root,
            repo,
            origin_commit,
        }
    }
}

fn run_with_stub_git(
    test_name: &str,
    env_var: &str,
    build_stub: impl FnOnce(&Path, &str) -> String,
    child: impl FnOnce(&Path),
) {
    if let Some(stub_dir) = std::env::var_os(env_var) {
        child(Path::new(&stub_dir));
        return;
    }

    let real_git = Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .expect("locate git");
    assert!(real_git.status.success(), "git is not on PATH");
    let real_git = String::from_utf8(real_git.stdout).expect("git path UTF-8");

    // Only `fetch` is intercepted; every other command reaches the real Git.
    // PATH is process-global, so the stub is installed only in a child.
    let stub_dir = TempDir::new().expect("stub dir");
    let stub = stub_dir.path().join("git");
    fs::write(&stub, build_stub(stub_dir.path(), real_git.trim())).expect("write stub git");
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("stub executable");
    let mut paths = vec![stub_dir.path().to_path_buf()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));

    let output_dir = TempDir::new().expect("child output dir");
    let mut command = Command::new(std::env::current_exe().expect("test binary"));
    command
        .args(["--exact", test_name, "--nocapture"])
        .env(env_var, stub_dir.path())
        .env("PATH", std::env::join_paths(paths).expect("stub PATH"));
    let output = run_child_test(&mut command, test_name, output_dir.path());
    assert_child_test_passed(test_name, output.status, &output.stdout, &output.stderr);
}

fn counting_fetch_stub(stub_dir: &Path, real_git: &str, hang_first_n: usize) -> String {
    let count_file = quote_posix_arg(&stub_dir.join(FETCH_COUNT_FILE).display().to_string());
    format!(
        "#!/bin/sh\nif [ \"$1\" = fetch ]; then\n  printf 'x\\n' >> {count_file}\n  count=0\n  while IFS= read -r _; do\n    count=$((count + 1))\n  done < {count_file}\n  if [ \"$count\" -le {hang_first_n} ]; then\n    sleep 600 &\n    wait\n    exit 1\n  fi\nfi\nexec {} \"$@\"\n",
        quote_posix_arg(real_git),
    )
}

fn fetch_count(stub_dir: &Path) -> usize {
    fs::read_to_string(stub_dir.join(FETCH_COUNT_FILE))
        .map(|contents| contents.lines().count())
        .unwrap_or(0)
}

#[test]
fn timed_out_origin_fetch_retries_once_and_pins_snapshot() {
    const TEST: &str = concat!(
        "app::task::pilot::source::tests::source::",
        "timed_out_origin_fetch_retries_once_and_pins_snapshot"
    );
    run_with_stub_git(
        TEST,
        "ORBIT_TEST_RETRY_FETCH_ONCE_DIR",
        |stub_dir, real_git| counting_fetch_stub(stub_dir, real_git, 1),
        |stub_dir| {
            let fixture = PreparedOriginFixture::new();
            let prepared = fixture
                .prepare_with_retry("main", TEST_FETCH_DEADLINE, TEST_FETCH_RETRY_DEADLINE)
                .expect("second fetch attempt succeeds after one timeout");
            assert_eq!(
                prepared["source"]["source_revision"], fixture.origin_commit,
                "{prepared}"
            );
            assert_eq!(
                prepared["source"]["source_ref"], "origin/main",
                "{prepared}"
            );
            assert_eq!(prepared["task_ids"], json!([fixture.task_id]), "{prepared}");
            let tracking = run_git(
                &fixture.repo,
                &[
                    "for-each-ref",
                    "--format=%(objectname)",
                    "refs/remotes/origin/main",
                ],
            )
            .expect("tracking ref");
            assert_eq!(tracking.stdout.trim(), fixture.origin_commit);
            let leftover = run_git(&fixture.repo, &["for-each-ref", "refs/orbit/pilot-source/"])
                .expect("private refs");
            assert_eq!(leftover.stdout.trim(), "");
            assert_eq!(fetch_count(stub_dir), 2);
        },
    );
}

#[test]
fn twice_timed_out_origin_fetch_fails_with_timeout() {
    const TEST_FETCH_TIMEOUT_RETRY_DEADLINE: Duration = Duration::from_secs(3);
    let test_name = concat!(
        "app::task::pilot::source::tests::source::",
        "twice_timed_out_origin_fetch_fails_with_timeout"
    );
    run_with_stub_git(
        test_name,
        "ORBIT_TEST_RETRY_FETCH_TWICE_DIR",
        |stub_dir, real_git| counting_fetch_stub(stub_dir, real_git, 3),
        |stub_dir| {
            let fixture = PreparedOriginFixture::new();
            let error = fixture
                .prepare_with_retry(
                    "main",
                    TEST_FETCH_DEADLINE,
                    TEST_FETCH_TIMEOUT_RETRY_DEADLINE,
                )
                .expect_err("two consecutive timeouts must fail preparation");
            assert!(
                error
                    .to_string()
                    .contains("remote failure: timed out fetching"),
                "unexpected error: {error}"
            );
            assert_eq!(fetch_count(stub_dir), 2);
        },
    );
}

#[test]
fn non_timeout_origin_fetch_failure_does_not_retry() {
    let test_name = concat!(
        "app::task::pilot::source::tests::source::",
        "non_timeout_origin_fetch_failure_does_not_retry"
    );
    run_with_stub_git(
        test_name,
        "ORBIT_TEST_NON_TIMEOUT_FETCH_DIR",
        |stub_dir, real_git| counting_fetch_stub(stub_dir, real_git, 0),
        |stub_dir| {
            let fixture = PreparedOriginFixture::new();
            let error = fixture
                .prepare("missing-branch")
                .expect_err("unknown remote branch must fail");
            assert!(
                error
                    .to_string()
                    .contains("remote failure: could not fetch origin/missing-branch"),
                "unexpected error: {error}"
            );
            assert_eq!(fetch_count(stub_dir), 1);
        },
    );
}

#[test]
fn hung_origin_fetch_is_killed_at_its_deadline() {
    const TEST: &str = concat!(
        "app::task::pilot::source::tests::source::",
        "hung_origin_fetch_is_killed_at_its_deadline"
    );
    run_with_stub_git(
        TEST,
        "ORBIT_TEST_HUNG_FETCH_DIR",
        |stub_dir, real_git| {
            let records = quote_posix_arg(&stub_dir.display().to_string());
            let real_git = quote_posix_arg(real_git);
            format!(
                r#"#!/bin/sh
if [ "$1" = fetch ]; then
  sleep 600 &
  if [ -r /proc/$$/stat ]; then
    record={records}/fetch-1.stat
    if [ -f "$record" ]; then
      record={records}/fetch-2.stat
    fi
    # Publish readiness only after both identities have been captured.
    cat "/proc/$$/stat" "/proc/$!/stat" > "$record.tmp" && mv "$record.tmp" "$record"
  fi
  wait
  exit 1
fi
exec {real_git} "$@"
"#,
            )
        },
        hung_fetch_child,
    );
}

fn hung_fetch_child(stub_dir: &Path) {
    let repo = TempDir::new().expect("repo");
    for args in [
        &["init", "-q", "--template=", "-b", "main"][..],
        &["remote", "add", "origin", "/nonexistent/origin.git"],
    ] {
        let output = run_git(repo.path(), args).expect("git setup");
        assert!(output.success, "git {args:?}: {}", output.stderr);
    }

    // Allow a loaded runner time to start each stub and publish its ready
    // record, while still bounding the fetch well below the stub's sleep.
    let deadline = Duration::from_secs(3);
    let started = Instant::now();
    let fetched = fetch_origin_branch(
        "task_pilot.prepare",
        repo.path(),
        "main",
        deadline,
        deadline,
    );
    let elapsed = started.elapsed();
    // Both the fetch and its one timeout retry run to the deadline, so the
    // bound covers two deadlines plus the same overhead slack as before.
    assert!(
        elapsed < 2 * deadline + Duration::from_secs(5),
        "the hung fetch ran {elapsed:?}, far past the {deadline:?} fetch deadline"
    );
    let error = fetched.expect_err("a hung fetch must fail, never read as fetched");
    assert!(
        error.to_string().contains("timed out fetching origin/main"),
        "the failure names the timeout: {error}"
    );

    #[cfg(target_os = "linux")]
    assert_hung_fetch_processes_gone(stub_dir);
    #[cfg(not(target_os = "linux"))]
    let _ = stub_dir;
}

#[cfg(target_os = "linux")]
fn assert_hung_fetch_processes_gone(stub_dir: &Path) {
    for attempt in 1..=2 {
        let ready = fs::read_to_string(stub_dir.join(format!("fetch-{attempt}.stat")))
            .unwrap_or_else(|error| {
                panic!("fetch attempt {attempt} did not publish readiness: {error}")
            });
        let records: Vec<_> = ready.lines().collect();
        assert_eq!(
            records.len(),
            2,
            "fetch attempt {attempt} needs two identities"
        );
        for (role, record) in ["leader", "child"].into_iter().zip(records) {
            let pid: u32 = record
                .split_once(' ')
                .expect("stat PID field")
                .0
                .parse()
                .expect("pid");
            let identity = parse_linux_process_stat(record).expect("recorded process stat");
            assert_gone(attempt, role, pid, identity.start_ticks);
        }
    }
}

#[cfg(target_os = "linux")]
fn assert_gone(attempt: usize, role: &str, pid: u32, start_ticks: u64) {
    let give_up = Instant::now() + Duration::from_secs(2);
    loop {
        let stat = match fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => parse_linux_process_stat(&stat).expect("live process stat"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => {
                panic!("cannot inspect fetch attempt {attempt} {role} PID {pid}: {error}")
            }
        };
        if stat.state == 'Z' || stat.start_ticks != start_ticks {
            return;
        }
        assert!(
            Instant::now() < give_up,
            "fetch attempt {attempt} {role} PID {pid} survived the timeout"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

fn assert_git(repo: &Path, args: &[&str]) {
    let output = run_git(repo, args).expect("git");
    assert!(output.success, "git {args:?}: {}", output.stderr);
}

fn git_stdout(repo: &Path, args: &[&str]) -> String {
    let output = run_git(repo, args).expect("git");
    assert!(output.success, "git {args:?}: {}", output.stderr);
    output.stdout.trim().to_string()
}

fn pilot_source_dir(repo: &Path) -> PathBuf {
    PathBuf::from(git_stdout(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    ))
    .join("refs")
    .join("orbit")
    .join("pilot-source")
}

fn assert_no_private_source_refs(repo: &Path) {
    let leftover = run_git(repo, &["for-each-ref", "refs/orbit/pilot-source/"]).expect("refs");
    assert!(leftover.success, "{}", leftover.stderr);
    assert_eq!(
        leftover.stdout.trim(),
        "",
        "private source refs must be removed: {}",
        leftover.stdout
    );
    assert!(
        !leftover.stderr.contains("broken ref"),
        "the namespace pin must not look like a ref: {}",
        leftover.stderr
    );
}

fn is_empty_dir(path: &Path) -> bool {
    path.is_dir() && fs::read_dir(path).expect("read dir").next().is_none()
}

fn assert_ref_db_valid(repo: &Path) {
    let fsck = run_git(repo, &["fsck"]).expect("git fsck");
    assert!(
        fsck.success,
        "git fsck failed:\nstdout: {}\nstderr: {}",
        fsck.stdout, fsck.stderr
    );
    assert!(
        !fsck.stderr.contains("badRefName") && !fsck.stderr.contains("badRefContent"),
        "git fsck reported ref errors:\n{}",
        fsck.stderr
    );

    let verify = run_git(repo, &["refs", "verify"]).expect("git refs verify");
    if !verify.success
        && (verify.stderr.contains("is not a git command")
            || verify.stderr.contains("unknown subcommand")
            || verify.stderr.contains("unknown option"))
    {
        return;
    }
    assert!(
        verify.success,
        "git refs verify failed:\nstdout: {}\nstderr: {}",
        verify.stdout, verify.stderr
    );
    assert!(
        !verify.stderr.contains("badRefName") && !verify.stderr.contains("badRefContent"),
        "git refs verify reported ref errors:\n{}",
        verify.stderr
    );
}

fn fetch_local_origin(repo: &Path) -> Result<String, DispatchError> {
    fetch_origin_branch(
        "task_pilot.prepare",
        repo,
        "main",
        TEST_FETCH_RETRY_DEADLINE,
        TEST_FETCH_RETRY_DEADLINE,
    )
}

/// Files-backend reproduction: deleting the last loose ref removes the
/// namespace directory. After the pin, overlapping fetches still succeed and
/// a later deletion leaves the directory in place.
#[test]
fn concurrent_private_source_fetches_keep_the_namespace() {
    let fixture = LocalBareOrigin::new();
    let namespace = pilot_source_dir(&fixture.repo);
    assert_git(
        &fixture.repo,
        &[
            "update-ref",
            "refs/orbit/pilot-source/probe",
            &fixture.origin_commit,
        ],
    );
    assert!(
        namespace.join("probe").is_file(),
        "the files backend stores the probe as a loose ref"
    );
    assert_git(
        &fixture.repo,
        &["update-ref", "-d", "refs/orbit/pilot-source/probe"],
    );
    assert!(
        !namespace.exists(),
        "deleting the last loose ref removes the namespace directory"
    );

    let barrier = Barrier::new(CONCURRENT_FETCHES);
    let barrier = &barrier;
    thread::scope(|scope| {
        for _ in 0..CONCURRENT_FETCHES {
            let repo = fixture.repo.clone();
            let commit = fixture.origin_commit.clone();
            scope.spawn(move || {
                barrier.wait();
                let fetched = fetch_local_origin(&repo).unwrap_or_else(|error| {
                    panic!("concurrent fetch failed: {error}");
                });
                assert_eq!(fetched, commit);
            });
        }
    });

    let keep = namespace.join(".orbit-keep");
    assert!(
        is_empty_dir(&keep),
        "the empty namespace keep subdirectory survives the fetches"
    );
    assert_no_private_source_refs(&fixture.repo);
    assert_ref_db_valid(&fixture.repo);

    assert_git(
        &fixture.repo,
        &[
            "update-ref",
            "refs/orbit/pilot-source/probe",
            &fixture.origin_commit,
        ],
    );
    assert_git(
        &fixture.repo,
        &["update-ref", "-d", "refs/orbit/pilot-source/probe"],
    );
    assert!(
        namespace.is_dir() && is_empty_dir(&keep),
        "deleting another ref must not remove the pinned namespace"
    );
    assert_no_private_source_refs(&fixture.repo);
    assert_ref_db_valid(&fixture.repo);
}

/// Whether the installed Git's `fsck` reports a loose ref with a dotfile name
/// component, the shape the legacy keep file has. An older Git does not check
/// ref names. The probe writes that shape into a scratch repository, so the
/// `badRefName` assertion is required wherever Git reports it.
fn git_fsck_reports_bad_ref_names() -> bool {
    let scratch = TempDir::new().expect("scratch repository");
    assert_git(scratch.path(), &["init", "-q"]);
    let namespace = scratch.path().join(".git/refs/orbit/probe");
    fs::create_dir_all(&namespace).expect("probe namespace");
    fs::write(namespace.join(".orbit-keep"), LEGACY_NOTE).expect("probe legacy file");
    let fsck = run_git(scratch.path(), &["fsck"]).expect("probe git fsck");
    fsck.stderr.contains("badRefName")
}

#[test]
fn legacy_dotfile_keep_is_replaced_with_directory_and_passes_ref_checks() {
    const TEST: &str = concat!(
        "app::task::pilot::source::tests::source::",
        "legacy_dotfile_keep_is_replaced_with_directory_and_passes_ref_checks"
    );
    let fixture = LocalBareOrigin::new();
    let namespace = pilot_source_dir(&fixture.repo);
    fs::create_dir_all(&namespace).expect("create namespace");
    let keep = namespace.join(".orbit-keep");
    fs::write(&keep, LEGACY_NOTE).expect("write legacy keep file");

    if git_fsck_reports_bad_ref_names() {
        let before = run_git(&fixture.repo, &["fsck"]).expect("git fsck before");
        assert!(
            !before.success && before.stderr.contains("badRefName"),
            "expected legacy dotfile to fail git fsck: stdout={} stderr={}",
            before.stdout,
            before.stderr
        );
    } else {
        report_git_feature_deferral(
            TEST,
            "fsck ref-name checks",
            "the legacy dotfile fsck assertion",
        );
    }

    let fetched = fetch_local_origin(&fixture.repo).expect("fetch replaces legacy keep file");
    assert_eq!(fetched, fixture.origin_commit);
    assert!(
        is_empty_dir(&keep),
        "legacy keep file must be replaced with an empty subdirectory"
    );
    assert_no_private_source_refs(&fixture.repo);
    assert_ref_db_valid(&fixture.repo);
}

#[test]
fn missing_directory_ref_lock_is_retried_then_fetches() {
    const TEST: &str = concat!(
        "app::task::pilot::source::tests::source::",
        "missing_directory_ref_lock_is_retried_then_fetches"
    );
    run_with_stub_git(
        TEST,
        "ORBIT_TEST_DIRECTORY_LOCK_ONCE_DIR",
        |stub_dir, real_git| directory_lock_stub(stub_dir, real_git, true),
        |stub_dir| {
            let fixture = LocalBareOrigin::new();
            let fetched = fetch_local_origin(&fixture.repo)
                .expect("the missing-directory lock error is retried");
            assert_eq!(fetched, fixture.origin_commit);
            assert_eq!(fetch_count(stub_dir), 2);
            assert_no_private_source_refs(&fixture.repo);
            assert!(
                is_empty_dir(&pilot_source_dir(&fixture.repo).join(".orbit-keep")),
                "the empty namespace keep subdirectory is in place"
            );
            assert_ref_db_valid(&fixture.repo);
        },
    );
}

#[test]
fn ref_lock_contention_stops_at_three_fetches() {
    const TEST: &str = concat!(
        "app::task::pilot::source::tests::source::",
        "ref_lock_contention_stops_at_three_fetches"
    );
    run_with_stub_git(
        TEST,
        "ORBIT_TEST_DIRECTORY_LOCK_ALWAYS_DIR",
        |stub_dir, real_git| directory_lock_stub(stub_dir, real_git, false),
        |stub_dir| {
            assert_eq!(
                GIT_FETCH_CAS_ATTEMPTS, 3,
                "ref-lock retries stay capped at three attempts, including the first"
            );
            let fixture = LocalBareOrigin::new();
            let error = fetch_local_origin(&fixture.repo)
                .expect_err("exhausted ref-lock retries must fail");
            let message = error.to_string();
            assert!(
                message.contains("unable to create directory"),
                "unexpected error: {message}"
            );
            assert!(
                message.contains("could not fetch origin/main"),
                "unexpected error: {message}"
            );
            assert_eq!(fetch_count(stub_dir), GIT_FETCH_CAS_ATTEMPTS as usize);
        },
    );
}

#[test]
fn authentication_and_network_fetch_failures_do_not_retry() {
    const TEST: &str = concat!(
        "app::task::pilot::source::tests::source::",
        "authentication_and_network_fetch_failures_do_not_retry"
    );
    run_with_stub_git(
        TEST,
        "ORBIT_TEST_AUTH_NETWORK_FETCH_DIR",
        |stub_dir, real_git| {
            let count_file =
                quote_posix_arg(&stub_dir.join(FETCH_COUNT_FILE).display().to_string());
            let real_git = quote_posix_arg(real_git);
            format!(
                "#!/bin/sh\n\
if [ \"$1\" = fetch ]; then\n\
  printf 'x\\n' >> {count_file}\n\
  count=0\n\
  while IFS= read -r _; do\n\
    count=$((count + 1))\n\
  done < {count_file}\n\
  if [ \"$count\" -eq 1 ]; then\n\
    echo \"fatal: Authentication failed for 'https://example.invalid/repo.git/'\" >&2\n\
    exit 1\n\
  fi\n\
  echo \"fatal: unable to access 'https://example.invalid/repo.git/': \
Could not resolve host: example.invalid\" >&2\n\
  exit 1\n\
fi\n\
exec {real_git} \"$@\"\n"
            )
        },
        |stub_dir| {
            let fixture = LocalBareOrigin::new();
            let auth = fetch_local_origin(&fixture.repo)
                .expect_err("authentication failure must not succeed");
            assert!(
                auth.to_string().contains("Authentication failed"),
                "unexpected error: {auth}"
            );
            assert_eq!(fetch_count(stub_dir), 1, "authentication is not retried");

            let network =
                fetch_local_origin(&fixture.repo).expect_err("network failure must not succeed");
            assert!(
                network.to_string().contains("Could not resolve host"),
                "unexpected error: {network}"
            );
            assert_eq!(fetch_count(stub_dir), 2, "a network failure is not retried");
        },
    );
}

fn directory_lock_stub(stub_dir: &Path, real_git: &str, fail_once: bool) -> String {
    let count_file = quote_posix_arg(&stub_dir.join(FETCH_COUNT_FILE).display().to_string());
    let real_git = quote_posix_arg(real_git);
    let guard = if fail_once {
        "if [ \"$count\" -le 1 ]; then\n"
    } else {
        "if [ \"$count\" -ge 1 ]; then\n"
    };
    format!(
        "#!/bin/sh\n\
if [ \"$1\" = fetch ]; then\n\
  printf 'x\\n' >> {count_file}\n\
  count=0\n\
  while IFS= read -r _; do\n\
    count=$((count + 1))\n\
  done < {count_file}\n\
  {guard}    echo \"{DIRECTORY_LOCK_ERROR}\" >&2\n\
    exit 1\n\
  fi\n\
fi\n\
exec {real_git} \"$@\"\n"
    )
}
