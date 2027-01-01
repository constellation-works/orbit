//! History replay at the admitted traversal limit, and canonical deadlines.
//!
//! ORB-14356: signing every commit with its own git process cannot finish a
//! range the traversal check admits, and swallowing a deadline on the
//! canonical pass turns that failure into an ambiguous mapping.

use orbit_automation::delivery::digest;
use orbit_automation::delivery::recovery::{
    self, HISTORY_REPLAY_COMMIT_LIMIT, HistoryReplayInput, Recovery,
};
use orbit_automation::{AutomationError, DeferredReason};
use orbit_store::Store;
use orbit_types::workflow::automation::recovery::{
    HistoryReplayRecord, RecoveryPreview, RecoveryRequest, refusal,
};
use orbit_types::workflow::automation::{
    AutomationState, CoverageClass, Delivery, DeliveryExclusion, DeliveryTrigger, ExcludedDelivery,
    SourcePage,
};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{Seek, Write as _};
use std::path::Path;
use std::time::{Duration, Instant};

use crate::app;
use crate::app::automation::source::SOURCE_DEADLINE;
#[cfg(unix)]
use crate::app::automation::source::SOURCE_ELAPSED_ENV;
#[cfg(unix)]
use crate::app::automation::source::test_support::with_delivery_source_clock;
use crate::app::automation::source::{
    Source, arm_canonical_signature_deadline, arm_expire_source_after_next_head,
    clear_canonical_signature_deadline, clear_expired_source,
};

struct ClearDeadlineFault;

impl Drop for ClearDeadlineFault {
    fn drop(&mut self) {
        clear_canonical_signature_deadline();
        clear_expired_source();
    }
}

struct Diverged {
    root: tempfile::TempDir,
    old: Vec<String>,
    new: Vec<String>,
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = crate::git_test_support::command()
        .args(args)
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "replay")
        .env("GIT_AUTHOR_EMAIL", "replay@example.com")
        .env("GIT_COMMITTER_NAME", "replay")
        .env("GIT_COMMITTER_EMAIL", "replay@example.com")
        .output()
        .expect("git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("git speaks utf-8")
        .trim()
        .to_string()
}

/// Two first-parent chains from one base. Step `i` on each chain uses the
/// same tree, so the parent-relative `.orbit` patch matches and the commits
/// themselves differ.
///
/// Import real Git objects in one process rather than spawning `add`,
/// `write-tree`, and `commit-tree` thousands of times for the limit rows.
/// Marks recover each chain in construction order without a per-commit query.
fn diverged(orphans: usize, canonical: usize) -> Diverged {
    let root = tempfile::tempdir().expect("tempdir");
    let repo = root.path();
    git(repo, &["init"]);
    let mut stream = String::from(
        "commit refs/heads/base\nmark :1\n\
         committer replay <replay@example.com> 0 +0000\n\
         data 4\nbase\nM 100644 inline .orbit/n\ndata 2\n0\n\n",
    );
    let mut next_mark = 2;
    let mut commit_chain = |count: usize, name: &str| {
        let mut parent = 1;
        let mut marks = Vec::with_capacity(count);
        for step in 0..count {
            let mark = next_mark;
            next_mark += 1;
            let message = format!("{name} {step}");
            let contents = format!("{}\n", step + 1);
            write!(
                stream,
                "commit refs/heads/{name}\nmark :{mark}\n\
                 committer replay <replay@example.com> 0 +0000\n\
                 data {}\n{message}\nfrom :{parent}\n\
                 M 100644 inline .orbit/n\ndata {}\n{contents}\n",
                message.len(),
                contents.len(),
            )
            .expect("import commit");
            parent = mark;
            marks.push(mark);
        }
        marks
    };
    let old_marks = commit_chain(orphans, "old");
    let new_marks = commit_chain(canonical, "new");
    stream.push_str("done\n");

    // File-backed input avoids a pipe-writing child that could outlive a
    // failed fixture; output() waits for the single importer before returning.
    let mut input = tempfile::tempfile().expect("import input");
    input.write_all(stream.as_bytes()).expect("write import");
    input.rewind().expect("rewind import");
    let marks_file = tempfile::NamedTempFile::new().expect("marks file");
    let output = crate::git_test_support::command()
        .args(["fast-import", "--quiet", "--done"])
        .arg(format!("--export-marks={}", marks_file.path().display()))
        .current_dir(repo)
        .stdin(input)
        .output()
        .expect("git fast-import");
    assert!(
        output.status.success(),
        "git fast-import failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let marks: BTreeMap<usize, String> = std::fs::read_to_string(marks_file.path())
        .expect("exported marks")
        .lines()
        .map(|line| {
            let (mark, commit) = line.split_once(' ').expect("mark and commit");
            (
                mark.strip_prefix(':')
                    .expect("mark prefix")
                    .parse()
                    .expect("mark number"),
                commit.to_string(),
            )
        })
        .collect();
    assert_eq!(
        marks.len(),
        1 + orphans + canonical,
        "every commit imported"
    );
    let base = &marks[&1];
    let commits = |chain: Vec<usize>| chain.into_iter().map(|mark| marks[&mark].clone()).collect();
    let old = commits(old_marks);
    let new: Vec<String> = commits(new_marks);

    git(
        repo,
        &["update-ref", "refs/heads/main", new.last().unwrap_or(base)],
    );
    git(repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);

    Diverged { root, old, new }
}

/// Tree of the base with `.orbit/n` set to `n` plus each of `files`.
fn tree_with(repo: &Path, base_tree: &str, n: usize, files: &[&str]) -> String {
    git(repo, &["read-tree", base_tree]);
    std::fs::write(repo.join(".orbit/n"), format!("{n}\n")).expect("orbit file");
    git(repo, &["add", ".orbit"]);
    for file in files {
        std::fs::write(repo.join(file), "side\n").expect("side file");
        git(repo, &["add", file]);
    }
    git(repo, &["write-tree"])
}

/// Two first-parent chains from one base, each one `.orbit` commit followed by
/// one `--no-ff` back-merge per name in `orphan_sides` / `canonical_sides`. A
/// merge brings in its named file from a side branch, so its first-parent patch
/// is that file and its `.orbit` tree equals every other commit's in the chain.
fn diverged_with_back_merges(orphan_sides: &[&str], canonical_sides: &[&str]) -> Diverged {
    let root = tempfile::tempdir().expect("tempdir");
    let repo = root.path();
    git(repo, &["init"]);
    std::fs::create_dir(repo.join(".orbit")).expect("orbit dir");
    std::fs::write(repo.join(".orbit/n"), "0\n").expect("base file");
    git(repo, &["add", ".orbit"]);
    let base_tree = git(repo, &["write-tree"]);
    let base = git(repo, &["commit-tree", &base_tree, "-m", "base"]);

    let chain = |sides: &[&str], message: &str| {
        let tree = tree_with(repo, &base_tree, 1, &[]);
        let mut parent = git(
            repo,
            &[
                "commit-tree",
                &tree,
                "-p",
                &base,
                "-m",
                &format!("{message} orbit"),
            ],
        );
        let mut commits = vec![parent.clone()];
        let mut merged = Vec::new();
        for side in sides {
            let side_tree = tree_with(repo, &base_tree, 0, &[side]);
            let side_commit = git(
                repo,
                &[
                    "commit-tree",
                    &side_tree,
                    "-p",
                    &base,
                    "-m",
                    &format!("side {side}"),
                ],
            );
            merged.push(*side);
            let merge_tree = tree_with(repo, &base_tree, 1, &merged);
            parent = git(
                repo,
                &[
                    "commit-tree",
                    &merge_tree,
                    "-p",
                    &parent,
                    "-p",
                    &side_commit,
                    "-m",
                    &format!("{message} back-merge {side}"),
                ],
            );
            commits.push(parent.clone());
        }
        commits
    };

    let old = chain(orphan_sides, "old");
    let new = chain(canonical_sides, "new");
    git(
        repo,
        &[
            "update-ref",
            "refs/heads/main",
            new.last().expect("canonical tip"),
        ],
    );
    git(repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);

    Diverged { root, old, new }
}

fn state_for<'a>(repo: &'a Path, old_tip: &str) -> (Source<'a>, AutomationState) {
    let source = Source::new(repo, &orbit_common::Env::capture());
    let repository = source.repository().expect("repository");
    // The orphan tip's merge base with main is the shared parent. Covered and
    // baseline stay there, which is what a replay of this divergence requires.
    let base_commit = source
        .git(&["merge-base", old_tip, "refs/heads/main"])
        .expect("merge base");
    let base = source.revision(&base_commit).expect("base revision");
    let observed = source.revision(old_tip).expect("observed revision");
    let state = AutomationState {
        members: None,
        consumer: "consumer".into(),
        epoch: "epoch".into(),
        trigger: None,
        repository,
        branch: "main".into(),
        generation: 1,
        baseline: base.clone(),
        observed,
        covered: base,
        pending_commits: Vec::new(),
        pending: Vec::new(),
        waived: Vec::new(),
        excluded: Vec::new(),
        unresolved: Default::default(),
        associations: Default::default(),
        lookup_retries: Default::default(),
        risk_classifications: Default::default(),
        security_lookahead: None,
        active: None,
        stall: None,
    };
    (source, state)
}

#[test]
fn missing_git_executable_defers_ancestor_check_instead_of_reporting_divergence() {
    // This fault changes PATH; isolate it from other source tests spawning Git.
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &missing_git_executable_defers_ancestor_check_instead_of_reporting_divergence,
    )) {
        return;
    }
    let root = tempfile::tempdir().expect("tempdir");
    let empty_bin = root.path().join("empty-bin");
    std::fs::create_dir(&empty_bin).expect("empty PATH directory");
    let path = empty_bin.to_str().expect("PATH is utf-8");
    let _path = orbit_common::test_env::scoped([("PATH", Some(path))]);
    let source = Source::new(root.path(), &orbit_common::Env::capture());

    let error = source
        .is_ancestor("older", "newer")
        .expect_err("a missing Git executable is an operational failure");
    assert!(
        matches!(
            &error,
            AutomationError::Deferred(DeferredReason::SourceSpawnFailed(_))
        ),
        "unexpected error: {error}"
    );
    assert!(
        !app::automation::source::is_batch_mismatch(&error),
        "a spawn failure must not become an unverifiable-coverage mismatch"
    );
}

fn diverged_with_inserted_canonical_commit() -> Diverged {
    let root = tempfile::tempdir().expect("tempdir");
    let repo = root.path();
    git(repo, &["init"]);
    std::fs::create_dir(repo.join(".orbit")).expect("orbit dir");
    std::fs::write(repo.join(".orbit/n"), "0\n").expect("base file");
    git(repo, &["add", ".orbit"]);
    let base_tree = git(repo, &["write-tree"]);
    let base = git(repo, &["commit-tree", &base_tree, "-m", "base"]);

    let empty = git(
        repo,
        &[
            "commit-tree",
            &base_tree,
            "-p",
            &base,
            "-m",
            "empty insertion",
        ],
    );

    std::fs::write(repo.join("outside.txt"), "inserted\n").expect("inserted file");
    git(repo, &["add", "outside.txt"]);
    let outside_tree = git(repo, &["write-tree"]);
    let old_outside = git(
        repo,
        &[
            "commit-tree",
            &outside_tree,
            "-p",
            &base,
            "-m",
            "old outside",
        ],
    );
    let canonical_outside = git(
        repo,
        &[
            "commit-tree",
            &outside_tree,
            "-p",
            &empty,
            "-m",
            "canonical outside",
        ],
    );

    std::fs::write(repo.join(".orbit/n"), "1\n").expect("replay file");
    git(repo, &["add", ".orbit"]);
    let replay_tree = git(repo, &["write-tree"]);
    let old_final = git(
        repo,
        &[
            "commit-tree",
            &replay_tree,
            "-p",
            &old_outside,
            "-m",
            "old final",
        ],
    );
    let canonical_final = git(
        repo,
        &[
            "commit-tree",
            &replay_tree,
            "-p",
            &canonical_outside,
            "-m",
            "canonical final",
        ],
    );
    git(repo, &["update-ref", "refs/heads/main", &canonical_final]);
    git(repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);

    let remote = root.path().join("remote.git");
    std::fs::create_dir(&remote).expect("remote dir");
    let output = crate::git_test_support::command()
        .args(["init", "--bare"])
        .current_dir(&remote)
        .output()
        .expect("init bare remote");
    assert!(output.status.success(), "git init --bare failed");
    let remote_text = remote.to_str().expect("remote path is utf-8");
    let provider_url = "https://github.com/example/repo.git";
    let rewrite = format!("url.{remote_text}.insteadOf");
    git(repo, &["config", &rewrite, provider_url]);
    git(repo, &["remote", "add", "origin", provider_url]);
    git(repo, &["push", "origin", "refs/heads/main"]);

    Diverged {
        root,
        old: vec![old_outside, old_final],
        new: vec![empty, canonical_outside, canonical_final],
    }
}

/// The pre-batch signature: one `rev-parse` of `.orbit` and one `diff-tree`.
fn direct_signature(repo: &Path, commit: &str) -> String {
    let orbit_tree = git(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{commit}:.orbit"),
        ],
    );
    let patch = git(
        repo,
        &[
            "diff-tree",
            "--binary",
            "--full-index",
            "--no-renames",
            "--no-commit-id",
            "-r",
            &format!("{commit}^1"),
            commit,
        ],
    );
    digest(format!("{orbit_tree}\0{patch}").as_bytes())
}

fn replay(
    source: &Source<'_>,
    state: &AutomationState,
) -> Result<(SourcePage, HistoryReplayRecord), AutomationError> {
    source.replay_history_with_lookup(
        "main",
        state,
        &|_, _, _| unreachable!("no provider lookup"),
        0,
    )
}

#[test]
fn admitted_replay_limit_completes_and_one_past_it_is_refused() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &admitted_replay_limit_completes_and_one_past_it_is_refused,
    )) {
        return;
    }
    clear_canonical_signature_deadline();
    for count in [201, HISTORY_REPLAY_COMMIT_LIMIT] {
        let history = diverged(count, count);
        let (source, mut state) =
            state_for(history.root.path(), history.old.last().expect("old tip"));
        let trigger = DeliveryTrigger {
            owner_machine: Some("fixture-machine".into()),
            branch: "main".into(),
            threshold: 1,
            max_wait_minutes: 60,
            coverage: CoverageClass::LandedCodeReviewV1,
            max_items: 50,
            retries: 1,
            security_policy: None,
        };
        state.trigger = Some(trigger.clone());
        state.pending_commits = history.old.clone();
        state.unresolved = history
            .old
            .iter()
            .map(|commit| (commit.clone(), "delivery_owner_evidence_pending".into()))
            .collect();
        state.lookup_retries = history
            .old
            .iter()
            .map(|commit| {
                (
                    commit.clone(),
                    orbit_types::workflow::automation::AssociationLookupRetry {
                        last_checked_at: chrono::DateTime::UNIX_EPOCH,
                        attempts: 3,
                    },
                )
            })
            .collect();
        let (page, record) = replay(&source, &state).expect(
            "ORB-14356: a 1000-commit replay finishes instead of exhausting the source deadline",
        );
        assert_eq!(
            record.mappings.len(),
            history.old.len(),
            "every admitted orphan maps"
        );
        for (index, mapping) in record.mappings.iter().enumerate() {
            assert_eq!(mapping.orphan.commit, history.old[index], "orphan {index}");
            assert_eq!(
                mapping.canonical.commit, history.new[index],
                "canonical {index}"
            );
        }
        let first = &record.mappings[0];
        let last = record.mappings.last().expect("last mapping");
        assert_eq!(
            first.proof_digest,
            direct_signature(history.root.path(), &history.old[0]),
            "batched signature matches the per-commit git signature"
        );
        assert_eq!(
            last.proof_digest,
            direct_signature(history.root.path(), history.old.last().expect("old tip")),
            "batched signature matches the per-commit git signature"
        );

        let store = Store::open_in_memory().expect("store");
        let baseline = AutomationState {
            observed: state.baseline.clone(),
            generation: 0,
            pending_commits: vec![],
            unresolved: Default::default(),
            lookup_retries: Default::default(),
            ..state.clone()
        };
        assert!(
            store
                .write(|tx| orbit_automation::checkpoint::initialize(tx, &baseline))
                .expect("initialize")
        );
        let ordinary = source
            .observe_with_lookup("main", &baseline, &|_, _| unreachable!("no provider"))
            .expect("ordinary observation");
        assert_eq!(ordinary.commits, history.new[..200]);
        assert_eq!(ordinary.through.commit, history.new[199]);
        assert!(!ordinary.complete, "ordinary observation remains paginated");
        assert!(
            store
                .write(|tx| orbit_automation::checkpoint::commit_state(tx, &baseline, &state, None))
                .expect("observe orphans")
        );
        let request = RecoveryRequest {
            replay_history: true,
            ..RecoveryRequest::default()
        };
        let operation = Recovery {
            consumer: &state.consumer,
            epoch: &state.epoch,
            trigger: &trigger,
            repository: &state.repository,
            host_refusal: None,
            request: &request,
            by: "operator",
            now: chrono::DateTime::UNIX_EPOCH,
            replay: Some(HistoryReplayInput { page, record }),
            resolved_action_id: None,
            expected_generation: Some(state.generation),
            action_terminal: false,
            action_failed_without_evidence: false,
        };
        let preview = recovery::preview(&store, &operation)
            .expect("a replay beyond the ordinary page limit can be previewed");
        assert!(preview.refusals.is_empty());
        assert_eq!(preview.debt.pending_commits, count);
        assert_eq!(preview.debt.unresolved, count);
        assert_eq!(
            store
                .read()
                .and_then(|snapshot| snapshot.automation().state(&state.consumer))
                .expect("state"),
            Some(state.clone()),
            "preview must leave the orphaned checkpoint untouched"
        );
        let apply_request = RecoveryRequest {
            reason: "reconcile the content-preserving rebase".into(),
            ..request
        };
        let applied = recovery::apply(
            &store,
            &Recovery {
                request: &apply_request,
                ..operation
            },
        )
        .expect("the returned replay page can be applied");
        assert_eq!(applied.applied, [RecoveryPreview::REPLAYED_HISTORY]);
        assert_eq!(applied.history_replay, preview.history_replay);
        let checkpoint = store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&state.consumer))
            .expect("state")
            .expect("checkpoint");
        assert_eq!(
            checkpoint.observed.commit,
            *history.new.last().expect("canonical tip")
        );
        assert_eq!(checkpoint.pending_commits, history.new);
        assert!(
            checkpoint.lookup_retries.is_empty(),
            "replay retires orphan lookup retry keys"
        );
        assert_eq!(
            checkpoint.unresolved,
            checkpoint
                .pending_commits
                .iter()
                .map(|commit| { (commit.clone(), "delivery_owner_evidence_pending".into()) })
                .collect()
        );
        assert_eq!(checkpoint.baseline, state.baseline);
        assert_eq!(checkpoint.covered, state.covered);
        assert_eq!(checkpoint.generation, state.generation + 1);
        assert_eq!(applied.history[0].replayed_history, applied.history_replay);
    }

    for (orphans, canonical) in [
        (HISTORY_REPLAY_COMMIT_LIMIT + 1, 1),
        (1, HISTORY_REPLAY_COMMIT_LIMIT + 1),
    ] {
        let over = diverged(orphans, canonical);
        let (source, state) = state_for(over.root.path(), over.old.last().expect("old tip"));
        match replay(&source, &state) {
            Err(AutomationError::Refused(reason)) => assert_eq!(
                reason,
                refusal::HISTORY_TRAVERSAL_LIMIT,
                "ORB-14356: one commit past the admitted limit is the traversal refusal"
            ),
            other => panic!("expected history_traversal_limit, got {other:?}"),
        }
    }
}

#[test]
fn back_merges_with_equal_orbit_trees_map_by_their_first_parent_patch() {
    let history = diverged_with_back_merges(&["a.txt", "b.txt"], &["a.txt", "b.txt"]);
    let repo = history.root.path();
    let (source, state) = state_for(repo, history.old.last().expect("old tip"));

    let (_page, record) = replay(&source, &state)
        .expect("back-merges with distinct first-parent patches are not ambiguous");

    assert_eq!(record.mappings.len(), history.old.len());
    for (index, mapping) in record.mappings.iter().enumerate() {
        assert_eq!(mapping.orphan.commit, history.old[index], "orphan {index}");
        assert_eq!(
            mapping.canonical.commit, history.new[index],
            "each orphan maps to its own canonical commit, merges included"
        );
        assert_eq!(
            mapping.proof_digest,
            direct_signature(repo, &history.old[index]),
            "batched signature of commit {index} matches the first-parent `<commit>^1 <commit>` signature"
        );
    }
    assert_ne!(
        record.mappings[1].proof_digest, record.mappings[2].proof_digest,
        "two merges with one `.orbit` tree still carry their own patch"
    );
}

#[test]
fn back_merge_with_a_different_first_parent_patch_is_not_mapped() {
    let history = diverged_with_back_merges(&["a.txt"], &["b.txt"]);
    let (source, state) = state_for(history.root.path(), history.old.last().expect("old tip"));

    match replay(&source, &state) {
        Err(AutomationError::Refused(reason)) => assert_eq!(
            reason,
            refusal::HISTORY_MAPPING_AMBIGUOUS,
            "an orphan merge whose patch no canonical merge shares has no mapping"
        ),
        other => panic!("expected history_mapping_ambiguous, got {other:?}"),
    }
}

/// An unresolved commit ahead of a certificate-excluded landing, rebased: the
/// exclusion is restated from its own record, without a provider lookup, and
/// moves onto its canonical commit with its certificate intact.
#[test]
fn replay_moves_a_retained_exclusion_onto_its_canonical_commit() {
    let history = diverged(2, 2);
    let (source, mut state) = state_for(history.root.path(), &history.old[1]);
    let trigger = DeliveryTrigger {
        owner_machine: Some("fixture-machine".into()),
        branch: "main".into(),
        threshold: 2,
        max_wait_minutes: 60,
        coverage: CoverageClass::LandedCodeReviewV1,
        max_items: 50,
        retries: 0,
        security_policy: None,
    };
    let landed_at = chrono::DateTime::UNIX_EPOCH;
    let excluded = ExcludedDelivery {
        delivery: Delivery {
            key: "pr:example/repo:main:2".into(),
            repository: state.repository.clone(),
            branch: "main".into(),
            before: source.revision(&history.old[0]).expect("before"),
            after: source.revision(&history.old[1]).expect("after"),
            commits: vec![history.old[1].clone()],
            task_ids: vec!["task-e".into()],
            unattributed: None,
            evidence_reference: "https://github.com/example/repo/pull/2".into(),
            evidence_digest: "evidence-2".into(),
            landed_at,
        },
        exclusion: DeliveryExclusion {
            attempt_id: "certificate-attempt".into(),
            assurance: "reviewed".into(),
            task_meaning_digest: "meaning".into(),
            final_candidate_tree: "reviewed-tree".into(),
        },
        decided_at: landed_at,
    };
    state.trigger = Some(trigger.clone());
    state.pending_commits = history.old.clone();
    state.unresolved = [(history.old[0].clone(), "provider_identity_missing".into())].into();
    state.excluded = vec![excluded.clone()];

    let (page, record) =
        replay(&source, &state).expect("a retained exclusion needs no fresh provider proof");

    let store = Store::open_in_memory().expect("store");
    let baseline = AutomationState {
        observed: state.baseline.clone(),
        generation: 0,
        pending_commits: vec![],
        unresolved: Default::default(),
        excluded: vec![],
        ..state.clone()
    };
    assert!(
        store
            .write(|tx| orbit_automation::checkpoint::initialize(tx, &baseline))
            .expect("initialize")
    );
    assert!(
        store
            .write(|tx| orbit_automation::checkpoint::commit_state(tx, &baseline, &state, None))
            .expect("observe orphans")
    );
    let request = RecoveryRequest {
        replay_history: true,
        reason: "reconcile the content-preserving rebase".into(),
        ..RecoveryRequest::default()
    };
    recovery::apply(
        &store,
        &Recovery {
            consumer: &state.consumer,
            epoch: &state.epoch,
            trigger: &trigger,
            repository: &state.repository,
            host_refusal: None,
            request: &request,
            by: "operator",
            now: landed_at,
            replay: Some(HistoryReplayInput { page, record }),
            resolved_action_id: None,
            expected_generation: Some(state.generation),
            action_terminal: false,
            action_failed_without_evidence: false,
        },
    )
    .expect("the replay applies");

    let checkpoint = store
        .read()
        .and_then(|snapshot| snapshot.automation().state(&state.consumer))
        .expect("state")
        .expect("checkpoint");
    assert_eq!(checkpoint.pending_commits, history.new);
    assert_eq!(
        checkpoint.unresolved,
        [(history.new[0].clone(), "provider_identity_missing".into())].into()
    );
    let [moved] = checkpoint.excluded.as_slice() else {
        panic!("one retained exclusion: {:?}", checkpoint.excluded);
    };
    assert_eq!(moved.delivery.commits, [history.new[1].clone()]);
    assert_eq!(moved.delivery.after.commit, history.new[1]);
    assert_eq!(moved.delivery.task_ids, excluded.delivery.task_ids);
    assert_eq!(
        (&moved.exclusion, moved.decided_at),
        (&excluded.exclusion, excluded.decided_at)
    );
    assert!(
        checkpoint.pending.is_empty(),
        "an exclusion is not new debt"
    );
}

#[test]
fn canonical_signature_deadline_propagates() {
    let _guard = ClearDeadlineFault;
    let history = diverged(1, 1);
    let (source, state) = state_for(history.root.path(), history.old.last().expect("old tip"));
    arm_canonical_signature_deadline();
    match replay(&source, &state) {
        Err(AutomationError::Deferred(reason)) => assert_eq!(
            reason.to_string(),
            "source_deadline",
            "ORB-14356: a deadline while signing canonical commits propagates"
        ),
        other => panic!(
            "ORB-14356: expected source_deadline, not a skipped proof that fails later, got {other:?}"
        ),
    }
}

#[test]
fn replay_provider_lookups_use_a_fresh_source_after_the_initial_head() {
    let _guard = ClearDeadlineFault;
    clear_expired_source();
    let history = diverged_with_inserted_canonical_commit();
    assert_eq!(
        direct_signature(history.root.path(), &history.old[0]),
        direct_signature(history.root.path(), &history.new[1]),
        "the old and canonical outside-file commits have the same patch"
    );
    assert_eq!(
        direct_signature(history.root.path(), &history.old[1]),
        direct_signature(history.root.path(), &history.new[2]),
        "the old and canonical automation commits have the same patch"
    );
    let (source, state) = state_for(history.root.path(), history.old.last().expect("old tip"));
    let lookups = Cell::new(0);
    arm_expire_source_after_next_head();

    let (page, record) = source
        .replay_history_with_lookup(
            "main",
            &state,
            &|lookup_source, _repository, _sha| {
                lookups.set(lookups.get() + 1);
                let origin = lookup_source.git(&["config", "--get", "remote.origin.url"])?;
                assert_eq!(origin, "https://github.com/example/repo.git");
                Ok("[]".into())
            },
            0,
        )
        .expect("replay's provider observation has a fresh command budget");

    assert_eq!(
        record.mappings.len(),
        2,
        "both orphans map past the insertion"
    );
    assert_eq!(
        page.commits, history.new,
        "the insertion is observed before the mapping"
    );
    assert_eq!(
        lookups.get(),
        3,
        "all observed commits get provider lookups"
    );
    assert!(
        page.unresolved
            .values()
            .all(|reason| reason != "evidence_unavailable"),
        "a stale pre-fetch source must not silently turn provider lookups into missing evidence"
    );
}

/// Deterministic clock and provider faults exercise the retry schedule through
/// the real evaluator and checkpoint store, including observations that do
/// not advance the source cursor.
#[test]
fn recorded_associations_survive_observation_and_missing_identities_back_off() {
    use orbit_automation::delivery::{self, ActionOutcome, DeliveryHost, Evaluation};
    use orbit_types::workflow::automation::{BatchAttempt, DeliveryAssociation, SourceRevision};

    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &recorded_associations_survive_observation_and_missing_identities_back_off,
    )) {
        return;
    }
    struct LookupHost<'a> {
        source: Source<'a>,
        calls: &'a Cell<usize>,
        missing: &'a str,
    }
    impl DeliveryHost for LookupHost<'_> {
        fn head(&self, branch: &str) -> Result<(String, SourceRevision), AutomationError> {
            self.source.head(branch)
        }
        fn observe(
            &self,
            branch: &str,
            state: &AutomationState,
        ) -> Result<SourcePage, AutomationError> {
            self.source.observe_with_lookup(branch, state, &|_, sha| {
                assert_eq!(
                    sha, self.missing,
                    "a recorded association is never queried again"
                );
                self.calls.set(self.calls.get() + 1);
                if self.calls.get() < 4 {
                    Err(AutomationError::Deferred(DeferredReason::SourceIo(
                        std::io::Error::other("provider offline").into(),
                    )))
                } else {
                    Ok("[]".into())
                }
            })
        }
        fn admit(&self, _: &BatchAttempt) -> Result<String, AutomationError> {
            unreachable!("this fixture never meets its delivery threshold")
        }
        fn outcome(&self, _: &BatchAttempt) -> Result<ActionOutcome, AutomationError> {
            unreachable!("no admitted action")
        }
    }

    let history = diverged_with_inserted_canonical_commit();
    let (source, mut state) = state_for(history.root.path(), history.old.last().unwrap());
    let store = Store::open_in_memory().unwrap();
    let trigger = DeliveryTrigger {
        owner_machine: None,
        branch: "main".into(),
        threshold: 50,
        max_wait_minutes: 60,
        coverage: CoverageClass::LandedCodeReviewV1,
        max_items: 50,
        retries: 0,
        security_policy: None,
    };
    state.trigger = Some(trigger.clone());
    let baseline = AutomationState {
        observed: state.baseline.clone(),
        generation: 0,
        ..state.clone()
    };
    assert!(
        store
            .write(|tx| orbit_automation::checkpoint::initialize(tx, &baseline))
            .unwrap()
    );
    state.observed = source.revision(history.new.last().unwrap()).unwrap();
    state.pending_commits = history.new.clone();
    state.unresolved = history
        .new
        .iter()
        .map(|sha| (sha.clone(), "landing_span_pending".into()))
        .collect();
    state.associations.insert(
        history.new[0].clone(),
        Some(DeliveryAssociation {
            key: "recorded-pr".into(),
            anchor: "anchor-not-yet-observed".into(),
            reference: "https://github.com/example/repo/pull/1".into(),
            landed_at: chrono::DateTime::UNIX_EPOCH,
            head: None,
        }),
    );
    state.associations.insert(history.new[1].clone(), None);
    assert!(
        store
            .write(|tx| orbit_automation::checkpoint::commit_state(tx, &baseline, &state, None))
            .unwrap()
    );
    let known = state.associations.clone();
    let calls = Cell::new(0);
    // The first three observations make two attempts, and later observations
    // exercise the five- and thirty-minute boundaries without sleeping.
    for (seconds, expected) in [
        (0, 1),
        (30, 1),
        (60, 2),
        (359, 2),
        (360, 3),
        (2159, 3),
        (2160, 4),
        (4000, 4),
    ] {
        let now = chrono::DateTime::UNIX_EPOCH + chrono::Duration::seconds(seconds);
        let host = LookupHost {
            source: Source::at(history.root.path(), now, &orbit_common::Env::capture()),
            calls: &calls,
            missing: &history.new[2],
        };
        let diagnostic = delivery::evaluate(
            &store,
            &host,
            Evaluation {
                consumer: &state.consumer,
                epoch: &state.epoch,
                trigger: &trigger,
                enabled: true,
                dry_run: false,
                now,
            },
        )
        .unwrap();
        assert_eq!(
            calls.get(),
            expected,
            "provider attempts at {seconds}s respect persisted backoff"
        );
        let persisted = store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&state.consumer))
            .unwrap()
            .unwrap();
        assert_eq!(diagnostic.state.as_ref(), Some(&persisted));
        for (sha, association) in &known {
            assert_eq!(persisted.associations.get(sha), Some(association));
        }
        if expected < 4 {
            assert_eq!(
                persisted.lookup_retries[&history.new[2]].attempts,
                expected as u32
            );
        } else {
            assert!(
                persisted.lookup_retries.is_empty(),
                "a successful identity lookup retires its retry state"
            );
        }
    }
}

// Kernel process cleanup and lock contention fault injection.

#[cfg(target_os = "linux")]
#[test]
fn timed_out_source_reaps_its_leader_and_kills_the_grandchild() {
    const GIT_CEILING_FOR_ISOLATED_CHILD: &str = "ORBIT_TEST_SOURCE_GIT_CEILING";
    // The isolated test child runs from its disposable home, so seed the
    // checkout root from the test runner before re-executing. Keep the value
    // in a test-only variable so the child does not derive it from TMPDIR.
    // A source archive has no checkout ancestor: then there is no checkout
    // to isolate from, and the fixture parent alone is the ceiling.
    let git_ceiling: Option<String> = match std::env::var(GIT_CEILING_FOR_ISOLATED_CHILD) {
        Ok(ceiling) if !ceiling.is_empty() => Some(ceiling),
        _ => std::env::current_dir().ok().and_then(|cwd| {
            cwd.ancestors()
                .find(|path| path.join(".git").exists())
                .and_then(|path| path.to_str().map(str::to_owned))
        }),
    };
    let git_ceiling = git_ceiling.as_deref().unwrap_or("");
    if crate::runtime::run_isolated_test_with_env(
        std::any::type_name_of_val(&timed_out_source_reaps_its_leader_and_kills_the_grandchild),
        &[
            ("GIT_CEILING_DIRECTORIES", git_ceiling),
            (GIT_CEILING_FOR_ISOLATED_CHILD, git_ceiling),
        ],
    ) {
        return;
    }
    // SAFETY: this isolated child adopts orphaned grandchildren so the test
    // can reap them and prove they are gone, even with a non-reaping PID 1.
    assert_eq!(unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1) }, 0);
    let root = tempfile::tempdir().unwrap();
    // Git splits GIT_CEILING_DIRECTORIES on colons. Stop discovery at the
    // checkout, and also at the fixture's parent when that path is UTF-8 and
    // colon-free, so a TMPDIR nested in another repository stays isolated.
    let ceilings = match root.path().parent().and_then(|parent| parent.to_str()) {
        Some(parent) if !parent.contains(':') && !git_ceiling.is_empty() => {
            format!("{git_ceiling}:{parent}")
        }
        Some(parent) if !parent.contains(':') => parent.to_owned(),
        _ => git_ceiling.to_owned(),
    };
    let _git_ceiling = orbit_common::test_env::scoped([
        ("GIT_CEILING_DIRECTORIES", Some(ceilings.as_str())),
        (GIT_CEILING_FOR_ISOLATED_CHILD, Some(git_ceiling)),
    ]);
    let source = Source::new(root.path(), &orbit_common::Env::capture());
    let started = Instant::now();
    let result = source.git(&[
        "-c",
        "alias.timeout-fixture=!sleep 60 & echo \"$PPID $$ $!\" > pids; wait",
        "timeout-fixture",
    ]);
    assert!(matches!(
        result,
        Err(orbit_automation::AutomationError::Deferred(
            DeferredReason::SourceBudget
        ))
    ));
    assert!(started.elapsed() < Duration::from_secs(5));
    let pids = std::fs::read_to_string(root.path().join("pids")).unwrap();
    let pids: Vec<i32> = pids
        .split_whitespace()
        .map(|pid| pid.parse().unwrap())
        .collect();
    assert_eq!(
        pids.len(),
        3,
        "fake command recorded git, shell and grandchild"
    );
    let cleanup_end = Instant::now() + Duration::from_secs(2);
    loop {
        // SAFETY: waitpid probes only the adopted test grandchild, without
        // blocking. kill(pid, 0) checks existence and sends no signal.
        for pid in &pids[1..] {
            unsafe {
                libc::waitpid(*pid, std::ptr::null_mut(), libc::WNOHANG);
            }
        }
        if pids.iter().all(|pid| unsafe { libc::kill(*pid, 0) } == -1) {
            break;
        }
        assert!(
            Instant::now() < cleanup_end,
            "source timeout left a leader or helper alive: {pids:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn held_fetch_lock_consumes_only_the_remaining_source_deadline() {
    use orbit_common::fs::file_lock::{FileLockOptions, acquire_exclusive_file_lock};

    let history = diverged(1, 1);
    let repo = history.root.path();
    git(
        repo,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/example/held.git",
        ],
    );
    let lock = acquire_exclusive_file_lock(
        &repo.join(".git/.orbit-git-fetch.lock"),
        "held fetch fixture",
        FileLockOptions::default(),
    )
    .unwrap();
    use crate::app::automation::source::test_support::with_delivery_source_clock;
    use std::cell::Cell;
    use std::rc::Rc;

    let spent = Rc::new(Cell::new(Duration::ZERO));
    let clock_spent = Rc::clone(&spent);
    let origin = Instant::now();
    with_delivery_source_clock(
        move || origin + clock_spent.get(),
        || {
            let source = Source::new(repo, &orbit_common::Env::capture());
            spent.set(SOURCE_DEADLINE - Duration::from_millis(250));
            let started = Instant::now();
            let result = source.head("main");
            assert!(result.is_err(), "a held lock must defer the fetch");
            assert!(
                matches!(&result, Err(AutomationError::Deferred(reason))
                if reason.to_string().contains("acquiring git fetch lock")),
                "the held fetch lock must cause the deferral: {result:?}"
            );
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "lock wait renewed the full timeout"
            );
            assert!(
                started.elapsed() >= Duration::from_millis(200),
                "the fixture must exercise real lock contention rather than an earlier error"
            );
        },
    );
    drop(lock);
}

/// ORB-25868: once a rate-limit answer holds the host's `graphql` quota, a
/// source pass's provider read defers without running `gh`.
#[test]
fn held_graphql_quota_defers_a_provider_read_without_running_gh() {
    use orbit_tools::github_quota::{self, GithubQuotaPolicy, GithubQuotaStore, RateLimitAnswer};

    let root = tempfile::tempdir().expect("tempdir");
    let records = tempfile::tempdir().expect("tempdir");
    let store = GithubQuotaStore::new(records.path().to_path_buf());
    let policy = GithubQuotaPolicy::default();
    let account = github_quota::inherited_account_key(&orbit_common::Env::capture());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    // Claim this interval's refresh, so the pass reads nothing at all.
    store.refresh_if_due(&policy, &account, now, &|| {
        RateLimitAnswer::Unknown("fixture".into())
    });
    store.record_throttle(
        &policy,
        &account,
        github_quota::RESOURCE_GRAPHQL,
        &orbit_common::ProviderReadThrottle {
            reset_epoch_seconds: Some(now + 600),
            principal: Some("user ID 42".into()),
            ..Default::default()
        },
        now,
    );

    let error = github_quota::with_scoped_guard(store.clone(), policy, || {
        Source::new(root.path(), &orbit_common::Env::capture()).ci_cover_pull_request("#1")
    })
    .expect_err("a held provider read defers");
    assert!(
        matches!(
            &error,
            AutomationError::Deferred(DeferredReason::EvidenceUnavailable(detail))
                if detail.contains("refused locally without calling GitHub")
        ),
        "{error:?}"
    );
    let graphql = store
        .status(&policy, &account, now)
        .resources
        .into_iter()
        .find(|resource| resource.resource == github_quota::RESOURCE_GRAPHQL)
        .expect("graphql status");
    assert_eq!(graphql.calls.background, 0, "no provider read may run");
    assert_eq!(graphql.refused.background, 1);
}

/// ORB-26140: a hold that meets a spent command budget is the timeout
/// deferral and leaves the refusal count unchanged; with budget left the same
/// hold defers as a counted refusal.
#[test]
fn held_quota_refusal_meeting_a_spent_command_budget_defers_as_source_budget_uncounted() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &held_quota_refusal_meeting_a_spent_command_budget_defers_as_source_budget_uncounted,
    )) {
        return;
    }
    use orbit_tools::github_quota::{self, GithubQuotaPolicy, GithubQuotaStore, RateLimitAnswer};

    let policy = GithubQuotaPolicy::default();
    let account = github_quota::inherited_account_key(&orbit_common::Env::capture());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    let held_store = || {
        let records = tempfile::tempdir().expect("tempdir");
        let store = GithubQuotaStore::new(records.path().to_path_buf());
        store.refresh_if_due(&policy, &account, now, &|| {
            RateLimitAnswer::Unknown("fixture".into())
        });
        store.record_throttle(
            &policy,
            &account,
            github_quota::RESOURCE_GRAPHQL,
            &orbit_common::ProviderReadThrottle {
                reset_epoch_seconds: Some(now + 600),
                principal: Some("user ID 42".into()),
                ..Default::default()
            },
            now,
        );
        (records, store)
    };
    let refused = |store: &GithubQuotaStore| {
        store
            .status(&policy, &account, now)
            .resources
            .into_iter()
            .find(|resource| resource.resource == github_quota::RESOURCE_GRAPHQL)
            .expect("graphql status")
            .refused
            .background
    };
    let root = tempfile::tempdir().expect("tempdir");

    let (_within_records, within) = held_store();
    let error = github_quota::with_scoped_guard(within.clone(), policy, || {
        Source::new(root.path(), &orbit_common::Env::capture()).ci_cover_pull_request("#1")
    })
    .expect_err("a held provider read defers");
    assert!(
        matches!(
            &error,
            AutomationError::Deferred(DeferredReason::EvidenceUnavailable(_))
        ),
        "{error:?}"
    );
    assert_eq!(refused(&within), 1);

    // Armed last: the skewed clock stays on this thread afterwards.
    let (_spent_records, spent) = held_store();
    github_quota::advance_deadline_clock_after_next_refusal_decision(
        std::time::Duration::from_secs(120),
    );
    let error = github_quota::with_scoped_guard(spent.clone(), policy, || {
        Source::new(root.path(), &orbit_common::Env::capture()).ci_cover_pull_request("#1")
    })
    .expect_err("a refusal met by a spent budget defers");
    assert!(
        matches!(
            &error,
            AutomationError::Deferred(DeferredReason::SourceBudget)
        ),
        "{error:?}"
    );
    assert_eq!(refused(&spent), 0);
}

/// ORB-25934: a slow `api rate_limit` quota probe is bounded by the source's
/// remaining budget and prevents spawning the original provider command when
/// `SOURCE_DEADLINE` expires during admission.
#[cfg(unix)]
#[test]
fn slow_quota_probe_consuming_source_deadline_prevents_spawning_gh() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &slow_quota_probe_consuming_source_deadline_prevents_spawning_gh,
    )) {
        return;
    }
    use orbit_tools::github_quota::{self, GithubQuotaPolicy, GithubQuotaStore};
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().expect("tempdir");
    let bin = root.path().join("bin");
    std::fs::create_dir_all(&bin).expect("bin dir");
    let gh = bin.join("gh");
    let calls = root.path().join("calls");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\n\
             [ \"$1\" = --warm-up ] && exit 0\n\
             printf '%s\\n' \"$*\" >> '{}'\n\
             if [ \"$*\" = 'api rate_limit' ]; then sleep 30; exit 0; fi\n\
             echo '{{}}'\n",
            calls.display()
        ),
    )
    .expect("write fake gh");
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).expect("chmod");

    let path = std::env::join_paths(
        std::iter::once(bin).chain(
            std::env::var_os("PATH")
                .into_iter()
                .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>()),
        ),
    )
    .expect("join PATH");
    let _env =
        orbit_common::test_env::scoped([("PATH", path.to_str()), (SOURCE_ELAPSED_ENV, None)]);

    let records = tempfile::tempdir().expect("tempdir");
    let store = GithubQuotaStore::new(records.path().to_path_buf());
    let policy = GithubQuotaPolicy::default();
    // A known record whose refresh is due, so the admission probe runs and the
    // source budget clips it. The clipped probe must leave the record as it
    // was, and the read admitted past its budget must not be charged to it.
    let epoch_now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs())
    };
    let account = github_quota::inherited_account_key(&orbit_common::Env::capture());
    let seeded_at = epoch_now() - 10_000;
    store.refresh_if_due(&policy, &account, seeded_at, &|| {
        let quota = |remaining| github_quota::ObservedQuota {
            limit: 5000,
            remaining,
            reset_epoch_seconds: seeded_at + 20_000,
        };
        github_quota::RateLimitAnswer::Known(
            [github_quota::RESOURCE_CORE, github_quota::RESOURCE_GRAPHQL]
                .into_iter()
                .map(|resource| (resource.to_string(), quota(4000)))
                .collect(),
        )
    });

    let spent = std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO));
    let clock_spent = std::rc::Rc::clone(&spent);
    let origin = Instant::now();
    let probe_seen = std::rc::Rc::new(std::cell::Cell::new(false));
    let observed = std::rc::Rc::clone(&probe_seen);
    let probe_spent = std::rc::Rc::clone(&spent);
    let error = with_delivery_source_clock(
        move || origin + clock_spent.get(),
        || {
            let source = Source::new(root.path(), &orbit_common::Env::capture());
            spent.set(SOURCE_DEADLINE - Duration::from_millis(80));
            github_quota::with_simulated_clipped_probe(
                move |probe| {
                    assert_eq!(probe.args, ["api", "rate_limit"]);
                    assert!(
                        matches!(probe.timeout_ms, Some(ms) if (1..=80).contains(&ms)),
                        "probe timeout must be clipped to the remaining source budget: {:?}",
                        probe.timeout_ms
                    );
                    observed.set(true);
                    probe_spent.set(SOURCE_DEADLINE);
                },
                || {
                    github_quota::with_scoped_guard(store.clone(), policy, || {
                        source.ci_cover_pull_request("#1")
                    })
                },
            )
        },
    )
    .expect_err("slow probe exhausting source deadline must defer");

    assert!(
        probe_seen.get(),
        "quota refresh must attempt the rate-limit probe"
    );
    assert!(
        matches!(
            error,
            AutomationError::Deferred(DeferredReason::SourceDeadline)
        ),
        "expected SourceDeadline, got {error:?}"
    );
    let recorded = std::fs::read_to_string(&calls).unwrap_or_default();
    assert_eq!(
        recorded.lines().collect::<Vec<_>>(),
        Vec::<&str>::new(),
        "expired quota probe must prevent spawning gh pr view"
    );
    let status = store.status(&policy, &account, epoch_now());
    for resource in &status.resources {
        assert_eq!(
            (resource.remaining, resource.calls.background),
            (Some(4000), 0),
            "a read admitted past its budget must leave the known record uncharged: {resource:?}"
        );
    }
}

/// Lane L5: an auto-task source's `gh` child is spawned with the cleared `gh`
/// environment, not this process's; provider keys never reach it.
#[cfg(unix)]
#[test]
fn source_gh_children_get_only_the_gh_environment() {
    let root = tempfile::tempdir().expect("tempdir");
    let gh = orbit_tools::github_quota::FixtureGh::create(root.path(), false).expect("fake gh");
    let env = orbit_common::Env::from_vars([
        (
            "PATH".to_string(),
            format!("{}:/usr/bin:/bin", root.path().display()),
        ),
        ("HOME".to_string(), root.path().display().to_string()),
        ("GH_TOKEN".to_string(), "operator-token".to_string()),
        ("ANTHROPIC_API_KEY".to_string(), "provider-key".to_string()),
        ("ORBIT_TASK_ID".to_string(), "ORB-1".to_string()),
    ]);
    let source = Source::new(root.path(), &env);
    source.ci_cover_pull_request("#1").expect("fake gh answers");
    assert_eq!(
        gh.calls(),
        ["pr view #1 --json state,mergeCommit,url"],
        "the source ran gh"
    );
    assert!(
        gh.last_environment_names()
            .iter()
            .any(|name| name == "GH_TOKEN")
    );
    assert_eq!(
        gh.last_environment_outside_gh_allowlist(),
        Vec::<String>::new()
    );
}

#[cfg(unix)]
#[test]
fn source_app_token_contention_respects_command_budget_without_spawning_gh() {
    use orbit_common::env::GithubApp;
    use orbit_common::fs::io::{FileLockOptions, hold_exclusive_file_lock_options};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let root = tempfile::tempdir().expect("tempdir");
    let gh = orbit_tools::github_quota::FixtureGh::create(root.path(), false).expect("fake gh");
    let global_dir = root.path().join("global");
    let app_dir = global_dir.join("state/github-app");
    std::fs::create_dir_all(&app_dir).unwrap();
    std::fs::set_permissions(&app_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let app = GithubApp {
        client_id: "Iv1.test".into(),
        installation_id: 99,
        private_key: root.path().join("missing.pem"),
        global_dir,
    };
    let lock_target = app_dir.join("installation-99.json");
    let (ready_tx, ready_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _lock = hold_exclusive_file_lock_options(
            &lock_target,
            "contending app refresh",
            FileLockOptions::default(),
        )
        .unwrap();
        ready_tx.send(()).unwrap();
        let _ = release_rx.recv_timeout(Duration::from_secs(30));
    });
    ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    let env = orbit_common::Env::from_vars([
        (
            "PATH".to_string(),
            format!("{}:/usr/bin:/bin", root.path().display()),
        ),
        ("HOME".to_string(), root.path().display().to_string()),
    ])
    .with_github(Some(app), Some("test"));

    let spent = std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO));
    let clock_spent = std::rc::Rc::clone(&spent);
    let origin = Instant::now();
    let started = Instant::now();
    let err = with_delivery_source_clock(
        move || origin + clock_spent.get(),
        || {
            let source = Source::new(root.path(), &env);
            spent.set(SOURCE_DEADLINE - Duration::from_millis(80));
            source.ci_cover_pull_request("#1")
        },
    )
    .expect_err("contended App lock must expire source deadline");
    let elapsed = started.elapsed();
    drop(release_tx);
    holder.join().unwrap();

    assert!(
        elapsed < Duration::from_secs(2),
        "source App lock wait must stop at 80 ms budget, took {elapsed:?}"
    );
    assert!(
        matches!(
            err,
            AutomationError::Deferred(DeferredReason::SourceDeadline)
        ),
        "expected SourceDeadline, got {err:?}"
    );
    assert!(
        gh.calls().is_empty(),
        "expired App lock must not spawn gh: {:?}",
        gh.calls()
    );
}

#[cfg(unix)]
#[test]
fn source_command_retry_evicts_rejected_replacement_without_removing_other_credential() {
    use orbit_common::env::GithubApp;
    use orbit_tools::github_auth::app::seed_installation_cache;
    use std::os::unix::fs::PermissionsExt;

    let cases = [
        (
            "second 401 evicts replacement token B",
            "gh: Bad credentials (HTTP 401)",
            None,
            None,
        ),
        (
            "second 401 preserves concurrent credential C",
            "gh: Bad credentials (HTTP 401)",
            Some("token-c"),
            Some("token-c"),
        ),
        (
            "second 403 preserves replacement token B",
            "gh: Resource not accessible by integration (HTTP 403)",
            None,
            Some("token-b"),
        ),
        (
            "second 502 preserves replacement token B",
            "HTTP 502: Bad Gateway",
            None,
            Some("token-b"),
        ),
    ];

    for (label, second_diagnostic, swap_to_c, expected_cached) in cases {
        let root = tempfile::tempdir().expect("tempdir");
        let global_dir = root.path().join("global");
        let app_dir = global_dir.join("state/github-app");
        std::fs::create_dir_all(&app_dir).unwrap();
        std::fs::set_permissions(&app_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let app = GithubApp {
            client_id: "Iv1.test".into(),
            installation_id: 99,
            private_key: root.path().join("unused.pem"),
            global_dir,
        };
        let cache_path = app_dir.join("installation-99.json");
        let record_b = root.path().join("record-b");
        let record_c = root.path().join("record-c");
        let calls = root.path().join("calls");

        seed_installation_cache(&app, "token-b").unwrap();
        std::fs::copy(&cache_path, &record_b).unwrap();
        if let Some(token_c) = swap_to_c {
            seed_installation_cache(&app, token_c).unwrap();
            std::fs::copy(&cache_path, &record_c).unwrap();
        }
        seed_installation_cache(&app, "token-a").unwrap();

        let swap_c_cmd = if swap_to_c.is_some() {
            format!("cp '{}' '{}'\n", record_c.display(), cache_path.display())
        } else {
            String::new()
        };
        let gh = root.path().join("gh");
        std::fs::write(
            &gh,
            format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$GH_TOKEN\" >> '{}'\n\
                 if [ \"$GH_TOKEN\" = token-a ]; then\n\
                   cp '{}' '{}'\n\
                   echo 'gh: Bad credentials (HTTP 401)' >&2\n\
                   exit 1\n\
                 fi\n\
                 {swap_c_cmd}\
                 echo '{second_diagnostic}' >&2\n\
                 exit 1\n",
                calls.display(),
                record_b.display(),
                cache_path.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();

        let env = orbit_common::Env::from_vars([
            (
                "PATH".to_string(),
                format!("{}:/usr/bin:/bin", root.path().display()),
            ),
            ("HOME".to_string(), root.path().display().to_string()),
        ])
        .with_github(Some(app), Some("test"));

        let source = Source::new(root.path(), &env);
        let error = source.ci_cover_pull_request("#1").expect_err(label);
        assert!(
            matches!(
                &error,
                AutomationError::Deferred(DeferredReason::EvidenceUnavailable(detail))
                    if detail.contains(second_diagnostic)
            ),
            "{label}: expected EvidenceUnavailable containing `{second_diagnostic}`, got {error:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&calls).unwrap(),
            "token-a\ntoken-b\n",
            "{label}: must stop after two spawns"
        );
        let cached = std::fs::read_to_string(&cache_path).unwrap();
        match expected_cached {
            None => assert_eq!(cached, "{}", "{label}"),
            Some(token) => assert!(
                cached.contains(token),
                "{label}: expected `{token}` to survive, got {cached}"
            ),
        }
    }
}

#[cfg(unix)]
#[test]
fn observe_matches_github_full_name_case_insensitively() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().expect("tempdir");
    let repo = root.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let run_git = |args: &[&str]| -> String {
        let out = std::process::Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    run_git(&["init", "-b", "main"]);
    run_git(&["config", "user.name", "Orbit Test"]);
    run_git(&["config", "user.email", "orbit@example.test"]);
    run_git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/OwnerOrg/OrbitRepo.git",
    ]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    run_git(&["add", "a.txt"]);
    run_git(&["commit", "-m", "base"]);
    let base_sha = run_git(&["rev-parse", "HEAD"]);
    let base_tree = run_git(&["rev-parse", "HEAD^{tree}"]);
    std::fs::write(repo.join("a.txt"), "two\n").unwrap();
    run_git(&["add", "a.txt"]);
    run_git(&["commit", "-m", "merged pr"]);
    let head_sha = run_git(&["rev-parse", "HEAD"]);
    run_git(&["update-ref", "refs/remotes/origin/main", &head_sha]);

    // Fake `gh` returning lowercase `ownerorg/orbitrepo` (different case from remote URL).
    let bin = root.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let gh = bin.join("gh");
    let pr_json = serde_json::json!([{
        "number": 42,
        "html_url": "https://github.com/ownerorg/orbitrepo/pull/42",
        "merged_at": "2026-10-04T12:00:00Z",
        "merge_commit_sha": head_sha,
        "base": {
            "ref": "main",
            "repo": { "full_name": "ownerorg/orbitrepo" }
        },
        "head": { "ref": "orbit/ORB-1" },
        "title": "Fix bug",
        "body": "Delivers ORB-1."
    }]);
    std::fs::write(&gh, format!("#!/bin/sh\necho '{}'\n", pr_json)).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();

    let env = orbit_common::Env::from_vars([
        (
            "PATH".to_string(),
            format!("{}:/usr/bin:/bin", bin.display()),
        ),
        ("HOME".to_string(), root.path().display().to_string()),
    ]);

    let rev = orbit_types::workflow::automation::SourceRevision {
        commit: base_sha,
        tree: base_tree,
    };
    let state = AutomationState {
        members: None,
        consumer: "m/ws/auto-task/review".into(),
        epoch: "e".into(),
        trigger: None,
        repository: "OwnerOrg/OrbitRepo".into(),
        branch: "main".into(),
        generation: 0,
        baseline: rev.clone(),
        observed: rev.clone(),
        covered: rev,
        pending_commits: vec![],
        pending: vec![],
        waived: vec![],
        excluded: vec![],
        unresolved: Default::default(),
        associations: Default::default(),
        lookup_retries: Default::default(),
        risk_classifications: Default::default(),
        security_lookahead: None,
        active: None,
        stall: None,
    };
    let source = Source::read_only(&repo, &env);
    let page = source.observe("main", &state).expect("observe");
    assert_eq!(
        page.deliveries.len(),
        1,
        "case-insensitive GitHub full_name must match merged PR: {page:?}"
    );
    assert_eq!(page.deliveries[0].commits, vec![head_sha]);
}

#[cfg(unix)]
#[test]
fn release_survey_peels_annotated_tags_to_commits() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().expect("tempdir");
    let repo = root.path().join("repo");
    let bin = root.path().join("bin");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let real_git = String::from_utf8(
        std::process::Command::new("which")
            .arg("git")
            .output()
            .expect("which git")
            .stdout,
    )
    .expect("utf-8 git path")
    .trim()
    .to_string();

    let run_git = |args: &[&str]| -> String {
        let out = std::process::Command::new(&real_git)
            .current_dir(&repo)
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    run_git(&["init", "-b", "main"]);
    run_git(&["config", "user.name", "Orbit Test"]);
    run_git(&["config", "user.email", "orbit@example.test"]);
    std::fs::write(repo.join("f.txt"), "1\n").unwrap();
    run_git(&["add", "f.txt"]);
    run_git(&["commit", "-m", "v1 commit"]);
    let tag_commit = run_git(&["rev-parse", "HEAD"]);
    run_git(&["tag", "-a", "v1.0.0", "-m", "release v1"]);
    std::fs::write(repo.join("f.txt"), "2\n").unwrap();
    run_git(&["add", "f.txt"]);
    run_git(&["commit", "-m", "post-release change"]);
    let pinned_commit = run_git(&["rev-parse", "HEAD"]);
    run_git(&["branch", "release", &pinned_commit]);

    // A later commit tagged v2.0.0 and a follow-up commit that `refs/heads/release`
    // advances to right after `rev-parse release^{commit}` returns.
    std::fs::write(repo.join("f.txt"), "3\n").unwrap();
    run_git(&["add", "f.txt"]);
    run_git(&["commit", "-m", "v2 commit"]);
    run_git(&["tag", "-a", "v2.0.0", "-m", "release v2"]);
    std::fs::write(repo.join("f.txt"), "4\n").unwrap();
    run_git(&["add", "f.txt"]);
    run_git(&["commit", "-m", "after v2"]);
    let moved_commit = run_git(&["rev-parse", "HEAD"]);

    let log_path = root.path().join("git-args.log");
    let shim = bin.join("git");
    std::fs::write(
        &shim,
        format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> '{log}'\n\
             out=$('{real_git}' \"$@\")\n\
             status=$?\n\
             if [ \"$status\" -ne 0 ]; then\n\
               exit \"$status\"\n\
             fi\n\
             case \"$*\" in\n\
               *'rev-parse --verify --end-of-options release^{{commit}}'*)\n\
                 '{real_git}' update-ref refs/heads/release '{moved_commit}'\n\
                 ;;\n\
               *'rev-parse --verify --end-of-options v1.0.0^{{commit}}'*)\n\
                 '{real_git}' tag -f -a v1.0.0 -m 'moved v1' '{pinned_commit}' >/dev/null\n\
                 ;;\n\
             esac\n\
             printf '%s\\n' \"$out\"\n",
            log = log_path.display(),
            real_git = real_git,
            moved_commit = moved_commit,
            pinned_commit = pinned_commit,
        ),
    )
    .unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o700)).unwrap();

    // Verify the parent unpeeled command sequence against the same shim sees the
    // moved refs (`v2.0.0` and `after v2`) instead of the pinned snapshot.
    let shim_git = |args: &[&str]| -> String {
        let out = std::process::Command::new(&shim)
            .current_dir(&repo)
            .args(args)
            .output()
            .expect("shim git");
        assert!(
            out.status.success(),
            "shim git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let _ = shim_git(&[
        "rev-parse",
        "--verify",
        "--end-of-options",
        "release^{commit}",
    ]);
    let old_tag = shim_git(&[
        "tag",
        "--merged",
        "release",
        "--list",
        "v*",
        "--sort=-version:refname",
    ]);
    assert_eq!(
        old_tag.lines().next(),
        Some("v2.0.0"),
        "parent unpeeled `tag --merged release` observes the moved branch: {old_tag}"
    );
    let old_log = shim_git(&[
        "log",
        "--no-merges",
        "--reverse",
        "--pretty=%H%x09%s",
        "v2.0.0..release",
    ]);
    assert!(
        old_log.contains(&moved_commit),
        "parent unpeeled `log v2.0.0..release` observes the moved branch: {old_log}"
    );

    // Reset refs and exercise `Source::release_survey("release")` through the shim.
    run_git(&["update-ref", "refs/heads/release", &pinned_commit]);
    run_git(&["tag", "-f", "-a", "v1.0.0", "-m", "release v1", &tag_commit]);
    std::fs::remove_file(&log_path).unwrap();

    let env = orbit_common::Env::from_vars([
        (
            "PATH".to_string(),
            format!("{}:/usr/bin:/bin", bin.display()),
        ),
        ("HOME".to_string(), root.path().display().to_string()),
    ]);
    let source = Source::read_only(&repo, &env);
    let survey = source.release_survey("release").expect("release survey");
    assert_eq!(survey.latest_tag.as_deref(), Some("v1.0.0"));
    assert_eq!(
        survey.latest_tag_revision.as_deref(),
        Some(tag_commit.as_str())
    );
    assert_eq!(survey.commits.len(), 1);
    assert_eq!(survey.commits[0].sha, pinned_commit);
    assert_eq!(survey.commits[0].subject, "post-release change");

    let recorded = std::fs::read_to_string(&log_path).unwrap();
    assert!(
        recorded.contains(&format!("tag --merged {pinned_commit} --list v*")),
        "release_survey must pass peeled pinned commit to `git tag --merged`: {recorded}"
    );
    assert!(
        recorded.contains(&format!(
            "log --no-merges --reverse --pretty=%H%x09%s --end-of-options {tag_commit}..{pinned_commit}"
        )),
        "release_survey must pass --end-of-options and peeled SHAs to `git log`: {recorded}"
    );
}

#[cfg(unix)]
#[test]
fn non_retry_invalidate_timeout_maps_to_source_deadline_not_evidence_unavailable() {
    use orbit_common::env::GithubApp;
    use orbit_tools::github_auth::app::seed_installation_cache;
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().expect("tempdir");
    let global_dir = root.path().join("global");
    let app_dir = global_dir.join("state/github-app");
    std::fs::create_dir_all(&app_dir).unwrap();
    std::fs::set_permissions(&app_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let app = GithubApp {
        client_id: "Iv1.test".into(),
        installation_id: 77,
        private_key: root.path().join("unused.pem"),
        global_dir,
    };
    seed_installation_cache(&app, "token-a").unwrap();

    // Fake `gh` fails with 401 on the first call, and fails again with 401 on
    // the second (non-retry) call while spending the source deadline so
    // `invalidate_diagnostic_by_deadline` sees an expired deadline.
    let gh = root.path().join("gh");
    let cache_path = app_dir.join("installation-77.json");
    let record_b = root.path().join("record-b");
    seed_installation_cache(&app, "token-b").unwrap();
    std::fs::copy(&cache_path, &record_b).unwrap();
    seed_installation_cache(&app, "token-a").unwrap();
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\n\
             if [ \"$GH_TOKEN\" = token-a ]; then\n\
               cp '{}' '{}'\n\
               echo 'gh: Bad credentials (HTTP 401)' >&2\n\
               exit 1\n\
             fi\n\
             echo 'gh: Bad credentials (HTTP 401)' >&2\n\
             exit 1\n",
            record_b.display(),
            cache_path.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();

    // Hold the github-app installation cache lock? Simpler: spend the clock
    // right before the second call finishes or lock the cache file. Actually
    // `invalidate_diagnostic_by_deadline` checks `deadline.is_some_and(expired)`
    // before touching the lock, so advancing the clock past the deadline is
    // deterministic via `with_delivery_source_clock`.
    let env = orbit_common::Env::from_vars([
        (
            "PATH".to_string(),
            format!("{}:/usr/bin:/bin", root.path().display()),
        ),
        ("HOME".to_string(), root.path().display().to_string()),
    ])
    .with_github(Some(app), Some("test"));

    let origin = Instant::now();
    let calls = std::cell::Cell::new(0usize);
    let error = with_delivery_source_clock(
        move || {
            let n = calls.get();
            calls.set(n + 1);
            // Keep the first call and retry admission within SOURCE_DEADLINE,
            // then advance past SOURCE_DEADLINE for the second (non-retry)
            // call's budget check.
            if n < 8 {
                origin
            } else {
                origin + SOURCE_DEADLINE
            }
        },
        || Source::new(root.path(), &env).ci_cover_pull_request("#1"),
    )
    .expect_err("expired non-retry invalidate diagnostic must defer");

    assert!(
        matches!(
            error,
            AutomationError::Deferred(
                DeferredReason::SourceDeadline | DeferredReason::SourceBudget
            )
        ),
        "expected SourceDeadline or SourceBudget, got {error:?}"
    );
}
