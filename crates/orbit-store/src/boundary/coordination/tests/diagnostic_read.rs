//! A diagnostic read (`orbit doctor`'s blocked-task and browser-kit checks)
//! used to run its whole index freshness scan and bundle hydration under the
//! shared task commit boundary, so a large partition under I/O pressure held
//! it for seconds. The diagnostic route now settles an interrupted commit
//! under the boundary, which is one existence check when nothing is pending,
//! and reads outside it. These tests count the in-lock freshness scans and
//! keep the answers equal to the coordinated reads on a healthy and an
//! interrupted partition, and on a partition with a task bundle genuinely in
//! flight: the commit's apply is held mid-flight while the diagnostic runs.
//! The diagnostic's row hydration waits for that bundle outside the commit
//! boundary, where it holds nothing another admission needs, and answers what
//! a coordinated read answers once the commit lands. The diagnostic route here
//! is the store entry the doctor's checks reach through `TaskAccess`.

use orbit_common::fs::io::FileLockOptions;
use orbit_types::task::{TaskComment, TaskStatus};
use std::collections::BTreeMap;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use super::claim_section::{Owner, lock_events_observed};
use super::commit_replay::leases;
use crate::boundary::coordination::apply::apply_fault::{self, Fault};
use crate::boundary::coordination::apply::slow_apply;
use crate::boundary::v2::TaskV2Store;
use crate::contract::*;
use crate::repository::task_index::{TaskRegistryStore, task_registry_path};

const PARTITION: &str = "orbit-test-123456";

/// Only a hang guard for the channel handshakes.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(60);

/// How soon a reader blocked on a held lock reports it, so a test can see
/// the reader has reached the lock.
const WAIT_REPORT: Duration = Duration::from_millis(100);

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

/// Every task, the in-flight claim's included.
fn everything() -> TaskListFilter {
    TaskListFilter::default()
}

/// A store over the partition that reports every boundary hold, however short.
fn reporting_store(owner: &Owner) -> TaskV2Store {
    TaskV2Store::with_commit_boundary(
        TaskRegistryStore::open(&task_registry_path(owner.root.path())).expect("open registry"),
        PARTITION.into(),
        Arc::new(owner.boundary_with(FileLockOptions {
            timeout: HANDSHAKE_TIMEOUT,
            warn_held_after: Some(Duration::ZERO),
            ..FileLockOptions::default()
        })),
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
    let (backlog, blocked_id) = shape_partition(&owner, None);
    (owner, backlog, blocked_id)
}

/// Block one task other than `claimed`, a task already admitted, which stays
/// in the backlog.
fn shape_partition(owner: &Owner, claimed: Option<&str>) -> (Vec<String>, String) {
    let mut ids = owner
        .tasks
        .list_tasks()
        .expect("list")
        .into_iter()
        .map(|task| task.id)
        .collect::<Vec<_>>();
    let blocked_id = ids
        .iter()
        .position(|id| Some(id.as_str()) != claimed)
        .map(|index| ids.remove(index))
        .expect("a task to block");
    let backlog = ids;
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
    (backlog, blocked_id)
}

fn comment(message: &str) -> TaskComment {
    TaskComment {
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
    commit: impl FnOnce() + Send + 'static,
    during: impl FnOnce(mpsc::SyncSender<()>) -> T,
) -> T {
    let (applying_tx, applying) = mpsc::sync_channel(1);
    let (release_tx, release) = mpsc::sync_channel(1);
    let committer = std::thread::spawn(move || {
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
    let _ = release_tx.send(());
    committer.join().expect("committer thread");
    read
}

/// A diagnostic read while a bind holds its bundle mid-apply. The apply has
/// released the partition, so the diagnostic neither scans under the boundary
/// nor holds anything another admission needs; its row hydration reads the
/// task's bundle, so it waits for the writer outside the boundary, and then
/// answers what a coordinated read answers once the commit has landed, the
/// bind included, never a half-applied one.
#[test]
fn a_diagnostic_read_waits_for_an_in_flight_bundle_outside_the_boundary() {
    let owner = Owner::open(3);
    let admitted = owner.admit("inflight");
    let (_, blocked_id) = shape_partition(&owner, Some(&admitted.claim.task_id));
    let bound_task = admitted.claim.task_id.clone();
    let reader = TaskV2Store::with_commit_boundary(
        TaskRegistryStore::open(&task_registry_path(owner.root.path())).expect("open registry"),
        PARTITION.into(),
        Arc::new(owner.boundary_with(FileLockOptions {
            timeout: HANDSHAKE_TIMEOUT,
            warn_after: WAIT_REPORT,
            warn_held_after: Some(Duration::ZERO),
            ..FileLockOptions::default()
        })),
    );
    let other = owner.boundary_with(FileLockOptions {
        timeout: HANDSHAKE_TIMEOUT,
        ..FileLockOptions::default()
    });
    let writer = owner.boundary_with(FileLockOptions {
        timeout: HANDSHAKE_TIMEOUT,
        warn_after: HANDSHAKE_TIMEOUT,
        ..FileLockOptions::default()
    });
    let settled = coordinated(&reader);
    assert_eq!(settled.rows[0].0, blocked_id);
    let bundle_lock = format!("/.{bound_task}.bundle.lock");

    let (answer, held) = while_in_flight(
        move || {
            admitted.bind(&writer);
        },
        |release| {
            // The apply no longer holds the partition: another admission passes.
            other
                .with_admission(|| Ok(()))
                .expect("an admission passes the held apply");
            let (waiting_tx, waiting) = mpsc::sync_channel(1);
            std::thread::scope(|scope| {
                let diagnostic_read = scope.spawn(|| {
                    lock_events_observed(
                        || diagnostic(&reader),
                        move |event| {
                            if event.get("message").map(String::as_str) == Some(WAITING_FOR_LOCK)
                                && event
                                    .get("lock_path")
                                    .is_some_and(|path| path.ends_with(&bundle_lock))
                            {
                                let _ = waiting_tx.send(());
                            }
                        },
                    )
                });
                waiting
                    .recv_timeout(HANDSHAKE_TIMEOUT)
                    .expect("the diagnostic reaches the held bundle");
                assert!(
                    !diagnostic_read.is_finished(),
                    "the diagnostic cannot answer a half-applied bind"
                );
                release.send(()).expect("release the apply");
                diagnostic_read.join().expect("diagnostic thread")
            })
        },
    );

    assert_eq!(
        freshness_scans(&held),
        0,
        "the diagnostic holds the boundary for no freshness scan: {held:?}"
    );
    assert_eq!(
        answer,
        coordinated(&reader),
        "the diagnostic answers what a coordinated read answers once the commit lands"
    );
    assert!(
        answer
            .candidates
            .iter()
            .any(|(id, run)| id == &bound_task && run.as_deref() == Some("leaf-inflight")),
        "the landed bind is read: {answer:?}"
    );
    assert_eq!(
        answer.rows[0].0, blocked_id,
        "the blocked page is unchanged"
    );
}
