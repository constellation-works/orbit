//! A diagnostic read (`orbit doctor`'s blocked-task and browser-kit checks)
//! used to run its whole index freshness scan and bundle hydration under the
//! shared task commit boundary, so a large partition under I/O pressure held
//! it for seconds. The diagnostic route now settles an interrupted commit
//! under the boundary, which is one existence check when nothing is pending,
//! and reads outside it. These tests count the in-lock freshness scans and
//! keep the answers equal to the coordinated reads on a healthy and an
//! interrupted partition, and on a partition with a task bundle genuinely in
//! flight. Candidate selection uses the decided envelope for status and tag
//! filters before the index catches up. Full row hydration waits for the
//! bundle outside the commit boundary, where it holds nothing another
//! admission needs. Both reads match the coordinated answer once apply lands.
//! These are the store entries the doctor's checks reach through `TaskAccess`.

use orbit_common::fs::io::FileLockOptions;
use orbit_types::task::{TaskComment, TaskStatus, UI_TAG};
use std::collections::BTreeMap;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use super::claim_section::{Owner, lock_events_observed};
use super::commit_replay::leases;
use crate::boundary::apply_fault::{self, Fault};
use crate::boundary::slow_apply;
use crate::contract::*;
use crate::repository::task_index::{TaskRegistryStore, task_registry_path};
use crate::task::TaskV2Store;

const PARTITION: &str = "orbit-test-123456";

/// Only a hang guard for the channel handshakes.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(60);

const WAITING_FOR_LOCK: &str = "still waiting for advisory file lock; a holder may be hung";

const HELD_REPORT: &str = "advisory file lock held past its threshold";

/// The hold step that scans every registered task's envelope.
const FRESHNESS_STEP: &str = "index freshness";

/// What a doctor check reads of a blocked page and a candidate selection.
#[derive(Debug, PartialEq)]
struct Answer {
    rows: Vec<(String, TaskStatus, usize, usize, usize)>,
    all_rows: Vec<(String, TaskStatus, usize, usize, usize)>,
    candidates: Vec<(String, Option<String>)>,
}

fn blocked() -> TaskListFilter {
    TaskListFilter {
        statuses: Some(vec![TaskStatus::Blocked]),
        ..TaskListFilter::default()
    }
}

/// Every task regardless of status or tag.
fn everything() -> TaskListFilter {
    TaskListFilter::default()
}

/// A store over the partition that reports every boundary hold, however short.
fn reporting_store(owner: &Owner) -> TaskV2Store {
    TaskV2Store::with_commit_boundary(
        TaskRegistryStore::open(&task_registry_path(owner.root.path())).expect("open registry"),
        PARTITION.into(),
        Arc::clone(
            owner
                .boundary_with(FileLockOptions {
                    timeout: HANDSHAKE_TIMEOUT,
                    warn_held_after: Some(Duration::ZERO),
                    ..FileLockOptions::default()
                })
                .commit_boundary(),
        ),
    )
}

/// How many boundary holds in `events` spent a step on the freshness scan.
fn freshness_scans(events: &[BTreeMap<String, String>]) -> usize {
    events
        .iter()
        .filter(|event| event.get("message").map(String::as_str) == Some(HELD_REPORT))
        .filter(|event| {
            event
                .get("steps")
                .is_some_and(|steps| steps.contains(FRESHNESS_STEP))
        })
        .count()
}

/// Three tasks: two backlog and one blocked. Returns the backlog ids and the
/// blocked id.
fn fixture() -> (Owner, Vec<String>, String) {
    let owner = Owner::open(3);
    let mut ids = owner
        .tasks
        .list_tasks()
        .expect("list")
        .into_iter()
        .map(|task| task.id)
        .collect::<Vec<_>>();
    let blocked_id = ids.pop().expect("a task to block");
    owner
        .tasks
        .update_task_history(
            &blocked_id,
            &TaskHistoryUpdateParams {
                actor: "human:fixture".into(),
                status: Some(TaskStatus::Blocked),
                append_comments: vec![comment("blocked")],
                ..TaskHistoryUpdateParams::default()
            },
        )
        .expect("block a task");
    (owner, ids, blocked_id)
}

fn comment(message: &str) -> TaskComment {
    TaskComment {
        actor: None,
        at: chrono::Utc::now(),
        by: "human:fixture".into(),
        message: message.into(),
        operation_id: None,
    }
}

fn shape(page: TaskPage) -> Vec<(String, TaskStatus, usize, usize, usize)> {
    page.items
        .into_iter()
        .map(|row| {
            (
                row.task.id,
                row.task.status,
                row.history.len(),
                row.comments.len(),
                row.artifacts.len(),
            )
        })
        .collect()
}

fn coordinated(store: &TaskV2Store) -> Answer {
    Answer {
        rows: shape(
            store
                .query_task_rows(&blocked(), usize::MAX, None, TaskListHydration::Full)
                .expect("coordinated blocked rows"),
        ),
        all_rows: shape(
            store
                .query_task_rows(&everything(), usize::MAX, None, TaskListHydration::Full)
                .expect("coordinated rows"),
        ),
        candidates: store
            .task_candidates(&everything(), usize::MAX)
            .expect("coordinated candidates")
            .items
            .into_iter()
            .map(|envelope| (envelope.id, envelope.job_run_id))
            .collect(),
    }
}

/// The diagnostic route: the store entry the doctor's checks read through.
fn diagnostic(store: &TaskV2Store) -> Answer {
    Answer {
        rows: shape(
            store
                .diagnostic_task_rows(&blocked(), TaskListHydration::Full)
                .expect("diagnostic blocked rows"),
        ),
        all_rows: shape(
            store
                .diagnostic_task_rows(&everything(), TaskListHydration::Full)
                .expect("diagnostic rows"),
        ),
        candidates: store
            .diagnostic_task_candidates(&everything(), usize::MAX)
            .expect("diagnostic candidates")
            .items
            .into_iter()
            .map(|envelope| (envelope.id, envelope.job_run_id))
            .collect(),
    }
}

#[test]
fn a_diagnostic_read_scans_no_envelopes_under_the_boundary() {
    let (owner, backlog, blocked_id) = fixture();
    let every = backlog.iter().cloned().chain([blocked_id.clone()]);
    let store = reporting_store(&owner);

    let (expected, held) = lock_events_observed(|| coordinated(&store), |_| {});
    let candidate_ids = expected
        .candidates
        .iter()
        .map(|(id, _)| id.clone())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(candidate_ids, every.collect());
    assert_eq!(expected.rows.len(), 1);
    assert_eq!(expected.rows[0].0, blocked_id);
    assert!(
        freshness_scans(&held) >= 2,
        "each coordinated read scans every envelope under the boundary: {held:?}"
    );

    let (observed, held) = lock_events_observed(|| diagnostic(&store), |_| {});
    assert_eq!(observed, expected, "the diagnostic answer is unchanged");
    assert_eq!(
        freshness_scans(&held),
        0,
        "the diagnostic route holds the boundary for no freshness scan: {held:?}"
    );
}

#[test]
fn a_diagnostic_read_settles_an_interrupted_commit_like_a_coordinated_read() {
    let owner = Owner::open(1);
    let admitted = owner.admit("crash");
    apply_fault::set(Fault::BeforeApply);
    admitted
        .try_bind(&owner.boundary)
        .expect_err("the committer dies in its apply");
    assert_eq!(leases(&owner).len(), 1, "the dead committer leaves a lease");

    let observed = diagnostic(&owner.tasks);
    assert!(
        leases(&owner).is_empty(),
        "the diagnostic route replays the commit"
    );
    assert!(
        owner
            .boundary
            .store
            .unsettled_task_commit_journal(owner.boundary.workspace_id())
            .expect("journal")
            .is_empty(),
        "the diagnostic route settles the journal"
    );
    assert_eq!(observed, coordinated(&owner.tasks));

    let bound = owner
        .tasks
        .observe_task_rows(
            &TaskListFilter::default(),
            usize::MAX,
            None,
            TaskListHydration::Full,
        )
        .expect("observed rows")
        .items;
    assert_eq!(
        bound[0].task.job_run_id.as_deref(),
        Some("leaf-crash"),
        "the observed row carries the replayed bind"
    );
}

/// Run `commit` on its own thread and hold its apply, with its bundle locked
/// and its lease live, until `during` releases it through the sender it is
/// given (or returns); then let it land. Returns what `during` read.
fn while_in_flight<T>(
    commit: impl FnOnce() + Send,
    during: impl FnOnce(mpsc::SyncSender<()>) -> T,
) -> T {
    std::thread::scope(|scope| {
        let (applying_tx, applying) = mpsc::sync_channel(1);
        let (release_tx, release) = mpsc::sync_channel(1);
        let committer = scope.spawn(move || {
            slow_apply::set(move || {
                applying_tx.send(()).expect("signal the held apply");
                release
                    .recv_timeout(HANDSHAKE_TIMEOUT)
                    .expect("release the apply after the diagnostic read");
            });
            commit();
        });
        applying
            .recv_timeout(HANDSHAKE_TIMEOUT)
            .expect("the commit reaches its apply");
        let read = during(release_tx.clone());
        // A no-op once `during` has released it.
        let _ = release_tx.try_send(());
        committer.join().expect("committer thread");
        read
    })
}

/// Hold status transitions into the filters used by the blocked-task and
/// browser-kit checks. The old index row is outside each filter, but the
/// decided envelope matches it before apply.
#[test]
fn a_diagnostic_read_waits_for_an_in_flight_bundle_outside_the_boundary() {
    let (owner, backlog, _) = fixture();
    let task_id = &backlog[0];
    let reader = reporting_store(&owner);
    for (from, to, tags) in [
        (TaskStatus::Backlog, TaskStatus::Blocked, Vec::new()),
        (
            TaskStatus::Blocked,
            TaskStatus::Backlog,
            vec![UI_TAG.into()],
        ),
    ] {
        let filter = TaskListFilter {
            statuses: Some(vec![to]),
            any_tags: tags.clone(),
            ..TaskListFilter::default()
        };
        let writer = Arc::clone(&owner.boundary);
        let params = TaskCoordinationCommitParams {
            task_id: task_id.clone(),
            actor: "human:fixture".into(),
            expected_status: vec![from],
            status: Some(to),
            tags: Some(tags),
            ..TaskCoordinationCommitParams::default()
        };
        let (candidates, page, held, waited) = while_in_flight(
            move || {
                let outcome = writer
                    .commit_boundary()
                    .commit_task_transition(&params)
                    .expect("commit transition");
                assert!(matches!(
                    outcome,
                    TaskCoordinationCommitOutcome::Committed(_)
                ));
            },
            |release| {
                owner
                    .boundary
                    .commit_boundary()
                    .with_admission(|| Ok(()))
                    .expect("an admission passes the held apply");
                let index = reader.observe_task_status_index().expect("read index");
                assert_eq!(
                    index.get(task_id),
                    Some(&from),
                    "the index still has the old status"
                );
                let decided = reader
                    .observe_task_envelopes_for_ids(&[task_id.clone()].into())
                    .expect("read decided envelope");
                assert_eq!(decided[0].status, to);

                let (candidates, mut held) = lock_events_observed(
                    || reader.diagnostic_task_candidates(&filter, usize::MAX),
                    |_| {},
                );
                // The first signal releases apply. Later signals can be dropped.
                let (progress_tx, progress) = mpsc::sync_channel(1);
                let bundle_lock = format!("/.{task_id}.bundle.lock");
                let (reader, filter) = (&reader, &filter);
                let (page, row_holds, waited) = std::thread::scope(|scope| {
                    let read = scope.spawn(move || {
                        let waiting = progress_tx.clone();
                        let result = lock_events_observed(
                            || reader.diagnostic_task_rows(filter, TaskListHydration::Full),
                            move |event| {
                                if event.get("message").map(String::as_str)
                                    == Some(WAITING_FOR_LOCK)
                                    && event
                                        .get("lock_path")
                                        .is_some_and(|path| path.ends_with(&bundle_lock))
                                {
                                    let _ = waiting.try_send(true);
                                }
                            },
                        );
                        // A read that omits the in-flight row can finish
                        // early. Release apply and compare its result too.
                        let _ = progress_tx.try_send(false);
                        result
                    });
                    let waited = progress.recv_timeout(HANDSHAKE_TIMEOUT);
                    release.send(()).expect("release the apply");
                    let (page, held) = read.join().expect("diagnostic reader");
                    (
                        page,
                        held,
                        waited.expect("read reaches the bundle lock or returns"),
                    )
                });
                held.extend(row_holds);
                (
                    candidates.expect("diagnostic candidates"),
                    page.expect("diagnostic rows"),
                    held,
                    waited,
                )
            },
        );
        let expected_candidates = reader
            .task_candidates(&filter, usize::MAX)
            .expect("coordinated candidates");
        let expected_page = reader
            .query_task_rows(&filter, usize::MAX, None, TaskListHydration::Full)
            .expect("coordinated rows");
        assert!(
            expected_candidates
                .items
                .iter()
                .any(|item| &item.id == task_id)
        );
        assert!(
            expected_page
                .items
                .iter()
                .any(|row| &row.task.id == task_id)
        );
        assert_eq!(
            (
                candidates.total,
                candidates.total_without_cursor,
                page.total,
                page.total_without_cursor
            ),
            (
                expected_candidates.total,
                expected_candidates.total_without_cursor,
                expected_page.total,
                expected_page.total_without_cursor
            ),
            "{to:?} candidate and row counts match after apply"
        );
        assert_eq!(
            candidates.items, expected_candidates.items,
            "{to:?} candidates"
        );
        assert_eq!(
            page.status_by_id, expected_page.status_by_id,
            "{to:?} dependency statuses reflect the applied commit"
        );
        assert_eq!(shape(page), shape(expected_page), "{to:?} hydrated rows");
        assert!(waited, "{to:?} hydration waits for the held bundle");
        assert_eq!(
            freshness_scans(&held),
            0,
            "diagnostics scan outside the boundary: {held:?}"
        );
    }
}
