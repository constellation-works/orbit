//! A pull that names the work its host has room for is granted only a task
//! inside that list; the rest stay in the owner's backlog as
//! `capacity_unavailable`, and a pull naming no list is unchanged. A template
//! the executor has no profile of is judged by its base class.

use orbit_store::contract::{AdmissionWorkFit, AdmissionWorkKey, TaskDocumentUpdateParams};

use super::*;

/// A backlog task with `tags` and `complexity`, on its own file so no
/// footprint holds it back.
fn task(owner: &Coordinated, title: &str, tags: &[&str], complexity: TaskComplexity) -> String {
    let path = format!("src/{title}.rs");
    let task = owner.create_task_in(title, &[path.as_str()]);
    owner
        .backends
        .task
        .document
        .update_task_document(
            &task.id,
            TaskDocumentUpdateParams {
                actor: "codex".into(),
                tags: Some(tags.iter().map(|tag| (*tag).to_string()).collect()),
                complexity: Some(complexity),
                ..Default::default()
            },
        )
        .unwrap();
    task.id
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_string()).collect()
}

fn fitting(request: &str, keys: &[(&str, &str)], templates: &[&str]) -> AdmissionRequest {
    with_fit(
        request,
        AdmissionWorkFit {
            keys: keys
                .iter()
                .map(|(work_class, complexity)| AdmissionWorkKey {
                    work_class: (*work_class).into(),
                    complexity: Some((*complexity).into()),
                })
                .collect(),
            templates: names(templates),
            ..Default::default()
        },
    )
}

fn with_fit(request: &str, fit: AdmissionWorkFit) -> AdmissionRequest {
    AdmissionRequest {
        admissible: Some(fit),
        ..owner_request(request)
    }
}

fn claimed(receipt: &AdmissionReceipt) -> Option<String> {
    receipt
        .claim
        .as_ref()
        .and(receipt.task.as_ref())
        .map(|task| task.id.clone())
}

fn unfit(receipt: &AdmissionReceipt) -> HashSet<String> {
    receipt
        .capacity_unavailable
        .iter()
        .map(|diagnostic| diagnostic.task_id.clone())
        .collect()
}

#[test]
fn no_diff_pull_overlaps_a_writer_without_reserving_its_context() {
    if !allocation_admission_isolated(
        "work_fit::no_diff_pull_overlaps_a_writer_without_reserving_its_context",
    ) {
        return;
    }
    let owner = Coordinated::fixture();
    owner.create_task_with_status("writer", &["src/shared.rs"], TaskStatus::InProgress, None);
    let review = owner.create_task_in("review", &["src/shared.rs"]);
    owner
        .backends
        .task
        .document
        .update_task_document(
            &review.id,
            TaskDocumentUpdateParams {
                actor: "codex".into(),
                tags: Some(vec!["no-diff-expected".into()]),
                ..Default::default()
            },
        )
        .unwrap();
    let receipt = owner.pull(&owner_request("review-over-writer"));
    assert_eq!(claimed(&receipt), Some(review.id));
    assert!(
        owner
            .active_reservations()
            .iter()
            .all(|reservation| reservation.files.is_empty())
    );
}

#[test]
fn a_pull_is_granted_only_work_its_host_has_room_for() {
    if !allocation_admission_isolated("work_fit::a_pull_is_granted_only_work_its_host_has_room_for")
    {
        return;
    }
    let root = TempDir::new().unwrap();
    let owner = Coordinated::open(root.path());
    let change = task(&owner, "change", &[], TaskComplexity::Hard);
    let no_diff = task(&owner, "sweep", &["no-diff-expected"], TaskComplexity::Low);
    let template = task(&owner, "audit", &["auto-task:audit"], TaskComplexity::Low);
    let unprofiled = task(
        &owner,
        "docs",
        &["auto-task:doc-duties", "no-diff-expected"],
        TaskComplexity::Low,
    );
    let every = HashSet::from([
        change.clone(),
        no_diff.clone(),
        template.clone(),
        unprofiled.clone(),
    ]);

    let receipt = owner.pull(&fitting("hard-room", &[("change", "low")], &[]));
    assert_eq!(
        claimed(&receipt),
        None,
        "no backlog task is inside the list"
    );
    assert_eq!(
        unfit(&receipt),
        every,
        "each task left out is reported as kept off for capacity"
    );
    assert!(owner.claims().is_empty());

    // A template with a profile that does not fit stays refused while
    // unprofiled `change` templates fit; an unprofiled `no-diff` template is
    // judged by its own base class.
    let receipt = owner.pull(&with_fit(
        "profiled-template-unfit",
        AdmissionWorkFit {
            unfit_templates: names(&["audit"]),
            unprofiled_template_classes: names(&["change"]),
            ..Default::default()
        },
    ));
    assert_eq!(claimed(&receipt), None);
    assert_eq!(unfit(&receipt), every);

    // A template the executor has no profile of fits by its base class
    // [ORB-16608].
    let receipt = owner.pull(&with_fit(
        "unprofiled-no-diff-room",
        AdmissionWorkFit {
            unfit_templates: names(&["audit"]),
            unprofiled_template_classes: names(&["no-diff"]),
            ..Default::default()
        },
    ));
    assert_eq!(claimed(&receipt), Some(unprofiled));

    let receipt = owner.pull(&fitting("no-diff-room", &[("no-diff", "low")], &[]));
    assert_eq!(claimed(&receipt), Some(no_diff));

    // A template task fits by its template, not by its class and complexity.
    let receipt = owner.pull(&fitting("template-room", &[("change", "low")], &["audit"]));
    assert_eq!(claimed(&receipt), Some(template));

    // Without a list, selection is as it was.
    let receipt = owner.pull(&owner_request("no-list"));
    assert_eq!(claimed(&receipt), Some(change));
    assert!(receipt.capacity_unavailable.is_empty());

    // An empty `auto-task:` tag beside a valid one names the valid template in
    // either order, so both tasks are judged as `audit` and not as `change`
    // low [ORB-23059]. Judged as `change` low, they would fit the first request.
    let empty_first = task(
        &owner,
        "empty-first",
        &["auto-task:", "auto-task:audit"],
        TaskComplexity::Low,
    );
    let empty_last = task(
        &owner,
        "empty-last",
        &["auto-task:audit", "auto-task:"],
        TaskComplexity::Low,
    );
    let both = HashSet::from([empty_first.clone(), empty_last.clone()]);

    let receipt = owner.pull(&with_fit(
        "empty-tag-unfit",
        AdmissionWorkFit {
            keys: vec![AdmissionWorkKey {
                work_class: "change".into(),
                complexity: Some("low".into()),
            }],
            unfit_templates: names(&["audit"]),
            ..Default::default()
        },
    ));
    assert_eq!(claimed(&receipt), None, "the template has no room");
    assert_eq!(unfit(&receipt), both);

    let first = claimed(&owner.pull(&fitting(
        "empty-tag-room",
        &[("change", "hard")],
        &["audit"],
    )));
    let second = claimed(&owner.pull(&fitting(
        "empty-tag-room-again",
        &[("change", "hard")],
        &["audit"],
    )));
    assert_eq!(
        HashSet::from([first, second]),
        HashSet::from([Some(empty_first), Some(empty_last)]),
        "both tasks fit by their template"
    );
}

/// A frozen follower claim permits a work-start transition only when its
/// holder is known to be no-diff-expected.
#[test]
fn work_start_respects_no_diff_claim_holder() {
    if !allocation_admission_isolated("work_fit::work_start_respects_no_diff_claim_holder") {
        return;
    }
    for no_diff in [false, true] {
        let root = TempDir::new().unwrap();
        let owner = Coordinated::open(root.path());
        let holder = owner.create_task_in("holder", &["src/other.rs"]);
        if no_diff {
            owner
                .backends
                .task
                .document
                .update_task_document(
                    &holder.id,
                    TaskDocumentUpdateParams {
                        actor: "codex".into(),
                        tags: Some(vec!["no-diff-expected".into()]),
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        let queued = owner.create_task_in("queued", &["src/shared.rs"]);
        let claim = ExecutionClaim {
            claim_id: "fixture-claim".into(),
            task_id: holder.id,
            request_id: "fixture-request".into(),
            executed_on: ExecutionLocation {
                machine_id: "follower".into(),
                machine_name: None,
            },
            run_context: AdmissionRunContext {
                run_id: "fixture-run".into(),
                job_name: "task_pipeline".into(),
                machine_name: None,
            },
            footprint: vec!["file:src/shared.rs".into()],
            reservation_id: "expired".into(),
            reservation_expires_at: "2020-01-01T00:00:00Z".into(),
            phase: ExecutionClaimPhase::Running,
            repair: None,
        };
        let connection = rusqlite::Connection::open(root.path().join("state.sqlite")).unwrap();
        connection.execute(
            "INSERT INTO task_coordination_rows(workspace_id, kind, row_id, payload_json, journal_id, created_at) VALUES (?1, 'distributed-execution-claim-v1', ?2, ?3, 'fixture', '2020-01-01T00:00:00Z')",
            rusqlite::params![PARTITION_ID, claim.claim_id, serde_json::to_string(&claim).unwrap()],
        ).unwrap();
        let start = owner.backends.task.history.update_task_history(
            &queued.id,
            orbit_store::contract::TaskHistoryUpdateParams {
                actor: "owner".into(),
                expected_status: Some(vec![TaskStatus::Backlog]),
                status: Some(TaskStatus::InProgress),
                status_event: Some("started".into()),
                ..Default::default()
            },
        );
        assert_eq!(start.is_ok(), no_diff, "{start:?}");
        if let Err(error) = start {
            assert!(
                error.to_string().contains("overlaps an execution claim"),
                "{error}"
            );
        }
    }
}
