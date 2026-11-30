//! Git checkout and bare remote shared by the landing scenarios.

use orbit_common::test_env;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

use super::host::{DeliveryHost, action_ok};
use super::validation::nextest_failures;
use super::{BASE, BRANCH, PR_NUMBER, RUN_ID, TASK_ID};
use crate::git_fixture;

/// A checkout on [`BRANCH`] one commit ahead of [`BASE`], both pushed to a bare remote that the
/// substitute forge reads and merges into.
pub(super) struct Fixture {
    pub(super) _root: TempDir,
    pub(super) repo: PathBuf,
    pub(super) forge: PathBuf,
    pub(super) base_sha: String,
    pub(super) candidate: String,
}

impl Fixture {
    /// A fresh repository and forge, made the active forge for `gh`.
    pub(super) fn new(sandbox: &Path) -> Self {
        thread_local! {
            static TEMPLATE: std::cell::RefCell<Option<Fixture>> =
                const { std::cell::RefCell::new(None) };
        }
        TEMPLATE.with(|slot| {
            let mut template = slot.borrow_mut();
            let seed = template.get_or_insert_with(|| Self::fresh(sandbox));
            seed.copy_to(sandbox)
        })
    }

    fn fresh(sandbox: &Path) -> Self {
        let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
        let forge = root.path().join("forge");
        let remote = forge.join("remote.git");
        let repo = root.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(root.path(), &["init", "--bare", path_str(&remote)]);
        git_fixture::init(&repo);
        let run_git = |args: &[&str]| git(&repo, args);
        run_git(&["remote", "add", "origin", path_str(&remote)]);
        run_git(&["checkout", "-b", BASE]);
        run_git(&["config", "user.name", "Orbit Test"]);
        run_git(&["config", "user.email", "orbit-test@example.invalid"]);
        fs::write(repo.join("README.md"), "base\n").unwrap();
        run_git(&["add", "README.md"]);
        run_git(&["commit", "-m", "base"]);
        run_git(&["push", "-u", "origin", BASE]);
        run_git(&["checkout", "-b", BRANCH]);
        let repo = repo.canonicalize().unwrap();
        let base_sha = run_git(&["rev-parse", BASE]);
        let fixture = Self {
            _root: root,
            repo,
            forge,
            base_sha,
            candidate: String::new(),
        };
        let candidate = fixture.commit("src/feature.txt", "reviewed change\n");
        fs::write(sandbox.join("active-forge"), path_str(&fixture.forge)).unwrap();
        fixture.script_checks(&["success"]);
        Self {
            candidate,
            ..fixture
        }
    }

    /// [`Fixture::new`] whose base carries a `Makefile` with a red `ci-lint` target, and whose
    /// candidate is rebased onto it.
    pub(super) fn with_red_lint(sandbox: &Path, runs: &Path) -> Self {
        let mut fixture = Self::new(sandbox);
        fixture.commit_on_base(
            "Makefile",
            &format!(
                "ci-lint:\n\t@echo ran >> '{}'\n\t@printf 'error: lint is red\\n  --> README.md:1:1\\n' >&2; exit 2\n",
                runs.display()
            ),
        );
        fixture.rebase_candidate();
        fixture
    }

    /// [`Fixture::new`] whose base fails [`RED_TESTS`] with nextest's `FAIL` line for each of
    /// `base_tests` (and libtest's echo of the first), with the candidate rebased onto it.
    pub(super) fn with_red_tests(
        sandbox: &Path,
        base_tests: &[&str],
        candidate_tests: Option<&[&str]>,
    ) -> Self {
        let mut fixture = Self::new(sandbox);
        let mut base_output = base_tests
            .first()
            .map(|test| format!("test {test} ... FAILED\n"))
            .unwrap_or_default();
        base_output.push_str(&nextest_failures(base_tests));
        fixture.commit_files_on_base(&[
            ("failing.txt", &base_output),
            ("Makefile", "ci-test:\n\t@cat failing.txt\n\t@exit 100\n"),
        ]);
        fixture.rebase_candidate();
        if let Some(tests) = candidate_tests {
            fixture.candidate = fixture.commit("failing.txt", &nextest_failures(tests));
        }
        fixture
    }

    pub(super) fn git(&self, args: &[&str]) -> String {
        git(&self.repo, args)
    }

    /// Run git against the forge's bare remote.
    pub(super) fn remote_git(&self, args: &[&str]) -> String {
        let git_dir = path_str(&self.forge.join("remote.git")).to_string();
        let mut full = vec!["--git-dir", git_dir.as_str()];
        full.extend_from_slice(args);
        self.git(&full)
    }

    pub(super) fn remote_parse(&self, rev: &str) -> String {
        self.remote_git(&["rev-parse", rev])
    }

    pub(super) fn write_forge(&self, name: &str, contents: impl AsRef<[u8]>) {
        fs::write(self.forge.join(name), contents).unwrap();
    }

    pub(super) fn write_repo(&self, rel: &str, contents: impl AsRef<[u8]>) {
        fs::write(self.repo.join(rel), contents).unwrap();
    }

    pub(super) fn script_lines(&self, name: &str, lines: &[&str]) {
        fs::write(self.forge.join(name), format!("{}\n", lines.join("\n"))).unwrap();
    }

    /// Copy only pristine preparation, before any action or scripted response mutates it.
    pub(super) fn copy_to(&self, sandbox: &Path) -> Self {
        let root = tempfile::tempdir_in(test_env::canonical_temp_dir()).unwrap();
        git_fixture::copy_template(self._root.path(), root.path());
        let repo = root.path().join("repo").canonicalize().unwrap();
        let forge = root.path().join("forge");
        fs::write(sandbox.join("active-forge"), path_str(&forge)).unwrap();
        Self {
            _root: root,
            repo,
            forge,
            base_sha: self.base_sha.clone(),
            candidate: self.candidate.clone(),
        }
    }

    /// Commit `file` on the base and push it, leaving the candidate checked out.
    pub(super) fn commit_on_base(&self, file: &str, contents: &str) {
        self.commit_files_on_base(&[(file, contents)]);
    }

    /// Seed one final base tree when the fixture observes no intermediate write. Separate base
    /// advances still use `commit_on_base` at each observation.
    pub(super) fn commit_files_on_base(&self, files: &[(&str, &str)]) {
        self.git(&["checkout", BASE]);
        for (file, contents) in files {
            let path = self.repo.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
        let mut add = vec!["add", "--"];
        add.extend(files.iter().map(|(file, _)| *file));
        self.git(&add);
        let names = files
            .iter()
            .map(|(file, _)| *file)
            .collect::<Vec<_>>()
            .join(", ");
        self.git(&["commit", "-m", &format!("base writes {names}")]);
        self.git(&["push", "origin", BASE]);
        self.git(&["checkout", BRANCH]);
    }

    /// Check states the forge reports, one per status read; the last repeats.
    pub(super) fn script_checks(&self, states: &[&str]) {
        self.script_lines("checks", states);
    }

    /// Answers to successive merge requests (see `merge-outcomes` in the substitute forge);
    /// requests past the script merge normally.
    pub(super) fn script_merges(&self, outcomes: &[&str]) {
        self.script_lines("merge-outcomes", outcomes);
    }

    /// Answers to successive creates; the final outcome repeats.
    pub(super) fn script_creates(&self, outcomes: &[&str]) {
        self.script_lines("create-outcomes", outcomes);
    }

    /// Answers to successive PR views; the final outcome repeats.
    pub(super) fn script_pr_views(&self, outcomes: &[&str]) {
        fs::write(
            self.forge.join("pr-view-outcomes"),
            format!("{}\n", outcomes.join("\n")),
        )
        .unwrap();
        fs::write(self.forge.join("pr-view-reads"), "0\n").unwrap();
    }

    /// Fail the next `reads` status reads with `stderr`, each before it is counted.
    pub(super) fn script_status_failures(&self, reads: u32, stderr: &str) {
        self.write_forge("status-faults", format!("{reads}\n"));
        self.write_forge("status-fault-stderr", stderr);
    }

    pub(super) fn script_pr_close_failure(&self, diagnostic: &str) {
        fs::write(self.forge.join("pr-close-failure"), diagnostic).unwrap();
    }

    pub(super) fn pr_view_reads(&self) -> usize {
        self.forge_state("pr-view-reads")
            .map(|value| value.parse().unwrap())
            .unwrap_or(0)
    }

    /// Answers to successive required-checks reads; the last repeats
    /// (`empty`, `truncated`, `fail`, `tls`, `success`, `pending`, `foreign_head` (a moved PR) or
    /// `stale_rollup` (an old rollup commit under the unchanged PR head)).
    pub(super) fn script_required_check_outcomes(&self, outcomes: &[&str]) {
        self.script_lines("required-checks-outcomes", outcomes);
        fs::write(self.forge.join("required-checks-reads"), "0\n").unwrap();
    }

    pub(super) fn required_check_reads(&self) -> usize {
        self.forge_state("required-checks-reads")
            .map(|value| value.parse().unwrap())
            .unwrap_or(0)
    }

    /// Script PR metadata independently of the real remote PR head ref.
    pub(super) fn script_heads(&self, heads: &[&str], remote_head: Option<&str>) {
        self.script_lines("heads", heads);
        self.write_forge(
            "heads-start",
            self.forge_state("reads").unwrap_or_else(|| "0".into()),
        );
        match remote_head {
            Some(head) => self.remote_git(&["update-ref", "refs/pull/42/head", head]),
            None => self.remote_git(&["update-ref", "-d", "refs/pull/42/head"]),
        };
    }

    /// Replace the opened head through the production lease-push boundary and hand its checkpoints
    /// to completion as the shipped pipeline does.
    pub(super) fn republished_completion_input(&self, host: &DeliveryHost) -> Value {
        self.git(&["commit", "--amend", "-m", "republished candidate"]);
        let pushed = action_ok(
            host,
            "git_push",
            &json!({
                "workspace_path": self.repo,
                "job_run_id": RUN_ID,
                "completed_task_ids": [TASK_ID],
                "branch": BRANCH,
                "rewrite_performed": true,
                "rewrite_head_before": self.candidate,
                "expected_remote_sha": self.candidate,
            }),
        );
        assert_eq!(pushed["decision"], "performed_force_with_lease");
        assert_eq!(pushed["remote_sha_before"], self.candidate);
        let mut input = self.complete_input();
        input["published_head_sha"] = pushed["local_sha"].clone();
        input["reviewed_head_sha"] = pushed["local_sha"].clone();
        input["previous_published_head_sha"] = pushed["remote_sha_before"].clone();
        input["max_wait_seconds"] = json!(60);
        input
    }

    /// Commit `file` on the checkout and push it, returning the new head.
    pub(super) fn commit(&self, file: &str, contents: &str) -> String {
        self.commit_file(file, contents, &format!("write {file}"));
        self.git(&["push", "-u", "origin", BRANCH]);
        self.head()
    }

    /// Land unrelated work on the base, leaving the candidate behind it.
    pub(super) fn advance_base(&self) {
        self.git(&["checkout", BASE]);
        fs::write(self.repo.join("base.txt"), "advanced\n").unwrap();
        self.git(&["add", "base.txt"]);
        self.git(&["commit", "-m", "advance base"]);
        self.git(&["push", "origin", BASE]);
        self.git(&["checkout", BRANCH]);
    }

    /// Land unrelated work on the base, then rebase and republish the candidate onto it.
    pub(super) fn advance_base_and_rebase(&self) {
        self.advance_base();
        self.git(&["rebase", BASE]);
        self.git(&["push", "--force", "origin", BRANCH]);
    }

    pub(super) fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    pub(super) fn remote_parent(&self, commit: &str) -> String {
        self.remote_parse(&format!("{commit}^"))
    }

    pub(super) fn local_tip(&self, branch: &str) -> String {
        self.git(&["rev-parse", branch])
    }

    /// [ORB-14905] The commit a held candidate's durable ref names on the remote, after checking
    /// the handoff says it carried it there.
    pub(super) fn durable_candidate(&self, handoff: &Value) -> String {
        assert_eq!(handoff["carry"], "durable", "{handoff}");
        let reference = handoff["durable_ref"].as_str().unwrap();
        assert_eq!(
            reference,
            format!("refs/orbit/candidates/{TASK_ID}/{RUN_ID}")
        );
        self.remote_parse(reference)
    }

    pub(super) fn remote_tip(&self, branch: &str) -> String {
        self.remote_parse(&format!("refs/heads/{branch}"))
    }

    pub(super) fn push_input(&self) -> Value {
        json!({"workspace_path": self.repo, "branch": BRANCH})
    }

    pub(super) fn bare_repo_at(&self, bare: &Path) {
        self.git(&["init", "--bare", path_str(bare)]);
    }

    pub(super) fn bare_repo(&self, name: &str) -> PathBuf {
        let bare = self.forge.join(name);
        self.bare_repo_at(&bare);
        bare
    }

    /// The validation step as the owner pipeline hands it the synchronized candidate.
    pub(super) fn validate_input(&self) -> Value {
        json!({
            "workspace_path": self.repo,
            "job_run_id": RUN_ID,
            "completed_task_ids": [TASK_ID],
            "base_sha": self.base_sha,
        })
    }

    pub(super) fn claim_input(&self) -> Value {
        json!({"workspace_path": self.repo, "base_sync": "local", "base_sha": self.base_sha})
    }

    pub(super) fn open_input(&self, reviewed_head: &str, reviewed_base: &str) -> Value {
        json!({
            "workspace_path": self.repo,
            "job_run_id": RUN_ID,
            "completed_task_ids": [TASK_ID],
            "head": BRANCH,
            "base": BASE,
            "base_ref": BASE,
            "base_sha": self.base_sha,
            "base_sync": "local",
            "reviewed_head_sha": reviewed_head,
            "reviewed_base_sha": reviewed_base,
        })
    }

    /// The completion step as a `--complete` pipeline hands it the run's published and reviewed
    /// candidate.
    pub(super) fn complete_input(&self) -> Value {
        json!({
            "workspace_path": self.repo,
            "job_run_id": RUN_ID,
            "completed_task_ids": [TASK_ID],
            "completion": "done",
            "pr_number": PR_NUMBER,
            "head": BRANCH,
            "base": BASE,
            "base_sync": "local",
            "published_head_sha": self.candidate,
            "reviewed_head_sha": self.candidate,
            "max_wait_seconds": 30,
            "poll_interval_seconds": 5,
        })
    }

    /// The same completion for an ungated run: the published head is still pinned, but no before-PR
    /// review settled it.
    pub(super) fn complete_ungated_input(&self) -> Value {
        let mut input = self.complete_input();
        input.as_object_mut().unwrap().remove("reviewed_head_sha");
        input
    }

    pub(super) fn forge_state(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.forge.join(name))
            .ok()
            .map(|value| value.trim().to_string())
    }

    pub(super) fn forge_lines(&self, name: &str) -> Vec<String> {
        self.forge_state(name)
            .map(|value| value.lines().map(ToOwned::to_owned).collect())
            .unwrap_or_default()
    }

    pub(super) fn forge_calls(&self) -> Vec<String> {
        self.forge_lines("calls")
    }

    pub(super) fn merge_requests(&self) -> Vec<String> {
        self.forge_lines("merge-requests")
    }

    pub(super) fn status_reads(&self) -> usize {
        let count = |name| {
            self.forge_state(name)
                .map(|value| value.parse().unwrap())
                .unwrap_or(0)
        };
        // `reads` counts open `pr view`s. `merged-reads` counts each merged
        // `pr view` on its own, so a second reconciliation read is visible.
        count("reads") + count("merged-reads")
    }

    fn commit_file(&self, file: &str, contents: &str, message: &str) {
        let path = self.repo.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
        self.git(&["add", file]);
        self.git(&["commit", "-m", message]);
    }

    pub(super) fn rebase_candidate(&mut self) {
        self.git(&["rebase", BASE]);
        self.git(&["push", "--force", "origin", BRANCH]);
        self.base_sha = self.git(&["rev-parse", BASE]);
        self.candidate = self.head();
    }
}

pub(super) fn commit_local(fx: &Fixture, file: &str, contents: &str) -> String {
    fx.commit_file(file, contents, &format!("review repair {file}"));
    fx.head()
}

pub(super) fn open_pr_files(fx: &Fixture) {
    fx.write_forge("pr-head", format!("{BRANCH}\n"));
    fx.write_forge("pr-base", format!("{BASE}\n"));
}

pub(super) fn advance_remote_branch(fx: &Fixture, branch: &str) -> String {
    let parent = fx.remote_parse(&format!("refs/heads/{branch}"));
    let tree = fx.remote_parse(&format!("{parent}^{{tree}}"));
    let next = commit_tree(fx, &tree, &[&parent], "unreviewed move");
    let name = format!("refs/heads/{branch}");
    fx.remote_git(&["update-ref", &name, &next, &parent]);
    next
}

/// Land `head` on the remote base the way the forge does, and remember `head` as the merged pull
/// request's head oid.
pub(super) fn merge_remote_head(fx: &Fixture, head: &str, method: &str) {
    let base_ref = format!("refs/heads/{BASE}");
    let parent = fx.remote_parse(&base_ref);
    let tree = fx.remote_parse(&format!("{head}^{{tree}}"));
    let parents: Vec<&str> = if method == "merge" {
        vec![&parent, head]
    } else {
        vec![&parent]
    };
    let landed = commit_tree(fx, &tree, &parents, "Land pull request #42");
    fx.remote_git(&["update-ref", &base_ref, &landed, &parent]);
    open_pr_files(fx);
    fx.write_forge("merged", format!("{landed}\n"));
    fx.write_forge("merged-head", format!("{head}\n"));
}

pub(super) fn delete_remote_branch(fx: &Fixture, branch: &str) {
    fx.remote_git(&["update-ref", "-d", &format!("refs/heads/{branch}")]);
}

fn commit_tree(fx: &Fixture, tree: &str, parents: &[&str], message: &str) -> String {
    let git_dir = path_str(&fx.forge.join("remote.git")).to_string();
    let mut args = vec![
        "-c",
        "user.name=Forge",
        "-c",
        "user.email=forge@example.invalid",
        "--git-dir",
        &git_dir,
        "commit-tree",
        tree,
    ];
    for parent in parents {
        args.extend(["-p", parent]);
    }
    args.extend(["-m", message]);
    fx.git(&args)
}

pub(super) fn remote_ref(fx: &Fixture, reference: &str) -> Option<String> {
    let output = crate::git_test_support::command()
        .args([
            "--git-dir",
            "remote.git",
            "rev-parse",
            "--verify",
            "--quiet",
            reference,
        ])
        .current_dir(&fx.forge)
        .output()
        .unwrap();
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!sha.is_empty()).then_some(sha)
}

pub(super) fn git(current_dir: &Path, args: &[&str]) -> String {
    git_fixture::run(current_dir, args)
}

pub(super) fn path_str(path: &Path) -> &str {
    path.to_str().unwrap()
}
