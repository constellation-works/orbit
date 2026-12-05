//! Already-landed scope for a baseline repair whose candidate is absorbed.
//!
//! ORB-32144: the repair is filed with no selectors, resumption finds the
//! candidate already on the base, and the commit step must anchor that
//! candidate's paths before the covering-scope check.

use chrono::Utc;
use orbit_types::task::ExecutionLocation;
use orbit_types::task::{Task, TaskHistoryEntry};
use orbit_types::tool::WorkerInvocation;
use orbit_types::workflow::PipelineState;
use orbit_types::workflow::handoff::already_landed_scope;
use serde_json::{Value, json};
use std::path::Path;

use super::{
    RUN_ID, TASK_ID, VerifierHost, evidence_artifacts, git_head, git_output, init_git_repo,
};

const COVERING_TASK: &str = "T2";

const GONE_PATH: &str = "gone.txt";

const REPAIR_PATH: &str = "repair.txt";

const REPAIR_BODY: &str = "landed repair\n";

struct RepairRepo {
    temp: tempfile::TempDir,
    head: String,
    covering: String,
    candidate: String,
}

impl RepairRepo {
    fn path(&self) -> &Path {
        self.temp.path()
    }
}

/// Candidate changes only `repair.txt`. The marked covering commit changes
/// that file and `extra.txt`, then an unrelated commit advances HEAD.
fn repair_repo() -> RepairRepo {
    let temp = tempfile::tempdir().expect("create tempdir");
    let repo = temp.path();
    init_git_repo(repo);
    let branch = git_output(repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    git_output(repo, &["checkout", "-q", "-b", "candidate"]);
    commit_file(repo, REPAIR_PATH, REPAIR_BODY, "candidate repair");
    let candidate = git_head(repo);
    git_output(repo, &["checkout", "-q", &branch]);
    std::fs::write(repo.join(REPAIR_PATH), REPAIR_BODY).unwrap();
    std::fs::write(repo.join("extra.txt"), "covering only\n").unwrap();
    git_output(repo, &["add", "--", REPAIR_PATH, "extra.txt"]);
    git_output(
        repo,
        &[
            "commit",
            "-q",
            "-m",
            &format!("land the repair [{COVERING_TASK}]"),
        ],
    );
    let covering = git_head(repo);
    commit_file(repo, "notes.txt", "later\n", "unrelated follow-up");
    let head = git_head(repo);
    RepairRepo {
        temp,
        head,
        covering,
        candidate,
    }
}

fn commit_file(repo: &Path, path: &str, body: &str, message: &str) {
    std::fs::write(repo.join(path), body).unwrap();
    git_output(repo, &["add", "--", path]);
    git_output(repo, &["commit", "-q", "-m", message]);
}

fn empty_task() -> Task {
    let mut task = super::fixture_task();
    task.context_files.clear();
    task
}

fn remember_resume(host: &VerifierHost, head: &str, source_sha: &str, reason_code: &str) {
    let mut state = PipelineState::new(RUN_ID.to_string(), "job".to_string(), json!({}));
    state.record_pipeline_output(
        "resume_candidate",
        json!({
            "phase": "candidate_resume",
            "outcome": "fresh",
            "reason_code": reason_code,
            "source_sha": source_sha,
            "base_sha": head,
        }),
    );
    *host.state.lock().unwrap() = Some(state);
}

fn attach(host: &VerifierHost, repo: &Path, task: &Task, head: &str, covering: &str) {
    let mut report = super::evidence_fixture::verifier_already_landed_report(head);
    report["covering_commit"] = json!(covering);
    report["covering_task_id"] = json!(COVERING_TASK);
    report["scope"] = already_landed_scope(task, &[]);
    host.set_artifacts(
        TASK_ID,
        evidence_artifacts("already-landed.json", report, head, "make test"),
    );
    let _ = repo;
}

fn context_files(host: &VerifierHost) -> Vec<String> {
    host.tasks
        .lock()
        .unwrap()
        .get(TASK_ID)
        .expect("fixture task")
        .context_files
        .clone()
}

fn history_len(host: &VerifierHost) -> usize {
    host.history.lock().unwrap().len()
}

fn bind_claim(host: &mut VerifierHost) {
    host.worker = Some(WorkerInvocation {
        owner_machine_id: "owner".into(),
        owner_workspace_id: "ws_owner".into(),
        owner_destination: "owner/ws_owner".into(),
        task_id: TASK_ID.into(),
        claim_id: "claim-verifier".into(),
        execution: ExecutionLocation {
            machine_id: "follower".into(),
            machine_name: None,
        },
        bound_run_id: RUN_ID.into(),
    });
}

fn run(host: &VerifierHost, repo: &Path, head: &str) -> Result<Value, orbit_common::OrbitError> {
    super::action(host, &super::commit_input(repo, head))
}

fn expect_refused(result: Result<Value, orbit_common::OrbitError>, expected: &str) {
    let message = result
        .expect_err("already-landed must stay refused")
        .to_string();
    assert!(
        message.contains(expected),
        "expected `{expected}`, got: {message}"
    );
}

pub(super) fn absorbed_empty_scope_repair_lands_and_records_its_file() {
    let repair = repair_repo();
    let task = empty_task();
    let mut host = VerifierHost::new(repair.path(), task.clone());
    remember_resume(&host, &repair.head, &repair.candidate, "already_on_base");
    attach(&host, repair.path(), &task, &repair.head, &repair.covering);

    bind_claim(&mut host);
    let claimed =
        run(&host, repair.path(), &repair.head).expect("claim leaf verifies absorbed repair");
    assert_eq!(claimed["decision"], "verified_already_landed");
    assert_eq!(claimed["committed"], false);
    assert!(
        context_files(&host).is_empty(),
        "a claim leaf persists no selectors, got {:?}",
        context_files(&host)
    );

    host.worker = None;
    let owner = run(&host, repair.path(), &repair.head).expect("owner records the candidate file");
    assert_eq!(owner["decision"], "verified_already_landed");
    assert_eq!(owner["committed"], false);
    assert_eq!(
        context_files(&host),
        vec![format!("file:{REPAIR_PATH}")],
        "anchors come from the candidate, not the covering commit's extra file"
    );
    assert_eq!(
        history_len(&host),
        1,
        "the candidate paths are recorded once"
    );

    let recheck = run(&host, repair.path(), &repair.head).expect("recheck after widening");
    assert_eq!(recheck["decision"], "verified_already_landed");
    assert_eq!(context_files(&host), vec![format!("file:{REPAIR_PATH}")]);
    assert_eq!(history_len(&host), 1, "a recheck does not widen again");
}

pub(super) fn absorbed_candidate_with_rejected_validation_leaves_scope_unchanged() {
    let repair = repair_repo();
    let task = empty_task();
    let host = VerifierHost::new(repair.path(), task.clone());
    remember_resume(&host, &repair.head, &repair.candidate, "already_on_base");
    attach(&host, repair.path(), &task, &repair.head, &repair.covering);

    let mut report = super::evidence_fixture::verifier_already_landed_report(&repair.head);
    report["covering_commit"] = json!(repair.covering);
    report["covering_task_id"] = json!(COVERING_TASK);
    report["scope"] = already_landed_scope(&task, &[]);
    host.set_artifacts(
        TASK_ID,
        vec![super::artifact("already-landed.json", report)],
    );
    let message = run(&host, repair.path(), &repair.head)
        .expect_err("a missing validation log must refuse the candidate")
        .to_string();
    assert!(
        !message.contains("covering scope"),
        "scope verification passes before validation is rejected: {message}"
    );
    assert!(
        context_files(&host).is_empty(),
        "a rejected candidate persists no selectors, got {:?}",
        context_files(&host)
    );
    assert_eq!(
        history_len(&host),
        0,
        "a rejected candidate adds no history"
    );
}

pub(super) fn declared_matching_scope_is_not_widened_again() {
    let repair = repair_repo();
    let mut task = empty_task();
    task.context_files = vec![format!("file:{REPAIR_PATH}")];
    let host = VerifierHost::new(repair.path(), task.clone());
    remember_resume(&host, &repair.head, &repair.candidate, "already_on_base");
    attach(&host, repair.path(), &task, &repair.head, &repair.covering);
    let result = run(&host, repair.path(), &repair.head).expect("declared scope still verifies");
    assert_eq!(result["decision"], "verified_already_landed");
    assert_eq!(context_files(&host), vec![format!("file:{REPAIR_PATH}")]);
    assert!(
        host.history.lock().unwrap().is_empty(),
        "a declaration that already names the file is not widened again"
    );
}

pub(super) fn empty_scope_without_own_candidate_stays_refused() {
    let repair = repair_repo();
    let task = empty_task();
    let host = VerifierHost::new(repair.path(), task.clone());
    attach(&host, repair.path(), &task, &repair.head, &repair.covering);
    expect_refused(
        run(&host, repair.path(), &repair.head),
        "covering scope is empty or changed since landing",
    );
    assert!(context_files(&host).is_empty());
}

pub(super) fn non_ancestor_covering_stays_refused() {
    let repair = repair_repo();
    let repo = repair.path();
    let branch = git_output(repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    git_output(repo, &["checkout", "-q", "-b", "side", &repair.candidate]);
    git_output(
        repo,
        &[
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            &format!("side marker [{COVERING_TASK}]"),
        ],
    );
    let side = git_head(repo);
    git_output(repo, &["checkout", "-q", &branch]);
    let task = empty_task();
    let host = VerifierHost::new(repo, task.clone());
    remember_resume(&host, &repair.head, &repair.candidate, "already_on_base");
    attach(&host, repo, &task, &repair.head, &side);
    expect_refused(run(&host, repo, &repair.head), "not a verified ancestor");
    assert!(
        context_files(&host).is_empty(),
        "ancestry fails before any widening"
    );
}

pub(super) fn unmarked_covering_stays_refused() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let repo = temp.path();
    init_git_repo(repo);
    let branch = git_output(repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    git_output(repo, &["checkout", "-q", "-b", "candidate"]);
    commit_file(repo, REPAIR_PATH, REPAIR_BODY, "candidate repair");
    let candidate = git_head(repo);
    git_output(repo, &["checkout", "-q", &branch]);
    commit_file(repo, REPAIR_PATH, REPAIR_BODY, "unmarked land");
    let unmarked = git_head(repo);
    commit_file(repo, "notes.txt", "later\n", "unrelated follow-up");
    let head = git_head(repo);
    let task = empty_task();
    let host = VerifierHost::new(repo, task.clone());
    remember_resume(&host, &head, &candidate, "already_on_base");
    attach(&host, repo, &task, &head, &unmarked);
    expect_refused(run(&host, repo, &head), "no matching task delivery marker");
    assert!(
        context_files(&host).is_empty(),
        "a missing marker fails before any widening"
    );
}

pub(super) fn anchored_path_edited_after_landing_stays_refused() {
    let repair = repair_repo();
    let repo = repair.path();
    commit_file(
        repo,
        REPAIR_PATH,
        "edited after landing\n",
        "edit repair after landing",
    );
    let head = git_head(repo);
    let task = empty_task();
    let host = VerifierHost::new(repo, task.clone());
    remember_resume(&host, &head, &repair.candidate, "already_on_base");
    attach(&host, repo, &task, &head, &repair.covering);
    for _ in 0..2 {
        expect_refused(run(&host, repo, &head), "the file changed after landing");
        assert!(
            context_files(&host).is_empty(),
            "a covering-scope refusal persists no selectors, got {:?}",
            context_files(&host)
        );
        assert_eq!(history_len(&host), 0, "a refusal adds no widening history");
    }
}

pub(super) fn differing_candidate_content_is_not_absorbed() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let repo = temp.path();
    init_git_repo(repo);
    let branch = git_output(repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    git_output(repo, &["checkout", "-q", "-b", "candidate"]);
    commit_file(repo, REPAIR_PATH, "from candidate\n", "candidate repair");
    let candidate = git_head(repo);
    git_output(repo, &["checkout", "-q", &branch]);
    commit_file(
        repo,
        REPAIR_PATH,
        "from covering\n",
        &format!("land a different repair [{COVERING_TASK}]"),
    );
    let head = git_head(repo);
    let task = empty_task();
    let host = VerifierHost::new(repo, task.clone());
    remember_resume(&host, &head, &candidate, "already_on_base");
    attach(&host, repo, &task, &head, &head);
    expect_refused(
        run(&host, repo, &head),
        "covering scope is empty or changed since landing",
    );
    assert!(context_files(&host).is_empty());
}

pub(super) fn irregular_candidate_paths_stay_refused() {
    #[cfg(unix)]
    refuse_symlink_candidate();
    refuse_gitlink_candidate();
}

#[cfg(unix)]
fn refuse_symlink_candidate() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let repo = temp.path();
    init_git_repo(repo);
    let branch = git_output(repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    git_output(repo, &["checkout", "-q", "-b", "candidate"]);
    std::os::unix::fs::symlink("target", repo.join("link.txt")).unwrap();
    git_output(repo, &["add", "--", "link.txt"]);
    git_output(repo, &["commit", "-q", "-m", "candidate symlink"]);
    let candidate = git_head(repo);
    git_output(repo, &["checkout", "-q", &branch]);
    std::os::unix::fs::symlink("target", repo.join("link.txt")).unwrap();
    git_output(repo, &["add", "--", "link.txt"]);
    git_output(
        repo,
        &[
            "commit",
            "-q",
            "-m",
            &format!("land symlink [{COVERING_TASK}]"),
        ],
    );
    let head = git_head(repo);
    let task = empty_task();
    let host = VerifierHost::new(repo, task.clone());
    remember_resume(&host, &head, &candidate, "already_on_base");
    attach(&host, repo, &task, &head, &head);
    expect_refused(
        run(&host, repo, &head),
        "candidate symlinks and gitlinks are refused",
    );
    assert!(context_files(&host).is_empty());
}

fn refuse_gitlink_candidate() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let repo = temp.path();
    init_git_repo(repo);
    let branch = git_output(repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let target = git_head(repo);
    git_output(repo, &["checkout", "-q", "-b", "candidate"]);
    git_output(
        repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{target},nested"),
        ],
    );
    git_output(repo, &["commit", "-q", "-m", "candidate gitlink"]);
    let candidate = git_head(repo);
    git_output(repo, &["checkout", "-q", &branch]);
    git_output(
        repo,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{target},nested"),
        ],
    );
    git_output(
        repo,
        &[
            "commit",
            "-q",
            "-m",
            &format!("land gitlink [{COVERING_TASK}]"),
        ],
    );
    let head = git_head(repo);
    let task = empty_task();
    let host = VerifierHost::new(repo, task.clone());
    remember_resume(&host, &head, &candidate, "already_on_base");
    attach(&host, repo, &task, &head, &head);
    expect_refused(
        run(&host, repo, &head),
        "candidate symlinks and gitlinks are refused",
    );
    assert!(context_files(&host).is_empty());
}

pub(super) fn stale_resume_is_not_absorbed() {
    let repair = repair_repo();
    let cases = [
        (
            "candidate_missing",
            repair.head.as_str(),
            repair.candidate.as_str(),
            false,
        ),
        (
            "already_on_base",
            repair.covering.as_str(),
            repair.candidate.as_str(),
            false,
        ),
        (
            "already_on_base",
            repair.head.as_str(),
            "not-a-full-object-id",
            false,
        ),
    ];
    for (reason_code, base_sha, source_sha, _) in cases {
        let task = empty_task();
        let host = VerifierHost::new(repair.path(), task.clone());
        remember_resume(&host, base_sha, source_sha, reason_code);
        attach(&host, repair.path(), &task, &repair.head, &repair.covering);
        expect_refused(
            run(&host, repair.path(), &repair.head),
            "covering scope is empty or changed since landing",
        );
        assert!(
            context_files(&host).is_empty(),
            "{reason_code} must not widen"
        );
    }

    let task = empty_task();
    let host = VerifierHost::new(repair.path(), task.clone());
    host.history.lock().unwrap().push((
        TASK_ID.to_string(),
        TaskHistoryEntry::new(Utc::now(), "system", "candidate_resume")
            .with_note(Some(format!("fresh: source_sha={}", repair.candidate))),
    ));
    attach(&host, repair.path(), &task, &repair.head, &repair.covering);
    expect_refused(
        run(&host, repair.path(), &repair.head),
        "covering scope is empty or changed since landing",
    );
    assert!(context_files(&host).is_empty());
}

pub(super) fn mixed_declared_scope_is_not_extended() {
    let repair = repair_repo();
    let mut task = empty_task();
    task.context_files = vec!["file:README.md".to_string()];
    let host = VerifierHost::new(repair.path(), task.clone());
    remember_resume(&host, &repair.head, &repair.candidate, "already_on_base");
    attach(&host, repair.path(), &task, &repair.head, &repair.covering);
    expect_refused(
        run(&host, repair.path(), &repair.head),
        "covering commit did not change the task's declared scope",
    );
    assert_eq!(context_files(&host), vec!["file:README.md".to_string()]);
}

/// `gone.txt` is tracked on the base. The candidate deletes it; the marked
/// covering commit deletes it too (plus an unrelated `extra.txt`), then an
/// unrelated commit advances HEAD.
fn deletion_repo() -> RepairRepo {
    let temp = tempfile::tempdir().expect("create tempdir");
    let repo = temp.path();
    init_git_repo(repo);
    commit_file(repo, GONE_PATH, "to delete\n", "add the doomed file");
    let branch = git_output(repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    git_output(repo, &["checkout", "-q", "-b", "candidate"]);
    git_output(repo, &["rm", "-q", "--", GONE_PATH]);
    git_output(repo, &["commit", "-q", "-m", "candidate deletion"]);
    let candidate = git_head(repo);
    git_output(repo, &["checkout", "-q", &branch]);
    git_output(repo, &["rm", "-q", "--", GONE_PATH]);
    std::fs::write(repo.join("extra.txt"), "covering only\n").unwrap();
    git_output(repo, &["add", "--", "extra.txt"]);
    git_output(
        repo,
        &[
            "commit",
            "-q",
            "-m",
            &format!("land the deletion [{COVERING_TASK}]"),
        ],
    );
    let covering = git_head(repo);
    commit_file(repo, "notes.txt", "later\n", "unrelated follow-up");
    let head = git_head(repo);
    RepairRepo {
        temp,
        head,
        covering,
        candidate,
    }
}

/// The covering commit deletes a file named like Git's rename status field
/// while also renaming an unrelated file. The candidate contains only the
/// deletion, which the owner should still recognize and record.
fn status_shaped_deletion_with_unrelated_rename_repo() -> RepairRepo {
    let temp = tempfile::tempdir().expect("create tempdir");
    let repo = temp.path();
    init_git_repo(repo);
    std::fs::write(repo.join("R100"), "delete this file\n").unwrap();
    std::fs::write(repo.join("moved-from.txt"), "rename this file\n").unwrap();
    git_output(repo, &["add", "--", "R100", "moved-from.txt"]);
    git_output(repo, &["commit", "-q", "-m", "add the files"]);

    let branch = git_output(repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    git_output(repo, &["checkout", "-q", "-b", "candidate"]);
    git_output(repo, &["rm", "-q", "--", "R100"]);
    git_output(repo, &["commit", "-q", "-m", "candidate deletion"]);
    let candidate = git_head(repo);

    git_output(repo, &["checkout", "-q", &branch]);
    git_output(repo, &["rm", "-q", "--", "R100"]);
    git_output(repo, &["mv", "--", "moved-from.txt", "moved-to.txt"]);
    git_output(
        repo,
        &[
            "commit",
            "-q",
            "-m",
            &format!("land deletion and unrelated rename [{COVERING_TASK}]"),
        ],
    );
    let covering = git_head(repo);
    commit_file(repo, "notes.txt", "later\n", "unrelated follow-up");
    let head = git_head(repo);
    RepairRepo {
        temp,
        head,
        covering,
        candidate,
    }
}

/// The covering commit renames the candidate's deleted anchor, so the
/// missing source path is move evidence and must not count as a deletion.
fn covering_rename_of_anchor_repo() -> RepairRepo {
    let temp = tempfile::tempdir().expect("create tempdir");
    let repo = temp.path();
    init_git_repo(repo);
    commit_file(repo, GONE_PATH, "to move\n", "add the anchor");

    let branch = git_output(repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    git_output(repo, &["checkout", "-q", "-b", "candidate"]);
    git_output(repo, &["rm", "-q", "--", GONE_PATH]);
    git_output(repo, &["commit", "-q", "-m", "candidate deletion"]);
    let candidate = git_head(repo);

    git_output(repo, &["checkout", "-q", &branch]);
    git_output(repo, &["mv", "--", GONE_PATH, "moved.txt"]);
    git_output(
        repo,
        &[
            "commit",
            "-q",
            "-m",
            &format!("cover the anchor with a rename [{COVERING_TASK}]"),
        ],
    );
    let covering = git_head(repo);
    RepairRepo {
        temp,
        head: covering.clone(),
        covering,
        candidate,
    }
}

/// The covering commit moves and edits the anchor plus a second file, and the
/// repository's `diff.renameLimit` is 1, so Git exits zero, skips exhaustive
/// rename detection and reports no rename. The anchor's absence is then no
/// proof of deletion.
fn covering_inexact_rename_over_limit_repo() -> RepairRepo {
    let temp = tempfile::tempdir().expect("create tempdir");
    let repo = temp.path();
    init_git_repo(repo);
    git_output(repo, &["config", "diff.renameLimit", "1"]);
    let body = |name: &str| {
        (0..20)
            .map(|n| format!("{name} line {n}\n"))
            .collect::<String>()
    };
    std::fs::write(repo.join(GONE_PATH), body("anchor")).unwrap();
    std::fs::write(repo.join("other.txt"), body("other")).unwrap();
    git_output(repo, &["add", "--", GONE_PATH, "other.txt"]);
    git_output(repo, &["commit", "-q", "-m", "add the files"]);

    let branch = git_output(repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    git_output(repo, &["checkout", "-q", "-b", "candidate"]);
    git_output(repo, &["rm", "-q", "--", GONE_PATH]);
    git_output(repo, &["commit", "-q", "-m", "candidate deletion"]);
    let candidate = git_head(repo);

    git_output(repo, &["checkout", "-q", &branch]);
    git_output(repo, &["mv", "--", GONE_PATH, "moved.txt"]);
    git_output(repo, &["mv", "--", "other.txt", "other-moved.txt"]);
    for path in ["moved.txt", "other-moved.txt"] {
        let mut text = std::fs::read_to_string(repo.join(path)).unwrap();
        text.push_str("edited\n");
        std::fs::write(repo.join(path), text).unwrap();
        git_output(repo, &["add", "--", path]);
    }
    git_output(
        repo,
        &[
            "commit",
            "-q",
            "-m",
            &format!("move and edit past the rename limit [{COVERING_TASK}]"),
        ],
    );
    let covering = git_head(repo);
    RepairRepo {
        temp,
        head: covering.clone(),
        covering,
        candidate,
    }
}

pub(super) fn absorbed_regular_file_deletion_lands_and_records_its_file() {
    let repair = deletion_repo();
    let task = empty_task();
    let mut host = VerifierHost::new(repair.path(), task.clone());
    remember_resume(&host, &repair.head, &repair.candidate, "already_on_base");
    attach(&host, repair.path(), &task, &repair.head, &repair.covering);

    bind_claim(&mut host);
    let claimed = run(&host, repair.path(), &repair.head).expect("claim leaf verifies deletion");
    assert_eq!(claimed["decision"], "verified_already_landed");
    assert!(context_files(&host).is_empty());

    host.worker = None;
    let owner = run(&host, repair.path(), &repair.head).expect("owner records the deleted file");
    assert_eq!(owner["decision"], "verified_already_landed");
    assert_eq!(owner["committed"], false);
    assert_eq!(context_files(&host), vec![format!("file:{GONE_PATH}")]);

    let recheck = run(&host, repair.path(), &repair.head).expect("recheck after widening");
    assert_eq!(recheck["decision"], "verified_already_landed");
    assert_eq!(context_files(&host), vec![format!("file:{GONE_PATH}")]);
}

pub(super) fn absorbed_deletion_matching_rename_status_is_recorded() {
    let repair = status_shaped_deletion_with_unrelated_rename_repo();
    let task = empty_task();
    let host = VerifierHost::new(repair.path(), task.clone());
    remember_resume(&host, &repair.head, &repair.candidate, "already_on_base");
    attach(&host, repair.path(), &task, &repair.head, &repair.covering);

    let result = run(&host, repair.path(), &repair.head)
        .expect("the unrelated rename status must not hide the deleted R100 file");
    assert_eq!(result["decision"], "verified_already_landed");
    assert_eq!(
        context_files(&host),
        vec!["file:R100".to_string()],
        "the absorbed deletion is recorded as the task's scope anchor"
    );
}

pub(super) fn covering_rename_of_absent_anchor_stays_refused() {
    let repair = covering_rename_of_anchor_repo();
    let task = empty_task();
    let host = VerifierHost::new(repair.path(), task.clone());
    remember_resume(&host, &repair.head, &repair.candidate, "already_on_base");
    attach(&host, repair.path(), &task, &repair.head, &repair.covering);

    expect_refused(
        run(&host, repair.path(), &repair.head),
        "scope anchor is unavailable",
    );
}

pub(super) fn covering_inexact_rename_past_limit_stays_refused() {
    let repair = covering_inexact_rename_over_limit_repo();
    let task = empty_task();
    let host = VerifierHost::new(repair.path(), task.clone());
    remember_resume(&host, &repair.head, &repair.candidate, "already_on_base");
    attach(&host, repair.path(), &task, &repair.head, &repair.covering);

    expect_refused(
        run(&host, repair.path(), &repair.head),
        "scope anchor is unavailable",
    );
}

pub(super) fn deleted_irregular_anchors_stay_refused() {
    for mode in ["120000", "160000"] {
        let temp = tempfile::tempdir().expect("create tempdir");
        let repo = temp.path();
        init_git_repo(repo);
        let object = if mode == "120000" {
            git_output(repo, &["rev-parse", "HEAD:README.md"])
        } else {
            git_head(repo)
        };
        git_output(
            repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("{mode},{object},{GONE_PATH}"),
            ],
        );
        git_output(repo, &["commit", "-q", "-m", "add irregular entry"]);
        let branch = git_output(repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
        git_output(repo, &["checkout", "-q", "-b", "candidate"]);
        git_output(repo, &["rm", "-q", "-f", "--", GONE_PATH]);
        git_output(repo, &["commit", "-q", "-m", "candidate deletion"]);
        let candidate = git_head(repo);
        git_output(repo, &["checkout", "-q", &branch]);
        git_output(repo, &["rm", "-q", "-f", "--", GONE_PATH]);
        git_output(
            repo,
            &[
                "commit",
                "-q",
                "-m",
                &format!("land deletion [{COVERING_TASK}]"),
            ],
        );
        let head = git_head(repo);

        let mut declared = empty_task();
        declared.context_files = vec![format!("file:{GONE_PATH}")];
        let host = VerifierHost::new(repo, declared.clone());
        attach(&host, repo, &declared, &head, &head);
        expect_refused(run(&host, repo, &head), "scope anchor is unavailable");

        let task = empty_task();
        let host = VerifierHost::new(repo, task.clone());
        remember_resume(&host, &head, &candidate, "already_on_base");
        attach(&host, repo, &task, &head, &head);
        expect_refused(
            run(&host, repo, &head),
            "candidate symlinks and gitlinks are refused",
        );
        assert!(context_files(&host).is_empty());
    }
}

pub(super) fn absent_anchor_without_deletion_evidence_stays_refused() {
    // The covering commit deleted `gone.txt`; the task names a file nothing
    // ever tracked, and a file the covering commit added then a later commit
    // moved away.
    let repair = deletion_repo();
    let repo = repair.path();
    commit_file(repo, "moved-from.txt", "body\n", "add file after landing");
    git_output(repo, &["mv", "moved-from.txt", "moved-to.txt"]);
    git_output(repo, &["commit", "-q", "-m", "move it"]);
    let head = git_head(repo);
    for anchor in ["never-tracked.txt", "moved-from.txt"] {
        let mut task = empty_task();
        task.context_files = vec![format!("file:{anchor}")];
        let host = VerifierHost::new(repo, task.clone());
        attach(&host, repo, &task, &head, &repair.covering);
        expect_refused(run(&host, repo, &head), "scope anchor is unavailable");
        assert_eq!(context_files(&host), vec![format!("file:{anchor}")]);
    }
}

pub(super) fn deleted_anchor_outside_workspace_stays_refused() {
    let repair = deletion_repo();
    let repo = repair.path();
    for selector in ["file:../gone.txt", "file:../../gone.txt"] {
        let mut task = empty_task();
        task.context_files = vec![selector.to_string()];
        let host = VerifierHost::new(repo, task.clone());
        attach(&host, repo, &task, &repair.head, &repair.covering);
        let message = run(&host, repo, &repair.head)
            .expect_err("a non-contained anchor must stay refused")
            .to_string();
        assert!(
            message.contains("scope anchor is unavailable")
                || message.contains("outside the tested workspace")
                || message.contains("invalid"),
            "unexpected refusal for {selector}: {message}"
        );
    }
}

pub(super) fn parentless_covering_absent_anchor_stays_refused() {
    // `init_git_repo` commits README.md as the root. Re-marking that root
    // makes the covering commit parentless while it still contains the
    // anchor; a later commit removes the anchor from the workspace.
    let temp = tempfile::tempdir().expect("create tempdir");
    let repo = temp.path();
    init_git_repo(repo);
    git_output(
        repo,
        &[
            "commit",
            "-q",
            "--amend",
            "-m",
            &format!("land the anchor [{COVERING_TASK}]"),
        ],
    );
    let covering = git_head(repo);
    assert_eq!(
        git_output(repo, &["show", "-s", "--format=%P", &covering]),
        "",
        "the covering commit must be parentless"
    );
    git_output(repo, &["rm", "-q", "--", "README.md"]);
    git_output(repo, &["commit", "-q", "-m", "remove the anchor"]);
    let head = git_head(repo);

    let mut task = empty_task();
    task.context_files = vec!["file:README.md".to_string()];
    let host = VerifierHost::new(repo, task.clone());
    attach(&host, repo, &task, &head, &covering);
    expect_refused(run(&host, repo, &head), "scope anchor is unavailable");
    assert_eq!(context_files(&host), vec!["file:README.md".to_string()]);
}
