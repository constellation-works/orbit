//! ORB-15797: under drain load a claim mutation held its partition
//! exclusively for seconds, every reader queued behind it, and the hold's
//! report blamed the whole operation. The section must not decode the
//! partition's whole claim lifecycle or sync more than its commit needs, a
//! reader must see the committed bind after the section releases, and a long
//! hold must name the step that cost it.

use orbit_common::fs::io::{FileLockOptions, with_exclusive_file_lock};
use orbit_common::test_env;
use orbit_types::task::{
    TaskPriority, TaskReferenceIndex, TaskRelation, TaskRelationType, TaskStatus, TaskType,
    task_dependencies_ready_with_index,
};
use orbit_types::workflow::ClaimFailureClass;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::{Layer, Registry};

use crate::Store;
use crate::boundary::TaskCommitBoundary;
use crate::boundary::section_probe::{SECTIONS, SectionCost};
use crate::boundary::{publish_checkpoint, slow_apply};
use crate::claim::AdmissionCall;
use crate::contract::*;
use crate::driver::file::task_bundle::{PENDING_WRITE_FILE_NAME, bundle_lock_target};
use crate::repository as store_records;
use crate::repository::task_index::{BindWorkspaceParams, TaskRegistryStore, task_registry_path};
use crate::task::TaskV2Store;
use crate::task::listing::listing_status_checkpoint;
use crate::task::pending_document_write_checkpoint;

const PARTITION: &str = "orbit-test-123456";

const MACHINE: &str = "machine-a";

/// Claims already bound in the partition before the measured one.
const BOUND_CLAIMS: usize = 12;

/// Only a hang guard for channel handshakes and lock acquisition, not a
/// reader-performance assertion.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(60);

const WAITING_FOR_LOCK: &str = "still waiting for advisory file lock; a holder may be hung";

const WAITING_FOR_WRITER: &str = "task index freshness waiting for a bundle writer";

const INDEX_FALLBACK: &str = "task index fallback";

/// Writers in the hold-time fixture, each mutating only its own claims.
const HOLD_WRITERS: usize = 4;

const HOLD_CLAIMS_PER_WRITER: usize = 2;

const HOLD_ROUNDS: usize = 10;

/// Handles used to inspect the durable rows and files at interrupted commit points.
pub(super) struct TestPartition {
    pub(super) partition_dir: PathBuf,
    pub(super) bundle_store: crate::repository::task_bundle::TaskBundleStoreV2,
    pub(super) store: Store,
    claims: crate::TaskCoordination,
}

impl TestPartition {
    fn new(boundary: Arc<TaskCommitBoundary>, registry: TaskRegistryStore, store: Store) -> Self {
        let partition = boundary.workspace_id();
        Self {
            partition_dir: registry
                .workspace_partition_dir(partition)
                .expect("partition"),
            bundle_store: crate::repository::task_bundle::TaskBundleStoreV2::new(
                registry,
                partition.into(),
            ),
            store,
            claims: crate::TaskCoordination::new(boundary),
        }
    }

    pub(super) fn workspace_id(&self) -> &str {
        self.commit_boundary().workspace_id()
    }

    pub(super) fn recover_if_pending(&self) -> Result<(), orbit_common::OrbitError> {
        self.commit_boundary().recover_if_pending()
    }
}

impl std::ops::Deref for TestPartition {
    type Target = crate::TaskCoordination;

    fn deref(&self) -> &Self::Target {
        &self.claims
    }
}

/// One owner partition: its commit boundary and a task store inside it.
pub(super) struct Owner {
    pub(super) root: TempDir,
    pub(super) boundary: Arc<TestPartition>,
    pub(super) tasks: Arc<TaskV2Store>,
    repo: PathBuf,
    orbit_dir: PathBuf,
}

impl Owner {
    /// A partition holding `tasks` backlog tasks with disjoint footprints.
    pub(super) fn open(tasks: usize) -> Self {
        Self::open_in(
            tempfile::tempdir_in(test_env::bulk_write_temp_dir()).expect("tempdir"),
            tasks,
        )
    }

    fn open_in(root: TempDir, tasks: usize) -> Self {
        let (boundary, tasks_store, repo, orbit_dir) =
            open_workspace_in_root(root.path(), PARTITION);
        let owner = Self {
            root,
            boundary,
            tasks: tasks_store,
            repo,
            orbit_dir,
        };
        for index in 0..tasks {
            owner.create(index);
        }
        owner
    }

    /// A second handle on this partition's boundary under `options`.
    pub(super) fn boundary_with(&self, options: FileLockOptions) -> TestPartition {
        let store = Store::open(&self.root.path().join("state.sqlite")).expect("open store");
        let registry =
            TaskRegistryStore::open(&task_registry_path(self.root.path())).expect("open registry");
        let boundary = TaskCommitBoundary::new(store.clone(), registry.clone(), PARTITION.into())
            .expect("open boundary")
            .with_lock_options(options);
        TestPartition::new(Arc::new(boundary), registry, store)
    }

    fn open_peer(&self, partition: &str) -> (Arc<TestPartition>, Arc<TaskV2Store>) {
        let (boundary, tasks, _, _) = open_workspace_in_root(self.root.path(), partition);
        (boundary, tasks)
    }

    fn create(&self, index: usize) {
        self.tasks
            .create_task(TaskCreateParams {
                actor: "codex".into(),
                parent_id: None,
                title: format!("Task {index}"),
                description: "Detailed task description".into(),
                acceptance_criteria: vec!["First criterion".into()],
                dependencies: Vec::new(),
                relations: Vec::new(),
                tags: Vec::new(),
                hold: None,
                required_tools: Vec::new(),
                granted_tools: Vec::new(),
                requires_labels: Vec::new(),
                not_before: None,
                plan: "1. Do the work".into(),
                execution_summary: String::new(),
                context_files: vec![format!("file:src/task_{index}.rs")],
                repo_root: None,
                created_by: Some("codex".into()),
                created_by_model: None,
                planned_by: None,
                implemented_by: None,
                status: TaskStatus::Backlog,
                priority: TaskPriority::Medium,
                complexity: None,
                task_type: TaskType::Feature,
                external_refs: Vec::new(),
                source_task_id: None,
                crew: None,
                crew_source: None,
                orchestrator: None,
                orchestrator_model: None,
                orchestrator_model_source: None,
                origin: None,
                rule_fingerprint: None,
                comments: Vec::new(),
                context_creation: Vec::new(),
                creation_decision: None,
                write_provenance: None,
                initial_artifacts: Vec::new(),
            })
            .expect("create task");
    }

    pub(super) fn state_database(&self) -> PathBuf {
        self.root.path().join("state.sqlite")
    }

    pub(super) fn admit(&self, request_id: &str) -> Admitted {
        let request = request(request_id);
        let lookup = self
            .boundary
            .admit_task(AdmissionCall {
                identity: &AdmissionIdentity::trusted_remote(ExecutionLocation {
                    machine_id: MACHINE.into(),
                    machine_name: None,
                }),
                request: &request,
                ordering: &AdmissionOrdering::default(),
                owner_version: "test",
                repo_root: &self.repo,
                orbit_dir: &self.orbit_dir,
                admission_holds: &BTreeMap::new(),
                held: &BTreeMap::new(),
                validation_hold: &|_, _, _| Ok(None),
                effective_task: None,
                guidance_capture: None,
            })
            .expect("admit");
        let AdmissionLookup::Found { receipt, .. } = lookup else {
            panic!("expected a receipt: {lookup:?}");
        };
        Admitted {
            request_id: request_id.into(),
            claim: receipt.claim.expect("a claim"),
            ship: request.ship,
        }
    }
}

/// One admitted claim and the invocation its unbound leaf acts under.
pub(super) struct Admitted {
    request_id: String,
    pub(super) claim: ExecutionClaim,
    ship: AdmissionShipContract,
}

impl Admitted {
    pub(super) fn worker(&self) -> ClaimInvocation {
        ClaimInvocation::trusted_worker(
            self.claim.task_id.clone(),
            self.claim.claim_id.clone(),
            MACHINE.into(),
            Some(self.run()),
        )
    }

    pub(super) fn bind(&self, boundary: &crate::TaskCoordination) -> ClaimMutationResult {
        self.try_bind(boundary).expect("bind")
    }

    pub(super) fn try_bind(
        &self,
        boundary: &crate::TaskCoordination,
    ) -> Result<ClaimMutationResult, orbit_common::OrbitError> {
        boundary.mutate_execution_claim(
            Some(&self.unbound()),
            "bind",
            &ClaimMutation::Bind {
                run: self.run(),
                ship: self.ship.clone(),
            },
        )
    }

    fn unbound(&self) -> ClaimInvocation {
        ClaimInvocation::trusted_worker(
            self.claim.task_id.clone(),
            self.claim.claim_id.clone(),
            MACHINE.into(),
            None,
        )
    }

    fn run(&self) -> ClaimRun {
        ClaimRun {
            machine_id: MACHINE.into(),
            run_id: format!("leaf-{}", self.request_id),
        }
    }
}

type Events = Arc<Mutex<Vec<BTreeMap<String, String>>>>;

fn request(id: &str) -> AdmissionRequest {
    AdmissionRequest {
        request_id: id.into(),
        caller_version: "test".into(),
        caller_schema: DISTRIBUTED_DRAIN_PROTOCOL_SCHEMA,
        caller_fingerprint: None,
        caller_before_pr: false,
        review_gate: false,
        selective_review: false,
        visual_resolution: 0,
        run_context: AdmissionRunContext {
            run_id: "drain".into(),
            job_name: "auto".into(),
            machine_name: None,
        },
        ship: AdmissionShipContract {
            mode: "pr".into(),
            base_branch: "agent-main".into(),
            landing_branch: "agent-main".into(),
            before_pr: false,
            before_landing: false,
            completion: "review".into(),
            authorization_reference: None,
            review: None,
        },
        crews: None,
        os: None,
        browser_kit: false,
        labels: Vec::new(),
        admissible: None,
    }
}

/// The one exclusive section `op` entered on this thread.
fn section_of<T>(op: impl FnOnce() -> T) -> (T, SectionCost) {
    SECTIONS.with(|sections| sections.borrow_mut().clear());
    let value = op();
    let sections = SECTIONS.with(|sections| sections.borrow().clone());
    assert_eq!(sections.len(), 1, "one exclusive section: {sections:?}");
    (value, sections[0])
}

/// Criterion: the admission sections of a claim's bind and of its budgeted
/// release decode only the claim's own lifecycle row, however many other
/// claims the partition holds, and request fewer durability syncs than before
/// ORB-15797. With 12 other bound claims a bind cost 6 syncs and 12 lifecycle
/// decodes, now 4 and 0; a release 8 and 14, now 5 and 2. A retried mutation
/// replays its receipt without an exclusive section at all.
#[test]
fn a_claim_mutation_section_decodes_its_own_claim_and_syncs_only_its_commit() {
    let owner = Owner::open(BOUND_CLAIMS + 1);
    for index in 0..BOUND_CLAIMS {
        owner
            .admit(&format!("earlier-{index}"))
            .bind(&owner.boundary);
    }
    let measured = owner.admit("measured");

    let (bound, bind) = section_of(|| measured.bind(&owner.boundary));
    assert_eq!(bound.phase, ExecutionClaimPhase::Running);
    assert_eq!(bind.kind, "admission", "{bind:?}");
    assert!(
        bind.state_decodes <= 1,
        "a bind decodes its own lifecycle row, not the partition's {BOUND_CLAIMS} others: \
         {bind:?}"
    );
    assert!(
        bind.durability_syncs <= 4,
        "a bind syncs its pending marker, its events and its envelope (was 6): {bind:?}"
    );

    // A retried bind is a read: no exclusive section, the recorded outcome.
    SECTIONS.with(|sections| sections.borrow_mut().clear());
    assert_eq!(measured.bind(&owner.boundary), bound);
    assert!(
        SECTIONS.with(|sections| sections.borrow().is_empty()),
        "a replayed mutation takes no exclusive section"
    );

    let (released, release) = section_of(|| {
        owner.boundary.mutate_execution_claim(
            Some(&measured.worker()),
            "release",
            &ClaimMutation::Release(ClaimEvidence {
                summary: Some("the leaf's worker died".into()),
                comment: Some("released for another attempt".into()),
                failure: Some(ClaimFailure {
                    class: ClaimFailureClass::Transient,
                    review_decision_pending: false,
                    reason: "worker died".into(),
                    crew: None,
                    candidate: None,
                    provider_limit: false,
                    provider_refusal: false,
                    owner_busy: false,
                    delivery_hold: false,
                    os_requirement: None,
                    upgrade_pending: false,
                }),
                ..Default::default()
            }),
        )
    });
    assert_eq!(
        released.expect("release").phase,
        ExecutionClaimPhase::Revoked
    );
    assert!(
        release.state_decodes <= 2,
        "a budgeted release decodes its own claim's lifecycle row, for its authority and \
         its task's release budget, not the partition's {BOUND_CLAIMS} others: {release:?}"
    );
    assert!(
        release.durability_syncs <= 5,
        "a release syncs its marker, its events, its comment and its envelope (was 8): \
         {release:?}"
    );
}

/// Observe diagnostics synchronously on the calling thread, including a
/// refused acquisition before the reader can return from `get_task`.
pub(super) fn lock_events_observed<T>(
    op: impl FnOnce() -> T,
    observe: impl Fn(&BTreeMap<String, String>) + Send + Sync + 'static,
) -> (T, Vec<BTreeMap<String, String>>) {
    struct Capture<F>(Events, F);
    struct Fields<'a>(&'a mut BTreeMap<String, String>);
    impl tracing::field::Visit for Fields<'_> {
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.0.insert(field.name().into(), value.into());
        }
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.insert(
                field.name().into(),
                format!("{value:?}").trim_matches('"').into(),
            );
        }
    }
    impl<S: tracing::Subscriber, F: Fn(&BTreeMap<String, String>) + 'static> Layer<S> for Capture<F> {
        fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
            if !matches!(
                event.metadata().target(),
                "orbit.common.fs.file_lock" | "orbit.store.task_query"
            ) && !event
                .metadata()
                .target()
                .starts_with("orbit_store::task::listing")
            {
                return;
            }
            let mut fields = BTreeMap::new();
            event.record(&mut Fields(&mut fields));
            (self.1)(&fields);
            self.0.lock().expect("events").push(fields);
        }
    }
    let events = Events::default();
    let dispatch =
        tracing::Dispatch::new(Registry::default().with(Capture(Arc::clone(&events), observe)));
    let value = tracing::dispatcher::with_default(&dispatch, op);
    let events = events.lock().expect("events").clone();
    (value, events)
}

/// [ORB-22425] A commit shows its envelope before its deferred apply updates
/// the index row, with the partition already released. A listing in that window
/// used to take the row for stale and scan and rebuild the whole workspace inside
/// its shared section, holding every admission behind it for seconds. It waits
/// for the bundle's writer instead, and still returns the decided state.
#[test]
fn a_listing_during_a_commit_apply_waits_for_the_writer_and_does_not_rebuild_the_index() {
    let owner = Owner::open(1);
    let admitted = owner.admit("listed");
    let task_id = admitted.claim.task_id.clone();
    let writer = owner.boundary_with(FileLockOptions {
        timeout: HANDSHAKE_TIMEOUT,
        warn_after: HANDSHAKE_TIMEOUT,
        ..FileLockOptions::default()
    });
    let reader_tasks = TaskV2Store::with_commit_boundary(
        TaskRegistryStore::open(&task_registry_path(owner.root.path())).expect("open registry"),
        PARTITION.into(),
        Arc::clone(
            owner
                .boundary_with(FileLockOptions {
                    timeout: HANDSHAKE_TIMEOUT,
                    ..FileLockOptions::default()
                })
                .commit_boundary(),
        ),
    );
    reader_tasks.list_tasks_bare().expect("the index serves");

    let (applying_tx, applying) = mpsc::channel();
    let (release_tx, release) = mpsc::channel();
    let committer = std::thread::spawn(move || {
        slow_apply::set(move || {
            applying_tx.send(()).expect("signal the slow apply");
            release
                .recv_timeout(HANDSHAKE_TIMEOUT)
                .expect("release the apply after the listing reaches the bundle");
        });
        admitted.bind(&writer)
    });
    applying
        .recv_timeout(HANDSHAKE_TIMEOUT)
        .expect("the commit reaches its apply");

    let (reached_tx, reached) = mpsc::channel();
    let (listed_tx, listed) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let bundle_lock = format!("/.{task_id}.bundle.lock");
        let (tasks, events) = lock_events_observed(
            || reader_tasks.list_tasks_bare(),
            move |event| {
                let message = event.get("message").map(String::as_str);
                if message == Some(WAITING_FOR_WRITER)
                    || (message == Some(WAITING_FOR_LOCK)
                        && event
                            .get("lock_path")
                            .is_some_and(|path| path.ends_with(&bundle_lock)))
                {
                    // Either wait proves the listing met the held bundle.
                    let _ = reached_tx.send(());
                }
            },
        );
        listed_tx
            .send((tasks, events))
            .expect("return the listing result");
    });
    reached
        .recv_timeout(HANDSHAKE_TIMEOUT)
        .expect("the listing meets the held bundle");
    release_tx.send(()).expect("release the writer");
    let (tasks, events) = listed
        .recv_timeout(HANDSHAKE_TIMEOUT)
        .expect("the listing completes after release");
    reader.join().expect("reader thread");
    committer.join().expect("committer thread");

    assert!(
        !events
            .iter()
            .any(|event| event.get("message").map(String::as_str) == Some(INDEX_FALLBACK)),
        "an in-flight commit is no reason to scan and rebuild the workspace: {events:?}"
    );
    assert_eq!(
        tasks.expect("listing")[0].job_run_id.as_deref(),
        Some("leaf-listed"),
        "the listing returns the decided state"
    );
}

/// [ORB-16389] Criterion: a claim commit's apply runs after its admission
/// section has released the partition. While a slow apply holds the task's
/// bundle, another admission in the partition decides and an envelope read
/// already sees the decided bind, `query_task_rows` serves the decided state
/// without waiting or scanning the workspace [ORB-31415], and a full task
/// read waits on the bundle lock and returns the whole bind, never a
/// half-applied one.
#[test]
fn a_slow_claim_apply_holds_its_bundle_and_not_its_partition() {
    const TASKS: usize = 20;
    const LIMIT: usize = 10;
    let owner = Owner::open(TASKS);
    let admitted = owner.admit("slow");
    let task_id = admitted.claim.task_id.clone();
    let writer = owner.boundary_with(FileLockOptions {
        timeout: HANDSHAKE_TIMEOUT,
        warn_after: HANDSHAKE_TIMEOUT,
        record_shared_holders: true,
        warn_held_after: Some(Duration::ZERO),
        prefer_exclusive_waiters: true,
    });
    let other = Arc::new(owner.boundary_with(FileLockOptions {
        timeout: HANDSHAKE_TIMEOUT,
        warn_after: HANDSHAKE_TIMEOUT,
        record_shared_holders: true,
        warn_held_after: None,
        prefer_exclusive_waiters: true,
    }));
    let reader_tasks = Arc::new(TaskV2Store::with_commit_boundary(
        TaskRegistryStore::open(&task_registry_path(owner.root.path())).expect("open registry"),
        PARTITION.into(),
        Arc::clone(other.commit_boundary()),
    ));
    let default_filter = TaskListFilter {
        terminal_last: true,
        ..TaskListFilter::default()
    };
    let in_progress_filter = TaskListFilter {
        statuses: Some(vec![TaskStatus::InProgress]),
        ..TaskListFilter::default()
    };
    let backlog_filter = TaskListFilter {
        statuses: Some(vec![TaskStatus::Backlog]),
        ..TaskListFilter::default()
    };
    reader_tasks
        .query_task_rows(
            &default_filter,
            LIMIT,
            None,
            TaskListHydration::EnvelopeOnly,
        )
        .expect("warm index stamps");
    let history_before = reader_tasks
        .get_task_row_bare(&task_id, false)
        .expect("read")
        .expect("task")
        .history
        .len();

    let (applying_tx, applying) = mpsc::channel();
    let (release_tx, release) = mpsc::channel();
    let committer = std::thread::spawn(move || {
        slow_apply::set(move || {
            applying_tx.send(()).expect("signal the slow apply");
            release
                .recv_timeout(HANDSHAKE_TIMEOUT)
                .expect("release the apply after the reader contends");
        });
        lock_events_observed(|| admitted.bind(&writer), |_| {})
    });
    applying
        .recv_timeout(HANDSHAKE_TIMEOUT)
        .expect("the commit reaches its apply");
    // Prove release through another real admission while the apply is held.
    // Release reports can be deferred until the retained bundle lock closes;
    // their emission is no longer a handshake for partition release.
    other
        .commit_boundary()
        .with_admission(|| Ok(()))
        .expect("an admission passes a held apply");
    let envelopes = reader_tasks
        .task_envelopes_for_ids_bare(&[task_id.clone()].into())
        .expect("envelope read");
    assert_eq!(
        envelopes[0].job_run_id.as_deref(),
        Some("leaf-slow"),
        "an envelope read sees the decided bind before its apply finishes"
    );

    // [ORB-31415] While the apply holds `task_id`'s bundle lock, `query_task_rows`
    // serves the decided state immediately without waiting or scanning.
    let bundle_reads = |op: &dyn Fn() -> TaskPage| {
        let before = store_records::task_bundle::LISTING_BUNDLE_READS.with(std::cell::Cell::get);
        let (page, events) = lock_events_observed(op, |_| {});
        let reads =
            store_records::task_bundle::LISTING_BUNDLE_READS.with(std::cell::Cell::get) - before;
        (page, events, reads)
    };
    for (filter, limit, expected_total, expect_in_progress) in [
        (&default_filter, LIMIT, TASKS, false),
        (&default_filter, TASKS, TASKS, true),
        (&in_progress_filter, LIMIT, 1, true),
        (&backlog_filter, LIMIT, TASKS - 1, false),
    ] {
        let (page, events, reads) = bundle_reads(&|| {
            reader_tasks
                .query_task_rows(filter, limit, None, TaskListHydration::EnvelopeOnly)
                .expect("query listing during slow apply")
        });
        assert!(
            reads <= 1,
            "query listing read {reads} bundles across {TASKS} tasks"
        );
        assert!(
            !events.iter().any(|event| {
                matches!(
                    event.get("message").map(String::as_str),
                    Some(WAITING_FOR_WRITER) | Some(INDEX_FALLBACK)
                )
            }),
            "must neither wait for the writer nor scan the workspace: {events:?}"
        );
        assert_eq!(page.total, expected_total);
        assert_eq!(
            page.status_by_id.get(&task_id),
            Some(&TaskStatus::InProgress),
            "compact listing status_by_id must match the in-flight decided status"
        );
        if expect_in_progress {
            let row = page
                .items
                .iter()
                .find(|row| row.task.id == task_id)
                .expect("in-flight task appears in listing");
            assert_eq!(row.task.status, TaskStatus::InProgress);
            assert_eq!(row.task.job_run_id.as_deref(), Some("leaf-slow"));
        } else if filter.statuses.is_some() {
            assert!(page.items.iter().all(|row| row.task.id != task_id));
        }
    }

    let (waiting_tx, waiting) = mpsc::channel();
    let (read_tx, read) = mpsc::channel();
    let reader = {
        let reader_tasks = Arc::clone(&reader_tasks);
        let bundle_lock = format!("/.{task_id}.bundle.lock");
        std::thread::spawn(move || {
            let (task, _) = lock_events_observed(
                || reader_tasks.get_task_row_bare(&task_id, false),
                move |event| {
                    if event.get("message").map(String::as_str) == Some(WAITING_FOR_LOCK)
                        && event
                            .get("lock_path")
                            .is_some_and(|path| path.ends_with(&bundle_lock))
                    {
                        waiting_tx.send(()).expect("signal reader contention");
                    }
                },
            );
            read_tx.send(task).expect("return the read result");
        })
    };
    // A lock warning, not a queued start message, proves the reader reached
    // the held bundle.
    waiting
        .recv_timeout(HANDSHAKE_TIMEOUT)
        .expect("a full read waits for the held bundle");
    assert!(
        matches!(read.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "a full reader cannot finish while the bind is half-applied"
    );
    release_tx.send(()).expect("release the writer");
    let row = read
        .recv_timeout(HANDSHAKE_TIMEOUT)
        .expect("reader completes after release")
        .expect("read")
        .expect("task");
    reader.join().expect("reader thread");
    let (bound, _) = committer.join().expect("committer thread");

    assert_eq!(bound.phase, ExecutionClaimPhase::Running);
    assert_eq!(
        row.task.job_run_id.as_deref(),
        Some("leaf-slow"),
        "the reader sees the committed bind"
    );
    assert!(
        row.history.len() > history_before,
        "the reader sees the bind's history with its envelope: {:?}",
        row.history
    );

    assert_slow_commit_dependency_overlay(&owner, &reader_tasks);
    assert_cross_workspace_pending_document_write_completed_archive();
}

fn create_task_with_deps(
    store: &TaskV2Store,
    title: &str,
    status: TaskStatus,
    dependencies: Vec<String>,
    selector: &str,
) -> orbit_types::task::Task {
    create_task_with_relations(store, title, status, dependencies, Vec::new(), selector)
}

fn create_task_with_relations(
    store: &TaskV2Store,
    title: &str,
    status: TaskStatus,
    dependencies: Vec<String>,
    relations: Vec<TaskRelation>,
    selector: &str,
) -> orbit_types::task::Task {
    store
        .create_task(TaskCreateParams {
            actor: "codex".into(),
            parent_id: None,
            title: title.into(),
            description: "Detailed task description".into(),
            acceptance_criteria: vec!["First criterion".into()],
            dependencies,
            relations,
            tags: Vec::new(),
            hold: None,
            required_tools: Vec::new(),
            granted_tools: Vec::new(),
            requires_labels: Vec::new(),
            not_before: None,
            plan: "1. Do the work".into(),
            execution_summary: String::new(),
            context_files: vec![selector.into()],
            repo_root: None,
            created_by: Some("codex".into()),
            created_by_model: None,
            planned_by: None,
            implemented_by: None,
            status,
            priority: TaskPriority::Medium,
            complexity: None,
            task_type: TaskType::Feature,
            external_refs: Vec::new(),
            source_task_id: None,
            crew: None,
            crew_source: None,
            orchestrator: None,
            orchestrator_model: None,
            orchestrator_model_source: None,
            origin: None,
            rule_fingerprint: None,
            comments: Vec::new(),
            context_creation: Vec::new(),
            creation_decision: None,
            write_provenance: None,
            initial_artifacts: Vec::new(),
        })
        .expect("create task")
}

/// While dependency target `B` is mid-commit (`in-progress -> done`, bundle
/// lock held during apply while SQLite still says `in-progress`), `query_task_rows`,
/// `query_task_row_pages`, and `observe_task_rows` overlay `B`'s decided `done`
/// status onto `page.status_by_id` and include dependent backlog task `A` in
/// `--ready` results without waiting on `B`'s bundle lock or scanning.
/// Conversely, while a dependency target is mid-commit (`backlog -> in-progress`),
/// a dependent backlog task is excluded from `--ready` results.
fn assert_slow_commit_dependency_overlay(owner: &Owner, reader_tasks: &Arc<TaskV2Store>) {
    const LIMIT: usize = 5;
    let target_b = create_task_with_deps(
        &owner.tasks,
        "Dependency B",
        TaskStatus::InProgress,
        Vec::new(),
        "file:src/dep_b.rs",
    );
    let dependent_a = create_task_with_deps(
        &owner.tasks,
        "Dependent A",
        TaskStatus::Backlog,
        vec![target_b.id.clone()],
        "file:src/dep_a.rs",
    );
    let target_c = create_task_with_deps(
        &owner.tasks,
        "Dependency C",
        TaskStatus::Backlog,
        Vec::new(),
        "file:src/dep_c.rs",
    );
    let dependent_d = create_task_with_deps(
        &owner.tasks,
        "Dependent D",
        TaskStatus::Backlog,
        vec![target_c.id.clone()],
        "file:src/dep_d.rs",
    );

    let default_filter = TaskListFilter {
        terminal_last: true,
        ..TaskListFilter::default()
    };
    let backlog_filter = TaskListFilter {
        statuses: Some(vec![TaskStatus::Backlog]),
        ..TaskListFilter::default()
    };
    reader_tasks
        .query_task_rows(&default_filter, 50, None, TaskListHydration::EnvelopeOnly)
        .expect("warm index stamps");

    let ready_residual = |task: &orbit_types::task::Task,
                          statuses: &BTreeMap<String, TaskStatus>| {
        let reference_index = TaskReferenceIndex::from_status_index(statuses);
        task_dependencies_ready_with_index(task, statuses, &reference_index)
    };
    let measure = |op: &dyn Fn() -> TaskPage| {
        let before = store_records::task_bundle::LISTING_BUNDLE_READS.with(std::cell::Cell::get);
        let (page, events) = lock_events_observed(op, |_| {});
        let reads =
            store_records::task_bundle::LISTING_BUNDLE_READS.with(std::cell::Cell::get) - before;
        assert!(
            !events.iter().any(|event| {
                matches!(
                    event.get("message").map(String::as_str),
                    Some(WAITING_FOR_LOCK) | Some(WAITING_FOR_WRITER) | Some(INDEX_FALLBACK)
                )
            }),
            "must neither wait on bundle lock/writer nor scan workspace: {events:?}"
        );
        (page, reads)
    };

    // Before B finishes, A is NOT ready (B is in-progress).
    let (before_page, _) = measure(&|| {
        reader_tasks
            .query_task_rows(
                &backlog_filter,
                50,
                Some(&ready_residual),
                TaskListHydration::EnvelopeOnly,
            )
            .expect("ready backlog before B commit")
    });
    assert!(
        before_page
            .items
            .iter()
            .all(|row| row.task.id != dependent_a.id),
        "A must not be ready while B is in-progress"
    );

    // Hold B's transition InProgress -> Done mid-apply.
    let writer = owner.boundary_with(FileLockOptions {
        timeout: HANDSHAKE_TIMEOUT,
        warn_after: HANDSHAKE_TIMEOUT,
        record_shared_holders: true,
        warn_held_after: Some(Duration::ZERO),
        prefer_exclusive_waiters: true,
    });
    let b_id = target_b.id.clone();
    let (applying_tx, applying) = mpsc::channel();
    let (release_tx, release) = mpsc::channel();
    let committer = std::thread::spawn(move || {
        slow_apply::set(move || {
            applying_tx.send(()).expect("signal slow apply");
            release
                .recv_timeout(HANDSHAKE_TIMEOUT)
                .expect("release slow apply");
        });
        writer
            .commit_boundary()
            .commit_task_transition(&TaskCoordinationCommitParams {
                task_id: b_id,
                actor: "codex".into(),
                expected_status: vec![TaskStatus::InProgress],
                status: Some(TaskStatus::Done),
                ..TaskCoordinationCommitParams::default()
            })
            .expect("commit B -> Done")
    });
    applying
        .recv_timeout(HANDSHAKE_TIMEOUT)
        .expect("B commit reaches apply");

    // 1. Compact & Full `--ready` on backlog_filter across query_task_rows,
    // query_task_row_pages, and observe_task_rows.
    let expected_ready_total = before_page.total + 1;
    for hydration in [TaskListHydration::EnvelopeOnly, TaskListHydration::Full] {
        let expected_max_reads = match hydration {
            TaskListHydration::EnvelopeOnly => 0,
            TaskListHydration::Full => LIMIT as u64,
        };
        let (page, reads) = measure(&|| {
            reader_tasks
                .query_task_rows(&backlog_filter, LIMIT, Some(&ready_residual), hydration)
                .expect("query_task_rows ready backlog during B apply")
        });
        assert!(reads <= expected_max_reads, "reads={reads}");
        assert_eq!(page.status_by_id.get(&target_b.id), Some(&TaskStatus::Done));
        assert!(page.items.iter().any(|row| row.task.id == dependent_a.id));
        assert_eq!(page.total, expected_ready_total);

        let (page, reads) = measure(&|| {
            reader_tasks
                .query_task_row_pages(
                    &[(backlog_filter.clone(), LIMIT)],
                    Some(&ready_residual),
                    hydration,
                )
                .expect("query_task_row_pages ready backlog during B apply")
                .pop()
                .expect("one page")
        });
        assert!(reads <= expected_max_reads, "reads={reads}");
        assert_eq!(page.status_by_id.get(&target_b.id), Some(&TaskStatus::Done));
        assert!(page.items.iter().any(|row| row.task.id == dependent_a.id));
        assert_eq!(page.total, expected_ready_total);

        let (page, reads) = measure(&|| {
            reader_tasks
                .observe_task_rows(&backlog_filter, LIMIT, Some(&ready_residual), hydration)
                .expect("observe_task_rows ready backlog during B apply")
        });
        assert!(reads <= expected_max_reads, "reads={reads}");
        assert_eq!(page.status_by_id.get(&target_b.id), Some(&TaskStatus::Done));
        assert!(page.items.iter().any(|row| row.task.id == dependent_a.id));
        assert_eq!(page.total, expected_ready_total);

        // Non-residual backlog listing (B is outside selected) also reports B as Done.
        let (page, reads) = measure(&|| {
            reader_tasks
                .query_task_rows(&backlog_filter, LIMIT, None, hydration)
                .expect("query_task_rows backlog without residual during B apply")
        });
        assert!(reads <= expected_max_reads, "reads={reads}");
        assert_eq!(page.status_by_id.get(&target_b.id), Some(&TaskStatus::Done));
    }

    // 2. Default compact listing (both with and without residual) sees B as Done.
    let (page, reads) = measure(&|| {
        reader_tasks
            .query_task_rows(&default_filter, 50, None, TaskListHydration::EnvelopeOnly)
            .expect("compact default listing during B apply")
    });
    assert_eq!(reads, 0);
    assert_eq!(page.status_by_id.get(&target_b.id), Some(&TaskStatus::Done));

    let (page, reads) = measure(&|| {
        reader_tasks
            .observe_task_rows(
                &default_filter,
                50,
                Some(&ready_residual),
                TaskListHydration::EnvelopeOnly,
            )
            .expect("observe compact ready default listing during B apply")
    });
    assert_eq!(reads, 0);
    assert_eq!(page.status_by_id.get(&target_b.id), Some(&TaskStatus::Done));
    assert!(page.items.iter().any(|row| row.task.id == dependent_a.id));

    release_tx.send(()).expect("release B apply");
    committer.join().expect("B committer finishes");

    // The archived envelope is visible before its index row and history are
    // published. All compact listing variants must retain B's indexed Done.
    let writer = owner.boundary_with(FileLockOptions {
        timeout: HANDSHAKE_TIMEOUT,
        warn_after: HANDSHAKE_TIMEOUT,
        record_shared_holders: true,
        warn_held_after: Some(Duration::ZERO),
        prefer_exclusive_waiters: true,
    });
    let b_id = target_b.id.clone();
    let (applying_tx, applying) = mpsc::channel();
    let (release_tx, release) = mpsc::channel();
    let committer = std::thread::spawn(move || {
        slow_apply::set(move || {
            applying_tx.send(()).expect("signal archive apply");
            release
                .recv_timeout(HANDSHAKE_TIMEOUT)
                .expect("release archive");
        });
        writer
            .commit_boundary()
            .commit_task_transition(&TaskCoordinationCommitParams {
                task_id: b_id,
                actor: "codex".into(),
                expected_status: vec![TaskStatus::Done],
                status: Some(TaskStatus::Archived),
                ..TaskCoordinationCommitParams::default()
            })
            .expect("archive B")
    });
    applying
        .recv_timeout(HANDSHAKE_TIMEOUT)
        .expect("archive reaches apply");
    for variant in 0..4 {
        let (page, reads) = measure(&|| {
            let hydration = TaskListHydration::EnvelopeOnly;
            match variant {
                0 => reader_tasks.query_task_rows(
                    &backlog_filter,
                    LIMIT,
                    Some(&ready_residual),
                    hydration,
                ),
                1 => reader_tasks
                    .query_task_row_pages(
                        &[(backlog_filter.clone(), LIMIT)],
                        Some(&ready_residual),
                        hydration,
                    )
                    .map(|mut pages| pages.pop().expect("one page")),
                2 => reader_tasks.observe_task_rows(
                    &backlog_filter,
                    LIMIT,
                    Some(&ready_residual),
                    hydration,
                ),
                _ => reader_tasks
                    .observe_task_row_pages(
                        &[(backlog_filter.clone(), LIMIT)],
                        Some(&ready_residual),
                        hydration,
                    )
                    .map(|mut pages| pages.pop().expect("one page")),
            }
            .expect("ready listing during archive")
        });
        assert_eq!(reads, 0);
        assert_eq!(page.status_by_id.get(&target_b.id), Some(&TaskStatus::Done));
        assert!(page.items.iter().any(|row| row.task.id == dependent_a.id));
    }
    release_tx.send(()).expect("release archive apply");
    committer.join().expect("archive committer finishes");

    // 2b. Done -> Archived index publication between selection and status
    // lookup must still show the dependent as ready without waiting. The
    // writer publishes history and the index row while still holding the
    // bundle lock; the listing captured the archived override while the
    // snapshot still said Done.
    let target_e = create_task_with_deps(
        &owner.tasks,
        "Dependency E",
        TaskStatus::Done,
        Vec::new(),
        "file:src/dep_e.rs",
    );
    let dependent_f = create_task_with_deps(
        &owner.tasks,
        "Dependent F",
        TaskStatus::Backlog,
        vec![target_e.id.clone()],
        "file:src/dep_f.rs",
    );
    let target_g = create_task_with_deps(
        &owner.tasks,
        "Dependency G",
        TaskStatus::Backlog,
        Vec::new(),
        "file:src/dep_g.rs",
    );
    let dependent_h = create_task_with_deps(
        &owner.tasks,
        "Dependent H",
        TaskStatus::Backlog,
        vec![target_g.id.clone()],
        "file:src/dep_h.rs",
    );
    let dependent_h2 = create_task_with_deps(
        &owner.tasks,
        "Second dependent H",
        TaskStatus::Backlog,
        vec![target_g.id.clone()],
        "file:src/dep_h2.rs",
    );
    let unrelated = create_task_with_deps(
        &owner.tasks,
        "Related target",
        TaskStatus::Done,
        Vec::new(),
        "file:src/related.rs",
    );
    let related = create_task_with_relations(
        &owner.tasks,
        "Related task",
        TaskStatus::Backlog,
        Vec::new(),
        vec![TaskRelation {
            relation_type: TaskRelationType::RelatedTo,
            target: unrelated.id.clone(),
            regression: None,
        }],
        "file:src/related_task.rs",
    );
    // Warm the new rows so the published-window listing exercises the
    // override path rather than a cold-scan fallback.
    reader_tasks
        .query_task_rows(&default_filter, 50, None, TaskListHydration::EnvelopeOnly)
        .expect("warm index stamps for E/G");
    let run_publish_window_listing = |target_id: &str,
                                      dependent_id: &str,
                                      from: TaskStatus,
                                      expect_ready: bool,
                                      expect_status: TaskStatus,
                                      blocking: bool| {
        let writer = owner.boundary_with(FileLockOptions {
            timeout: HANDSHAKE_TIMEOUT,
            warn_after: HANDSHAKE_TIMEOUT,
            record_shared_holders: true,
            warn_held_after: Some(Duration::ZERO),
            prefer_exclusive_waiters: true,
        });
        let task_id = target_id.to_string();
        let (applying_tx, applying) = mpsc::channel();
        let (allow_publish_tx, allow_publish) = mpsc::channel::<()>();
        let (published_tx, published) = mpsc::channel::<()>();
        let (allow_unlock_tx, allow_unlock) = mpsc::channel::<()>();
        let committer = std::thread::spawn(move || {
            slow_apply::set(move || {
                applying_tx.send(()).expect("signal publish-window apply");
                allow_publish
                    .recv_timeout(HANDSHAKE_TIMEOUT)
                    .expect("release publish-window apply to publish");
            });
            publish_checkpoint::set(move || {
                published_tx
                    .send(())
                    .expect("signal publish-window published");
                allow_unlock
                    .recv_timeout(HANDSHAKE_TIMEOUT)
                    .expect("release publish-window bundle lock");
            });
            writer
                .commit_boundary()
                .commit_task_transition(&TaskCoordinationCommitParams {
                    task_id,
                    actor: "codex".into(),
                    expected_status: vec![from],
                    status: Some(TaskStatus::Archived),
                    ..TaskCoordinationCommitParams::default()
                })
                .expect("archive in publish window")
        });
        applying
            .recv_timeout(HANDSHAKE_TIMEOUT)
            .expect("publish-window commit reaches apply");
        // First compact variant runs with its selection before publication
        // and its status lookup after, via deterministic checkpoints.
        let (at_status_tx, at_status) = mpsc::channel::<()>();
        let (proceed_tx, proceed) = mpsc::channel::<()>();
        let (result_tx, result) =
            mpsc::channel::<(TaskPage, u64, Vec<BTreeMap<String, String>>, [usize; 3])>();
        let reader_tasks_clone = Arc::clone(reader_tasks);
        let measured_id = target_id.to_string();
        let backlog_filter_clone = backlog_filter.clone();
        let reader = std::thread::spawn(move || {
            listing_status_checkpoint::clear_counts();
            listing_status_checkpoint::set(move || {
                at_status_tx
                    .send(())
                    .expect("signal listing at status lookup");
                proceed
                    .recv_timeout(HANDSHAKE_TIMEOUT)
                    .expect("release listing status lookup after publish");
            });
            let before =
                store_records::task_bundle::LISTING_BUNDLE_READS.with(std::cell::Cell::get);
            let (page, events) = lock_events_observed(
                || {
                    reader_tasks_clone
                        .query_task_rows(
                            &backlog_filter_clone,
                            50,
                            Some(&|task: &orbit_types::task::Task,
                                   statuses: &BTreeMap<String, TaskStatus>| {
                                let reference_index =
                                    TaskReferenceIndex::from_status_index(statuses);
                                task_dependencies_ready_with_index(task, statuses, &reference_index)
                            }),
                            TaskListHydration::EnvelopeOnly,
                        )
                        .expect("ready listing across publish")
                },
                |_| {},
            );
            let reads = store_records::task_bundle::LISTING_BUNDLE_READS.with(std::cell::Cell::get)
                - before;
            result_tx
                .send((
                    page,
                    reads,
                    events,
                    [
                        listing_status_checkpoint::count(&measured_id, "override_probe"),
                        listing_status_checkpoint::count(&measured_id, "events"),
                        listing_status_checkpoint::count(&measured_id, "history"),
                    ],
                ))
                .expect("return publish-window listing");
        });
        at_status
            .recv_timeout(HANDSHAKE_TIMEOUT)
            .expect("listing reaches status lookup before publish");
        allow_publish_tx
            .send(())
            .expect("let writer publish history and index");
        published
            .recv_timeout(HANDSHAKE_TIMEOUT)
            .expect("writer publishes while still holding the bundle lock");
        proceed_tx
            .send(())
            .expect("let listing look up statuses after publish");
        let (page, reads, events, counts) = result
            .recv_timeout(HANDSHAKE_TIMEOUT)
            .expect("publish-window listing finishes");
        assert!(
            !events.iter().any(|event| {
                matches!(
                    event.get("message").map(String::as_str),
                    Some(WAITING_FOR_LOCK) | Some(WAITING_FOR_WRITER) | Some(INDEX_FALLBACK)
                )
            }),
            "must neither wait on bundle lock/writer nor scan workspace: {events:?}"
        );
        assert_eq!(
            reads, 0,
            "compact listing across publish must read no bundles"
        );
        assert_eq!(
            page.status_by_id.get(target_id),
            Some(&expect_status),
            "publish-window status projection"
        );
        assert_eq!(
            page.items.iter().any(|row| row.task.id == dependent_id),
            expect_ready,
            "publish-window readiness"
        );
        assert_eq!(counts, if blocking { [1, 1, 0] } else { [0, 0, 0] });
        reader.join().expect("publish-window reader finishes");
        // Remaining compact variants run after publication while the writer
        // still holds the lock, covering the post-publication start.
        for variant in 1..4 {
            listing_status_checkpoint::clear_counts();
            let (page, reads) = measure(&|| {
                let hydration = TaskListHydration::EnvelopeOnly;
                match variant {
                    1 => reader_tasks
                        .query_task_row_pages(
                            &[(backlog_filter.clone(), 50)],
                            Some(&ready_residual),
                            hydration,
                        )
                        .map(|mut pages| pages.pop().expect("one page")),
                    2 => reader_tasks.observe_task_rows(
                        &backlog_filter,
                        50,
                        Some(&ready_residual),
                        hydration,
                    ),
                    _ => reader_tasks
                        .observe_task_row_pages(
                            &[(backlog_filter.clone(), 50)],
                            Some(&ready_residual),
                            hydration,
                        )
                        .map(|mut pages| pages.pop().expect("one page")),
                }
                .expect("ready listing after publish while locked")
            });
            assert_eq!(
                listing_status_checkpoint::count(target_id, "probe"),
                usize::from(blocking)
            );
            assert_eq!(
                listing_status_checkpoint::count(target_id, "events"),
                usize::from(blocking)
            );
            assert_eq!(listing_status_checkpoint::count(target_id, "history"), 0);
            assert_eq!(
                reads, 0,
                "compact listing after publish must read no bundles"
            );
            assert_eq!(
                page.status_by_id.get(target_id),
                Some(&expect_status),
                "post-publish status projection"
            );
            assert_eq!(
                page.items.iter().any(|row| row.task.id == dependent_id),
                expect_ready,
                "post-publish readiness"
            );
        }
        allow_unlock_tx
            .send(())
            .expect("release publish-window bundle lock");
        committer.join().expect("publish-window committer finishes");
        listing_status_checkpoint::clear_counts();
        let page = reader_tasks
            .query_task_rows(
                &backlog_filter,
                1,
                Some(&ready_residual),
                TaskListHydration::EnvelopeOnly,
            )
            .expect("one-row ready page after unlock");
        assert_eq!(page.status_by_id.get(target_id), Some(&expect_status));
        assert_eq!(
            listing_status_checkpoint::count(target_id, "probe"),
            usize::from(blocking)
        );
        assert_eq!(
            listing_status_checkpoint::count(target_id, "history"),
            usize::from(blocking)
        );
        assert_eq!(listing_status_checkpoint::count(target_id, "events"), 0);
    };
    run_publish_window_listing(
        &target_e.id,
        &dependent_f.id,
        TaskStatus::Done,
        true,
        TaskStatus::Done,
        true,
    );
    run_publish_window_listing(
        &target_g.id,
        &dependent_h.id,
        TaskStatus::Backlog,
        false,
        TaskStatus::Archived,
        true,
    );
    assert!(
        !reader_tasks
            .query_task_rows(
                &backlog_filter,
                50,
                Some(&ready_residual),
                TaskListHydration::EnvelopeOnly
            )
            .expect("shared dependency listing")
            .items
            .iter()
            .any(|row| row.task.id == dependent_h2.id)
    );
    run_publish_window_listing(
        &unrelated.id,
        &related.id,
        TaskStatus::Done,
        true,
        TaskStatus::Archived,
        false,
    );

    // 3. Also verify slow commit C (Backlog -> InProgress) keeps D unready and
    // reports C as InProgress in compact status_by_id.
    let writer = owner.boundary_with(FileLockOptions {
        timeout: HANDSHAKE_TIMEOUT,
        warn_after: HANDSHAKE_TIMEOUT,
        record_shared_holders: true,
        warn_held_after: Some(Duration::ZERO),
        prefer_exclusive_waiters: true,
    });
    let c_id = target_c.id.clone();
    let (applying_tx, applying) = mpsc::channel();
    let (release_tx, release) = mpsc::channel();
    let committer = std::thread::spawn(move || {
        slow_apply::set(move || {
            applying_tx.send(()).expect("signal C slow apply");
            release
                .recv_timeout(HANDSHAKE_TIMEOUT)
                .expect("release C slow apply");
        });
        writer
            .commit_boundary()
            .commit_task_transition(&TaskCoordinationCommitParams {
                task_id: c_id,
                actor: "codex".into(),
                expected_status: vec![TaskStatus::Backlog],
                status: Some(TaskStatus::InProgress),
                ..TaskCoordinationCommitParams::default()
            })
            .expect("commit C -> InProgress")
    });
    applying
        .recv_timeout(HANDSHAKE_TIMEOUT)
        .expect("C commit reaches apply");

    let (page, reads) = measure(&|| {
        reader_tasks
            .query_task_rows(
                &backlog_filter,
                50,
                Some(&ready_residual),
                TaskListHydration::EnvelopeOnly,
            )
            .expect("compact ready backlog during C apply")
    });
    assert_eq!(reads, 0);
    assert_eq!(
        page.status_by_id.get(&target_c.id),
        Some(&TaskStatus::InProgress)
    );
    assert!(
        page.items.iter().all(|row| row.task.id != dependent_d.id),
        "D must remain unready while C is in-flight Backlog -> InProgress"
    );

    release_tx.send(()).expect("release C apply");
    committer.join().expect("C committer finishes");
}

fn open_workspace_in_root(
    root: &std::path::Path,
    partition: &str,
) -> (Arc<TestPartition>, Arc<TaskV2Store>, PathBuf, PathBuf) {
    let registry = TaskRegistryStore::open(&task_registry_path(root)).expect("open registry");
    let repo = root.join(partition);
    let orbit_dir = repo.join(".orbit");
    std::fs::create_dir_all(&orbit_dir).expect("create orbit dir");
    registry
        .bind_workspace(BindWorkspaceParams {
            partition_id: Some(partition.to_string()),
            slug: partition.to_string(),
            repo_root: repo.clone(),
            workspace_path: repo.clone(),
            orbit_dir: orbit_dir.clone(),
            repo_fingerprint: None,
        })
        .expect("bind workspace");
    let store = Store::open(&root.join("state.sqlite")).expect("open store");
    let backends = crate::CoordinatedWorkspaceBackends::workspace_coordinated_backends(
        registry.clone(),
        partition.into(),
        store.clone(),
    )
    .expect("compose");
    let partition = TestPartition::new(backends.commit_boundary, registry, store);
    (Arc::new(partition), backends.task.task, repo, orbit_dir)
}

/// ORB-31935: while a document-only write in workspace B holds B's bundle lock
/// and has created `.pending-write.yaml`, a ready-filtered compact listing in
/// workspace A must still resolve a completed-then-archived prerequisite in B as
/// `Done` (keeping its dependent ready) without waiting for B's bundle lock,
/// while an archive that never reached `Done` or whose history/pending record is
/// unreadable stays `Archived` (keeping its dependent unready).
fn assert_cross_workspace_pending_document_write_completed_archive() {
    let owner_a = Owner::open(0);
    let (boundary_b, tasks_b) = owner_a.open_peer("ws_peer_b");

    let completed_archive = create_task_with_deps(
        &tasks_b,
        "Completed prerequisite",
        TaskStatus::Done,
        Vec::new(),
        "file:src/completed_archive.rs",
    );
    boundary_b
        .commit_boundary()
        .commit_task_transition(&TaskCoordinationCommitParams {
            task_id: completed_archive.id.clone(),
            actor: "codex".into(),
            expected_status: vec![TaskStatus::Done],
            status: Some(TaskStatus::Archived),
            ..TaskCoordinationCommitParams::default()
        })
        .expect("archive completed prerequisite");

    let uncompleted_archive = create_task_with_deps(
        &tasks_b,
        "Uncompleted prerequisite",
        TaskStatus::Backlog,
        Vec::new(),
        "file:src/uncompleted_archive.rs",
    );
    boundary_b
        .commit_boundary()
        .commit_task_transition(&TaskCoordinationCommitParams {
            task_id: uncompleted_archive.id.clone(),
            actor: "codex".into(),
            expected_status: vec![TaskStatus::Backlog],
            status: Some(TaskStatus::Archived),
            ..TaskCoordinationCommitParams::default()
        })
        .expect("archive uncompleted prerequisite");

    let unreadable_archive = create_task_with_deps(
        &tasks_b,
        "Unreadable prerequisite",
        TaskStatus::Done,
        Vec::new(),
        "file:src/unreadable_archive.rs",
    );
    boundary_b
        .commit_boundary()
        .commit_task_transition(&TaskCoordinationCommitParams {
            task_id: unreadable_archive.id.clone(),
            actor: "codex".into(),
            expected_status: vec![TaskStatus::Done],
            status: Some(TaskStatus::Archived),
            ..TaskCoordinationCommitParams::default()
        })
        .expect("archive unreadable prerequisite");

    let ready_dependent = create_task_with_deps(
        &owner_a.tasks,
        "Ready dependent",
        TaskStatus::Backlog,
        vec![completed_archive.id.clone()],
        "file:src/ready_dep.rs",
    );
    let unready_dependent = create_task_with_deps(
        &owner_a.tasks,
        "Unready dependent",
        TaskStatus::Backlog,
        vec![uncompleted_archive.id.clone()],
        "file:src/unready_dep.rs",
    );
    let unreadable_dependent = create_task_with_deps(
        &owner_a.tasks,
        "Unreadable dependent",
        TaskStatus::Backlog,
        vec![unreadable_archive.id.clone()],
        "file:src/unreadable_dep.rs",
    );

    let default_filter = TaskListFilter {
        terminal_last: true,
        ..TaskListFilter::default()
    };
    let backlog_filter = TaskListFilter {
        statuses: Some(vec![TaskStatus::Backlog]),
        ..TaskListFilter::default()
    };
    owner_a
        .tasks
        .query_task_rows(&default_filter, 50, None, TaskListHydration::EnvelopeOnly)
        .expect("warm index stamps in workspace A");

    let ready_residual = |task: &orbit_types::task::Task,
                          statuses: &BTreeMap<String, TaskStatus>| {
        let reference_index = TaskReferenceIndex::from_status_index(statuses);
        task_dependencies_ready_with_index(task, statuses, &reference_index)
    };
    let run_compact_ready = |variant: usize| {
        listing_status_checkpoint::clear_counts();
        let before = store_records::task_bundle::LISTING_BUNDLE_READS.with(std::cell::Cell::get);
        let (page, events) = lock_events_observed(
            || {
                let hydration = TaskListHydration::EnvelopeOnly;
                match variant {
                    0 => owner_a.tasks.query_task_rows(
                        &backlog_filter,
                        50,
                        Some(&ready_residual),
                        hydration,
                    ),
                    1 => owner_a
                        .tasks
                        .query_task_row_pages(
                            &[(backlog_filter.clone(), 50)],
                            Some(&ready_residual),
                            hydration,
                        )
                        .map(|mut pages| pages.pop().expect("one page")),
                    2 => owner_a.tasks.observe_task_rows(
                        &backlog_filter,
                        50,
                        Some(&ready_residual),
                        hydration,
                    ),
                    _ => owner_a
                        .tasks
                        .observe_task_row_pages(
                            &[(backlog_filter.clone(), 50)],
                            Some(&ready_residual),
                            hydration,
                        )
                        .map(|mut pages| pages.pop().expect("one page")),
                }
                .expect("compact ready listing in workspace A")
            },
            |_| {},
        );
        let reads =
            store_records::task_bundle::LISTING_BUNDLE_READS.with(std::cell::Cell::get) - before;
        assert!(
            !events.iter().any(|event| {
                matches!(
                    event.get("message").map(String::as_str),
                    Some(WAITING_FOR_LOCK) | Some(WAITING_FOR_WRITER) | Some(INDEX_FALLBACK)
                )
            }),
            "must neither wait on bundle lock/writer nor scan workspace: {events:?}"
        );
        assert!(
            !events.iter().any(|event| {
                event.get("task_id") == Some(&completed_archive.id)
                    && event.get("message").is_some_and(|message| {
                        message.contains("archived dependency history unreadable")
                    })
            }),
            "completed archive history must remain readable: {events:?}"
        );
        assert_eq!(reads, 0, "compact listing must read no bundles");
        page
    };

    let pause_document_update =
        |target_id: &str, title: Option<&str>, description: Option<&str>| {
            let tasks = Arc::clone(&tasks_b);
            let target_id = target_id.to_string();
            let title = title.map(ToOwned::to_owned);
            let description = description.map(ToOwned::to_owned);
            let (paused_tx, paused) = mpsc::channel();
            let (release_tx, release) = mpsc::channel();
            let writer = std::thread::spawn(move || {
                pending_document_write_checkpoint::set(move || {
                    paused_tx
                        .send(())
                        .expect("signal pending-write marker created");
                    release
                        .recv_timeout(HANDSHAKE_TIMEOUT)
                        .expect("release paused document write");
                });
                tasks
                    .update_task_document(
                        &target_id,
                        &TaskDocumentUpdateParams {
                            actor: "codex".into(),
                            title,
                            description,
                            ..Default::default()
                        },
                    )
                    .expect("document update")
            });
            paused
                .recv_timeout(HANDSHAKE_TIMEOUT)
                .expect("writer pauses after creating pending-write marker");
            (release_tx, writer)
        };

    // 1. Live title + description write pending on completed archive in B.
    let completed_bundle = boundary_b
        .bundle_store
        .bundle_path(&completed_archive.id)
        .expect("completed bundle path");
    let (release_tx, writer) = pause_document_update(
        &completed_archive.id,
        Some("Updated archived prerequisite title"),
        Some("Updated archived prerequisite description"),
    );
    assert!(
        completed_bundle.join(PENDING_WRITE_FILE_NAME).is_file(),
        "pending-write marker must exist while paused"
    );
    for variant in 0..4 {
        let page = run_compact_ready(variant);
        assert_eq!(
            listing_status_checkpoint::count(&completed_archive.id, "probe"),
            1
        );
        assert_eq!(
            listing_status_checkpoint::count(&completed_archive.id, "events"),
            1
        );
        assert_eq!(
            listing_status_checkpoint::count(&completed_archive.id, "history"),
            0
        );
        assert_eq!(
            page.status_by_id.get(&completed_archive.id),
            Some(&TaskStatus::Done),
            "completed archive with live pending document write projects as Done (variant {variant})"
        );
        assert!(
            page.items
                .iter()
                .any(|row| row.task.id == ready_dependent.id),
            "dependent must stay ready during pending document write (variant {variant})"
        );
        assert_eq!(
            page.status_by_id.get(&uncompleted_archive.id),
            Some(&TaskStatus::Archived)
        );
        assert!(
            page.items
                .iter()
                .all(|row| row.task.id != unready_dependent.id)
        );
    }
    release_tx
        .send(())
        .expect("release completed document write");
    writer.join().expect("completed document writer finishes");

    // Pause after the envelope rename while the bundle lock and journal remain.
    let before_events =
        crate::driver::file::task_bundle::bundle_io::read_committed_events_at(&completed_bundle)
            .expect("read committed history before write");
    let events_path = completed_bundle.join(orbit_types::task::TASK_EVENTS_FILE_NAME);
    let original_events = std::fs::read(&events_path).expect("read event bytes");
    let old_envelope =
        std::fs::read(completed_bundle.join(orbit_types::task::TASK_ENVELOPE_FILE_NAME))
            .expect("read old envelope");
    let (paused_tx, paused) = mpsc::channel();
    let (release_tx, release) = mpsc::channel();
    let tasks = Arc::clone(&tasks_b);
    let id = completed_archive.id.clone();
    let target = completed_bundle.clone();
    let writer = std::thread::spawn(move || {
        crate::driver::file::task_bundle::bundle_io::pending_finish_checkpoint::set(
            target,
            move || {
                paused_tx.send(()).expect("signal finish checkpoint");
                release
                    .recv_timeout(HANDSHAKE_TIMEOUT)
                    .expect("release finish checkpoint");
            },
        );
        tasks
            .update_task_document(
                &id,
                &TaskDocumentUpdateParams {
                    actor: "codex".into(),
                    title: Some("Published title".into()),
                    ..Default::default()
                },
            )
            .expect("publish document update");
    });
    paused
        .recv_timeout(HANDSHAKE_TIMEOUT)
        .expect("writer reached finish checkpoint");
    assert_ne!(
        old_envelope,
        std::fs::read(completed_bundle.join(orbit_types::task::TASK_ENVELOPE_FILE_NAME))
            .expect("read published envelope")
    );
    assert!(completed_bundle.join(PENDING_WRITE_FILE_NAME).is_file());
    // A valid extra row represents an unsettled append and must not leak.
    use std::io::Write;
    let mut events_file = std::fs::OpenOptions::new()
        .append(true)
        .open(&events_path)
        .expect("open events");
    events_file
        .write_all(&original_events)
        .expect("append unsettled events");
    let committed =
        crate::driver::file::task_bundle::bundle_io::read_committed_events_at(&completed_bundle)
            .expect("read committed prefix");
    assert_eq!(committed.len(), before_events.len());
    for variant in 0..4 {
        let page = run_compact_ready(variant);
        assert_eq!(
            page.status_by_id.get(&completed_archive.id),
            Some(&TaskStatus::Done)
        );
        assert!(
            page.items
                .iter()
                .any(|row| row.task.id == ready_dependent.id)
        );
    }
    events_file
        .set_len(original_events.len() as u64)
        .expect("restore events");
    release_tx.send(()).expect("release writer");
    writer.join().expect("writer finishes");

    // 2. Live description write pending on never-Done archive in B keeps dependent unready.
    let uncompleted_bundle = boundary_b
        .bundle_store
        .bundle_path(&uncompleted_archive.id)
        .expect("uncompleted bundle path");
    let (release_tx, writer) = pause_document_update(
        &uncompleted_archive.id,
        None,
        Some("Updated never-done archive description"),
    );
    assert!(
        uncompleted_bundle.join(PENDING_WRITE_FILE_NAME).is_file(),
        "pending-write marker must exist while paused"
    );
    let page = run_compact_ready(0);
    assert_eq!(
        page.status_by_id.get(&uncompleted_archive.id),
        Some(&TaskStatus::Archived)
    );
    assert!(
        page.items
            .iter()
            .all(|row| row.task.id != unready_dependent.id)
    );
    assert!(
        page.items
            .iter()
            .any(|row| row.task.id == ready_dependent.id)
    );
    release_tx
        .send(())
        .expect("release uncompleted document write");
    writer.join().expect("uncompleted document writer finishes");

    // 3. Unreadable history (corrupt pending-write record while lock is held)
    // still keeps the dependency Archived and leaves its dependent unready
    // without failing the listing.
    let unreadable_bundle = boundary_b
        .bundle_store
        .bundle_path(&unreadable_archive.id)
        .expect("unreadable bundle path");
    let unreadable_pending = unreadable_bundle.join(PENDING_WRITE_FILE_NAME);
    let (locked_tx, locked) = mpsc::channel();
    let (unlock_tx, unlock) = mpsc::channel();
    let lock_target = bundle_lock_target(&unreadable_bundle);
    let pending_path_for_thread = unreadable_pending.clone();
    let locker = std::thread::spawn(move || {
        with_exclusive_file_lock(&lock_target, "task artifact v2", || {
            std::fs::write(&pending_path_for_thread, b"corrupt: [pending")
                .expect("write corrupt pending record");
            locked_tx.send(()).expect("signal unreadable hold");
            unlock
                .recv_timeout(HANDSHAKE_TIMEOUT)
                .expect("release unreadable hold");
            std::fs::remove_file(&pending_path_for_thread).expect("remove corrupt pending record");
            Ok::<(), orbit_common::OrbitError>(())
        })
        .expect("exclusive bundle lock");
    });
    locked
        .recv_timeout(HANDSHAKE_TIMEOUT)
        .expect("unreadable bundle locked");
    let page = run_compact_ready(0);
    assert_eq!(
        page.status_by_id.get(&unreadable_archive.id),
        Some(&TaskStatus::Archived)
    );
    assert!(
        page.items
            .iter()
            .all(|row| row.task.id != unreadable_dependent.id),
        "unreadable history must keep dependent unready"
    );
    assert!(
        page.items
            .iter()
            .any(|row| row.task.id == ready_dependent.id),
        "healthy completed archive remains ready alongside unreadable neighbor"
    );
    unlock_tx.send(()).expect("release unreadable hold");
    locker.join().expect("unreadable locker finishes");

    // A rename followed by a failed parent sync leaves the same journal after
    // the writer releases its lock. Even then the extra row stays hidden.
    orbit_common::fs::io::fail_next_staged_commit(
        completed_bundle.join(orbit_types::task::TASK_ENVELOPE_FILE_NAME),
        true,
    );
    assert!(
        tasks_b
            .update_task_document(
                &completed_archive.id,
                &TaskDocumentUpdateParams {
                    actor: "codex".into(),
                    title: Some("Sync failure title".into()),
                    ..Default::default()
                }
            )
            .is_err()
    );
    assert!(completed_bundle.join(PENDING_WRITE_FILE_NAME).is_file());
    events_file
        .write_all(&original_events)
        .expect("append unsettled events after failure");
    let committed =
        crate::driver::file::task_bundle::bundle_io::read_committed_events_at(&completed_bundle)
            .expect("read prefix after failed sync");
    assert_eq!(committed.len(), before_events.len());
    events_file
        .set_len(original_events.len() as u64)
        .expect("restore events after failure");
}

/// A directory on a real disk for the hold-time fixture: tmpfs syncs cost
/// nothing, so a hold measured there says nothing about a busy disk.
/// `ORBIT_HOLD_FIXTURE_DIR` overrides the default, the workspace `target/`.
fn hold_fixture_dir() -> PathBuf {
    let dir = std::env::var_os("ORBIT_HOLD_FIXTURE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
            manifest
                .ancestors()
                .nth(2)
                .unwrap_or(manifest)
                .join("target")
        });
    orbit_common::fs::io::create_private_dir_all(&dir).expect("create fixture dir");
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).expect("path");
        let mut stat = std::mem::MaybeUninit::<libc::statfs>::zeroed();
        // Safety: `statfs` reads the NUL-terminated path and fills only the
        // struct it is handed; a zero return means it did.
        assert_eq!(unsafe { libc::statfs(path.as_ptr(), stat.as_mut_ptr()) }, 0);
        assert_ne!(
            unsafe { stat.assume_init() }.f_type,
            libc::TMPFS_MAGIC,
            "the hold-time fixture needs a real disk, not tmpfs: {}",
            dir.display()
        );
    }
    dir
}

fn percentile(sorted: &[Duration], fraction: f64) -> Duration {
    let rank = ((sorted.len() as f64 * fraction).ceil() as usize).clamp(1, sorted.len());
    sorted[rank - 1]
}

/// [ORB-16389] Criterion 1, measured on demand: concurrent claim mutations
/// on a real disk, with every durability sync real, so each writer's syncs
/// are the others' fsync load. Reports the exclusive admission sections'
/// hold p50/p95 beside the mutations' own latency. Before the apply moved out
/// of the section the holds were p50 ~24 ms, p95 ~26-29 ms on an ext4 disk;
/// after, p50 ~1.2-1.3 ms and p95 ~1.5-1.9 ms. Run it explicitly:
/// `cargo test -p orbit-store --lib exclusive_claim_sections_stay_short -- --ignored --nocapture`.
#[test]
#[ignore = "measurement on a real disk with real syncs; run explicitly"]
#[allow(
    clippy::print_stderr,
    reason = "the measurement's report is its output"
)]
fn exclusive_claim_sections_stay_short_under_concurrent_durable_mutations() {
    let _durable = test_env::require_durable_syncs();
    let owner = Owner::open_in(
        tempfile::tempdir_in(hold_fixture_dir()).expect("tempdir"),
        HOLD_WRITERS * HOLD_CLAIMS_PER_WRITER,
    );
    let mut claims = (0..HOLD_WRITERS * HOLD_CLAIMS_PER_WRITER)
        .map(|index| {
            let admitted = owner.admit(&format!("hold-{index}"));
            admitted.bind(&owner.boundary);
            admitted
        })
        .collect::<Vec<_>>();
    let barrier = Arc::new(std::sync::Barrier::new(HOLD_WRITERS));
    let writers = (0..HOLD_WRITERS)
        .map(|_| {
            let mine = claims.split_off(claims.len() - HOLD_CLAIMS_PER_WRITER);
            let boundary = Arc::clone(&owner.boundary);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                SECTIONS.with(|sections| sections.borrow_mut().clear());
                barrier.wait();
                let mut latencies = Vec::new();
                for round in 0..HOLD_ROUNDS {
                    for claim in &mine {
                        let started = std::time::Instant::now();
                        let result = boundary
                            .mutate_execution_claim(
                                Some(&claim.worker()),
                                &format!("evidence-{round}"),
                                &ClaimMutation::Evidence(ClaimEvidence {
                                    summary: Some(format!("summary after round {round}")),
                                    comment: Some(format!("progress in round {round}")),
                                    ..Default::default()
                                }),
                            )
                            .expect("evidence");
                        latencies.push(started.elapsed());
                        assert_eq!(result.phase, ExecutionClaimPhase::Running);
                    }
                }
                let holds = SECTIONS.with(|sections| sections.borrow().clone());
                (mine, holds, latencies)
            })
        })
        .collect::<Vec<_>>();
    let mut holds = Vec::new();
    let mut syncs = Vec::new();
    let mut latencies = Vec::new();
    for writer in writers {
        let (mine, sections, mutation) = writer.join().expect("writer thread");
        for claim in &mine {
            let bundle = owner
                .boundary
                .bundle_store
                .read_bundle_lightweight(&claim.claim.task_id)
                .expect("read bundle");
            assert_eq!(
                bundle.comments.len(),
                HOLD_ROUNDS,
                "every committed comment landed on {}",
                claim.claim.task_id
            );
            assert_eq!(
                bundle.execution_summary.trim(),
                format!("summary after round {}", HOLD_ROUNDS - 1)
            );
        }
        let admissions = sections
            .iter()
            .filter(|section| section.kind == "admission");
        syncs.extend(admissions.clone().map(|section| section.durability_syncs));
        holds.extend(admissions.map(|section| section.held));
        latencies.extend(mutation);
    }
    assert_eq!(
        holds.len(),
        HOLD_WRITERS * HOLD_CLAIMS_PER_WRITER * HOLD_ROUNDS,
        "one exclusive section per mutation"
    );
    holds.sort();
    latencies.sort();
    let (hold_p50, hold_p95) = (percentile(&holds, 0.5), percentile(&holds, 0.95));
    let mutation_p50 = percentile(&latencies, 0.5);
    syncs.sort_unstable();
    assert_eq!(
        syncs.last(),
        Some(&0),
        "a claim mutation's admission section leaves every durability sync to its apply, \
         which runs after the section"
    );
    eprintln!(
        "exclusive admission hold over {} sections: p50 {hold_p50:?}, p95 {hold_p95:?}, \
         durability syncs {}..={}; mutation latency p50 {mutation_p50:?}, p95 {:?}",
        holds.len(),
        syncs[0],
        syncs[syncs.len() - 1],
        percentile(&latencies, 0.95),
    );
}
