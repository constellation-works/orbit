//! A rebase started with `--autostash` keeps the edits it put aside only in a
//! file under its state directory, so collecting the worktree must save them
//! first or keep it.

use super::dirty_rescue::{expire_unreachable_objects, git_ok};
use super::*;

const RUN_ID: &str = "jrun-autostash-gc";

const TASK_ID: &str = "T-AUTOSTASH-GC";

/// A settled task's checkout stopped on a conflict, with one tracked file
/// whose staged and unstaged edits Git put aside before the rebase.
struct StoppedRebase {
    fixture: Fixture,
    host: LifecycleHost,
    checkout: Checkout,
    autostash: PathBuf,
}

impl StoppedRebase {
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
        assert!(!git_ok(
            path,
            &["rebase", backend, "--autostash", "agent-main"]
        ));
        assert_eq!(
            fs::read_to_string(path.join("notes.txt")).unwrap(),
            "committed\n"
        );
        let admin = PathBuf::from(git(path, &["rev-parse", "--absolute-git-dir"]));
        let state = if backend == "--merge" {
            "rebase-merge"
        } else {
            "rebase-apply"
        };
        let autostash = admin.join(state).join("autostash");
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
        let run = job_run(RUN_ID, JobRunState::Failed, setup_input(&[TASK_ID], RUN_ID));
        orbit_engine::collect_worktrees(
            &self.fixture.repo,
            std::slice::from_ref(&run),
            &self.host,
            &orbit_engine::WorktreeGcOptions {
                delete,
                rescue_dirty: true,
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

fn the_edits_put_aside_outlive_the_collected_worktree() {
    for backend in ["--merge", "--apply"] {
        let stopped = StoppedRebase::new(backend);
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

fn an_autostash_that_cannot_be_proven_saved_keeps_the_worktree() {
    for backend in ["--merge", "--apply"] {
        let stopped = StoppedRebase::new(backend);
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
        let stopped = StoppedRebase::new(backend);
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
    let stopped = StoppedRebase::new("--merge");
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

#[test]
fn autostash_gc_contracts() {
    isolated_in(module_path!(), "autostash_gc_contracts", || {
        crate::git_fixture::run_scenarios(&[
            (
                "the_edits_put_aside_outlive_the_collected_worktree",
                the_edits_put_aside_outlive_the_collected_worktree,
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
        ]);
    });
}
