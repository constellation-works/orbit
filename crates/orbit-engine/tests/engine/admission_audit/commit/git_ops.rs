#![cfg(unix)]

use orbit_common::security::child_env::AGENT_SUBPROCESS_BASELINE_VARS;
use orbit_types::task::{TaskDecision, TaskRelation, TaskRelationType, TaskStatus};
use orbit_types::workflow::handoff::{
    EXTERNAL_MERGE_SETTLED_EVENT, ExternalMergeSettlementEvidence,
};
use serde_json::json;
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use super::git_commit as commit_batch_changes;
use super::git_commit;
use super::git_output;
use super::test_support::{CommitTestHost, initialized_git_repo, task_with_file};

fn executable(path: &Path, contents: &str) {
    fs::write(path, contents).expect("write executable");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("make executable");
}

fn commit_candidate(repo: &Path) {
    fs::write(repo.join("README.md"), "candidate\n").expect("candidate change");
    let host = CommitTestHost::new(
        vec![task_with_file("T1", "Candidate", "README.md", "codex")],
        repo.to_path_buf(),
    );
    commit_batch_changes(
        &host,
        &json!({"workspace_path": repo, "job_run_id": "batch-1"}),
    )
    .expect("commit candidate");
    assert_eq!(
        git_output(repo, &["show", "HEAD:README.md"]).unwrap(),
        "candidate"
    );
}

#[test]
fn commit_child_environment_excludes_parent_secrets() {
    if !crate::admission_audit::run_isolated(concat!(
        module_path!(),
        "::commit_child_environment_excludes_parent_secrets"
    )) {
        return;
    }

    let exact_test = concat!(
        "admission_audit::commit::git_ops::",
        "commit_child_environment_excludes_parent_secrets"
    );
    if std::env::var("ORBIT_TEST_SECRET").ok().as_deref() == Some(exact_test) {
        let temp = initialized_git_repo();
        commit_candidate(temp.path());
        return;
    }

    // Observe Git's entry environment rather than enabling a repository hook.
    // Isolating PATH and the canary in a child avoids process-global env races.
    let bin = tempfile::tempdir().expect("observer directory");
    let observed_path = bin.path().join("observed-env");
    let real_git = Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .expect("locate Git");
    assert!(real_git.status.success());
    let real_git = String::from_utf8(real_git.stdout).expect("Git path UTF-8");
    let quote = |value: &str| format!("'{}'", value.replace('\'', "'\"'\"'"));
    executable(
        &bin.path().join("git"),
        &format!(
            "#!/bin/sh\nif [ -n \"$GIT_AUTHOR_NAME\" ]; then env -0 > {}; fi\nexec {} \"$@\"\n",
            quote(observed_path.to_str().unwrap()),
            quote(real_git.trim()),
        ),
    );
    let mut paths = vec![bin.path().to_path_buf()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let decoy = initialized_git_repo();
    let snapshot = || {
        let mut bytes = [".git/config", ".git/HEAD", ".git/index", "README.md"]
            .map(|path| fs::read(decoy.path().join(path)).unwrap())
            .to_vec();
        for args in [
            vec!["for-each-ref"],
            vec!["worktree", "list", "--porcelain"],
        ] {
            bytes.push(git_output(decoy.path(), &args).unwrap().into_bytes());
        }
        bytes
    };
    let before = snapshot();
    for common_only in [false, true] {
        if observed_path.exists() {
            fs::remove_file(&observed_path).expect("clear previous observed environment");
        }
        let mut child = Command::new(std::env::current_exe().expect("test executable"));
        orbit_common::test_env::clear_inherited_authority(|name| {
            child.env_remove(name);
        });
        let git_dir = decoy.path().join(".git");
        child.env("GIT_COMMON_DIR", &git_dir);
        if !common_only {
            child
                .env("GIT_DIR", &git_dir)
                .env("GIT_WORK_TREE", decoy.path())
                .env("GIT_INDEX_FILE", git_dir.join("index"))
                .env("GIT_OBJECT_DIRECTORY", git_dir.join("objects"))
                .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", git_dir.join("objects"));
        }
        let output = child
            .args(["--exact", exact_test, "--nocapture"])
            .env("ORBIT_TEST_SECRET", exact_test)
            .env("PATH", std::env::join_paths(&paths).expect("observer PATH"))
            .output()
            .expect("isolated environment test");
        assert_eq!(
            snapshot(),
            before,
            "fixture Git commands changed the decoy's config, HEAD, index, refs, worktrees or README (common_only={common_only})"
        );
        orbit_common::test_env::assert_child_test_passed(
            exact_test,
            output.status,
            &output.stdout,
            &output.stderr,
        );

        let observed = fs::read(&observed_path).unwrap_or_else(|err| {
            panic!("production commit ran the observer (common_only={common_only}): {err}")
        });
        let observed = String::from_utf8(observed).expect("environment UTF-8");
        assert!(
            !observed.contains("ORBIT_TEST_SECRET="),
            "parent secret leaked (common_only={common_only})"
        );
        assert!(
            observed.contains("GIT_AUTHOR_NAME="),
            "missing GIT_AUTHOR_NAME (common_only={common_only})"
        );
        assert!(
            observed.contains("GIT_COMMITTER_NAME="),
            "missing GIT_COMMITTER_NAME (common_only={common_only})"
        );
        assert!(
            observed.contains("GIT_OPTIONAL_LOCKS=0"),
            "missing GIT_OPTIONAL_LOCKS=0 (common_only={common_only})"
        );
        for entry in observed.split('\0').filter(|entry| !entry.is_empty()) {
            let name = entry.split_once('=').expect("environment entry").0;
            // The observer shell adds PWD, SHLVL and _ after process creation.
            let git_context = matches!(
                name,
                "SSH_AUTH_SOCK"
                    | "GIT_OPTIONAL_LOCKS"
                    | "GIT_AUTHOR_NAME"
                    | "GIT_AUTHOR_EMAIL"
                    | "GIT_COMMITTER_NAME"
                    | "GIT_COMMITTER_EMAIL"
                    | "PWD"
                    | "SHLVL"
                    | "_"
            );
            assert!(
                AGENT_SUBPROCESS_BASELINE_VARS.contains(&name) || git_context,
                "unexpected commit child variable (common_only={common_only}): {name}"
            );
        }
    }
}

fn write_rel(repo: &Path, path: &str, contents: &str) {
    let full = repo.join(path);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("parent directory");
    }
    fs::write(full, contents).expect("write file");
}

fn commit_names(repo: &Path, revision: &str) -> BTreeSet<String> {
    git_output(repo, &["show", "--format=", "--name-only", revision])
        .expect("commit names")
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

#[test]
fn commit_stages_ignored_tracked_deletion_without_ignored_untracked_files() {
    if !crate::admission_audit::run_isolated(concat!(
        module_path!(),
        "::commit_stages_ignored_tracked_deletion_without_ignored_untracked_files"
    )) {
        return;
    }

    let temp = initialized_git_repo();
    let workspace = temp.path();
    write_rel(workspace, "cache/tracked.pyc", "tracked cache artifact\n");
    super::git_success(workspace, &["add", "cache/tracked.pyc"]).expect("stage tracked cache file");
    super::git_success(workspace, &["commit", "-m", "track cache artifact"])
        .expect("commit tracked cache file");

    fs::remove_file(workspace.join("cache/tracked.pyc")).expect("delete tracked cache file");
    fs::write(workspace.join(".gitignore"), "cache/\n").expect("ignore cache directory");
    write_rel(workspace, "cache/untracked.pyc", "ignored cache artifact\n");

    let mut task = task_with_file("T-IGNORE", "Ignore deleted cache", ".gitignore", "codex");
    task.context_files = vec![
        "file:.gitignore".to_string(),
        "file:cache/tracked.pyc".to_string(),
    ];
    let host = CommitTestHost::new(vec![task], workspace.to_path_buf());
    git_commit(
        &host,
        &json!({"workspace_path": workspace, "job_run_id": "batch-1"}),
    )
    .expect("commit ignored tracked deletion");

    assert_eq!(
        commit_names(workspace, "HEAD"),
        BTreeSet::from([".gitignore".to_string(), "cache/tracked.pyc".to_string()])
    );
    assert_eq!(
        git_output(workspace, &["show", "HEAD:.gitignore"]).unwrap(),
        "cache/"
    );
    assert!(
        git_output(workspace, &["cat-file", "-e", "HEAD:cache/tracked.pyc"]).is_err(),
        "the deleted tracked path must be absent from the new commit"
    );
    assert!(workspace.join("cache/untracked.pyc").exists());
    assert_eq!(
        git_output(
            workspace,
            &["status", "--porcelain", "--untracked-files=all"]
        )
        .unwrap(),
        "",
        "the ignored untracked path stays in the worktree without being staged"
    );
}

/// ORB-14096: candidate paths are literal Git pathspecs. A file named `*` or
/// `a[bc]` must stage and commit only itself, not scratch, a character-class
/// neighbour, or another task's files such as `app/i/page.tsx`.
#[test]
fn glob_candidate_names_stage_and_commit_only_themselves() {
    if !crate::admission_audit::run_isolated(concat!(
        module_path!(),
        "::glob_candidate_names_stage_and_commit_only_themselves"
    )) {
        return;
    }

    let temp = initialized_git_repo();
    let workspace = temp.path();
    write_rel(workspace, "*", "star\n");
    write_rel(workspace, "a[bc]", "brackets\n");
    write_rel(workspace, "ab", "class-neighbour\n");
    write_rel(workspace, "app/[id]/page.tsx", "id page\n");
    write_rel(workspace, "app/i/page.tsx", "other task\n");
    write_rel(workspace, "other.txt", "unrelated\n");
    write_rel(workspace, ".orbit/tmp/scratch.txt", "scratch\n");
    fs::write(workspace.join("README.md"), "tracked modification\n").expect("modify README");

    let glob_task = {
        let mut task = task_with_file("T-GLOB", "Glob names", "unused", "grok");
        task.context_files = vec![
            "file:*".to_string(),
            "file:a[bc]".to_string(),
            "file:app/[id]/page.tsx".to_string(),
        ];
        task
    };
    let other_task = {
        let mut task = task_with_file("T-OTHER", "Other files", "unused", "grok");
        task.context_files = vec![
            "file:ab".to_string(),
            "file:README.md".to_string(),
            "file:app/i/page.tsx".to_string(),
            "file:other.txt".to_string(),
        ];
        task
    };
    let host = CommitTestHost::new(vec![glob_task, other_task], workspace.to_path_buf());
    let output = git_commit(
        &host,
        &json!({
            "scope": "per_task",
            "job_run_id": "batch-1",
            "workspace_path": workspace,
            "completed_task_ids": ["T-GLOB", "T-OTHER"],
        }),
    )
    .expect("literal candidate names commit");

    assert_eq!(output["committed_task_ids"], json!(["T-GLOB", "T-OTHER"]));
    assert_eq!(
        git_output(workspace, &["log", "-1", "--format=%s", "HEAD~1"]).unwrap(),
        "chore: Glob names [T-GLOB]"
    );
    assert_eq!(
        commit_names(workspace, "HEAD~1"),
        BTreeSet::from([
            "*".to_string(),
            "a[bc]".to_string(),
            "app/[id]/page.tsx".to_string(),
        ]),
        "ORB-14096: a candidate named `*` or `a[bc]` must stage and commit only itself"
    );
    assert_eq!(
        commit_names(workspace, "HEAD"),
        BTreeSet::from([
            "README.md".to_string(),
            "ab".to_string(),
            "app/i/page.tsx".to_string(),
            "other.txt".to_string(),
        ]),
        "ORB-14096: another task's files and character-class neighbours stay out of the glob commit"
    );
    assert_eq!(
        git_output(
            workspace,
            &["status", "--porcelain", "--untracked-files=all"]
        )
        .unwrap(),
        "?? .orbit/tmp/scratch.txt",
        "ORB-14096: scratch excluded from candidate paths must stay unstaged"
    );
    assert_eq!(
        fs::read_to_string(workspace.join(".orbit/tmp/scratch.txt")).unwrap(),
        "scratch\n"
    );
}

#[test]
fn regression_fallback_ignores_quoted_fix_subjects() {
    if !crate::admission_audit::run_isolated(concat!(
        module_path!(),
        "::regression_fallback_ignores_quoted_fix_subjects"
    )) {
        return;
    }

    let temp = initialized_git_repo();
    let repo = temp.path();
    let commit_task = |id: &str, title: &str, target: Option<&str>| {
        fs::write(repo.join("README.md"), format!("{id}\n")).unwrap();
        let mut task = task_with_file(id, title, "README.md", "codex");
        if let Some(target) = target {
            task.relations.push(TaskRelation {
                relation_type: TaskRelationType::RegressionFrom,
                target: target.to_string(),
                regression: None,
            });
        }
        let host = CommitTestHost::new(vec![task], repo.to_path_buf());
        git_commit(
            &host,
            &json!({"workspace_path": repo, "job_run_id": "batch-1"}),
        )
        .expect("commit task");
        git_output(repo, &["rev-parse", "HEAD"]).unwrap()
    };

    let culprit = commit_task("T-CULPRIT", "Original behavior", None);
    let subject = git_output(repo, &["show", "-s", "--format=%s", &culprit]).unwrap();
    assert!(subject.contains("[T-CULPRIT]"));
    let first = commit_task("T-REPAIR-1", "First repair", Some("T-CULPRIT"));
    let expected = format!("Fixes: {} (\"{subject}\")", &culprit[..12]);
    assert!(
        git_output(repo, &["log", "-1", "--format=%B"])
            .unwrap()
            .contains(&expected)
    );
    commit_task("T-REPAIR-2", "Second repair", Some("T-CULPRIT"));
    let message = git_output(repo, &["log", "-1", "--format=%B"]).unwrap();
    assert!(message.contains(&expected), "wrong attribution: {message}");
    assert!(!message.contains(&format!("Fixes: {}", &first[..12])));

    // A marker only in another commit's body is not ownership evidence.
    super::git_success(
        repo,
        &[
            "commit",
            "--allow-empty",
            "-m",
            "Unrelated",
            "-m",
            "Fixes: deadbeef (\"[T-MISSING] unknown\")",
        ],
    )
    .unwrap();
    commit_task("T-REPAIR-3", "Missing evidence", Some("T-MISSING"));
    let message = git_output(repo, &["log", "-1", "--format=%B"]).unwrap();
    assert!(
        !message.contains("Fixes:"),
        "unexpected attribution: {message}"
    );
    assert!(message.contains("Regression-From: T-MISSING"));
}

/// [ORB-30151] A pull request merged outside Orbit settles with `... outside
/// Orbit`; an owner decision settles with `... by owner decision`. Both notes
/// resolve a regression target to its merge commit, so the fix carries the
/// `Fixes:` trailer. An abbreviated commit under either suffix resolves to
/// nothing.
#[test]
fn regression_fixes_resolve_external_merge_settlement_suffixes() {
    if !crate::admission_audit::run_isolated(concat!(
        module_path!(),
        "::regression_fixes_resolve_external_merge_settlement_suffixes"
    )) {
        return;
    }

    let temp = initialized_git_repo();
    let repo = temp.path();
    // Landed subjects omit the target marker, so only the recorded settlement
    // can attribute the commit.
    let land = |name: &str| {
        fs::write(repo.join("README.md"), format!("{name}\n")).unwrap();
        super::git_success(repo, &["commit", "-am", &format!("Land {name}")]).unwrap();
        let sha = git_output(repo, &["rev-parse", "HEAD"]).unwrap();
        let subject = git_output(repo, &["show", "-s", "--format=%s", &sha]).unwrap();
        (sha, subject)
    };
    let fix_message = |id: &str, target: &str, note: &str| {
        fs::write(repo.join("README.md"), format!("{id}\n")).unwrap();
        let mut task = task_with_file(id, "Repair", "README.md", "codex");
        task.relations.push(TaskRelation {
            relation_type: TaskRelationType::RegressionFrom,
            target: target.to_string(),
            regression: None,
        });
        let host = CommitTestHost::new(vec![task], repo.to_path_buf())
            .with_external_merge_settlement(target, note);
        git_commit(
            &host,
            &json!({"workspace_path": repo, "job_run_id": "batch-1"}),
        )
        .expect("commit fix");
        git_output(repo, &["log", "-1", "--format=%B"]).unwrap()
    };

    let (owner_sha, owner_subject) = land("owner");
    let message = fix_message(
        "T-FIX-OWNER",
        "T-OWNER",
        &format!(
            "settled from pull request #41, merged into main as {owner_sha} by owner decision"
        ),
    );
    assert!(
        message.contains(&format!(
            "Fixes: {} (\"{owner_subject}\")",
            &owner_sha[..12]
        )),
        "owner decision must resolve: {message}"
    );

    let (outside_sha, outside_subject) = land("outside");
    let message = fix_message(
        "T-FIX-OUTSIDE",
        "T-OUTSIDE",
        &format!(
            "settled from pull request #42, merged into main at 2026-11-27T00:33:03Z as {outside_sha} outside Orbit"
        ),
    );
    assert!(
        message.contains(&format!(
            "Fixes: {} (\"{outside_subject}\")",
            &outside_sha[..12]
        )),
        "outside Orbit must resolve: {message}"
    );

    let fix_message_with_entry = |id: &str,
                                  target: &str,
                                  event: &str,
                                  note: Option<&str>,
                                  to_status: Option<TaskStatus>,
                                  decision: Option<TaskDecision>| {
        fs::write(repo.join("README.md"), format!("{id}\n")).unwrap();
        let mut task = task_with_file(id, "Repair", "README.md", "codex");
        task.relations.push(TaskRelation {
            relation_type: TaskRelationType::RegressionFrom,
            target: target.to_string(),
            regression: None,
        });
        let host = CommitTestHost::new(vec![task], repo.to_path_buf())
            .with_settlement_history_entry(target, event, note, to_status, decision);
        git_commit(
            &host,
            &json!({"workspace_path": repo, "job_run_id": "batch-1"}),
        )
        .expect("commit fix");
        git_output(repo, &["log", "-1", "--format=%B"]).unwrap()
    };

    let (verified_head_sha, verified_head_subject) = land("verified-head-legacy");
    let head_sha = "1234567890abcdef1234567890abcdef12345678";
    let verified_head_note = format!(
        "settled from pull request #45, merged into release-landing at 2026-11-27T00:33:03Z as {verified_head_sha} outside Orbit; verified accepted candidate plus base merges at head {head_sha}"
    );
    let message = fix_message(
        "T-FIX-VERIFIED-HEAD",
        "T-VERIFIED-HEAD",
        &verified_head_note,
    );
    assert!(
        message.contains(&format!(
            "Fixes: {} (\"{verified_head_subject}\")",
            &verified_head_sha[..12]
        )),
        "historical verified-head note must resolve: {message}"
    );

    let (typed_sha, typed_subject) = land("typed-settlement");
    let typed_note = format!(
        "settled from pull request #46, merged into release-landing at 2026-11-27T00:33:03Z as {typed_sha} outside Orbit; verified accepted candidate plus base merges at head {head_sha}"
    );
    let message = fix_message_with_entry(
        "T-FIX-TYPED",
        "T-TYPED",
        EXTERNAL_MERGE_SETTLED_EVENT,
        Some(&typed_note),
        Some(TaskStatus::Done),
        Some(TaskDecision::ExternalMergeSettled(
            ExternalMergeSettlementEvidence {
                pr_number: 46,
                base_branch: "release-landing".into(),
                merge_commit: typed_sha.clone(),
            },
        )),
    );
    assert!(
        message.contains(&format!(
            "Fixes: {} (\"{typed_subject}\")",
            &typed_sha[..12]
        )),
        "typed ExternalMergeSettled must resolve: {message}"
    );

    let (typed_no_note_sha, typed_no_note_subject) = land("typed-without-note");
    let message = fix_message_with_entry(
        "T-FIX-TYPED-NO-NOTE",
        "T-TYPED-NO-NOTE",
        EXTERNAL_MERGE_SETTLED_EVENT,
        None,
        Some(TaskStatus::Done),
        Some(TaskDecision::ExternalMergeSettled(
            ExternalMergeSettlementEvidence {
                pr_number: 47,
                base_branch: "main".into(),
                merge_commit: typed_no_note_sha.clone(),
            },
        )),
    );
    assert!(
        message.contains(&format!(
            "Fixes: {} (\"{typed_no_note_subject}\")",
            &typed_no_note_sha[..12]
        )),
        "typed ExternalMergeSettled must resolve without prose note: {message}"
    );

    let (abbreviated_sha, _) = land("abbreviated");
    let abbreviated = &abbreviated_sha[..12];
    for (id, target, note) in [
        (
            "T-FIX-ABBREV-OWNER",
            "T-ABBREV-OWNER",
            format!(
                "settled from pull request #43, merged into main as {abbreviated} by owner decision"
            ),
        ),
        (
            "T-FIX-ABBREV-OUTSIDE",
            "T-ABBREV-OUTSIDE",
            format!(
                "settled from pull request #44, merged into main at 2026-11-27T00:33:03Z as {abbreviated} outside Orbit"
            ),
        ),
        (
            "T-FIX-ABBREV-VERIFIED-HEAD",
            "T-ABBREV-VERIFIED-HEAD",
            format!(
                "settled from pull request #48, merged into main at 2026-11-27T00:33:03Z as {outside_sha} outside Orbit; verified accepted candidate plus base merges at head {abbreviated}"
            ),
        ),
        (
            "T-FIX-MALFORMED-SUFFIX",
            "T-MALFORMED-SUFFIX",
            format!(
                "settled from pull request #49, merged into main at 2026-11-27T00:33:03Z as {outside_sha} outside Orbit; unexpected suffix"
            ),
        ),
    ] {
        let message = fix_message(id, target, &note);
        assert!(
            !message.contains("Fixes:"),
            "invalid settlement note must not resolve ({target}): {message}"
        );
        assert!(
            message.contains(&format!("Regression-From: {target}")),
            "{message}"
        );
    }

    let valid_note = format!(
        "settled from pull request #50, merged into main at 2026-11-27T00:33:03Z as {outside_sha} outside Orbit"
    );
    for (id, target, event, decision) in [
        (
            "T-FIX-MALFORMED-TYPED",
            "T-MALFORMED-TYPED",
            EXTERNAL_MERGE_SETTLED_EVENT,
            Some(TaskDecision::ExternalMergeSettled(
                ExternalMergeSettlementEvidence {
                    pr_number: 50,
                    base_branch: "main".into(),
                    merge_commit: abbreviated.into(),
                },
            )),
        ),
        (
            "T-FIX-UNRELATED-DECISION",
            "T-UNRELATED-DECISION",
            EXTERNAL_MERGE_SETTLED_EVENT,
            Some(TaskDecision::DrainApprovalHeld {
                classification: "other".into(),
            }),
        ),
        (
            "T-FIX-UNRELATED-EVENT",
            "T-UNRELATED-EVENT",
            "status_changed",
            None,
        ),
    ] {
        let message = fix_message_with_entry(
            id,
            target,
            event,
            Some(&valid_note),
            Some(TaskStatus::Done),
            decision,
        );
        assert!(
            !message.contains("Fixes:"),
            "malformed/unrelated decision or event must not resolve ({target}): {message}"
        );
        assert!(
            message.contains(&format!("Regression-From: {target}")),
            "{message}"
        );
    }

    // Typed PullRequestDelivered resolves without a note; empty or abbreviated
    // merge commits still resolve nothing.
    let (pr_delivered_sha, pr_delivered_subject) = land("pr-delivered-no-note");
    let message = fix_message_with_entry(
        "T-FIX-PR-DELIVERED",
        "T-PR-DELIVERED",
        "status_changed",
        None,
        Some(TaskStatus::Done),
        Some(TaskDecision::PullRequestDelivered(
            orbit_types::task::PullRequestDeliveryEvidence {
                pr_number: 51,
                merge_commit: pr_delivered_sha.clone(),
            },
        )),
    );
    assert!(
        message.contains(&format!(
            "Fixes: {} (\"{pr_delivered_subject}\")",
            &pr_delivered_sha[..12]
        )),
        "typed PullRequestDelivered without note must resolve: {message}"
    );
    for (id, target, merge_commit) in [
        ("T-FIX-PR-EMPTY", "T-PR-EMPTY", ""),
        ("T-FIX-PR-ABBREV", "T-PR-ABBREV", &pr_delivered_sha[..12]),
    ] {
        let message = fix_message_with_entry(
            id,
            target,
            "status_changed",
            None,
            Some(TaskStatus::Done),
            Some(TaskDecision::PullRequestDelivered(
                orbit_types::task::PullRequestDeliveryEvidence {
                    pr_number: 52,
                    merge_commit: merge_commit.into(),
                },
            )),
        );
        assert!(
            !message.contains("Fixes:"),
            "empty/abbreviated PullRequestDelivered must not resolve ({target}): {message}"
        );
    }
}

#[test]
fn git_commit_neutralizes_forge_mentions_in_subjects_and_bodies() {
    if !crate::admission_audit::run_isolated(concat!(
        module_path!(),
        "::git_commit_neutralizes_forge_mentions_in_subjects_and_bodies"
    )) {
        return;
    }
    for scope in ["all", "per_task", "per_task_finalize"] {
        let temp = initialized_git_repo();
        let repo = temp.path();
        fs::write(repo.join("README.md"), "candidate\n").unwrap();
        let mut task = task_with_file(
            "T1",
            "opus@auto @orbit-tools/cli dev@example.com",
            "README.md",
            "codex",
        );
        task.description = "@auto @astrojs/core dev@example.com\n\n`@kept`\n\n~~~text\n@fenced\n~~~\n\nSee https://medium.com/@someone/post\n\n[docs](https://example.com)@auto ://@auto ](@auto)\n\nCo-authored-by: @author <author@example.com>".into();
        let mut config = orbit_engine::PrConfig::default();
        config.conventions.commit_body = Some(
            orbit_types::workflow::ConventionTemplate::parse(
                "commit.body_template",
                "{{description}}",
                orbit_types::workflow::TemplateSurface::Text,
            )
            .unwrap(),
        );
        let host = CommitTestHost::new(vec![task], repo.to_path_buf()).with_pr_config(config);
        git_commit(
            &host,
            &json!({"workspace_path": repo, "job_run_id": "batch-1", "scope": scope}),
        )
        .unwrap();
        let message = git_output(repo, &["log", "-1", "--format=%B"]).unwrap();
        assert!(
            message.contains("@\u{200d}auto @\u{200d}astrojs/core dev@example.com"),
            "{scope}: {message}"
        );
        assert!(
            message.contains("`@kept`\n\n~~~text\n@fenced\n~~~"),
            "{scope}: {message}"
        );
        assert!(
            message.contains("See https://medium.com/@someone/post\n"),
            "{scope}: {message}"
        );
        assert!(
            message.contains(
                "[docs](https://example.com)@\u{200d}auto ://@\u{200d}auto ](@\u{200d}auto)\n"
            ),
            "{scope}: {message}"
        );
        assert!(
            message.contains("Co-authored-by: @author <author@example.com>"),
            "{scope}: {message}"
        );
        let subject = message.lines().next().unwrap();
        assert!(
            subject.contains("opus@\u{200d}auto @\u{200d}orbit-tools/cli dev@example.com"),
            "{scope}: {subject}"
        );
    }
}

/// [ORB-25009] Mention neutralization put a zero-width joiner inside the
/// review crew trailer (`Orbit-Review-Crew: haiku@‍xhigh`). The registered
/// trailer block is data and stays byte-identical; prose is still protected.
#[test]
fn reviewer_repair_commit_keeps_trailer_values_byte_identical() {
    if !crate::admission_audit::run_isolated(concat!(
        module_path!(),
        "::reviewer_repair_commit_keeps_trailer_values_byte_identical"
    )) {
        return;
    }
    let temp = initialized_git_repo();
    let repo = temp.path();
    fs::write(repo.join("README.md"), "repaired\n").unwrap();
    let task = task_with_file("ORB-7", "Tighten the guard", "README.md", "codex");
    let message = orbit_engine::review_gate::reviewer_repair_message(
        std::slice::from_ref(&task),
        "ask @auto about the guard",
        &["F1".to_string()],
        &["README.md".to_string()],
        "attempt-1",
        "haiku@xhigh",
    );
    orbit_engine::review_gate::commit_reviewer_repairs(
        &orbit_common::Env::capture(),
        repo,
        "anthropic / haiku",
        &message,
        &orbit_types::workflow::CommitEmails::default(),
    )
    .unwrap()
    .expect("a repair commit");
    let committed = git_output(repo, &["log", "-1", "--format=%B"]).unwrap();
    assert!(
        committed.contains("\nOrbit-Review-Crew: haiku@xhigh"),
        "{committed}"
    );
    assert!(
        committed.contains("ask @\u{200d}auto about the guard"),
        "{committed}"
    );
    let author = git_output(repo, &["log", "-1", "--format=%an <%ae>"]).unwrap();
    assert_eq!(author, "orbit[haiku] <reviewer@orbit.invalid>");
}
