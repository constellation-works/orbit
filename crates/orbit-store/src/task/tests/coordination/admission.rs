//! ORB-14724: a pull admission holds its partition's commit boundary
//! exclusively, so the partition's task writes wait while it runs. The
//! section must cost what one decision needs, not what the partition holds,
//! and a candidate that changes between selection and the section must never
//! be admitted from the selection's stale view.
//!
//! ORB-15106: it held the host lock exclusively too, so every workspace's
//! task reads and writes on the host waited on one drain's admissions. Only a
//! decision that reads another partition's dependency may still stall other
//! partitions.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_common::fs::io::FileLockOptions;
use orbit_common::test_env::{self, FixtureProgress};
use orbit_types::task::{Task, TaskComment, TaskHistoryEntry, TaskPriority, TaskStatus, TaskType};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

use crate::Store;
use crate::boundary::coordination::TaskCommitBoundary;
use crate::boundary::coordination::after_selection;
use crate::boundary::coordination::section_probe::{SECTIONS, SectionCost};
use crate::boundary::coordination::{AdmissionCall, ValidationHold};
use crate::contract::*;
use crate::repository::task_index::{BindWorkspaceParams, TaskRegistryStore, task_registry_path};
use crate::task::TaskV2Store;

const PARTITION: &str = "orbit-test-123456";
const OTHER_PARTITION: &str = "other-test-654321";

/// Large enough that scanning the full partition exceeds the 18-bundle read
/// bound, without making this admission test spend minutes on durable seeding.
const PARTITION_TASKS: usize = 128;

const BACKLOG: usize = 40;

const IN_PROGRESS: usize = 10;

const REVIEW: usize = 5;

/// Backlog tasks the selection itself rules out, ahead of the admitted one.
const CONFLICTING: usize = 5;

const NO_HOLD: &ValidationHold<'static> =
    &|_: &Task, _: &[TaskComment], _: &[TaskHistoryEntry]| Ok(None);
/// One owner partition: its commit boundary and a task store inside it.
struct Owner {
    _root: Option<TempDir>,
    root: PathBuf,
    partition: &'static str,
    boundary: Arc<TaskCommitBoundary>,
    tasks: Arc<TaskV2Store>,
    repo: PathBuf,
    orbit_dir: PathBuf,
}
impl Owner {
    fn open() -> Self {
        // A partition seed fsyncs every task; keep it off a disk-backed `TMPDIR`.
        let root = tempfile::tempdir_in(test_env::bulk_write_temp_dir()).expect("tempdir");
        let mut owner = Self::open_in(root.path(), PARTITION);
        owner._root = Some(root);
        owner
    }

    /// Another workspace partition on the same host: the same registry,
    /// journal and host lock.
    fn neighbour(&self) -> Self {
        Self::open_in(&self.root, OTHER_PARTITION)
    }

    fn open_in(root: &Path, partition: &'static str) -> Self {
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
            store,
        )
        .expect("compose");
        let tasks = Arc::new(TaskV2Store::with_commit_boundary(
            registry,
            partition.into(),
            Arc::clone(&backends.commit_boundary),
        ));
        Self {
            _root: None,
            root: root.to_path_buf(),
            partition,
            boundary: backends.commit_boundary,
            tasks,
            repo,
            orbit_dir,
        }
    }

    /// A second handle on this partition's boundary that gives up on a
    /// contended lock within milliseconds, standing in for an ordinary
    /// section that would otherwise wait out the production deadline.
    fn impatient_boundary(&self) -> TaskCommitBoundary {
        TaskCommitBoundary::new(
            Store::open(&self.root.join("state.sqlite")).expect("open store"),
            TaskRegistryStore::open(&task_registry_path(&self.root)).expect("open registry"),
            self.partition.into(),
        )
        .expect("open boundary")
        .with_lock_options(FileLockOptions {
            timeout: Duration::from_millis(300),
            warn_after: Duration::from_millis(20),
            record_shared_holders: true,
            warn_held_after: None,
            prefer_exclusive_waiters: true,
        })
    }

    fn create(&self, spec: Spec<'_>) -> Task {
        self.tasks
            .create_task(TaskCreateParams {
                actor: "codex".into(),
                parent_id: None,
                title: spec.title.into(),
                description: "Detailed task description".into(),
                acceptance_criteria: vec!["First criterion".into()],
                dependencies: spec.dependencies,
                relations: Vec::new(),
                tags: Vec::new(),
                hold: None,
                required_tools: Vec::new(),
                granted_tools: Vec::new(),
                requires_labels: Vec::new(),
                not_before: None,
                plan: "1. Do the work".into(),
                execution_summary: String::new(),
                context_files: vec![spec.file],
                repo_root: None,
                created_by: Some("codex".into()),
                created_by_model: None,
                planned_by: None,
                implemented_by: None,
                status: spec.status,
                priority: spec.priority,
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
            })
            .expect("create task")
    }

    /// Admit one request, re-checking each committed candidate's holds with
    /// `hold`, and return the receipt with the one admission section's cost.
    fn admit(
        &self,
        request_id: &str,
        hold: &ValidationHold<'_>,
    ) -> (AdmissionReceipt, SectionCost) {
        let (receipt, sections) = self.admit_sections(request_id, hold);
        assert_eq!(sections.len(), 1, "one exclusive section per admission");
        (receipt, sections[0])
    }

    /// [`Self::admit`], returning every admission section it entered.
    fn admit_sections(
        &self,
        request_id: &str,
        hold: &ValidationHold<'_>,
    ) -> (AdmissionReceipt, Vec<SectionCost>) {
        SECTIONS.with(|sections| sections.borrow_mut().clear());
        let lookup = self
            .boundary
            .admit_task(AdmissionCall {
                identity: &AdmissionIdentity::trusted_remote(ExecutionLocation {
                    machine_id: "machine-a".into(),
                    machine_name: None,
                }),
                request: &request(request_id),
                ordering: &AdmissionOrdering::default(),
                owner_version: "test",
                repo_root: &self.repo,
                orbit_dir: &self.orbit_dir,
                admission_holds: &BTreeMap::new(),
                held: &BTreeMap::new(),
                validation_hold: hold,
                effective_task: None,
                guidance_capture: None,
            })
            .expect("admit");
        let AdmissionLookup::Found { receipt, .. } = lookup else {
            panic!("expected a receipt: {lookup:?}");
        };
        let sections = SECTIONS.with(|sections| sections.borrow().clone());
        (*receipt, sections)
    }

    fn status(&self, id: &str) -> TaskStatus {
        self.tasks.get_task_bare(id).unwrap().unwrap().status
    }
}
struct Spec<'a> {
    title: &'a str,
    status: TaskStatus,
    priority: TaskPriority,
    file: String,
    dependencies: Vec<String>,
}
impl<'a> Spec<'a> {
    fn new(title: &'a str, status: TaskStatus, file: &str) -> Self {
        Self {
            title,
            status,
            priority: TaskPriority::Medium,
            file: file.into(),
            dependencies: Vec::new(),
        }
    }
}

/// What changes a selected backlog task between selection and the section.
#[derive(Clone, Copy)]
enum Change {
    Status,
    Dependency,
    Footprint,
    PilotHold,
}

impl Owner {
    /// `task` as one owner-local drain wave candidate, with the footprint
    /// its gate would reserve.
    fn wave_candidate(&self, task: &Task) -> OwnerWaveCandidate {
        OwnerWaveCandidate {
            task_id: task.id.clone(),
            footprint: crate::boundary::coordination::canonical_footprint(
                &task.context_files,
                &self.repo,
            )
            .expect("canonical footprint"),
        }
    }
}

/// What an ordinary section in each partition got while an admission
/// section was deciding.
struct Neighbours {
    own: Result<(), OrbitError>,
    other: Result<(), OrbitError>,
}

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

/// A mostly completed partition shaped like the incident's: almost every task is
/// done, about 40 are backlog — each depending on one done task, the first
/// few overlapping an in-flight footprint — and 15 are in flight. One
/// admission's exclusive section reads the in-flight tasks, the one
/// candidate it re-checks, that candidate's dependency and the commit's own
/// read: nothing proportional to the partition, and nothing canonical. The
/// pilot re-check runs once, for the committed candidate, on the comments and
/// history the section already read.
#[test]
#[allow(clippy::print_stderr)]
fn one_admission_section_reads_only_the_candidate_in_flight_and_dependency_bundles() {
    let mut progress = FixtureProgress::start("admission partition");
    let owner = Owner::open();
    progress.phase("seed tasks", PARTITION_TASKS);
    let mut create = |spec: Spec<'_>| {
        let task = owner.create(spec);
        progress.advance();
        task
    };
    let done = (0..PARTITION_TASKS - BACKLOG - IN_PROGRESS - REVIEW)
        .map(|index| {
            create(Spec::new(
                "done",
                TaskStatus::Done,
                &format!("src/done_{index}.rs"),
            ))
            .id
        })
        .collect::<Vec<_>>();
    for (index, status) in std::iter::repeat_n(TaskStatus::InProgress, IN_PROGRESS)
        .chain(std::iter::repeat_n(TaskStatus::Review, REVIEW))
        .enumerate()
    {
        create(Spec::new(
            "in flight",
            status,
            &format!("src/flight_{index}.rs"),
        ));
    }
    let backlog = (0..BACKLOG)
        .map(|index| {
            let conflicting = index < CONFLICTING;
            create(Spec {
                priority: if conflicting {
                    TaskPriority::Critical
                } else {
                    TaskPriority::Medium
                },
                dependencies: vec![done[index].clone()],
                ..Spec::new(
                    "backlog",
                    TaskStatus::Backlog,
                    &if conflicting {
                        format!("src/flight_{index}.rs")
                    } else {
                        format!("src/backlog_{index}.rs")
                    },
                )
            })
        })
        .collect::<Vec<_>>();

    progress.phase("admission", 1);
    let rechecked = Rc::new(Cell::new(0));
    let counted = Rc::clone(&rechecked);
    let hold = move |_: &Task, _: &[TaskComment], _: &[TaskHistoryEntry]| {
        counted.set(counted.get() + 1);
        Ok(None)
    };
    let (receipt, cost) = owner.admit("pull-1", &hold);
    progress.advance();
    progress.finish();

    let claimed = receipt.claim.as_ref().expect("a claim").task_id.clone();
    assert_eq!(claimed, backlog[CONFLICTING].id, "{receipt:?}");
    assert_eq!(receipt.deferred_conflicts.len(), CONFLICTING, "{receipt:?}");
    assert_eq!(owner.status(&claimed), TaskStatus::InProgress);
    assert_eq!(
        cost.canonical_reads, 0,
        "ORB-14724: no artifact-hashing read inside the admission section"
    );
    assert_eq!(
        rechecked.get(),
        1,
        "ORB-14724: holds are re-checked for the committed candidate only, not per backlog task"
    );
    // In flight, the re-read candidate, its one dependency, and the commit.
    let bound = (IN_PROGRESS + REVIEW + 3) as u64;
    assert!(
        cost.lightweight_reads <= bound,
        "ORB-14724: the admission section read {} bundles of a {PARTITION_TASKS}-task partition; \
         it may read only in-flight, candidate and dependency bundles ({bound})",
        cost.lightweight_reads
    );
    eprintln!(
        "ORB-14724 admission section on {PARTITION_TASKS} tasks: held {:?}, {} lightweight and {} \
         canonical bundle reads",
        cost.held, cost.lightweight_reads, cost.canonical_reads
    );
}

/// Each way a selected candidate can change after selection is judged on
/// what the section reads, so the stale selection never admits it: a task
/// that left `backlog`, gained an unfinished dependency, moved onto an
/// in-flight footprint, or was held by a pilot apply is deferred or skipped.
#[test]
fn a_candidate_changed_after_selection_is_never_admitted_from_the_selection() {
    for change in [
        Change::Status,
        Change::Dependency,
        Change::Footprint,
        Change::PilotHold,
    ] {
        let owner = Owner::open();
        let in_flight = owner.create(Spec::new(
            "in flight",
            TaskStatus::InProgress,
            "src/flight.rs",
        ));
        let unfinished = owner.create(Spec::new(
            "unfinished",
            TaskStatus::Proposed,
            "src/other.rs",
        ));
        let candidate = owner.create(Spec {
            priority: TaskPriority::Critical,
            ..Spec::new("candidate", TaskStatus::Backlog, "src/candidate.rs")
        });
        let next = owner.create(Spec::new("next", TaskStatus::Backlog, "src/next.rs"));

        let tasks = Arc::clone(&owner.tasks);
        let id = candidate.id.clone();
        after_selection::set(move || {
            let actor = "human:fixture".to_string();
            match change {
                Change::Status => tasks.update_task_history(
                    &id,
                    &TaskHistoryUpdateParams {
                        actor,
                        status: Some(TaskStatus::Blocked),
                        ..TaskHistoryUpdateParams::default()
                    },
                ),
                Change::Dependency => tasks.update_task_document(
                    &id,
                    &TaskDocumentUpdateParams {
                        actor,
                        dependencies: Some(vec![unfinished.id]),
                        ..TaskDocumentUpdateParams::default()
                    },
                ),
                Change::Footprint => tasks.update_task_document(
                    &id,
                    &TaskDocumentUpdateParams {
                        actor,
                        context_files: Some(vec!["src/flight.rs".into()]),
                        ..TaskDocumentUpdateParams::default()
                    },
                ),
                Change::PilotHold => tasks.update_task_history(
                    &id,
                    &TaskHistoryUpdateParams {
                        actor,
                        append_comments: vec![TaskComment {
                            at: Utc::now(),
                            by: "task-pilot".into(),
                            message: "held".into(),
                            operation_id: None,
                        }],
                        ..TaskHistoryUpdateParams::default()
                    },
                ),
            }
            .expect("change the selected candidate");
        });
        let hold = |_: &Task, comments: &[TaskComment], _: &[TaskHistoryEntry]| {
            Ok(comments
                .iter()
                .any(|comment| comment.message == "held")
                .then(|| "held by a pilot apply".to_string()))
        };
        let (receipt, _) = owner.admit("pull-1", &hold);

        let claimed = receipt.claim.as_ref().map(|claim| claim.task_id.clone());
        assert_eq!(
            claimed.as_deref(),
            Some(next.id.as_str()),
            "the changed candidate is passed over for the next one: {receipt:?}"
        );
        assert_ne!(owner.status(&candidate.id), TaskStatus::InProgress);
        let diagnosed = receipt
            .invalid_candidates
            .iter()
            .chain(&receipt.deferred_conflicts)
            .find(|diagnostic| diagnostic.task_id == candidate.id);
        match change {
            Change::Status => assert!(diagnosed.is_none(), "{receipt:?}"),
            Change::Dependency => {
                assert_eq!(diagnosed.expect("diagnosed").blocked_by.len(), 1);
            }
            Change::Footprint => {
                assert_eq!(
                    diagnosed.expect("diagnosed").blocked_by,
                    vec![in_flight.id.clone()]
                );
            }
            Change::PilotHold => {
                assert_eq!(
                    diagnosed.expect("diagnosed").reason,
                    "held by a pilot apply"
                );
            }
        }
    }
}

/// ORB-15514: the owner's local drain admits a wave between a pull grant's
/// selection and its admission section, and its gate has not reserved yet.
/// The wave passed the same section, so the grant reads its footprint there
/// and takes neither the admitted task nor one that overlaps it.
#[test]
fn a_grant_never_takes_a_footprint_the_owner_wave_admitted_before_its_section() {
    let owner = Owner::open();
    let overlapping = owner.create(Spec {
        priority: TaskPriority::Critical,
        ..Spec::new("overlapping", TaskStatus::Backlog, "src/shared.rs")
    });
    // The admitted task itself ranks ahead of the free one, so the grant
    // examines it too.
    let local = owner.create(Spec {
        priority: TaskPriority::High,
        ..Spec::new("local", TaskStatus::Backlog, "src/shared.rs")
    });
    let free = owner.create(Spec {
        priority: TaskPriority::Low,
        ..Spec::new("free", TaskStatus::Backlog, "src/free.rs")
    });

    let boundary = Arc::clone(&owner.boundary);
    let wave = vec![owner.wave_candidate(&local)];
    let admitted = Rc::new(std::cell::RefCell::new(None));
    let recorded = Rc::clone(&admitted);
    after_selection::set(move || {
        *recorded.borrow_mut() = Some(boundary.admit_owner_wave(&wave, None).expect("owner wave"));
    });
    // The wave's own section, then the grant's.
    let (receipt, sections) = owner.admit_sections("pull-1", NO_HOLD);
    assert_eq!(sections.len(), 2, "{sections:?}");

    assert_eq!(
        admitted
            .borrow()
            .clone()
            .expect("the wave ran between selection and section"),
        vec![OwnerWaveAdmission::admitted(&local.id)],
        "nothing held the wave"
    );
    assert_eq!(
        receipt.claim.as_ref().map(|claim| claim.task_id.as_str()),
        Some(free.id.as_str()),
        "ORB-15514: the grant passes over the wave's footprint: {receipt:?}"
    );
    for held in [&overlapping, &local] {
        let deferred = receipt
            .deferred_conflicts
            .iter()
            .find(|diagnostic| diagnostic.task_id == held.id)
            .unwrap_or_else(|| panic!("{} deferred: {receipt:?}", held.id));
        assert_eq!(deferred.blocked_by, vec![local.id.clone()], "{receipt:?}");
        assert_eq!(owner.status(&held.id), TaskStatus::Backlog);
    }
}

/// ORB-15514: the other order. A grant that committed before the wave's
/// section keeps its footprint: the wave refuses the overlapping candidate,
/// naming the claim, and admits the rest.
#[test]
fn an_owner_wave_after_a_grant_refuses_the_claimed_footprint() {
    let owner = Owner::open();
    let pulled = owner.create(Spec {
        priority: TaskPriority::Critical,
        ..Spec::new("pulled", TaskStatus::Backlog, "src/shared.rs")
    });
    let (receipt, _) = owner.admit("pull-1", NO_HOLD);
    let claim = receipt.claim.expect("a claim");
    assert_eq!(claim.task_id, pulled.id);

    let overlapping = owner.create(Spec::new(
        "overlapping",
        TaskStatus::Backlog,
        "src/shared.rs",
    ));
    let free = owner.create(Spec::new("free", TaskStatus::Backlog, "src/free.rs"));
    let admissions = owner
        .boundary
        .admit_owner_wave(
            &[
                owner.wave_candidate(&overlapping),
                owner.wave_candidate(&free),
            ],
            None,
        )
        .expect("owner wave");

    assert_eq!(admissions.len(), 2);
    assert_eq!(admissions[0].task_id, overlapping.id);
    assert_eq!(
        admissions[0]
            .blocked_by
            .as_ref()
            .map(|claim| claim.claim_id.as_str()),
        Some(claim.claim_id.as_str()),
        "the wave names the claim holding the footprint"
    );
    assert_eq!(admissions[1], OwnerWaveAdmission::admitted(&free.id));
}

/// Admit one request from `owner` and, from inside its admission section,
/// enter an ordinary section in `owner`'s partition and in `other`'s.
fn admit_while_probing(
    owner: &Owner,
    other: &Owner,
) -> (AdmissionReceipt, Vec<SectionCost>, Neighbours) {
    let own = owner.impatient_boundary();
    let neighbour = other.impatient_boundary();
    let probed = std::cell::RefCell::new(None);
    let hold = |_: &Task, _: &[TaskComment], _: &[TaskHistoryEntry]| {
        // Ordinary sections run on their own threads, as another process's
        // task reads would.
        let neighbours = std::thread::scope(|scope| {
            let own = scope.spawn(|| own.enter_ordinary(|| Ok(())));
            let other = scope.spawn(|| neighbour.enter_ordinary(|| Ok(())));
            Neighbours {
                own: own.join().expect("own partition probe"),
                other: other.join().expect("other partition probe"),
            }
        });
        *probed.borrow_mut() = Some(neighbours);
        Ok(None)
    };
    let (receipt, sections) = owner.admit_sections("pull-1", &hold);
    let neighbours = probed
        .into_inner()
        .expect("the admission section ran its hold check");
    (receipt, sections, neighbours)
}

/// The section kind an ordinary section timed out behind.
fn blocked_by(result: &Result<(), OrbitError>) -> String {
    let error = result
        .as_ref()
        .expect_err("the ordinary section was excluded");
    let timeout = error.file_lock_timeout().expect("a typed lock timeout");
    timeout
        .holder
        .as_ref()
        .map(|holder| holder.label.clone())
        .unwrap_or_else(|| panic!("an exclusive holder named in {timeout:?}"))
}

/// A candidate whose dependency is in its own partition is decided in a
/// section that excludes only that partition: an ordinary section in another
/// workspace partition runs to completion while it decides, and one in the
/// admitting partition still waits for the decision.
#[test]
fn an_admission_within_its_partition_leaves_other_partitions_running() {
    let owner = Owner::open();
    let other = owner.neighbour();
    let prerequisite = owner.create(Spec::new("done", TaskStatus::Done, "src/done.rs"));
    let candidate = owner.create(Spec {
        dependencies: vec![prerequisite.id],
        ..Spec::new("candidate", TaskStatus::Backlog, "src/candidate.rs")
    });
    other.create(Spec::new(
        "neighbour",
        TaskStatus::Backlog,
        "src/neighbour.rs",
    ));

    let (receipt, sections, neighbours) = admit_while_probing(&owner, &other);

    assert_eq!(
        receipt.claim.as_ref().map(|claim| claim.task_id.as_str()),
        Some(candidate.id.as_str()),
        "{receipt:?}"
    );
    assert_eq!(
        sections
            .iter()
            .map(|section| section.kind)
            .collect::<Vec<_>>(),
        ["admission"],
        "ORB-15106: a decision within one partition never takes the host lock exclusively"
    );
    assert!(
        neighbours.other.is_ok(),
        "ORB-15106: another partition's ordinary section ran while the admission decided: {:?}",
        neighbours.other
    );
    assert!(
        blocked_by(&neighbours.own).contains(": admission at "),
        "the admitting partition stays excluded for the decision: {:?}",
        neighbours.own
    );
}

/// A candidate whose dependency another workspace partition holds is the
/// case that still needs the host lock: the partition-scoped section stops
/// at that dependency before writing anything, and the decision is taken
/// again in a host-wide section that excludes every partition's ordinary
/// sections, so the dependency cannot move while the decision rests on it.
#[test]
fn an_admission_reading_another_partitions_dependency_excludes_the_host() {
    let owner = Owner::open();
    let other = owner.neighbour();
    let prerequisite = other.create(Spec::new("done", TaskStatus::Done, "src/done.rs"));
    let candidate = owner.create(Spec {
        dependencies: vec![prerequisite.id.clone()],
        ..Spec::new("candidate", TaskStatus::Backlog, "src/candidate.rs")
    });

    let (receipt, sections, neighbours) = admit_while_probing(&owner, &other);

    assert_eq!(
        receipt.claim.as_ref().map(|claim| claim.task_id.as_str()),
        Some(candidate.id.as_str()),
        "the cross-partition dependency is satisfied: {receipt:?}"
    );
    assert_eq!(owner.status(&candidate.id), TaskStatus::InProgress);
    assert_eq!(other.status(&prerequisite.id), TaskStatus::Done);
    assert_eq!(
        sections
            .iter()
            .map(|section| section.kind)
            .collect::<Vec<_>>(),
        ["admission", "host admission"],
        "the partition-scoped section stops at the cross-partition dependency, then decides host-wide"
    );
    // The candidate, its dependency, and the commit.
    let bound = 3;
    assert!(
        sections[1].lightweight_reads <= bound,
        "the host-wide section read {} bundles; it may read only the candidate, its dependency \
         and the commit's own ({bound})",
        sections[1].lightweight_reads
    );
    assert!(
        blocked_by(&neighbours.other).contains(": host admission at "),
        "the cross-partition dependency read excludes other partitions' ordinary sections: {:?}",
        neighbours.other
    );
    assert!(
        blocked_by(&neighbours.own).contains(": host admission at "),
        "{:?}",
        neighbours.own
    );
}
