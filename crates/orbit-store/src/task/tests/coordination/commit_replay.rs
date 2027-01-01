//! ORB-16389: a claim commit applies after its admission section has
//! released the partition, under its task's bundle lock and commit lease. A
//! committer that dies between its decision and the end of its apply leaves
//! a committed journal row and a dead lease, or no lease at all once a host
//! crash has lost the lease's name. The partition must converge to the
//! committed state, and nothing may use the half-applied bundle first.
//! Journal retention must not take that committed row away.

use chrono::{TimeDelta, Utc};
use orbit_common::fs::io::FileLockOptions;
use std::time::Duration;

use super::claim_section::Owner;
use crate::boundary::apply_fault::{self, Fault};
use crate::contract::{ExecutionClaimPhase, RetentionWorkspaceScope, TaskCommitJournalState};
use crate::repository::task_bundle::COMMIT_LEASE_DIR;

/// The partition's commit leases, by name.
pub(super) fn leases(owner: &Owner) -> Vec<std::path::PathBuf> {
    match std::fs::read_dir(owner.boundary.partition_dir.join(COMMIT_LEASE_DIR)) {
        Ok(entries) => entries
            .map(|entry| entry.expect("lease entry").path())
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("read lease dir: {error}"),
    }
}

/// The event names a bind appended past `before` history entries.
fn appended(owner: &Owner, task_id: &str, before: usize) -> Vec<String> {
    owner
        .tasks
        .get_task_row_bare(task_id, false)
        .expect("read")
        .expect("task")
        .history
        .into_iter()
        .skip(before)
        .map(|entry| entry.event)
        .collect()
}

fn history_len(owner: &Owner, task_id: &str) -> usize {
    owner
        .tasks
        .get_task_row_bare(task_id, false)
        .expect("read")
        .expect("task")
        .history
        .len()
}

/// Criterion: a bind whose committer dies after its decision, before its
/// apply or with only its history appended, converges on the next read to
/// the state an uninterrupted bind leaves: its claim running, its envelope
/// bound, its history appended exactly once, its journal settled and its
/// lease gone. Until then the bundle refuses readers and writers.
#[test]
fn a_bind_interrupted_after_its_decision_converges_to_the_committed_state() {
    let reference = Owner::open(1);
    let admitted = reference.admit("crash");
    let before = history_len(&reference, &admitted.claim.task_id);
    admitted.bind(&reference.boundary);
    let expected = appended(&reference, &admitted.claim.task_id, before);
    assert!(!expected.is_empty(), "a bind appends history");

    for fault in [Fault::BeforeApply, Fault::AfterEvents] {
        let owner = Owner::open(1);
        let admitted = owner.admit("crash");
        let task_id = admitted.claim.task_id.clone();
        let before = history_len(&owner, &task_id);

        apply_fault::set(fault);
        admitted
            .try_bind(&owner.boundary)
            .expect_err("the committer dies in its apply");
        assert_eq!(
            leases(&owner).len(),
            1,
            "{fault:?}: the dead committer leaves its lease"
        );
        owner
            .boundary
            .bundle_store
            .read_bundle_lightweight(&task_id)
            .expect_err("a bundle read is refused until the commit replays");
        owner
            .boundary
            .bundle_store
            .with_bundle_write_lock(&task_id, || Ok(()))
            .expect_err("a bundle write is refused until the commit replays");

        // Any read through the store settles the partition first.
        assert_eq!(
            appended(&owner, &task_id, before),
            expected,
            "{fault:?}: the replay appends the bind's history exactly once"
        );
        let row = owner
            .tasks
            .get_task_row_bare(&task_id, false)
            .expect("read")
            .expect("task");
        assert_eq!(row.task.job_run_id.as_deref(), Some("leaf-crash"));
        assert!(
            owner
                .boundary
                .store
                .unsettled_task_commit_journal(owner.boundary.workspace_id())
                .expect("journal")
                .is_empty(),
            "{fault:?}: the replay settles the journal"
        );
        assert!(
            leases(&owner).is_empty(),
            "{fault:?}: the replay clears the lease"
        );

        // The claim's receipt replays the committed outcome.
        assert_eq!(
            admitted.bind(&owner.boundary).phase,
            ExecutionClaimPhase::Running
        );
        assert_eq!(appended(&owner, &task_id, before), expected);
    }
}

/// Criterion: a host crash can lose a lease's name, which is not durable,
/// while the decision it guarded survives. Opening the partition's boundary,
/// as every process does before it reads, replays that decision.
#[test]
fn opening_a_boundary_replays_a_decision_whose_lease_was_lost() {
    let owner = Owner::open(1);
    let admitted = owner.admit("lost");
    let task_id = admitted.claim.task_id.clone();
    let before = history_len(&owner, &task_id);

    apply_fault::set(Fault::BeforeApply);
    admitted
        .try_bind(&owner.boundary)
        .expect_err("the committer dies before its apply");
    for lease in leases(&owner) {
        std::fs::remove_file(lease).expect("lose the lease");
    }

    let reopened = owner.boundary_with(FileLockOptions {
        timeout: Duration::from_secs(10),
        ..FileLockOptions::default()
    });
    assert!(
        reopened
            .store
            .unsettled_task_commit_journal(reopened.workspace_id())
            .expect("journal")
            .is_empty(),
        "opening the boundary settles the orphaned decision"
    );
    assert!(
        !appended(&owner, &task_id, before).is_empty(),
        "the replay applied the bind's history"
    );
}

/// Criterion: journal retention deletes only applied decisions. A decision a
/// dead committer left committed survives the pass however old it is, and
/// the next read still replays it to the committed state.
#[test]
fn journal_retention_keeps_an_interrupted_decision_for_its_replay() {
    let owner = Owner::open(2);
    let settled = owner.admit("settled");
    settled.bind(&owner.boundary);
    let admitted = owner.admit("crash");
    let task_id = admitted.claim.task_id.clone();
    let before = history_len(&owner, &task_id);
    apply_fault::set(Fault::BeforeApply);
    admitted
        .try_bind(&owner.boundary)
        .expect_err("the committer dies before its apply");

    // Age every row, the unsettled one oldest, so neither its age nor its
    // recency protects it: only its state does.
    let store = &owner.boundary.store;
    let applied_at = (Utc::now() - TimeDelta::days(400)).to_rfc3339();
    let unsettled_at = (Utc::now() - TimeDelta::days(500)).to_rfc3339();
    store
        .connection()
        .lock()
        .expect("store connection")
        .execute(
            "UPDATE task_commit_journal \
             SET created_at = CASE WHEN state = 'applied' THEN ?1 ELSE ?2 END, \
                 applied_at = CASE WHEN state = 'applied' THEN ?1 END",
            [&applied_at, &unsettled_at],
        )
        .expect("age the journal");
    let scope = RetentionWorkspaceScope {
        workspace_id: owner.boundary.workspace_id(),
        legacy_ids: None,
    };
    let plan = store
        .read()
        .unwrap()
        .retention()
        .journal_candidates(scope, Utc::now())
        .expect("plan");
    assert!(
        !plan.journal_ids.is_empty(),
        "the settled claim's earlier decisions are selected"
    );
    assert_eq!(
        store
            .write(|tx| tx
                .retention()
                .delete_applied_journal_rows(&plan.journal_ids))
            .expect("prune"),
        plan.journal_ids.len()
    );
    let unsettled = store
        .unsettled_task_commit_journal(owner.boundary.workspace_id())
        .expect("journal");
    assert_eq!(unsettled.len(), 1, "the interrupted decision survives");
    assert_eq!(unsettled[0].state, TaskCommitJournalState::Committed);
    assert_eq!(unsettled[0].task_id, task_id);

    // The next read replays it exactly as it would have without the pass.
    assert!(
        !appended(&owner, &task_id, before).is_empty(),
        "the replay applied the bind's history"
    );
    let row = owner
        .tasks
        .get_task_row_bare(&task_id, false)
        .expect("read")
        .expect("task");
    assert_eq!(row.task.job_run_id.as_deref(), Some("leaf-crash"));
    assert!(
        store
            .unsettled_task_commit_journal(owner.boundary.workspace_id())
            .expect("journal")
            .is_empty(),
        "the replay settles the journal"
    );
    assert_eq!(
        admitted.bind(&owner.boundary).phase,
        ExecutionClaimPhase::Running,
        "the claim's receipt replays the committed outcome"
    );
    assert_eq!(
        settled.bind(&owner.boundary).phase,
        ExecutionClaimPhase::Running,
        "a claim whose decisions were pruned still replays its receipt"
    );
}

#[test]
fn a_commit_interrupted_during_tail_repair_replays_once_and_settles() {
    use crate::TaskHistoryRepository;
    use crate::contract::{ClaimEvidence, ClaimMutation};
    use crate::driver::file::task_bundle::bundle_io::jsonl_append_fault;
    use orbit_types::task::{TASK_COMMENTS_FILE_NAME, TASK_EVENTS_FILE_NAME};

    let reference = Owner::open(1);
    let ref_admitted = reference.admit("ref");
    let before_bind = history_len(&reference, &ref_admitted.claim.task_id);
    ref_admitted.bind(&reference.boundary);
    let expected_bind = appended(&reference, &ref_admitted.claim.task_id, before_bind);
    reference
        .boundary
        .mutate_execution_claim(
            Some(&ref_admitted.worker()),
            "ref-seed",
            &ClaimMutation::Evidence(ClaimEvidence {
                comment: Some("existing".into()),
                ..Default::default()
            }),
        )
        .expect("seed existing comment");
    let before_evidence = history_len(&reference, &ref_admitted.claim.task_id);
    reference
        .boundary
        .mutate_execution_claim(
            Some(&ref_admitted.worker()),
            "ref-evidence",
            &ClaimMutation::Evidence(ClaimEvidence {
                comment: Some("settled comment".into()),
                ..Default::default()
            }),
        )
        .expect("reference evidence");
    let expected_evidence = appended(&reference, &ref_admitted.claim.task_id, before_evidence);
    assert!(!expected_bind.is_empty());
    assert!(!expected_evidence.is_empty());

    let comments_of = |owner: &Owner, task_id: &str| -> Vec<String> {
        TaskHistoryRepository {
            store: std::sync::Arc::clone(&owner.tasks),
        }
        .get_task_comments(task_id)
        .expect("read comments")
        .expect("task exists")
        .into_iter()
        .map(|comment| comment.message)
        .collect()
    };

    for partial_bytes in [0usize, 12] {
        // 1. Bind interrupted during events.jsonl tail repair.
        let owner = Owner::open(1);
        let admitted = owner.admit("torn-bind");
        let task_id = admitted.claim.task_id.clone();
        let bundle_dir = owner
            .boundary
            .bundle_store
            .bundle_path(&task_id)
            .expect("bundle dir");
        let events_path = bundle_dir.join(TASK_EVENTS_FILE_NAME);
        let before = history_len(&owner, &task_id);
        let mut raw_events = std::fs::read(&events_path).expect("read events");
        raw_events.extend_from_slice(b"{\"event\":\"torn");
        std::fs::write(&events_path, raw_events).expect("write torn events tail");

        jsonl_append_fault::set(events_path.clone(), partial_bytes);
        admitted
            .try_bind(&owner.boundary)
            .expect_err("bind interrupted during events tail repair");
        assert_eq!(leases(&owner).len(), 1);
        owner
            .boundary
            .bundle_store
            .read_bundle_lightweight(&task_id)
            .expect_err("bundle read refused until replay");

        assert_eq!(
            appended(&owner, &task_id, before),
            expected_bind,
            "partial={partial_bytes}: bind events replay once"
        );
        assert!(leases(&owner).is_empty());
        assert!(
            owner
                .boundary
                .store
                .unsettled_task_commit_journal(owner.boundary.workspace_id())
                .expect("journal")
                .is_empty()
        );
        assert_eq!(
            admitted.bind(&owner.boundary).phase,
            ExecutionClaimPhase::Running
        );
        assert_eq!(appended(&owner, &task_id, before), expected_bind);

        // 2. Claim evidence interrupted during comments.jsonl tail repair (with
        //    pre-existing torn tails on both events.jsonl and comments.jsonl).
        owner
            .boundary
            .mutate_execution_claim(
                Some(&admitted.worker()),
                "seed-existing",
                &ClaimMutation::Evidence(ClaimEvidence {
                    comment: Some("existing".into()),
                    ..Default::default()
                }),
            )
            .expect("seed existing comment");
        let comments_path = bundle_dir.join(TASK_COMMENTS_FILE_NAME);
        let mut raw_comments = std::fs::read(&comments_path).expect("read comments");
        raw_comments.extend_from_slice(b"{\"body\":\"caf\xC3");
        std::fs::write(&comments_path, raw_comments).expect("write torn comments tail");
        let mut raw_events = std::fs::read(&events_path).expect("read events");
        raw_events.extend_from_slice(b"{\"event\":\"torn");
        std::fs::write(&events_path, raw_events).expect("write torn events tail");
        let before_ev = history_len(&owner, &task_id);

        jsonl_append_fault::set(comments_path.clone(), partial_bytes);
        owner
            .boundary
            .mutate_execution_claim(
                Some(&admitted.worker()),
                "torn-evidence",
                &ClaimMutation::Evidence(ClaimEvidence {
                    comment: Some("settled comment".into()),
                    ..Default::default()
                }),
            )
            .expect_err("evidence interrupted during comments tail repair");
        assert_eq!(leases(&owner).len(), 1);

        assert_eq!(
            appended(&owner, &task_id, before_ev),
            expected_evidence,
            "partial={partial_bytes}: evidence events replay once"
        );
        assert_eq!(
            comments_of(&owner, &task_id),
            vec!["existing", "settled comment"],
            "partial={partial_bytes}: evidence comment replays once"
        );
        assert!(leases(&owner).is_empty());
        assert!(
            owner
                .boundary
                .store
                .unsettled_task_commit_journal(owner.boundary.workspace_id())
                .expect("journal")
                .is_empty()
        );
        let replayed = owner
            .boundary
            .mutate_execution_claim(
                Some(&admitted.worker()),
                "torn-evidence",
                &ClaimMutation::Evidence(ClaimEvidence {
                    comment: Some("settled comment".into()),
                    ..Default::default()
                }),
            )
            .expect("replay receipt");
        assert_eq!(replayed.phase, ExecutionClaimPhase::Running);
        assert_eq!(
            comments_of(&owner, &task_id),
            vec!["existing", "settled comment"]
        );
    }
}

#[test]
fn damaged_committed_log_prefix_refuses_replay_without_apply_effects() {
    use crate::TaskHistoryRepository;
    use crate::contract::{ClaimEvidence, ClaimMutation};
    use orbit_types::task::{TASK_COMMENTS_FILE_NAME, TASK_EVENTS_FILE_NAME};
    use std::collections::BTreeMap;

    for log in [TASK_EVENTS_FILE_NAME, TASK_COMMENTS_FILE_NAME] {
        for short in [true, false] {
            let owner = Owner::open(1);
            let admitted = owner.admit("damaged");
            admitted.bind(&owner.boundary);
            let task_id = &admitted.claim.task_id;
            owner
                .boundary
                .mutate_execution_claim(
                    Some(&admitted.worker()),
                    "seed-comment",
                    &ClaimMutation::Evidence(ClaimEvidence {
                        comment: Some("existing".into()),
                        ..Default::default()
                    }),
                )
                .expect("seed comment");
            let before_history = history_len(&owner, task_id);
            let bundle = owner
                .boundary
                .bundle_store
                .bundle_path(task_id)
                .expect("bundle");
            let log_path = bundle.join(log);
            let original = std::fs::read(&log_path).expect("read log");
            assert!(original.len() > 1);
            assert_eq!(original.last(), Some(&b'\n'));

            apply_fault::set(Fault::BeforeApply);
            owner
                .boundary
                .mutate_execution_claim(
                    Some(&admitted.worker()),
                    "pending-evidence",
                    &ClaimMutation::Evidence(ClaimEvidence {
                        summary: Some("new summary".into()),
                        comment: Some("new comment".into()),
                        ..Default::default()
                    }),
                )
                .expect_err("interrupt committed evidence");
            let journal_before = owner
                .boundary
                .store
                .unsettled_task_commit_journal(owner.boundary.workspace_id())
                .expect("journal");
            assert_eq!(journal_before.len(), 1);
            assert_eq!(journal_before[0].state, TaskCommitJournalState::Committed);

            let mut damaged = original.clone();
            if short {
                damaged.pop();
            } else {
                *damaged.last_mut().expect("nonempty") = b'!';
            }
            std::fs::write(&log_path, damaged).expect("damage prefix");
            let snapshot = || -> BTreeMap<_, _> {
                std::fs::read_dir(&bundle)
                    .expect("bundle directory")
                    .map(|entry| entry.expect("entry").path())
                    .filter(|path| path.is_file())
                    .map(|path| {
                        (
                            path.file_name().expect("name").to_owned(),
                            std::fs::read(&path).expect("file"),
                        )
                    })
                    .collect()
            };
            let before = snapshot();
            owner
                .boundary
                .recover_if_pending()
                .expect_err("damaged prefix must refuse replay");
            assert_eq!(snapshot(), before, "{log}, short={short}: bundle changed");
            assert_eq!(
                owner
                    .boundary
                    .store
                    .unsettled_task_commit_journal(owner.boundary.workspace_id())
                    .expect("journal"),
                journal_before
            );

            std::fs::write(&log_path, original).expect("restore original prefix");
            owner
                .boundary
                .recover_if_pending()
                .expect("restored replay settles");
            let events = appended(&owner, task_id, before_history);
            assert!(!events.is_empty());
            let comments = TaskHistoryRepository {
                store: std::sync::Arc::clone(&owner.tasks),
            }
            .get_task_comments(task_id)
            .expect("comments")
            .expect("task");
            assert_eq!(
                comments
                    .iter()
                    .map(|c| c.message.as_str())
                    .collect::<Vec<_>>(),
                vec!["existing", "new comment"]
            );
            assert!(
                owner
                    .boundary
                    .store
                    .unsettled_task_commit_journal(owner.boundary.workspace_id())
                    .expect("journal")
                    .is_empty()
            );
            owner
                .boundary
                .recover_if_pending()
                .expect("repeat recovery");
            assert_eq!(appended(&owner, task_id, before_history), events);
        }
    }
}

/// A skipped live committer that fails in `apply_committed` after
/// `recover_locked` probed its lease as `Held` must not have its newly dead
/// lease unlinked while its journal row stays `Committed`.
#[test]
fn recover_preserves_dead_lease_when_skipped_committer_fails_before_cleanup() {
    use crate::boundary::{after_recover_scan, slow_apply};
    use crate::driver::file::task_bundle::bundle_io::jsonl_append_fault;
    use orbit_common::fs::io::{FileLockProbe, probe_file_lock};
    use orbit_types::task::TASK_EVENTS_FILE_NAME;
    use std::sync::mpsc;

    let owner = Owner::open(1);
    let admitted = owner.admit("skipped-race");
    let task_id = admitted.claim.task_id.clone();
    let before = history_len(&owner, &task_id);
    let bundle_dir = owner
        .boundary
        .bundle_store
        .bundle_path(&task_id)
        .expect("bundle dir");
    let events_path = bundle_dir.join(TASK_EVENTS_FILE_NAME);
    let lease_dir = owner.boundary.partition_dir.join(COMMIT_LEASE_DIR);
    let lease_path = lease_dir.join(&task_id);

    // An unrelated free staged lease should still be cleared by recovery.
    std::fs::create_dir_all(&lease_dir).expect("create lease dir");
    let staged_lease = lease_dir.join(".staged-orphan");
    std::fs::write(&staged_lease, b"").expect("write staged lease");

    let (held_tx, held_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let (failed_tx, failed_rx) = mpsc::channel();
    let committer_boundary = owner.boundary_with(FileLockOptions {
        timeout: Duration::from_secs(10),
        ..FileLockOptions::default()
    });
    let committer = std::thread::spawn(move || {
        slow_apply::set(move || {
            held_tx.send(()).expect("signal lease held");
            resume_rx.recv().expect("resume apply");
        });
        jsonl_append_fault::set(events_path, 0);
        let outcome = admitted.try_bind(&committer_boundary);
        failed_tx
            .send(outcome.is_err())
            .expect("report failed apply");
    });

    held_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("committer holds its lease in apply_deferred");

    let probe_path = lease_path.clone();
    after_recover_scan::set(move || {
        resume_tx.send(()).expect("release committer to fail");
        let failed = failed_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("committer finished apply");
        assert!(failed, "committer apply must fail");
        assert_eq!(
            probe_file_lock(&probe_path).expect("probe lease"),
            FileLockProbe::Free,
            "committer unlocked its lease before clear_dead_commit_leases ran"
        );
    });

    owner
        .boundary
        .commit_boundary()
        .recover()
        .expect("recovery completes without clearing the unsettled lease");
    committer.join().expect("committer thread");

    assert!(
        !staged_lease.exists(),
        "unrelated free staged lease is still cleared"
    );
    let unsettled = owner
        .boundary
        .store
        .unsettled_task_commit_journal(owner.boundary.workspace_id())
        .expect("journal");
    assert_eq!(unsettled.len(), 1, "unapplied commit stays unsettled");
    assert_eq!(unsettled[0].state, TaskCommitJournalState::Committed);
    assert_eq!(unsettled[0].task_id, task_id);
    assert_eq!(
        leases(&owner),
        vec![lease_path.clone()],
        "unsettled commit's dead lease remains intact"
    );
    owner
        .boundary
        .bundle_store
        .read_bundle_lightweight(&task_id)
        .expect_err("bundle read stays fenced until replay");
    owner
        .boundary
        .bundle_store
        .with_bundle_write_lock(&task_id, || Ok(()))
        .expect_err("bundle write stays fenced until replay");

    // The next recovery replays the committed bind and then clears the lease.
    owner
        .boundary
        .recover_if_pending()
        .expect("subsequent recovery replays the commit");
    assert!(
        owner
            .boundary
            .store
            .unsettled_task_commit_journal(owner.boundary.workspace_id())
            .expect("journal")
            .is_empty(),
        "replay settles the journal"
    );
    assert!(leases(&owner).is_empty(), "replay clears the lease");
    let row = owner
        .tasks
        .get_task_row_bare(&task_id, false)
        .expect("read")
        .expect("task");
    assert_eq!(row.task.job_run_id.as_deref(), Some("leaf-skipped-race"));
    assert!(!appended(&owner, &task_id, before).is_empty());
}

/// `commit_locked_effects` returns the finalized coordination rows produced by
/// `make_rows` rather than the placeholder `params.rows`.
#[test]
fn commit_locked_effects_returns_finalized_rows_from_make_rows() {
    use crate::contract::{
        ClaimCommitEffects, ClaimEvidence, TaskCoordinationCommitOutcome,
        TaskCoordinationCommitParams, TaskCoordinationRow,
    };

    let owner = Owner::open(1);
    let admitted = owner.admit("finalized-rows");
    let task_id = admitted.claim.task_id.clone();
    let placeholder = TaskCoordinationRow {
        kind: "test-finalized-row-v1".into(),
        row_id: "row-1".into(),
        payload_json: r#"{"stage":"placeholder"}"#.into(),
    };
    let finalized = TaskCoordinationRow {
        kind: "test-finalized-row-v1".into(),
        row_id: "row-1".into(),
        payload_json: r#"{"stage":"finalized"}"#.into(),
    };
    let params = TaskCoordinationCommitParams {
        task_id,
        actor: "test".into(),
        rows: vec![placeholder.clone()],
        ..Default::default()
    };

    let boundary = owner.boundary.commit_boundary();
    let outcome = boundary
        .with_admission(|| {
            boundary.commit_locked_effects(
                &params,
                &mut |_| Ok(vec![finalized.clone()]),
                &ClaimCommitEffects::default(),
                &ClaimEvidence::default(),
                None,
            )
        })
        .expect("commit_locked_effects");
    let TaskCoordinationCommitOutcome::Committed(committed) = outcome else {
        panic!("expected Committed outcome, got {outcome:?}");
    };
    assert_eq!(committed.rows, vec![finalized.clone()]);
    assert_ne!(committed.rows, vec![placeholder]);
    let stored = boundary
        .coordination_row(&finalized.kind, &finalized.row_id)
        .expect("read coordination row")
        .expect("row stored");
    assert_eq!(stored, finalized);
}
