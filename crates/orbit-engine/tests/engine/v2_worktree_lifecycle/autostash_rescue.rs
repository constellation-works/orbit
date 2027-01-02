//! A rebase or merge started with `--autostash` keeps the edits it put aside
//! only in a file under the worktree's Git directory, so collection must save
//! them first or keep that directory. State files there are untrusted.

use std::cell::{Cell, RefCell};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::rc::Rc;

use super::dirty_rescue::{expire_unreachable_objects, git_ok};
use super::*;

const RUN_ID: &str = "jrun-autostash-gc";

const TASK_ID: &str = "T-AUTOSTASH-GC";

/// A settled task's checkout stopped on a conflict, with one tracked file
/// whose staged and unstaged edits Git put aside before a rebase of either
/// backend, or before a merge.
struct Stopped {
    fixture: Fixture,
    host: LifecycleHost,
    checkout: Checkout,
    autostash: PathBuf,
}

impl Stopped {
    fn new(backend: &str) -> Self {
        let fixture = Fixture::new();
        let host = LifecycleHost::new(&fixture.repo);
        let (_, checkout) = setup_checkout(&host, TASK_ID, RUN_ID);
        let path = &checkout.path;
        // The conflict is on the last commit, so HEAD already holds the notes.
        commit_file(path, "notes.txt", "first draft\n");
        commit_file(path, "notes.txt", "committed\n");
        commit_file(path, "base.txt", "branch version\n");
        commit_file(&fixture.repo, "base.txt", "base version\n");
        fs::write(path.join("notes.txt"), "staged before rebase\n").unwrap();
        git(path, &["add", "notes.txt"]);
        fs::write(path.join("notes.txt"), "unstaged before rebase\n").unwrap();
        let operation = if backend == "merge" {
            ["merge", "--autostash", "agent-main"].to_vec()
        } else {
            ["rebase", backend, "--autostash", "agent-main"].to_vec()
        };
        assert!(!git_ok(path, &operation));
        assert_eq!(
            fs::read_to_string(path.join("notes.txt")).unwrap(),
            "committed\n"
        );
        let admin = worktree_admin_path(path);
        let autostash = admin.join(match backend {
            "--merge" => "rebase-merge/autostash",
            "--apply" => "rebase-apply/autostash",
            _ => "MERGE_AUTOSTASH",
        });
        assert!(autostash.is_file(), "{backend}");
        host.set_status(TASK_ID, TaskStatus::Done);
        Self {
            fixture,
            host,
            checkout,
            autostash,
        }
    }

    fn collect(&self, delete: bool) -> orbit_engine::WorktreeGcResult {
        self.collect_with(delete, true)
    }

    fn collect_with(&self, delete: bool, rescue_dirty: bool) -> orbit_engine::WorktreeGcResult {
        let run = job_run(RUN_ID, JobRunState::Failed, setup_input(&[TASK_ID], RUN_ID));
        orbit_engine::collect_worktrees(
            &self.fixture.repo,
            std::slice::from_ref(&run),
            &self.host,
            &orbit_engine::WorktreeGcOptions {
                delete,
                rescue_dirty,
                run_id: Some(RUN_ID.to_string()),
                ..Default::default()
            },
        )
        .unwrap()
    }

    fn assert_kept(&self, case: &str) {
        for delete in [false, true] {
            let report = &self.collect(delete).reports[0];
            assert_eq!(
                report.action, "skipped:autostash_unsaved",
                "{case}: {report:?}"
            );
            assert!(report.detail.is_some(), "{case}: {report:?}");
            assert!(self.checkout.path.exists(), "{case}");
            assert!(self.autostash.exists(), "{case}");
        }
    }
}

/// What a fixture does to a state directory in the middle of a read.
#[derive(Clone, Copy, Debug)]
enum Swap {
    /// Another directory takes its place.
    Replaced,
    /// A link to another directory takes its place.
    Redirected,
}

impl Swap {
    const ALL: [Self; 2] = [Self::Replaced, Self::Redirected];

    /// Move `directory` into `scratch` and put a stand-in there whose `file`
    /// is forged. Returns where the original went.
    fn apply(self, directory: &Path, file: &str, scratch: &Path) -> PathBuf {
        let (aside, stand_in) = (scratch.join("aside"), scratch.join("stand-in"));
        fs::create_dir(&stand_in).unwrap();
        for entry in fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_file() {
                fs::copy(entry.path(), stand_in.join(entry.file_name())).unwrap();
            }
        }
        fs::write(stand_in.join(file), "forged\n").unwrap();
        fs::rename(directory, &aside).unwrap();
        match self {
            Self::Replaced => fs::rename(&stand_in, directory).unwrap(),
            Self::Redirected => std::os::unix::fs::symlink(&stand_in, directory).unwrap(),
        }
        aside
    }

    fn undo(self, directory: &Path, scratch: &Path) {
        let stand_in = scratch.join("stand-in");
        match self {
            Self::Replaced => fs::rename(directory, &stand_in).unwrap(),
            Self::Redirected => fs::remove_file(directory).unwrap(),
        }
        fs::rename(scratch.join("aside"), directory).unwrap();
        fs::remove_dir_all(stand_in).unwrap();
    }
}

fn worktree_admin_path(path: &Path) -> PathBuf {
    let output = crate::git_test_support::command()
        .args(["rev-parse", "--absolute-git-dir"])
        .current_dir(path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    PathBuf::from(OsStr::from_bytes(
        output.stdout.strip_suffix(b"\n").unwrap(),
    ))
}

fn the_edits_put_aside_outlive_the_collected_worktree() {
    for backend in ["--merge", "--apply"] {
        let stopped = Stopped::new(backend);
        let repo = &stopped.fixture.repo;
        let dry = stopped.collect(false);
        assert_eq!(dry.reports[0].action, "would_remove", "{backend}: {dry:?}");
        let result = stopped.collect(true);
        let report = &result.reports[0];
        assert_eq!(report.action, "removed", "{backend}: {report:?}");
        assert!(!stopped.checkout.path.exists(), "{backend}");
        let recovery = &report.recovery.as_ref().unwrap().location;
        expire_unreachable_objects(repo);

        // The restore an operator runs: the original branch commit, then the
        // edits with their index.
        let restore = stopped.fixture.repo.parent().unwrap().join("restore");
        let restore_path = restore.to_str().unwrap();
        let tip = format!("{recovery}^2");
        git(repo, &["worktree", "add", "--detach", restore_path, &tip]);
        let autostash = format!("{recovery}^7");
        git(&restore, &["stash", "apply", "--index", &autostash]);
        assert_eq!(
            fs::read_to_string(restore.join("notes.txt")).unwrap(),
            "unstaged before rebase\n",
            "{backend}"
        );
        assert_eq!(
            git(&restore, &["show", ":notes.txt"]),
            "staged before rebase",
            "{backend}"
        );
    }
}

// Git on macOS rejects the non-UTF-8 directory at repository setup.
#[cfg(target_os = "linux")]
fn a_non_utf8_git_directory_allows_rebase_collection() {
    let stopped = Stopped::new("--merge");
    let repo = &stopped.fixture.repo;
    let store = repo.with_file_name(OsStr::from_bytes(b"store-\xff"));
    let moved = crate::git_test_support::command()
        .args(["init", "--quiet", "--separate-git-dir"])
        .arg(&store)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(moved.status.success(), "{moved:?}");

    let checkout = &stopped.checkout.path;
    let admin = worktree_admin_path(checkout);
    assert!(admin.starts_with(&store), "{admin:?}");
    let index = admin.join("index");
    let original_index = fs::read(&index).unwrap();
    fs::write(checkout.join("base.txt"), "working resolution\n").unwrap();

    let dry = stopped.collect(false);
    assert_eq!(dry.reports[0].action, "would_remove", "{dry:?}");
    assert_eq!(fs::read(&index).unwrap(), original_index);

    let result = stopped.collect(true);
    let report = &result.reports[0];
    assert_eq!(report.action, "removed", "{report:?}");
    assert!(!checkout.exists());
    let recovery = report.recovery.as_ref().unwrap();
    assert_eq!(recovery.source, "rebase_ref");
    let reference = &recovery.location;
    assert_eq!(
        git(repo, &["show", &format!("{reference}:base.txt")]),
        "working resolution",
    );
    assert_eq!(
        git(repo, &["show", &format!("{reference}^6:base.txt")]),
        "branch version",
    );
}

fn an_autostash_that_cannot_be_proven_saved_keeps_the_worktree() {
    for backend in ["--merge", "--apply"] {
        let stopped = Stopped::new(backend);
        let oid = fs::read_to_string(&stopped.autostash).unwrap();

        // A name Git could resolve is not the recorded commit.
        fs::write(&stopped.autostash, "HEAD\n").unwrap();
        stopped.assert_kept("not an object id");

        // Each of these still yields the recorded id to a read that follows
        // links and takes the whole file.
        fs::write(&stopped.autostash, format!("{}{}", oid, "\n".repeat(200))).unwrap();
        stopped.assert_kept("oversized file");

        let elsewhere = stopped.fixture.repo.parent().unwrap().join("elsewhere");
        fs::write(&elsewhere, &oid).unwrap();
        fs::remove_file(&stopped.autostash).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &stopped.autostash).unwrap();
        stopped.assert_kept("symbolic link");

        // Opening a pipe to read blocks until a writer comes.
        fs::remove_file(&stopped.autostash).unwrap();
        let made = std::process::Command::new("mkfifo")
            .arg(&stopped.autostash)
            .status()
            .unwrap();
        assert!(made.success(), "{made}");
        stopped.assert_kept("named pipe");

        fs::remove_file(&stopped.autostash).unwrap();
        fs::create_dir(&stopped.autostash).unwrap();
        stopped.assert_kept("unreadable file");
        fs::remove_dir(&stopped.autostash).unwrap();

        fs::write(&stopped.autostash, &oid).unwrap();
        let spec = format!("{}:notes.txt", oid.trim());
        let blob = git(&stopped.fixture.repo, &["rev-parse", &spec]);
        let object = stopped
            .fixture
            .repo
            .join(".git/objects")
            .join(&blob[..2])
            .join(&blob[2..]);
        fs::remove_file(object).unwrap();
        stopped.assert_kept("missing content");
    }
}

fn a_branch_checked_out_over_the_rebase_keeps_the_worktree() {
    for backend in ["--merge", "--apply"] {
        let stopped = Stopped::new(backend);
        let path = &stopped.checkout.path;
        git(path, &["checkout", "--force", &stopped.checkout.branch]);
        assert!(stopped.autostash.is_file(), "{backend}");
        assert_eq!(git(path, &["status", "--porcelain"]), "", "{backend}");
        stopped.assert_kept("clean on its branch");

        fs::write(path.join("notes.txt"), "later edit\n").unwrap();
        stopped.assert_kept("dirty on its branch");

        // What the report tells the operator to run.
        git(path, &["checkout", "--", "notes.txt"]);
        git(path, &["rebase", "--quit"]);
        let result = stopped.collect(true);
        assert_eq!(result.reports[0].action, "removed", "{result:?}");
        assert_eq!(
            git(&stopped.fixture.repo, &["show", "stash@{0}:notes.txt"]),
            "unstaged before rebase",
            "{backend}"
        );
    }
}

/// The loose object file holding `spec`.
fn loose_object(repo: &Path, spec: &str) -> PathBuf {
    let oid = git(repo, &["rev-parse", spec]);
    repo.join(".git/objects").join(&oid[..2]).join(&oid[2..])
}

/// Whether the repository holds `spec` without asking its promisor remote.
fn held_locally(repo: &Path, spec: &str) -> bool {
    std::process::Command::new("git")
        .args(["cat-file", "-e", spec])
        .current_dir(repo)
        .env("GIT_NO_LAZY_FETCH", "1")
        .status()
        .unwrap()
        .success()
}

/// In a partial clone Git answers for a missing object by fetching it, which
/// would write to the repository, on a dry run too, and prove nothing is held.
fn a_partial_clone_fetches_nothing_to_prove_an_autostash() {
    let stopped = Stopped::new("--merge");
    let repo = &stopped.fixture.repo;
    let oid = fs::read_to_string(&stopped.autostash).unwrap();
    // A full copy made the promisor remote, so every fetch would succeed.
    let promisor = repo.parent().unwrap().join("promisor");
    let promisor_path = promisor.to_str().unwrap();
    git(
        repo,
        &[
            "clone",
            "--quiet",
            "--bare",
            "--no-hardlinks",
            ".",
            promisor_path,
        ],
    );
    git(&promisor, &["config", "uploadpack.allowFilter", "true"]);
    for (key, value) in [
        ("core.repositoryformatversion", "1"),
        ("extensions.partialclone", "promisor"),
        ("remote.promisor.url", promisor_path),
        ("remote.promisor.promisor", "true"),
    ] {
        git(repo, &["config", key, value]);
    }

    // Older history a blobless clone would not hold, and the autostash does
    // not need.
    let old = git(
        repo,
        &[
            "rev-parse",
            &format!("{}~2:notes.txt", stopped.checkout.branch),
        ],
    );
    fs::remove_file(loose_object(repo, &old)).unwrap();
    let dry = stopped.collect(false);
    assert_eq!(dry.reports[0].action, "would_remove", "{dry:?}");

    let put_aside = git(repo, &["rev-parse", &format!("{}:notes.txt", oid.trim())]);
    let object = loose_object(repo, &put_aside);
    let held = fs::read(&object).unwrap();
    fs::remove_file(&object).unwrap();
    stopped.assert_kept("content only the promisor holds");
    assert!(!held_locally(repo, &put_aside));

    fs::write(&object, held).unwrap();
    let result = stopped.collect(true);
    assert_eq!(result.reports[0].action, "removed", "{result:?}");
    assert!(!held_locally(repo, &old));
}

/// The edits come back from `commit`, index and working file both.
fn assert_restores(repo: &Path, base: &str, commit: &str, case: &str) {
    let restore = repo.parent().unwrap().join("restore");
    let restore_path = restore.to_str().unwrap();
    git(repo, &["worktree", "add", "--detach", restore_path, base]);
    git(&restore, &["stash", "apply", "--index", commit]);
    assert_eq!(
        fs::read_to_string(restore.join("notes.txt")).unwrap(),
        "unstaged before rebase\n",
        "{case}"
    );
    assert_eq!(
        git(&restore, &["show", ":notes.txt"]),
        "staged before rebase",
        "{case}"
    );
}

/// Git does not count `MERGE_AUTOSTASH` as a use of its commit, so keeping the
/// worktree is not enough: the commit needs a ref.
fn an_interrupted_merge_keeps_its_put_aside_edits() {
    let stopped = Stopped::new("merge");
    let path = &stopped.checkout.path;
    let repo = &stopped.fixture.repo;
    stopped.assert_kept("conflicted merge");

    // Resolved and not committed, the checkout looks clean.
    git(path, &["checkout", "--ours", "base.txt"]);
    git(path, &["add", "base.txt"]);
    assert_eq!(git(path, &["status", "--porcelain"]), "");
    stopped.assert_kept("resolved merge");

    let report = stopped.collect(true).reports.remove(0);
    let recovery = report.recovery.as_ref().unwrap();
    expire_unreachable_objects(repo);
    let base = format!("{}^1", recovery.location);
    assert_restores(repo, &base, &recovery.location, "merge");

    fs::write(&stopped.autostash, "HEAD\n").unwrap();
    stopped.assert_kept("not an object id");
}

fn a_hand_deleted_worktree_does_not_lose_its_put_aside_edits() {
    for backend in ["--merge", "--apply", "merge"] {
        let stopped = Stopped::new(backend);
        let repo = &stopped.fixture.repo;
        let admin = git(&stopped.checkout.path, &["rev-parse", "--absolute-git-dir"]);
        fs::remove_dir_all(&stopped.checkout.path).unwrap();

        let dry = stopped.collect(false);
        assert_eq!(dry.reports.len(), 1, "{backend}: {dry:?}");
        assert_eq!(dry.reports[0].action, "would_save_autostash", "{backend}");
        assert!(dry.reports[0].recovery.is_none(), "{backend}");

        let result = stopped.collect(true);
        let report = &result.reports[0];
        assert_eq!(report.action, "saved_autostash", "{backend}: {report:?}");
        let recovery = report.recovery.clone().unwrap();
        assert!(!Path::new(&admin).exists(), "{backend}");
        expire_unreachable_objects(repo);
        let base = format!("{}^1", recovery.location);
        assert_restores(repo, &base, &recovery.location, backend);
    }
}

fn a_newline_in_a_checkout_path_is_preserved() {
    let stopped = Stopped::new("merge");
    let repo = &stopped.fixture.repo;
    let checkout = repo.parent().unwrap().join("checkout\nwith-newline");
    git(
        repo,
        &[
            "worktree",
            "add",
            "--detach",
            checkout.to_str().unwrap(),
            "HEAD",
        ],
    );
    let admin = PathBuf::from(git(&checkout, &["rev-parse", "--absolute-git-dir"]));
    fs::copy(&stopped.autostash, admin.join("MERGE_AUTOSTASH")).unwrap();

    for delete in [false, true] {
        let result = stopped.collect(delete);
        assert!(
            result.reports.iter().all(|report| report.path != checkout),
            "{result:?}"
        );
        assert!(checkout.join(".git").is_file());
    }
    fs::remove_dir_all(&checkout).unwrap();
    let result = stopped.collect(true);
    let report = result
        .reports
        .iter()
        .find(|report| report.path == checkout)
        .unwrap();
    assert_eq!(report.action, "saved_autostash", "{report:?}");
    let recovery = report.recovery.as_ref().unwrap();
    assert_restores(
        repo,
        &format!("{}^1", recovery.location),
        &recovery.location,
        "newline",
    );
}

// macOS refuses a path that is not UTF-8.
#[cfg(target_os = "linux")]
fn a_non_utf8_checkout_path_is_preserved() {
    use std::process::Command;

    let stopped = Stopped::new("merge");
    let repo = &stopped.fixture.repo;
    let checkout = repo
        .parent()
        .unwrap()
        .join(OsStr::from_bytes(b"checkout-\xff-bytes"));
    let added = Command::new("git")
        .args(["worktree", "add", "--detach"])
        .arg(&checkout)
        .arg("HEAD")
        .current_dir(repo)
        .status()
        .unwrap();
    assert!(added.success(), "{added}");
    let admin = worktree_admin_path(&checkout);
    fs::copy(&stopped.autostash, admin.join("MERGE_AUTOSTASH")).unwrap();

    let prune_present = Command::new("git")
        .args([
            "worktree",
            "prune",
            "--dry-run",
            "--verbose",
            "--expire=now",
        ])
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(prune_present.status.success(), "{prune_present:?}");
    assert!(prune_present.stdout.is_empty(), "{prune_present:?}");
    assert!(
        prune_present.stderr.is_empty(),
        "Git must not select the present checkout: {prune_present:?}"
    );
    assert!(checkout.join(".git").is_file());

    for delete in [false, true] {
        let result = stopped.collect(delete);
        serde_json::to_string(&result).unwrap();
        assert!(
            result.reports.iter().all(|report| report.path != checkout),
            "{result:?}"
        );
        assert!(checkout.join(".git").is_file());
        assert!(!admin.join("locked").exists());
    }

    fs::remove_dir_all(&checkout).unwrap();
    let prune_missing = Command::new("git")
        .args([
            "worktree",
            "prune",
            "--dry-run",
            "--verbose",
            "--expire=now",
        ])
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(prune_missing.status.success(), "{prune_missing:?}");
    assert!(prune_missing.stdout.is_empty(), "{prune_missing:?}");
    let selected = b"Removing worktrees/checkout-\xff-bytes:";
    assert!(
        prune_missing
            .stderr
            .windows(selected.len())
            .any(|window| window == selected),
        "Git must select the missing native-byte checkout on stderr: {prune_missing:?}"
    );

    let dry = stopped.collect(false);
    serde_json::to_string(&dry).unwrap();
    let dry_report = dry
        .reports
        .iter()
        .find(|report| report.path == checkout)
        .unwrap();
    assert_eq!(dry_report.action, "would_save_autostash", "{dry:?}");

    let result = stopped.collect(true);
    let json = serde_json::to_string(&result).unwrap();
    assert!(json.contains(&checkout.to_string_lossy().into_owned()));
    let report = result
        .reports
        .iter()
        .find(|report| report.path == checkout)
        .unwrap();
    assert_eq!(report.action, "saved_autostash", "{report:?}");
    let recovery = report.recovery.as_ref().unwrap();
    assert_restores(
        repo,
        &format!("{}^1", recovery.location),
        &recovery.location,
        "non-utf8",
    );
}

/// Git names a separate Git directory in bytes: taken as trimmed text, or
/// decoded lossily, it is a directory that is not there.
fn a_separate_git_directory_is_read_under_its_own_name() {
    use std::process::Command;

    let mut names: Vec<&[u8]> = vec![b"store "];
    // macOS refuses a name that is not UTF-8.
    if cfg!(target_os = "linux") {
        names.push(b"store-\xff");
    }
    for name in names {
        for backend in ["merge", "--merge"] {
            let case = format!("{} {backend}", name.escape_ascii());
            let stopped = Stopped::new(backend);
            let repo = &stopped.fixture.repo;
            let store = repo.parent().unwrap().join(OsStr::from_bytes(name));
            let moved = Command::new("git")
                .args(["init", "--quiet", "--separate-git-dir"])
                .arg(&store)
                .current_dir(repo)
                .status()
                .unwrap();
            assert!(moved.success() && store.is_dir(), "{case}: {moved}");
            // The interrupted merge keeps a present checkout, as it does with
            // the usual layout.
            if backend == "merge" {
                for delete in [false, true] {
                    let report = &stopped.collect(delete).reports[0];
                    assert_eq!(
                        report.action, "skipped:autostash_unsaved",
                        "{case}: {report:?}"
                    );
                    assert!(stopped.checkout.path.exists(), "{case}");
                }
            }

            fs::remove_dir_all(&stopped.checkout.path).unwrap();
            let dry = stopped.collect(false);
            assert_eq!(dry.reports.len(), 1, "{case}: {dry:?}");
            assert_eq!(dry.reports[0].action, "would_save_autostash", "{case}");
            let result = stopped.collect(true);
            let report = &result.reports[0];
            assert_eq!(report.action, "saved_autostash", "{case}: {report:?}");
            let recovery = report.recovery.as_ref().unwrap();
            expire_unreachable_objects(repo);
            assert_restores(
                repo,
                &format!("{}^1", recovery.location),
                &recovery.location,
                &case,
            );
        }
    }
}

/// A lock keeps the worktree, not the commit its state file names, and a sweep
/// that rescues nothing keeps a stopped rebase the same way.
fn a_kept_worktree_keeps_its_put_aside_edits_through_expiry() {
    for (backend, locked) in [
        ("merge", true),
        ("--merge", true),
        ("--apply", true),
        ("--merge", false),
    ] {
        let case = format!("{backend}, locked {locked}");
        let stopped = Stopped::new(backend);
        let repo = &stopped.fixture.repo;
        let path = stopped.checkout.path.to_str().unwrap();
        let action = if locked {
            git(
                repo,
                &["worktree", "lock", "--reason", "kept by hand", path],
            );
            "skipped:worktree_locked"
        } else {
            "skipped:dirty_rescue_candidate"
        };
        let collect = |delete| stopped.collect_with(delete, locked).reports.remove(0);

        let dry = collect(false);
        assert_eq!(dry.action, action, "{case}: {dry:?}");
        assert!(dry.recovery.is_none(), "{case}: {dry:?}");
        assert_eq!(
            git(repo, &["for-each-ref", "refs/orbit/autostash"]),
            "",
            "{case}: a dry run writes no ref"
        );

        let report = collect(true);
        assert_eq!(report.action, action, "{case}: {report:?}");
        let recovery = report.recovery.as_ref().expect(&case);
        if locked {
            assert_eq!(
                report.detail.as_deref(),
                Some("Git holds this worktree locked: kept by hand"),
                "{case}"
            );
        }
        expire_unreachable_objects(repo);
        assert_restores(
            repo,
            &format!("{}^1", recovery.location),
            &recovery.location,
            &case,
        );
        assert!(stopped.autostash.is_file(), "{case}");

        if locked {
            fs::write(&stopped.autostash, "not a commit\n").unwrap();
            let report = collect(true);
            assert_eq!(report.action, action, "{case}: {report:?}");
            assert!(report.recovery.is_none(), "{case}: {report:?}");
            let detail = report.detail.as_deref().unwrap();
            assert!(
                detail.contains("kept by hand") && detail.contains("does not hold a commit id"),
                "{case}: {detail}"
            );
        }
        assert!(stopped.checkout.path.exists(), "{case}");
    }
}

fn an_untrusted_gitdir_record_conservatively_protects_autostash() {
    for case in ["symlink", "directory", "oversized"] {
        let stopped = Stopped::new("merge");
        let repo = &stopped.fixture.repo;
        let path = &stopped.checkout.path;
        let admin = PathBuf::from(git(path, &["rev-parse", "--absolute-git-dir"]));
        let gitdir = admin.join("gitdir");
        let target = stopped.fixture.repo.parent().unwrap().join("gitdir-target");
        let original = fs::read(&gitdir).unwrap();
        fs::remove_file(&gitdir).unwrap();
        match case {
            "symlink" => {
                fs::write(&target, &original).unwrap();
                std::os::unix::fs::symlink(&target, &gitdir).unwrap();
            }
            "directory" => fs::create_dir(&gitdir).unwrap(),
            "oversized" => {
                // Trailing newlines stay invisible to Git, so this proves the
                // size limit itself protects recovery.
                let mut padded = original.clone();
                padded.resize(padded.len() + 4097, b'\n');
                fs::write(&gitdir, padded).unwrap();
            }
            _ => unreachable!(),
        }

        let dry = stopped.collect(false);
        assert!(
            dry.reports
                .iter()
                .any(|report| report.action == "would_save_autostash"),
            "{case}: {dry:?}"
        );
        let result = stopped.collect(true);
        let report = result
            .reports
            .iter()
            .find(|report| report.action == "saved_autostash")
            .unwrap_or_else(|| panic!("{case}: {result:?}"));
        let recovery = report.recovery.as_ref().unwrap();
        expire_unreachable_objects(repo);
        assert_restores(
            repo,
            &format!("{}^1", recovery.location),
            &recovery.location,
            case,
        );
    }
}

fn a_hand_deleted_worktree_with_an_unprovable_autostash_survives_every_prune() {
    for backend in ["--merge", "--apply", "merge"] {
        let stopped = Stopped::new(backend);
        let repo = &stopped.fixture.repo;
        let admin = PathBuf::from(git(
            &stopped.checkout.path,
            &["rev-parse", "--absolute-git-dir"],
        ));
        fs::write(&stopped.autostash, "HEAD\n").unwrap();
        fs::remove_dir_all(&stopped.checkout.path).unwrap();

        for delete in [false, true] {
            let report = &stopped.collect(delete).reports[0];
            assert_eq!(
                report.action, "skipped:autostash_unsaved",
                "{backend}: {report:?}"
            );
            assert!(report.detail.is_some(), "{backend}: {report:?}");
        }
        git(repo, &["worktree", "prune", "--expire=now"]);
        assert!(stopped.autostash.is_file(), "{backend}");
        assert!(admin.join("locked").is_file(), "{backend}");
        let again = stopped.collect(true);
        assert_eq!(again.reports[0].action, "skipped:autostash_unsaved");
    }
}

/// Git prunes an entry whose `gitdir` it cannot follow to a file, so such a
/// record must not count as a checkout that is still there.
fn an_entry_that_does_not_name_its_checkout_is_saved_before_the_prune() {
    for (case, record) in [
        ("empty", ""),
        ("blank", "\n"),
        ("itself", ".\n"),
        ("padded", " PADDED\n"),
    ] {
        let stopped = Stopped::new("merge");
        let repo = &stopped.fixture.repo;
        let path = &stopped.checkout.path;
        let admin = PathBuf::from(git(path, &["rev-parse", "--absolute-git-dir"]));
        let gitdir = admin.join("gitdir");
        // Git keeps a leading space as part of the path it looks for.
        let kept_elsewhere = path.join(".git").display().to_string();
        fs::write(&gitdir, record.replace("PADDED", &kept_elsewhere)).unwrap();
        if case != "padded" {
            fs::remove_dir_all(path).unwrap();
        }

        let result = stopped.collect(true);
        let report = result
            .reports
            .iter()
            .find(|report| report.action == "saved_autostash")
            .unwrap_or_else(|| panic!("{case}: {result:?}"));
        let recovery = report.recovery.clone().unwrap();
        expire_unreachable_objects(repo);
        let base = format!("{}^1", recovery.location);
        assert_restores(repo, &base, &recovery.location, case);
    }
}

/// Finder's `.DS_Store` and the like are not worktree entries.
fn a_stray_file_among_the_entries_stops_no_sweep() {
    let stopped = Stopped::new("merge");
    let repo = &stopped.fixture.repo;
    let stray = repo.join(".git/worktrees/.DS_Store");
    fs::write(&stray, "not an entry").unwrap();
    fs::remove_dir_all(&stopped.checkout.path).unwrap();

    for (delete, action) in [(false, "would_save_autostash"), (true, "saved_autostash")] {
        let reports = stopped.collect(delete).reports;
        assert_eq!(reports.len(), 1, "{reports:?}");
        assert_eq!(reports[0].action, action, "{reports:?}");
    }
}

/// A link in place of the state directory is no better than one in place of
/// the file.
fn a_linked_rebase_state_directory_keeps_the_worktree() {
    for backend in ["--merge", "--apply"] {
        let stopped = Stopped::new(backend);
        let state = stopped.autostash.parent().unwrap().to_path_buf();
        let elsewhere = stopped.fixture.repo.parent().unwrap().join("state");
        fs::rename(&state, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &state).unwrap();

        for delete in [false, true] {
            let report = &stopped.collect(delete).reports[0];
            assert_eq!(report.action, "skipped:branch_unknown", "{report:?}");
            assert!(stopped.checkout.path.exists(), "{backend}");
        }
    }
}

/// A directory swapped out only while a file is read, and put back before the
/// read is checked, supplies nothing: collection reads the directory it holds.
fn a_swapped_state_directory_supplies_no_contents() {
    use orbit_engine::test_support::{StateReadBoundary, with_state_read_hook};

    for swap in Swap::ALL {
        let stopped = Stopped::new("--merge");
        let recorded = fs::read_to_string(&stopped.autostash).unwrap();
        let scratch = stopped.fixture.repo.parent().unwrap().to_path_buf();
        let target = stopped.autostash.clone();
        let swaps = Rc::new(Cell::new(0));
        let seen = Rc::clone(&swaps);
        let result = with_state_read_hook(
            move |boundary, path| {
                if path != target {
                    return;
                }
                let directory = path.parent().unwrap();
                if boundary == StateReadBoundary::DirectoryHeld {
                    swap.apply(directory, "autostash", &scratch);
                    seen.set(seen.get() + 1);
                } else {
                    // The stand-in is still in place after the read.
                    assert_eq!(fs::read_to_string(path).unwrap(), "forged\n");
                    swap.undo(directory, &scratch);
                }
            },
            || stopped.collect(true),
        );

        assert!(swaps.get() > 0, "{swap:?}");
        let report = &result.reports[0];
        assert_eq!(report.action, "removed", "{swap:?}: {report:?}");
        let recovery = &report.recovery.as_ref().unwrap().location;
        assert_eq!(
            git(
                &stopped.fixture.repo,
                &["rev-parse", &format!("{recovery}^7")]
            ),
            recorded.trim(),
            "{swap:?}"
        );
    }
}

/// A state directory that changes identity during a read keeps the checkout,
/// whichever of the files that decide its recovery was being read.
fn a_state_directory_changed_during_a_read_keeps_the_worktree() {
    use orbit_engine::test_support::{StateReadBoundary, with_state_read_hook};

    for backend in ["--merge", "--apply"] {
        for (file, action) in [
            ("head-name", "skipped:branch_unknown"),
            ("orig-head", "skipped:dirty_rescue_candidate"),
            ("autostash", "skipped:autostash_unsaved"),
        ] {
            for swap in Swap::ALL {
                let case = format!("{backend} {file} {swap:?}");
                let stopped = Stopped::new(backend);
                let scratch = stopped.fixture.repo.parent().unwrap().to_path_buf();
                let target = stopped.autostash.with_file_name(file);
                let aside = Rc::new(RefCell::new(None));
                let moved = Rc::clone(&aside);
                let result = with_state_read_hook(
                    move |boundary, path| {
                        if boundary == StateReadBoundary::DirectoryHeld
                            && path == target
                            && moved.borrow().is_none()
                        {
                            let original = swap.apply(path.parent().unwrap(), file, &scratch);
                            *moved.borrow_mut() = Some(original);
                        }
                    },
                    || stopped.collect(true),
                );

                let aside = aside.borrow().clone().expect(&case);
                let report = &result.reports[0];
                assert_eq!(report.action, action, "{case}: {report:?}");
                assert!(stopped.checkout.path.exists(), "{case}");
                assert!(aside.join("autostash").is_file(), "{case}");
            }
        }
    }
}

/// With the checkout gone, only the entry records the edits: one whose
/// directory changes during a read, or is left as a link, survives the prune.
fn a_changed_state_directory_survives_every_prune() {
    use orbit_engine::test_support::{StateReadBoundary, with_state_read_hook};

    for backend in ["--merge", "--apply", "merge"] {
        for swap in Swap::ALL {
            let case = format!("{backend} {swap:?}");
            let stopped = Stopped::new(backend);
            let repo = &stopped.fixture.repo;
            fs::remove_dir_all(&stopped.checkout.path).unwrap();
            let scratch = repo.parent().unwrap().to_path_buf();
            let target = stopped.autostash.clone();
            let aside = Rc::new(RefCell::new(None));
            let moved = Rc::clone(&aside);
            // For a merge the directory is the admin directory itself.
            let result = with_state_read_hook(
                move |boundary, path| {
                    if boundary == StateReadBoundary::DirectoryHeld
                        && path == target
                        && moved.borrow().is_none()
                    {
                        let file = path.file_name().unwrap().to_str().unwrap();
                        let original = swap.apply(path.parent().unwrap(), file, &scratch);
                        *moved.borrow_mut() = Some(original);
                    }
                },
                || stopped.collect(true),
            );

            let aside = aside.borrow().clone().expect(&case);
            let report = &result.reports[0];
            assert_eq!(
                report.action, "skipped:autostash_unsaved",
                "{case}: {report:?}"
            );
            git(repo, &["worktree", "prune", "--expire=now"]);
            let file = stopped.autostash.file_name().unwrap();
            assert!(aside.join(file).is_file(), "{case}");
            assert!(
                stopped.autostash.parent().unwrap().exists(),
                "{case}: the entry was pruned"
            );
        }
    }

    // Left as a link that leads to no autostash, before the sweep looks.
    for backend in ["--merge", "--apply"] {
        let stopped = Stopped::new(backend);
        let repo = &stopped.fixture.repo;
        fs::remove_dir_all(&stopped.checkout.path).unwrap();
        let state = stopped.autostash.parent().unwrap();
        let empty = repo.parent().unwrap().join("empty");
        fs::create_dir(&empty).unwrap();
        let aside = repo.parent().unwrap().join("state");
        fs::rename(state, &aside).unwrap();
        std::os::unix::fs::symlink(&empty, state).unwrap();

        let report = &stopped.collect(true).reports[0];
        assert_eq!(report.action, "skipped:autostash_unsaved", "{report:?}");
        git(repo, &["worktree", "prune", "--expire=now"]);
        assert!(state.is_symlink(), "{backend}: the entry was pruned");
    }
}

/// `head-name` and `orig-head` are read under the same limits as the
/// autostash: a read that follows links and takes the whole file would accept
/// each of these.
fn the_other_rebase_state_files_are_read_under_the_same_limits() {
    for backend in ["--merge", "--apply"] {
        let stopped = Stopped::new(backend);
        let state = stopped.autostash.parent().unwrap();
        for (file, action) in [
            ("head-name", "skipped:branch_unknown"),
            ("orig-head", "skipped:dirty_rescue_candidate"),
        ] {
            let path = state.join(file);
            let recorded = fs::read_to_string(&path).unwrap();
            let kept = |case: &str, expected: &str| {
                for delete in [false, true] {
                    let report = &stopped.collect(delete).reports[0];
                    assert_eq!(report.action, action, "{backend} {case}: {report:?}");
                    let detail = report.detail.as_deref().unwrap_or("");
                    assert!(
                        detail.contains(expected),
                        "{backend} {case}: expected {expected:?} in {report:?}"
                    );
                    assert!(stopped.checkout.path.exists(), "{backend} {case}");
                }
            };

            fs::write(&path, format!("{recorded}{}", "\n".repeat(8192))).unwrap();
            kept("oversized", "longer than");

            let elsewhere = stopped.fixture.repo.parent().unwrap().join(file);
            fs::write(&elsewhere, &recorded).unwrap();
            fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
            kept("symbolic link", "symbolic link");

            fs::remove_file(&path).unwrap();
            let made = std::process::Command::new("mkfifo")
                .arg(&path)
                .status()
                .unwrap();
            assert!(made.success(), "{made}");
            kept("named pipe", "not a regular file");

            fs::remove_file(&path).unwrap();
            fs::write(&path, recorded).unwrap();
        }

        // Even when HEAD is back on a branch, `git status` still opens
        // `head-name`; validate it before status so a pipe cannot stall Git.
        let head_name = state.join("head-name");
        git(
            &stopped.checkout.path,
            &["checkout", "--force", &stopped.checkout.branch],
        );
        fs::remove_file(&head_name).unwrap();
        let made = std::process::Command::new("mkfifo")
            .arg(&head_name)
            .status()
            .unwrap();
        assert!(made.success(), "{made}");
        for delete in [false, true] {
            let report = &stopped.collect(delete).reports[0];
            assert_eq!(
                report.action, "skipped:branch_unknown",
                "{backend}: {report:?}"
            );
            let detail = report.detail.as_deref().unwrap_or("");
            assert!(
                detail.contains("cannot read rebase branch")
                    && detail.contains("not a regular file"),
                "{backend}: {report:?}"
            );
            assert!(stopped.checkout.path.exists(), "{backend}");
        }
    }
}

/// A leftover state directory without `head-name` keeps a checkout that is
/// back on its branch, clean, and would be collected without the directory.
fn an_incomplete_rebase_state_directory_keeps_an_attached_worktree() {
    for backend in ["--merge", "--apply"] {
        let stopped = Stopped::new(backend);
        let path = &stopped.checkout.path;
        let state = stopped.autostash.parent().unwrap();
        git(path, &["checkout", "--force", &stopped.checkout.branch]);
        fs::remove_file(&stopped.autostash).unwrap();
        fs::remove_file(state.join("head-name")).unwrap();

        for delete in [false, true] {
            let report = &stopped.collect(delete).reports[0];
            assert_eq!(
                report.action, "skipped:branch_unknown",
                "{backend}: {report:?}"
            );
            let detail = report.detail.as_deref().unwrap_or("");
            assert!(detail.contains("has no head-name"), "{backend}: {report:?}");
            assert!(path.exists(), "{backend}");
        }

        fs::remove_dir_all(state).unwrap();
        let report = &stopped.collect(true).reports[0];
        assert_eq!(report.action, "removed", "{backend}: {report:?}");
        assert!(!path.exists(), "{backend}");
    }
}

/// The one ref a save leaves for `repo`'s put-aside edits.
fn saved_edits(repo: &Path) -> String {
    git(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/orbit/autostash",
        ],
    )
}

/// Another run's setup prunes the repository before it adds its own checkout.
fn run_setup_keeps_the_put_aside_edits_of_a_hand_deleted_worktree() {
    for backend in ["--merge", "--apply", "merge"] {
        let stopped = Stopped::new(backend);
        let repo = &stopped.fixture.repo;
        let admin = git(&stopped.checkout.path, &["rev-parse", "--absolute-git-dir"]);
        fs::remove_dir_all(&stopped.checkout.path).unwrap();

        setup_checkout(&stopped.host, "T-NEXT", "jrun-next");

        assert!(!Path::new(&admin).exists(), "{backend}");
        let saved = saved_edits(repo);
        expire_unreachable_objects(repo);
        assert_restores(repo, &format!("{saved}^1"), &saved, backend);
    }
}

fn run_setup_keeps_the_entry_of_edits_it_cannot_save() {
    for backend in ["--merge", "--apply", "merge"] {
        let stopped = Stopped::new(backend);
        let admin = PathBuf::from(git(
            &stopped.checkout.path,
            &["rev-parse", "--absolute-git-dir"],
        ));
        fs::write(&stopped.autostash, "HEAD\n").unwrap();
        fs::remove_dir_all(&stopped.checkout.path).unwrap();

        let (_, next) = setup_checkout(&stopped.host, "T-NEXT", "jrun-next");

        assert!(next.path.is_dir(), "{backend}");
        assert!(stopped.autostash.is_file(), "{backend}");
        assert!(admin.join("locked").is_file(), "{backend}");
    }
}

fn a_kept_worktree_saves_the_edits_of_a_merge_and_of_a_rebase() {
    let stopped = Stopped::new("--merge");
    let repo = &stopped.fixture.repo;
    let rebase = fs::read_to_string(&stopped.autostash).unwrap();
    fs::write(repo.join("base.txt"), "put aside for a merge\n").unwrap();
    let merge = git(repo, &["stash", "create"]);
    let admin = git(&stopped.checkout.path, &["rev-parse", "--absolute-git-dir"]);
    fs::write(
        Path::new(&admin).join("MERGE_AUTOSTASH"),
        format!("{merge}\n"),
    )
    .unwrap();

    let report = stopped.collect(true).reports.remove(0);

    assert_eq!(report.action, "skipped:autostash_unsaved", "{report:?}");
    let saved = saved_edits(repo);
    for commit in [merge.as_str(), rebase.trim()] {
        assert!(saved.contains(commit), "{commit}: {saved}");
    }
}

/// Another run of the same path holds it before a deleting pass looks.
fn a_worktree_shared_by_two_runs_saves_its_put_aside_edits() {
    let stopped = Stopped::new("--merge");
    let repo = &stopped.fixture.repo;
    let rebase = fs::read_to_string(&stopped.autostash).unwrap();
    stopped.host.add_task("T-OPEN", TaskStatus::InProgress);
    let runs = [
        job_run(RUN_ID, JobRunState::Failed, setup_input(&[TASK_ID], RUN_ID)),
        job_run(
            "jrun-shares-the-path",
            JobRunState::Failed,
            setup_input(&["T-OPEN"], RUN_ID),
        ),
    ];

    let result = orbit_engine::collect_worktrees(
        repo,
        &runs,
        &stopped.host,
        &orbit_engine::WorktreeGcOptions {
            delete: true,
            run_id: Some(RUN_ID.to_string()),
            ..Default::default()
        },
    )
    .unwrap();

    let report = &result.reports[0];
    assert_eq!(report.action, "skipped:ambiguous_run_path", "{report:?}");
    assert!(saved_edits(repo).contains(rebase.trim()), "{report:?}");
}

/// With no put-aside files, an entry whose directory is replaced or redirected
/// while its `gitdir` record is read still prevents pruning in that pass.
fn a_changed_gitdir_directory_without_put_aside_files_skips_prune() {
    use orbit_engine::test_support::{StateReadBoundary, with_state_read_hook};

    for swap in Swap::ALL {
        let case = format!("{swap:?}");
        let fixture = Fixture::new();
        let host = LifecycleHost::new(&fixture.repo);
        let (_, target_checkout) = setup_checkout(&host, "T-GITDIR-SWAP", "jrun-gitdir-swap");
        let (_, dead_checkout) = setup_checkout(&host, "T-GITDIR-DEAD", "jrun-gitdir-dead");
        let admin = worktree_admin_path(&target_checkout.path);
        let dead_admin = worktree_admin_path(&dead_checkout.path);
        fs::remove_dir_all(&target_checkout.path).unwrap();
        fs::remove_dir_all(&dead_checkout.path).unwrap();

        let scratch = fixture.repo.parent().unwrap().join("gitdir-swap");
        fs::create_dir(&scratch).unwrap();
        let target = admin.join("gitdir");
        let aside = Rc::new(RefCell::new(None));
        let moved = Rc::clone(&aside);
        let run = job_run(
            "jrun-gitdir-swap",
            JobRunState::Failed,
            setup_input(&["T-GITDIR-SWAP"], "jrun-gitdir-swap"),
        );
        let hook_scratch = scratch.clone();
        let result = with_state_read_hook(
            move |boundary, path| {
                if boundary == StateReadBoundary::DirectoryHeld
                    && path == target
                    && moved.borrow().is_none()
                {
                    let original = swap.apply(path.parent().unwrap(), "gitdir", &hook_scratch);
                    *moved.borrow_mut() = Some(original);
                }
            },
            || {
                orbit_engine::collect_worktrees(
                    &fixture.repo,
                    std::slice::from_ref(&run),
                    &host,
                    &orbit_engine::WorktreeGcOptions {
                        delete: true,
                        run_id: Some("jrun-gitdir-swap".to_string()),
                        ..Default::default()
                    },
                )
                .unwrap()
            },
        );

        let aside = aside.borrow().clone().expect(&case);
        assert!(aside.join("gitdir").is_file(), "{case}");
        assert!(
            result.reports.iter().any(|report| {
                report.path == admin
                    && report.action == "skipped:autostash_unsaved"
                    && report
                        .detail
                        .as_deref()
                        .is_some_and(|detail| detail.contains("cannot read gitdir"))
            }),
            "{case}: {result:?}"
        );
        assert!(
            fs::symlink_metadata(&admin).is_ok(),
            "{case}: the entry was pruned"
        );
        assert!(
            dead_admin.is_dir(),
            "{case}: another dead entry was pruned in the same pass"
        );
        assert!(
            !scratch.join("stand-in/locked").exists(),
            "{case}: wrote a locked file into the stand-in directory"
        );

        // Once the stand-in is removed and the original directory is restored,
        // the pass prunes entries whose checkouts are really gone.
        swap.undo(&admin, &scratch);
        orbit_engine::prune_worktrees(&orbit_common::Env::capture(), &fixture.repo).unwrap();
        assert!(!admin.exists(), "{case}: dead entry should be pruned");
        assert!(
            !dead_admin.exists(),
            "{case}: other dead entry should be pruned"
        );
    }

    // Calling `prune_worktrees` directly follows the same rule.
    let fixture = Fixture::new();
    let host = LifecycleHost::new(&fixture.repo);
    let (_, target_checkout) = setup_checkout(&host, "T-GITDIR-DIRECT", "jrun-gitdir-direct");
    let (_, dead_checkout) = setup_checkout(&host, "T-GITDIR-DIRECT-DEAD", "jrun-gitdir-dd");
    let admin = worktree_admin_path(&target_checkout.path);
    let dead_admin = worktree_admin_path(&dead_checkout.path);
    fs::remove_dir_all(&target_checkout.path).unwrap();
    fs::remove_dir_all(&dead_checkout.path).unwrap();
    let scratch = fixture.repo.parent().unwrap().join("gitdir-direct");
    fs::create_dir(&scratch).unwrap();
    let target = admin.join("gitdir");
    let moved = Rc::new(Cell::new(false));
    let seen = Rc::clone(&moved);
    with_state_read_hook(
        move |boundary, path| {
            if boundary == StateReadBoundary::DirectoryHeld && path == target && !seen.get() {
                Swap::Replaced.apply(path.parent().unwrap(), "gitdir", &scratch);
                seen.set(true);
            }
        },
        || orbit_engine::prune_worktrees(&orbit_common::Env::capture(), &fixture.repo).unwrap(),
    );
    assert!(moved.get());
    assert!(admin.is_dir(), "direct prune deleted the entry");
    assert!(
        dead_admin.is_dir(),
        "direct prune deleted another dead entry in the same pass"
    );
}

#[test]
fn autostash_gc_contracts() {
    isolated_in(module_path!(), "autostash_gc_contracts", || {
        crate::git_fixture::run_scenarios(&[
            (
                "the_edits_put_aside_outlive_the_collected_worktree",
                the_edits_put_aside_outlive_the_collected_worktree,
            ),
            #[cfg(target_os = "linux")]
            (
                "a_non_utf8_git_directory_allows_rebase_collection",
                a_non_utf8_git_directory_allows_rebase_collection,
            ),
            (
                "an_autostash_that_cannot_be_proven_saved_keeps_the_worktree",
                an_autostash_that_cannot_be_proven_saved_keeps_the_worktree,
            ),
            (
                "a_partial_clone_fetches_nothing_to_prove_an_autostash",
                a_partial_clone_fetches_nothing_to_prove_an_autostash,
            ),
            (
                "a_branch_checked_out_over_the_rebase_keeps_the_worktree",
                a_branch_checked_out_over_the_rebase_keeps_the_worktree,
            ),
            (
                "an_interrupted_merge_keeps_its_put_aside_edits",
                an_interrupted_merge_keeps_its_put_aside_edits,
            ),
            (
                "a_separate_git_directory_is_read_under_its_own_name",
                a_separate_git_directory_is_read_under_its_own_name,
            ),
            (
                "a_kept_worktree_keeps_its_put_aside_edits_through_expiry",
                a_kept_worktree_keeps_its_put_aside_edits_through_expiry,
            ),
            (
                "a_hand_deleted_worktree_does_not_lose_its_put_aside_edits",
                a_hand_deleted_worktree_does_not_lose_its_put_aside_edits,
            ),
            (
                "a_newline_in_a_checkout_path_is_preserved",
                a_newline_in_a_checkout_path_is_preserved,
            ),
            #[cfg(target_os = "linux")]
            (
                "a_non_utf8_checkout_path_is_preserved",
                a_non_utf8_checkout_path_is_preserved,
            ),
            (
                "an_untrusted_gitdir_record_conservatively_protects_autostash",
                an_untrusted_gitdir_record_conservatively_protects_autostash,
            ),
            (
                "a_hand_deleted_worktree_with_an_unprovable_autostash_survives_every_prune",
                a_hand_deleted_worktree_with_an_unprovable_autostash_survives_every_prune,
            ),
            (
                "an_entry_that_does_not_name_its_checkout_is_saved_before_the_prune",
                an_entry_that_does_not_name_its_checkout_is_saved_before_the_prune,
            ),
            (
                "a_stray_file_among_the_entries_stops_no_sweep",
                a_stray_file_among_the_entries_stops_no_sweep,
            ),
            (
                "a_linked_rebase_state_directory_keeps_the_worktree",
                a_linked_rebase_state_directory_keeps_the_worktree,
            ),
            (
                "a_swapped_state_directory_supplies_no_contents",
                a_swapped_state_directory_supplies_no_contents,
            ),
            (
                "a_state_directory_changed_during_a_read_keeps_the_worktree",
                a_state_directory_changed_during_a_read_keeps_the_worktree,
            ),
            (
                "a_changed_state_directory_survives_every_prune",
                a_changed_state_directory_survives_every_prune,
            ),
            (
                "a_changed_gitdir_directory_without_put_aside_files_skips_prune",
                a_changed_gitdir_directory_without_put_aside_files_skips_prune,
            ),
            (
                "the_other_rebase_state_files_are_read_under_the_same_limits",
                the_other_rebase_state_files_are_read_under_the_same_limits,
            ),
            (
                "an_incomplete_rebase_state_directory_keeps_an_attached_worktree",
                an_incomplete_rebase_state_directory_keeps_an_attached_worktree,
            ),
            (
                "run_setup_keeps_the_put_aside_edits_of_a_hand_deleted_worktree",
                run_setup_keeps_the_put_aside_edits_of_a_hand_deleted_worktree,
            ),
            (
                "run_setup_keeps_the_entry_of_edits_it_cannot_save",
                run_setup_keeps_the_entry_of_edits_it_cannot_save,
            ),
            (
                "a_kept_worktree_saves_the_edits_of_a_merge_and_of_a_rebase",
                a_kept_worktree_saves_the_edits_of_a_merge_and_of_a_rebase,
            ),
            (
                "a_worktree_shared_by_two_runs_saves_its_put_aside_edits",
                a_worktree_shared_by_two_runs_saves_its_put_aside_edits,
            ),
        ]);
    });
}
