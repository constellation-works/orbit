//! A task blocked by a failure handoff that published its candidate is
//! requeued onto that candidate — by an operator, or by the cleared-infra
//! requeue of a transient infrastructure block — and its next run adopts the
//! same branch, head and pull request without re-implementing. The
//! publication's authentication refusals still refuse, and a changed task
//! specification is refused with an explicit discard-and-rerun exit. Nothing
//! is requeued while the run that published is still live, and a human's
//! word on a transient block stands over the automatic requeue.

use orbit_core::app::routine::{DiscoveredWorkspaces, RoutineWorkspaceProvider};
use orbit_core::app::routine::{RoutineMachineIdentity, SweepOptions};
use orbit_core::app::run::JobRunListParams;
use orbit_core::app::task;
use orbit_core::runtime::task_pr_forge::{ForgePullRequest, TaskPrForge};
use orbit_engine::ReviewGate;
use orbit_engine::RunLifecycle;
use orbit_types::task::{TaskDecision, TaskHistoryEntry};
use orbit_types::workflow::{
    TRANSIENT_INFRA_BLOCKED_EVENT, TRANSIENT_INFRA_REQUEUE_DEFERRED_EVENT,
    TRANSIENT_INFRA_REQUEUE_REFUSED_EVENT, TRANSIENT_INFRA_REQUEUED_EVENT, TransientInfraRequeue,
    TransientInfrastructure,
};
use orbit_types::workspace::{Workspace, WorkspaceStatus};
use std::path::Path;
use std::sync::{Arc, Mutex};

use super::failed_publication::{
    advanced_base_handoff_fixture, configure_before_pr_review, escalated_handoff_fixture,
    escalated_handoff_fixture_with, failed_sync_handoff_fixture,
};
use super::published_owner::{checkpoint, next, save_run};
use super::*;

/// One open delivery PR; records every close.
#[derive(Clone)]
pub(super) struct Forge {
    open: ForgePullRequest,
    pub(super) closed: Arc<Mutex<Vec<(u64, String)>>>,
}

impl TaskPrForge for Forge {
    fn open_pull_requests(
        &self,
        _: &Path,
    ) -> Result<Vec<ForgePullRequest>, orbit_common::OrbitError> {
        let closed = self.closed.lock().unwrap();
        Ok(
            (!closed.iter().any(|(number, _)| *number == self.open.number))
                .then(|| self.open.clone())
                .into_iter()
                .collect(),
        )
    }

    fn authenticated_login(&self, _: &Path) -> Result<String, orbit_common::OrbitError> {
        Ok(self.open.author.clone())
    }

    fn close_pull_request(
        &self,
        _: &Path,
        number: u64,
        comment: &str,
    ) -> Result<(), orbit_common::OrbitError> {
        self.closed.lock().unwrap().push((number, comment.into()));
        Ok(())
    }
}

/// A forge holding the fixture's PR 17 open, as Orbit authored it.
pub(super) fn delivery_forge(f: &Fixture) -> Forge {
    Forge {
        open: ForgePullRequest {
            number: 17,
            head_branch: f.branch.clone(),
            body: format!("Delivers {}.", f.task),
            author: "orbit-bot".into(),
        },
        closed: Arc::default(),
    }
}

struct SingleWorkspace(orbit_core::runtime::Run);

impl RoutineWorkspaceProvider for SingleWorkspace {
    fn discover_workspaces(
        &self,
        _: &Path,
    ) -> Result<DiscoveredWorkspaces, orbit_common::OrbitError> {
        let workspace = Workspace {
            id: self.0.base().workspace_id()?,
            name: "fixture".into(),
            retired_names: Vec::new(),
            owner_machine_id: None,
            git_remote: None,
            ship_mode: None,
            base_branch: "main".into(),
            status: WorkspaceStatus::Active,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        Ok(DiscoveredWorkspaces {
            entries: vec![(workspace, self.0.clone())],
            ..DiscoveredWorkspaces::default()
        })
    }
}

/// One owner clock tick over the fixture's workspace.
fn tick(f: &Fixture) {
    let sweep = orbit_core::test_support::run_sweep_at(
        &f._root.path().join("global"),
        SweepOptions::default(),
        RoutineMachineIdentity {
            machine_id: "hm_fixture".into(),
            machine_name: "fixture".into(),
        },
        &SingleWorkspace(f.runtime.clone()),
        chrono::Utc::now(),
    )
    .unwrap();
    assert!(!sweep.lock_busy);
}

pub(super) fn requeue(f: &Fixture, discard: bool) -> Result<Value, orbit_common::OrbitError> {
    orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.task.requeue",
        json!({"id": f.task, "workspace": f.repo, "reason": "the publication is sound; resume it",
            "discard_candidate": discard}),
    )
}

pub(super) fn status(f: &Fixture) -> TaskStatus {
    task::get_task(f.runtime.stored(), &f.task).unwrap().status
}

/// The index of step `id` in the fixture's pipeline definition.
fn step_index(f: &Fixture, id: &str) -> u32 {
    let path = f
        ._root
        .path()
        .join("global/resources/jobs/task_pr_pipeline.yaml");
    let job: Value = serde_yaml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    job["spec"]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .position(|step| step["id"] == id)
        .unwrap() as u32
}

/// The next run adopts the published candidate and carries it, unchanged,
/// through commit, validation, push and the same pull request.
pub(super) fn assert_next_run_resumes_the_published_candidate(f: &Fixture) {
    let before = serde_json::to_value(
        orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id).unwrap(),
    )
    .unwrap();
    let (run, setup) = next(f);
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    let resumed = f.action(
        "candidate_resume",
        json!({"job_run_id":run.run_id,"task_ids":[f.task],
        "workspace_path":checkout,"base_sha":setup["base_sha"]}),
    );
    assert_eq!(resumed["outcome"], "resumed_carried", "{resumed}");
    assert_eq!(resumed["implement"], false, "no new implementation");
    assert_eq!(resumed["source_run_id"], f.source.run_id);
    assert_eq!(resumed["reused_branch"], f.branch, "no new branch");
    assert_eq!(resumed["reused_head_sha"], f.head);
    assert_eq!(resumed["prior_pull_request"], "17");
    checkpoint(
        f,
        &run.run_id,
        step_index(f, "resume_candidate"),
        "resume_candidate",
        resumed,
    );
    f.action(
        "git_commit",
        json!({"job_run_id":run.run_id,"scope":"all","workspace_path":checkout,
        "base_sha":setup["base_sha"],"base_ref":setup["base_ref"]}),
    );
    let validated = f.action(
        "candidate_validate",
        json!({"job_run_id":run.run_id,"completed_task_ids":[f.task],
        "workspace_path":checkout,"base_sha":setup["base_sha"],"base_ref":setup["base_ref"]}),
    );
    assert_eq!(validated["decision"], "passed", "validation runs afresh");
    let pushed = f.action(
        "git_push",
        json!({"job_run_id":run.run_id,"workspace_path":checkout,"branch":f.branch,
        "base":"main","base_ref":setup["base_ref"]}),
    );
    assert_eq!(pushed["branch"], f.branch);
    assert_eq!(pushed["remote_sha_before"], f.head);
    checkpoint(f, &run.run_id, step_index(f, "push"), "push", pushed);
    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["headRefOid"] = json!(git(&checkout, &["rev-parse", "HEAD"]));
    std::fs::write(&f.answer, answer.to_string()).unwrap();
    let opened = f.action(
        "pr_open",
        json!({"job_run_id":run.run_id,"workspace_path":checkout,"completed_task_ids":[f.task],
        "head":f.branch,"base":"main","base_ref":setup["base_ref"],"base_sha":setup["base_sha"]}),
    );
    assert_eq!(opened["pr_reused"], true, "no new pull request");
    assert_eq!(opened["pr_number"], "17");
    assert_eq!(
        serde_json::to_value(
            orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id).unwrap()
        )
        .unwrap(),
        before,
        "the stopped run's receipts are immutable"
    );
}

/// A refused requeue leaves the task, its history and the run's receipts as
/// they were.
pub(super) fn refused(f: &Fixture, discard: bool, case: &str) -> String {
    let task = serde_json::to_value(task::get_task(f.runtime.stored(), &f.task).unwrap()).unwrap();
    let history =
        serde_json::to_value(task::get_task_history(f.runtime.stored(), &f.task).unwrap()).unwrap();
    let state = serde_json::to_value(
        orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id).unwrap(),
    )
    .unwrap();
    let error = requeue(f, discard)
        .err()
        .unwrap_or_else(|| panic!("{case}: unexpectedly requeued"));
    assert_eq!(
        serde_json::to_value(task::get_task(f.runtime.stored(), &f.task).unwrap()).unwrap(),
        task,
        "{case}: task changed"
    );
    assert_eq!(
        serde_json::to_value(task::get_task_history(f.runtime.stored(), &f.task).unwrap()).unwrap(),
        history,
        "{case}: history written"
    );
    assert_eq!(
        serde_json::to_value(
            orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id).unwrap()
        )
        .unwrap(),
        state,
        "{case}: receipt rewritten"
    );
    error.to_string()
}

/// The incident: a blocked failure-handoff task could only be archived and
/// refiled. An operator requeue now resumes its published candidate.
fn operator_requeue_resumes_the_failure_handoff_candidate_and_pull_request() {
    let (f, _) = escalated_handoff_fixture(None, None);
    assert_eq!(status(&f), TaskStatus::Blocked);
    assert!(
        task::transient_infra_blocked_tasks(&f.runtime)
            .unwrap()
            .is_empty(),
        "an agent's escalation is not an infra block"
    );
    let answer = requeue(&f, false).unwrap();
    assert_eq!(answer["status"], "backlog");
    assert_eq!(answer["source_run_id"], f.source.run_id);
    assert_eq!(answer["resumes"]["pull_request"], "17");
    assert_eq!(answer["resumes"]["branch"], f.branch);
    assert_eq!(answer["resumes"]["head_sha"], f.head);
    assert_eq!(answer["candidate_discarded"], false);
    // Only a blocked task is requeued; a repeat writes nothing.
    let history = task::get_task_history(f.runtime.stored(), &f.task)
        .unwrap()
        .len();
    assert!(
        requeue(&f, false).is_err(),
        "a backlog task is not requeued"
    );
    assert_eq!(
        task::get_task_history(f.runtime.stored(), &f.task)
            .unwrap()
            .len(),
        history
    );
    assert_next_run_resumes_the_published_candidate(&f);
}

/// Live, foreign and newer executions still refuse the publication, at the
/// requeue and with nothing written.
fn requeue_keeps_the_published_owner_refusals() {
    let (f, _) = escalated_handoff_fixture(None, None);
    let stopped =
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &f.source.run_id).unwrap();
    let set_origin = |run: &orbit_types::workflow::JobRun| {
        // Ordinary upsert preserves the trusted execution origin; model hostile
        // persisted evidence explicitly in this isolated fixture.
        f.runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .with_transaction(|tx| {
                tx.connection()
                    .execute(
                        "UPDATE job_runs SET executed_on_json = ?1 WHERE run_id = ?2",
                        [
                            serde_json::to_string(&run.executed_on).unwrap(),
                            run.run_id.clone(),
                        ],
                    )
                    .unwrap();
                Ok(())
            })
            .unwrap();
    };
    let mut live = stopped.clone();
    live.state = JobRunState::Running;
    live.pid = Some(std::process::id());
    live.finished_at = None;
    save_run(&f, &live);
    refused(&f, false, "live");
    save_run(&f, &stopped);
    let mut foreign = stopped.clone();
    foreign.executed_on.as_mut().unwrap().machine_id = "hm_other".into();
    set_origin(&foreign);
    refused(&f, false, "foreign");
    set_origin(&stopped);
    let newer = orbit_core::test_support::EngineHost::new(&f.runtime)
        .insert_job_run(
            "task_pr_pipeline",
            1,
            Utc::now(),
            Some(json!({"task_ids":[f.task]})),
            None,
        )
        .unwrap();
    assert_eq!(newer.job_id, "task_pr_pipeline");
    refused(&f, false, "newer execution");
    assert_eq!(status(&f), TaskStatus::Blocked);
}

/// Any newer cancelled `task_pr_pipeline` execution refuses requeue, even
/// when its host `push` reuses the source handoff's exact publication.
fn requeue_refuses_a_newer_cancelled_run_even_with_host_reuse_receipt() {
    for (label, pr, head) in [
        ("different PR", "18", Some("old-head")),
        ("different head", "17", Some("different-head")),
        ("same publication control", "17", None),
    ] {
        let (f, _) = escalated_handoff_fixture(None, None);
        let original = &f.state.failure_activity_checkpoint.as_ref().unwrap().output;
        let base_branch = f
            .source
            .input
            .as_ref()
            .and_then(|input| input.get("base_branch"))
            .and_then(Value::as_str)
            .unwrap();
        assert_eq!(base_branch, "main");
        let same_publication = head.is_none();
        let head = head.unwrap_or(f.head.as_str());
        let (pr_number, pr_url, branch, base_sha, push_decision, remote_sha_before) =
            if same_publication {
                assert_eq!(original["pr_number"], pr);
                assert_eq!(original["branch"], f.branch);
                assert_eq!(original["head_sha"], f.head);
                assert_eq!(original["target_base_sha"], f.base);
                assert_eq!(original["push"]["phase"], "push");
                assert_eq!(original["push"]["branch"], f.branch);
                assert_eq!(original["push"]["local_sha"], f.head);
                assert!(matches!(
                    original["push"]["decision"].as_str(),
                    Some(
                        "performed_create"
                            | "performed_fast_forward"
                            | "performed_force_with_lease"
                            | "reused_current"
                    )
                ));
                (
                    original["pr_number"].as_str().unwrap().to_string(),
                    original["pr_url"].as_str().unwrap().to_string(),
                    original["branch"].as_str().unwrap().to_string(),
                    original["target_base_sha"].as_str().unwrap().to_string(),
                    "reused_current".to_string(),
                    json!(head),
                )
            } else {
                (
                    pr.to_string(),
                    format!("https://github.com/owner/repository/pull/{pr}"),
                    f.branch.clone(),
                    f.base.clone(),
                    if pr == "17" {
                        "performed_fast_forward".to_string()
                    } else {
                        "performed_create".to_string()
                    },
                    if pr == "17" {
                        json!(f.head)
                    } else {
                        Value::Null
                    },
                )
            };
        let mut newer = orbit_core::test_support::EngineHost::new(&f.runtime)
            .insert_job_run(
                "task_pr_pipeline",
                1,
                Utc::now(),
                Some(json!({"task_ids":[f.task],"base_branch":base_branch})),
                None,
            )
            .unwrap();
        newer.state = JobRunState::Cancelled;
        newer.finished_at = Some(Utc::now());
        save_run(&f, &newer);
        let state = orbit_types::workflow::PipelineState::new(
            newer.run_id.clone(),
            newer.job_id.clone(),
            newer.input.clone().unwrap(),
        );
        orbit_core::app::run::write_run_state(f.runtime.stored(), &newer.run_id, &state).unwrap();
        let push_index = step_index(&f, "push");
        let pr_open_index = step_index(&f, "pr_open");
        checkpoint(
            &f,
            &newer.run_id,
            push_index,
            "push",
            json!({
                "phase": "push",
                "decision": push_decision,
                "local_sha": head,
                "branch": branch,
                "remote_sha_before": remote_sha_before,
            }),
        );
        let reused = pr_number == "17";
        checkpoint(
            &f,
            &newer.run_id,
            pr_open_index,
            "pr_open",
            json!({
                "phase": "pr_open",
                "decision": if reused { "reused" } else { "performed" },
                "pr_created": !reused,
                "pr_reused": reused,
                "pr_number": pr_number,
                "pr_url": pr_url,
                "head": branch,
                "base": base_branch,
                "base_ref": "origin/main",
                "base_sha": base_sha,
            }),
        );
        if same_publication {
            let recorded = orbit_core::app::run::read_run_state(f.runtime.stored(), &newer.run_id)
                .unwrap()
                .unwrap();
            assert!(recorded.published_through_pipeline(), "{label}");
            assert!(
                matches!(
                    recorded.successful_checkpoint(push_index, "push"),
                    orbit_types::workflow::SuccessfulCheckpoint::Recorded(_)
                ),
                "{label}: push checkpoint must be authenticated success"
            );
            assert!(
                matches!(
                    recorded.successful_checkpoint(pr_open_index, "pr_open"),
                    orbit_types::workflow::SuccessfulCheckpoint::Recorded(_)
                ),
                "{label}: pr_open checkpoint must be authenticated success"
            );
            let pushed = &recorded.pipeline["push"];
            let opened = &recorded.pipeline["pr_open"];
            assert_eq!(pushed["phase"], "push", "{label}");
            assert_eq!(pushed["decision"], "reused_current", "{label}");
            assert_eq!(pushed["branch"], original["branch"], "{label}");
            assert_eq!(pushed["local_sha"], original["head_sha"], "{label}");
            assert_eq!(
                pushed["remote_sha_before"], original["head_sha"],
                "{label}: host reused the already-published head"
            );
            assert_eq!(opened["phase"], "pr_open", "{label}");
            assert_eq!(opened["pr_number"], original["pr_number"], "{label}");
            assert_eq!(opened["pr_url"], original["pr_url"], "{label}");
            assert_eq!(opened["head"], original["branch"], "{label}");
            assert_eq!(opened["base"], base_branch, "{label}");
            assert_eq!(opened["base_ref"], "origin/main", "{label}");
            assert_eq!(opened["base_sha"], original["target_base_sha"], "{label}");
            assert_eq!(
                git(
                    &f.repo,
                    &["rev-parse", "--verify", &format!("{head}^{{commit}}")]
                ),
                head,
                "{label}: head commit must exist"
            );
            assert_eq!(
                git(
                    &f.repo,
                    &["rev-parse", "--verify", &format!("{base_sha}^{{commit}}")]
                ),
                base_sha,
                "{label}: base commit must exist"
            );
        }
        let message = refused(&f, false, label);
        assert!(
            message.contains("newer execution makes publication association ambiguous"),
            "{label}: {message}"
        );
    }
}

fn requeue_names_the_held_completion_resume() {
    let (f, _) = escalated_handoff_fixture(None, None);
    let mut newer = orbit_core::test_support::EngineHost::new(&f.runtime)
        .insert_job_run(
            "task_pr_pipeline",
            2,
            Utc::now(),
            Some(json!({"task_ids":[f.task]})),
            None,
        )
        .unwrap();
    newer.retry_source_run_id = Some(f.source.run_id.clone());
    newer.state = JobRunState::Held;
    newer.finished_at = Some(Utc::now());
    save_run(&f, &newer);
    let now = Utc::now();
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .complete_job_run_step(
            &newer.run_id,
            &orbit_store::contract::JobRunStepParams {
                step_index: 9,
                // Match the finalizer's appended Job diagnostic, rather than
                // the completion activity's audit row.
                target_type: orbit_types::workflow::JobTargetType::Job,
                target_id: newer.job_id.clone(),
                state: JobRunState::Held,
                started_at: now,
                finished_at: now,
                duration_ms: None,
                exit_code: None,
                lock_wait_ms: None,
                agent_response_json: None,
                error_code: Some(
                    orbit_types::workflow::DeliveryRefusal::CheckEvidenceInconclusive
                        .error_code()
                        .into(),
                ),
                error_message: Some("failed-job log unreadable".into()),
            },
        )
        .unwrap();
    let message = refused(&f, false, "held completion");
    assert!(
        message.contains(&format!("orbit job resume {}", newer.run_id)),
        "{message}"
    );
}

/// A discarded candidate is never resumed, and a changed specification is
/// reported with discard-and-rerun as its exit, which then implements fresh.
fn changed_or_discarded_candidates_are_refused_with_a_discard_exit() {
    let (mut f, _) = escalated_handoff_fixture(None, None);
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        orbit_core::app::task::TaskUpdateParams {
            discard_candidate: true,
            ..Default::default()
        },
        "human".into(),
    )
    .unwrap();
    refused(&f, false, "discarded");
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        orbit_core::app::task::TaskUpdateParams {
            description: Some("Repair the remaining compiler error and its sibling".into()),
            ..Default::default()
        },
        "human".into(),
    )
    .unwrap();
    let error = refused(&f, false, "changed specification");
    assert!(
        error.contains("--discard-candidate"),
        "the mismatch offers its exit: {error}"
    );
    super::requeue_command::assert_displayed_requeue_commands(&error, &f.task);
    let forge = delivery_forge(&f);
    f.runtime = orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(forge.clone()));
    let answer = requeue(&f, true).unwrap();
    assert_eq!(answer["status"], "backlog");
    assert_eq!(answer["candidate_discarded"], true);
    assert_eq!(answer["discard_closure"], "settled", "{answer}");
    let closed = forge.closed.lock().unwrap().clone();
    assert_eq!(
        closed.iter().map(|(number, _)| *number).collect::<Vec<_>>(),
        [17],
        "the discarded candidate's [BLOCKED] pull request is closed"
    );
    let (run, setup) = next(&f);
    let resumed = f.action(
        "candidate_resume",
        json!({"job_run_id":run.run_id,"task_ids":[f.task],
        "workspace_path":setup["workspace_path"],"base_sha":setup["base_sha"]}),
    );
    assert_eq!(
        resumed["implement"], true,
        "the rerun implements fresh: {resumed}"
    );
    assert_ne!(resumed["outcome"], "resumed_carried");
}

/// A delivery step that lost to a locked store blocks the task on transient
/// infrastructure; once the probe passes, the cleared-infra requeue resumes
/// the candidate its failure handoff published.
fn a_transient_infra_block_is_requeued_onto_its_candidate_after_the_probe() {
    let (f, _) = escalated_handoff_fixture(None, Some(TransientInfrastructure::StoreLocked));
    assert_eq!(status(&f), TaskStatus::Blocked);
    let blocked = task::transient_infra_blocked_tasks(&f.runtime).unwrap();
    assert_eq!(blocked.len(), 1, "{blocked:?}");
    assert_eq!(blocked[0].class, TransientInfrastructure::StoreLocked);
    assert_eq!(blocked[0].pull_request.as_deref(), Some("17"));
    assert!(blocked[0].cleared, "the store takes a write now");
    assert!(!blocked[0].exhausted);
    let requeued = task::requeue_cleared_transient_infra_blocks(&f.runtime).unwrap();
    assert_eq!(requeued.len(), 1);
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    for event in [
        TRANSIENT_INFRA_BLOCKED_EVENT,
        TRANSIENT_INFRA_REQUEUED_EVENT,
    ] {
        let entry = history.iter().find(|entry| entry.event == event).unwrap();
        assert_eq!(entry.by, "system");
        let note = match (&entry.decision, event) {
            (Some(TaskDecision::TransientInfraBlock(block)), TRANSIENT_INFRA_BLOCKED_EVENT) => {
                assert_eq!(block.run_id, blocked[0].run_id);
                serde_json::to_string(block).unwrap()
            }
            (Some(TaskDecision::TransientInfraRequeue(retry)), TRANSIENT_INFRA_REQUEUED_EVENT) => {
                assert_eq!(retry.pull_request, blocked[0].pull_request);
                serde_json::to_string(retry).unwrap()
            }
            _ => panic!("missing decision for {event}"),
        };
        assert_eq!(entry.note.as_ref(), Some(&note));
    }
    assert_eq!(status(&f), TaskStatus::Backlog);
    assert!(
        task::transient_infra_blocked_tasks(&f.runtime)
            .unwrap()
            .is_empty(),
        "the block is spent"
    );
    assert!(
        task::requeue_cleared_transient_infra_blocks(&f.runtime)
            .unwrap()
            .is_empty(),
        "a repeat requeues nothing"
    );
    assert_next_run_resumes_the_published_candidate(&f);
}

/// A publication that already took its automatic requeues stays blocked for
/// an operator, who can still requeue it.
fn transient_requeues_are_bounded_per_publication() {
    let (mut f, _) = escalated_handoff_fixture(None, Some(TransientInfrastructure::LockBusy));
    let spent = TaskHistoryEntry {
        actor: None,
        at: Utc::now(),
        by: "system".into(),
        event: TRANSIENT_INFRA_REQUEUED_EVENT.into(),
        note: Some(
            serde_json::to_string(&TransientInfraRequeue {
                schema_version: 1,
                run_id: "jrun-earlier".into(),
                class: TransientInfrastructure::LockBusy,
                pull_request: Some("17".into()),
            })
            .unwrap(),
        ),
        from_status: None,
        to_status: None,
        operation_id: None,
        decision: None,
        surface: None,
        caller: None,
    };
    let retry = TransientInfraRequeue::from_entry(&spent).unwrap();
    let typed = spent
        .clone()
        .with_decision(Some(TaskDecision::TransientInfraRequeue(retry.clone())));
    let unpublished = spent
        .clone()
        .with_decision(Some(TaskDecision::TransientInfraRequeue(
            TransientInfraRequeue {
                pull_request: None,
                ..retry
            },
        )));
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: vec![spent, typed, unpublished],
                ..Default::default()
            },
        )
        .unwrap();
    let blocked = task::transient_infra_blocked_tasks(&f.runtime).unwrap();
    assert_eq!(blocked.len(), 1);
    assert_eq!(blocked[0].requeues, 2);
    assert!(blocked[0].exhausted);
    assert!(
        task::requeue_cleared_transient_infra_blocks(&f.runtime)
            .unwrap()
            .is_empty()
    );
    assert_eq!(status(&f), TaskStatus::Blocked, "the bound holds");
    assert_eq!(requeue(&f, false).unwrap()["resumes"]["pull_request"], "17");
    // The preserved [BLOCKED] pull request survives a shelf move: the next
    // run still resumes it.
    let forge = delivery_forge(&f);
    f.runtime = orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(forge.clone()));
    for shelf in [TaskStatus::Someday, TaskStatus::Backlog] {
        task::update_task_as_human(
            &f.runtime,
            &f.task,
            orbit_core::app::task::TaskUpdateParams {
                status: Some(shelf),
                ..Default::default()
            },
            "human".into(),
        )
        .unwrap();
    }
    assert!(
        forge.closed.lock().unwrap().is_empty(),
        "a shelf move after the requeue closes nothing"
    );
}

/// The race: final recovery blocks the task while its run is still live and
/// before its failure handoff publishes. Neither the clock nor an operator
/// requeues it then; once the run stops with its publication, the clock
/// requeues it onto that candidate.
fn nothing_is_requeued_until_the_publishing_run_stops() {
    let (f, _) =
        escalated_handoff_fixture_with(None, Some(TransientInfrastructure::StoreLocked), &|f| {
            assert_eq!(status(f), TaskStatus::Blocked, "blocked before the handoff");
            let blocked = task::transient_infra_blocked_tasks(&f.runtime).unwrap();
            assert_eq!(blocked.len(), 1, "{blocked:?}");
            assert_eq!(blocked[0].pull_request, None, "nothing published yet");
            assert!(
                blocked[0]
                    .held
                    .as_deref()
                    .is_some_and(|held| held.contains("may still")),
                "{blocked:?}"
            );
            assert!(
                task::requeue_cleared_transient_infra_blocks(&f.runtime)
                    .unwrap()
                    .is_empty()
            );
            tick(f);
            assert_eq!(
                status(f),
                TaskStatus::Blocked,
                "the clock waits for the run"
            );
            let error = refused(f, false, "live run, unpublished");
            assert!(error.contains("may still"), "{error}");
        });
    tick(&f);
    assert_eq!(
        status(&f),
        TaskStatus::Backlog,
        "the clock requeues it once the run stopped with its publication"
    );
    assert_next_run_resumes_the_published_candidate(&f);
}

/// A human's comment after the block stands over the automatic requeue; the
/// operator requeue remains theirs to run.
fn a_human_word_on_a_transient_block_stands() {
    let (f, _) = escalated_handoff_fixture(None, Some(TransientInfrastructure::LockBusy));
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        orbit_core::app::task::TaskUpdateParams {
            comment: Some("Holding this one: the lock holder is under investigation.".into()),
            ..Default::default()
        },
        "human".into(),
    )
    .unwrap();
    let blocked = task::transient_infra_blocked_tasks(&f.runtime).unwrap();
    assert_eq!(blocked.len(), 1);
    assert!(
        blocked[0]
            .held
            .as_deref()
            .is_some_and(|held| held.starts_with("human ")),
        "{blocked:?}"
    );
    tick(&f);
    assert_eq!(status(&f), TaskStatus::Blocked, "the human's call stands");
    assert_eq!(requeue(&f, false).unwrap()["resumes"]["pull_request"], "17");
}

/// History entries of `event` recorded by Orbit on the fixture task.
pub(super) fn recorded(f: &Fixture, event: &str) -> usize {
    task::get_task_history(f.runtime.stored(), &f.task)
        .unwrap()
        .iter()
        .filter(|entry| entry.event == event && entry.by == "system")
        .count()
}

/// Move the latest deferred authentication into the past in this isolated
/// fixture, preserving the recorded-attempt count while advancing its clock.
fn advance_transient_deferral_backoff(f: &Fixture) {
    let events = f
        .runtime
        .base()
        .global_root()
        .join("tasks/workspaces")
        .join(f.runtime.base().workspace_id().unwrap())
        .join(&f.task)
        .join(orbit_types::task::TASK_EVENTS_FILE_NAME);
    let raw = std::fs::read_to_string(&events).unwrap();
    let mut rows = raw
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    let latest = rows
        .iter_mut()
        .rev()
        .find(|row| row["type"] == TRANSIENT_INFRA_REQUEUE_DEFERRED_EVENT && row["by"] == "system")
        .expect("a transient authentication failure was recorded");
    latest["at"] = json!((Utc::now() - chrono::Duration::minutes(11)).to_rfc3339());
    let lines = rows
        .iter()
        .map(serde_json::to_string)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    std::fs::write(events, format!("{}\n", lines.join("\n"))).unwrap();
}

/// Repeated transient forge failures defer automatic requeue only up to its
/// bound, leaving the blocked publication for an operator afterward.
fn automatic_authentication_failures_are_bounded() {
    let (f, _) = escalated_handoff_fixture(None, Some(TransientInfrastructure::StoreLocked));
    // Record every forge invocation so the test proves attempts, not only the
    // task's final held status.
    let gh = f._root.path().join("bin/gh");
    let attempts = f._root.path().join("forge-attempts");
    let quoted_attempts = attempts.display().to_string().replace('\'', "'\\''");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\nprintf 'attempt\\n' >> '{quoted_attempts}'\necho 'HTTP 502' >&2\nexit 1\n"
        ),
    )
    .unwrap();

    // The production cap is five. Advance the persisted retry timestamp after
    // each public requeue call rather than sleeping through the ten-minute
    // backoff; each attempt still records its real transient failure.
    const DEFERRAL_LIMIT: usize = 5;
    for attempt in 1..=DEFERRAL_LIMIT {
        let forge_calls_before =
            std::fs::read_to_string(&attempts).map_or(0, |calls| calls.lines().count());
        assert!(
            task::requeue_cleared_transient_infra_blocks(&f.runtime)
                .unwrap()
                .is_empty(),
            "transient forge errors leave the publication blocked"
        );
        assert_eq!(
            recorded(&f, TRANSIENT_INFRA_REQUEUE_DEFERRED_EVENT),
            attempt
        );
        assert!(
            std::fs::read_to_string(&attempts).unwrap().lines().count() > forge_calls_before,
            "deferral {attempt} reached the failing forge"
        );
        assert_eq!(status(&f), TaskStatus::Blocked);
        advance_transient_deferral_backoff(&f);
    }

    assert_eq!(recorded(&f, TRANSIENT_INFRA_REQUEUE_REFUSED_EVENT), 0);
    let forge_calls_at_cap = std::fs::read_to_string(&attempts).unwrap().lines().count();
    let blocked = task::transient_infra_blocked_tasks(&f.runtime).unwrap();
    assert_eq!(blocked.len(), 1, "{blocked:?}");
    assert!(
        blocked[0]
            .held
            .as_deref()
            .is_some_and(|held| held.contains("failed 5 times on transient errors")),
        "the exhausted authentication bound holds the task: {blocked:?}"
    );

    // Even after the backoff expires again, exhausted authentication failures
    // do not retry, append deferral records, or release the blocked task.
    for _ in 0..2 {
        assert!(
            task::requeue_cleared_transient_infra_blocks(&f.runtime)
                .unwrap()
                .is_empty()
        );
    }
    assert_eq!(
        recorded(&f, TRANSIENT_INFRA_REQUEUE_DEFERRED_EVENT),
        DEFERRAL_LIMIT
    );
    assert_eq!(
        std::fs::read_to_string(&attempts).unwrap().lines().count(),
        forge_calls_at_cap,
        "the forge is no longer queried after the cap"
    );
    assert_eq!(status(&f), TaskStatus::Blocked);
}

/// A global activity file caught mid-edit fails catalog loading, not
/// publication authentication: automatic requeue defers while the file does
/// not parse, then resumes the same candidate once the file is repaired and
/// the deferral backoff passes.
fn an_unloadable_activity_catalog_defers_automatic_requeue_until_repaired() {
    let (f, _) = escalated_handoff_fixture(None, Some(TransientInfrastructure::StoreLocked));
    let activities = f._root.path().join("global/resources/activities");
    std::fs::create_dir_all(&activities).unwrap();
    let broken = activities.join("mid_edit.yaml");
    std::fs::write(&broken, "schemaVersion: 2\nkind: Activity\nmetadata: [").unwrap();
    assert!(
        f.runtime.host().v2_activity_catalog().is_err(),
        "the broken global activity file prevents loading the catalog"
    );

    assert!(
        task::requeue_cleared_transient_infra_blocks(&f.runtime)
            .unwrap()
            .is_empty(),
        "an unloadable activity catalog leaves the block in place"
    );
    assert_eq!(recorded(&f, TRANSIENT_INFRA_REQUEUE_DEFERRED_EVENT), 1);
    assert_eq!(recorded(&f, TRANSIENT_INFRA_REQUEUE_REFUSED_EVENT), 0);
    assert_eq!(status(&f), TaskStatus::Blocked);
    let blocked = task::transient_infra_blocked_tasks(&f.runtime).unwrap();
    assert_eq!(blocked.len(), 1, "{blocked:?}");
    assert!(
        blocked[0]
            .held
            .as_deref()
            .is_some_and(|held| held.contains("retrying after a transient error")),
        "the deferral holds with retry backoff, not a permanent refusal: {blocked:?}"
    );

    std::fs::remove_file(&broken).unwrap();
    assert!(
        f.runtime.host().v2_activity_catalog().is_ok(),
        "removing the broken file restores catalog loading"
    );
    // Backoff still holds the task before it expires.
    assert!(
        task::requeue_cleared_transient_infra_blocks(&f.runtime)
            .unwrap()
            .is_empty()
    );
    assert_eq!(recorded(&f, TRANSIENT_INFRA_REQUEUE_DEFERRED_EVENT), 1);
    assert_eq!(status(&f), TaskStatus::Blocked);

    advance_transient_deferral_backoff(&f);
    let requeued = task::requeue_cleared_transient_infra_blocks(&f.runtime).unwrap();
    assert_eq!(requeued.len(), 1, "{requeued:?}");
    assert_eq!(requeued[0].task_id, f.task);
    assert_eq!(recorded(&f, TRANSIENT_INFRA_REQUEUE_REFUSED_EVENT), 0);
    assert_eq!(recorded(&f, TRANSIENT_INFRA_REQUEUED_EVENT), 1);
    assert_eq!(status(&f), TaskStatus::Backlog);
    assert_next_run_resumes_the_published_candidate(&f);
}

/// A candidate discarded by automation no longer authenticates: the clock
/// records that once and stops asking.
fn a_refused_publication_is_recorded_once() {
    use orbit_types::workflow::TRANSIENT_INFRA_REQUEUE_REFUSED_EVENT;
    let (f, _) = escalated_handoff_fixture(None, Some(TransientInfrastructure::LockBusy));
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: vec![TaskHistoryEntry {
                    actor: None,
                    at: Utc::now(),
                    by: "system".into(),
                    event: orbit_types::task::CANDIDATE_DISCARDED_EVENT.into(),
                    note: Some("fixture discard".into()),
                    from_status: None,
                    to_status: None,
                    operation_id: None,
                    decision: None,
                    surface: None,
                    caller: None,
                }],
                ..Default::default()
            },
        )
        .unwrap();
    for _ in 0..2 {
        assert!(
            task::requeue_cleared_transient_infra_blocks(&f.runtime)
                .unwrap()
                .is_empty()
        );
    }
    assert_eq!(recorded(&f, TRANSIENT_INFRA_REQUEUE_REFUSED_EVENT), 1);
    assert_eq!(status(&f), TaskStatus::Blocked);
    let blocked = task::transient_infra_blocked_tasks(&f.runtime).unwrap();
    assert!(
        blocked[0]
            .held
            .as_deref()
            .is_some_and(|held| held.contains("could not authenticate")),
        "{blocked:?}"
    );
}

/// An operator re-blocks the backlog task, as a human would.
fn reblock(f: &Fixture) {
    orbit_core::adapter::tool_execution::run_tool(
        &f.runtime,
        "orbit.task.update",
        json!({"id": f.task, "workspace": f.repo, "status": "blocked", "model": "claude"}),
    )
    .unwrap();
    assert_eq!(status(f), TaskStatus::Blocked);
}

/// Requeue, re-block and requeue again onto the same stopped run: the second
/// requeue appends no second preservation record, so the next run still
/// admits the one candidate.
fn a_repeated_operator_requeue_keeps_one_preservation_record() {
    let (f, _) = escalated_handoff_fixture(None, None);
    requeue(&f, false).unwrap();
    let preserved = task::get_task_history(f.runtime.stored(), &f.task)
        .unwrap()
        .into_iter()
        .filter(|entry| {
            entry.event == orbit_types::workflow::PUBLISHED_OWNER_REQUEUED_EVENT
                && entry.by == "system"
        })
        .collect::<Vec<_>>();
    assert_eq!(preserved.len(), 1);
    let Some(orbit_types::task::TaskDecision::PreservedPublication(record)) =
        &preserved[0].decision
    else {
        panic!(
            "expected typed PreservedPublication decision, got {:?}",
            preserved[0]
        );
    };
    assert_eq!(record.schema_version, 1);
    assert_eq!(record.source_run_id, f.source.run_id);
    assert!(record.failure_handoff);
    assert_eq!(
        orbit_types::workflow::PreservedPublication::from_history_entry(&preserved[0]).unwrap(),
        record.clone()
    );
    let note_json: Value = serde_json::from_str(preserved[0].note.as_deref().unwrap()).unwrap();
    assert_eq!(note_json["failure_handoff"], true);
    reblock(&f);
    let answer = requeue(&f, false).unwrap();
    assert_eq!(answer["resumes"]["pull_request"], "17");
    assert_eq!(recorded(&f, "published_owner_requeued"), 1);
    assert_next_run_resumes_the_published_candidate(&f);
}

/// A repeated requeue after the task changed refuses with the discard exit:
/// the record on file describes the old task, which admission would refuse
/// as changed, so the second requeue appends nothing.
fn a_repeated_requeue_of_a_changed_task_is_refused_with_a_discard_exit() {
    let (f, _) = escalated_handoff_fixture(None, None);
    requeue(&f, false).unwrap();
    reblock(&f);
    orbit_core::adapter::tool_execution::run_tool(&f.runtime,
            "orbit.task.update",
            json!({"id": f.task, "workspace": f.repo, "title": "Retitled after the requeue", "model": "claude"}),
        )
        .unwrap();
    let error = refused(&f, false, "changed task");
    assert!(error.contains("--discard-candidate"), "{error}");
    assert_eq!(recorded(&f, "published_owner_requeued"), 1);
}

/// A pull request on record that no handoff receipt binds is refused with
/// the discard exit, as the next admission would refuse it.
fn a_requeue_without_a_receipt_refuses_an_unbound_pull_request() {
    let (f, _) = escalated_handoff_fixture(None, None);
    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    state.failure_activity_checkpoint = None;
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
    assert!(
        task::get_task(f.runtime.stored(), &f.task)
            .unwrap()
            .github_pr_number()
            .is_some()
    );
    let error = refused(&f, false, "unbound pull request");
    assert!(error.contains("--discard-candidate"), "{error}");
    let answer = requeue(&f, true).unwrap();
    assert_eq!(answer["status"], "backlog");
}

/// A plain status update through the public task-update tool, as an
/// operator or agent would move a blocked task back to backlog.
pub(super) fn plain_backlog(f: &Fixture, discard: bool) -> Result<(), orbit_common::OrbitError> {
    if discard {
        // The tool host carries `discard_candidate` as a CLI-style option;
        // the human surface below is the same shared core operation.
        task::update_task_as_human(
            &f.runtime,
            &f.task,
            orbit_core::app::task::TaskUpdateParams {
                status: Some(TaskStatus::Backlog),
                discard_candidate: true,
                ..Default::default()
            },
            "human".into(),
        )?;
        return Ok(());
    }
    orbit_core::adapter::tool_execution::run_tool(
        &f.runtime,
        "orbit.task.update",
        json!({"id": f.task, "workspace": f.repo, "status": "backlog", "model": "claude"}),
    )?;
    Ok(())
}

/// A refused plain update leaves the task and its history as they were.
fn plain_refused(f: &Fixture, case: &str) -> String {
    let task = serde_json::to_value(task::get_task(f.runtime.stored(), &f.task).unwrap()).unwrap();
    let history =
        serde_json::to_value(task::get_task_history(f.runtime.stored(), &f.task).unwrap()).unwrap();
    let error = plain_backlog(f, false)
        .err()
        .unwrap_or_else(|| panic!("{case}: unexpectedly returned to backlog"));
    assert_eq!(
        serde_json::to_value(task::get_task(f.runtime.stored(), &f.task).unwrap()).unwrap(),
        task,
        "{case}: task changed"
    );
    assert_eq!(
        serde_json::to_value(task::get_task_history(f.runtime.stored(), &f.task).unwrap()).unwrap(),
        history,
        "{case}: history written"
    );
    assert_eq!(status(f), TaskStatus::Blocked, "{case}: task moved");
    error.to_string()
}

/// A plain blocked-to-backlog update authenticates the failure-handoff
/// publication like a requeue: it returns to backlog with the preservation
/// recorded, and its next run resumes the same candidate and pull request.
fn plain_status_update_resumes_the_failure_handoff_candidate() {
    let (f, _) = escalated_handoff_fixture(None, None);
    assert_eq!(status(&f), TaskStatus::Blocked);
    plain_backlog(&f, false).unwrap();
    assert_eq!(status(&f), TaskStatus::Backlog);
    assert_eq!(recorded(&f, "published_owner_requeued"), 1);
    assert_next_run_resumes_the_published_candidate(&f);
}

/// A plain update a requeue would refuse (specification changed after
/// publication) is refused with the discard exit and nothing written; a
/// plain update with the discard option then discards and closes the PR.
fn plain_status_update_refuses_changed_publication_and_discard_closes_it() {
    let (mut f, _) = escalated_handoff_fixture(None, None);
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        orbit_core::app::task::TaskUpdateParams {
            description: Some("Repair the remaining compiler error and its sibling".into()),
            ..Default::default()
        },
        "human".into(),
    )
    .unwrap();
    let error = plain_refused(&f, "changed specification");
    // ORB-20955 (observed on ORB-20867): the refusal must name the supported
    // operator CLI discard route with the task id, not a top-level MCP field.
    let expected_route = format!(
        "orbit task update {} --status backlog --discard-candidate",
        f.task
    );
    assert!(
        error.contains(&expected_route),
        "ORB-20955: the mismatch names the supported operator route: {error}"
    );
    assert!(
        error.contains("orbit.task.update MCP does not accept"),
        "ORB-20955: the mismatch explains the MCP boundary: {error}"
    );
    assert!(
        !error.contains("MCP: discard_candidate"),
        "ORB-20955: the mismatch must not advertise an MCP field: {error}"
    );
    assert!(
        !error.contains("discard_candidate=true"),
        "ORB-20955: the mismatch must not advertise an MCP field: {error}"
    );
    // The ordinary MCP update surface still refuses a top-level discard
    // field; only the operator CLI carries it.
    let task_before =
        serde_json::to_value(task::get_task(f.runtime.stored(), &f.task).unwrap()).unwrap();
    let history_before =
        serde_json::to_value(task::get_task_history(f.runtime.stored(), &f.task).unwrap()).unwrap();
    let mcp_discard_error = orbit_core::adapter::tool_execution::run_tool(
        &f.runtime,
        "orbit.task.update",
        json!({"id": f.task, "workspace": f.repo, "status": "backlog",
                "discard_candidate": true, "model": "claude"}),
    )
    .err()
    .unwrap_or_else(|| panic!("ORB-20955: MCP unexpectedly accepted discard_candidate"))
    .to_string();
    assert!(
        mcp_discard_error.contains("discard_candidate"),
        "ORB-20955: the MCP refusal names the field: {mcp_discard_error}"
    );
    assert!(
        mcp_discard_error.contains("unknown field")
            || mcp_discard_error.contains("does not accept"),
        "ORB-20955: the MCP refusal keeps the CLI-only contract: {mcp_discard_error}"
    );
    assert_eq!(
        serde_json::to_value(task::get_task(f.runtime.stored(), &f.task).unwrap()).unwrap(),
        task_before,
        "ORB-20955: refused MCP discard changed the task"
    );
    assert_eq!(
        serde_json::to_value(task::get_task_history(f.runtime.stored(), &f.task).unwrap()).unwrap(),
        history_before,
        "ORB-20955: refused MCP discard wrote history"
    );
    let forge = delivery_forge(&f);
    f.runtime = orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(forge.clone()));
    plain_backlog(&f, true).unwrap();
    assert_eq!(status(&f), TaskStatus::Backlog);
    let closed = forge.closed.lock().unwrap().clone();
    assert_eq!(
        closed.iter().map(|(number, _)| *number).collect::<Vec<_>>(),
        [17],
        "the discarded candidate's [BLOCKED] pull request is closed"
    );
    let (run, setup) = next(&f);
    let resumed = f.action(
        "candidate_resume",
        json!({"job_run_id":run.run_id,"task_ids":[f.task],
        "workspace_path":setup["workspace_path"],"base_sha":setup["base_sha"]}),
    );
    assert_eq!(
        resumed["implement"], true,
        "the rerun implements fresh: {resumed}"
    );
}

/// A plain update with an unbound pull request on record is refused like a
/// requeue, and the candidate-resume refusal names the publishing run and
/// its discard route instead of a stopped successor.
fn plain_status_update_refuses_an_unbound_pull_request() {
    let (f, _) = escalated_handoff_fixture(None, None);
    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    state.failure_activity_checkpoint = None;
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
    let error = plain_refused(&f, "unbound pull request");
    assert!(error.contains("--discard-candidate"), "{error}");
    let resume_error = orbit_core::test_support::EngineHost::new(&f.runtime)
        .owner_published_candidate(&f.task, Some(&f.source.run_id))
        .expect_err("an unbound publication refuses candidate resume")
        .to_string();
    assert!(
        resume_error.contains(&f.source.run_id),
        "the refusal names the publishing run: {resume_error}"
    );
    assert!(
        resume_error.contains("discard"),
        "the refusal names its next step: {resume_error}"
    );
    assert!(
        !resume_error.contains("stopped successor"),
        "no successor is pointed at: {resume_error}"
    );
}

/// A blocked-to-backlog update that also selects the task's crew authenticates
/// the publication against the provenance it writes: the explicit pin is what
/// the preservation records, so the next run resumes the same candidate.
fn a_backlog_return_that_selects_the_crew_keeps_the_candidate_resumable() {
    let (f, _) = escalated_handoff_fixture(None, None);
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        orbit_core::app::task::TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            crew: Some(Some("fixture".into())),
            ..Default::default()
        },
        "human".into(),
    )
    .unwrap();
    assert_eq!(status(&f), TaskStatus::Backlog);
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task)
            .unwrap()
            .crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("explicit")
    );
    assert_eq!(recorded(&f, "published_owner_requeued"), 1);
    assert_next_run_resumes_the_published_candidate(&f);
}

/// A blocked-to-backlog update that clears the crew redraws it. The redraw's
/// provenance differs from the explicit pin the task held beforehand, so the
/// preservation must record the redraw, not the pin it replaced.
fn a_backlog_return_that_redraws_the_crew_keeps_the_candidate_resumable() {
    let (f, _) = escalated_handoff_fixture(None, None);
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        orbit_core::app::task::TaskUpdateParams {
            crew: Some(Some("fixture".into())),
            ..Default::default()
        },
        "human".into(),
    )
    .unwrap();
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task)
            .unwrap()
            .crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("explicit")
    );
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        orbit_core::app::task::TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            crew: Some(None),
            ..Default::default()
        },
        "human".into(),
    )
    .unwrap();
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(task.status, TaskStatus::Backlog);
    assert_ne!(
        task.crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("explicit"),
        "the clear redrew the crew"
    );
    assert_next_run_resumes_the_published_candidate(&f);
}

/// Production never records a step as `failed`: the executor checkpoints
/// completed steps only, so the step that failed has no `step_states` entry.
/// The fixture records one by hand; this returns the run to the shape a real
/// validate failure leaves, and names the failed step.
fn forget_the_failed_step_state(f: &Fixture) -> String {
    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    let failed = state
        .failure_activity_checkpoint
        .as_ref()
        .unwrap()
        .failed_step_id
        .clone();
    assert_eq!(failed, "validate", "the fixture fails at validation");
    assert!(
        state
            .step_states
            .remove(&step_index(f, &failed))
            .is_some_and(|s| s == JobRunState::Failed),
        "the fixture recorded the failed step by hand"
    );
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
    failed
}

/// Rewrite one field of the failure-handoff receipt a run persisted.
fn tamper_receipt(f: &Fixture, key: &str, value: Value) {
    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    state.failure_activity_checkpoint.as_mut().unwrap().output[key] = value;
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
}

/// The incident (ORB-21216): a run failed at `validate`, its failure handoff
/// published a PR, and the task spec never changed, yet requeue refused the
/// handoff because the failed step had no `failed` entry in `step_states`.
fn requeue_resumes_a_validate_failure_handoff_whose_failed_step_has_no_recorded_state() {
    let (f, _) = escalated_handoff_fixture(None, None);
    forget_the_failed_step_state(&f);
    let answer = requeue(&f, false).unwrap();
    assert_eq!(answer["status"], "backlog");
    assert_eq!(answer["resumes"]["pull_request"], "17");
    assert_eq!(answer["resumes"]["head_sha"], f.head);
    assert_next_run_resumes_the_published_candidate(&f);
}

fn task_run_count(f: &Fixture) -> u64 {
    orbit_core::app::run::count_job_runs_observed(
        f.runtime.stored(),
        JobRunListParams {
            task_id: Some(f.task.clone()),
            ..Default::default()
        },
    )
    .unwrap()
}

fn requeue_recovers_the_owner_commit_after_sync_fails_with_output() {
    use orbit_types::workflow::{REVIEW_CONTRACT_VERSION, REVIEW_REPORT_ARTIFACT};

    let (f, owner_commit) = failed_sync_handoff_fixture();
    assert_eq!(f.state.step_states[&3], JobRunState::Failed);
    assert!(f.state.pipeline["sync_base"]["error"].is_string());
    assert_eq!(f.state.pipeline["commit"]["commit_sha"], owner_commit);

    let runs = task_run_count(&f);
    let answer = requeue(&f, false).unwrap();
    assert_eq!(answer["status"], "backlog");
    assert_eq!(answer["source_run_id"], f.source.run_id);
    assert_eq!(answer["resumes"]["head_sha"], f.head);
    assert_eq!(answer["resumes"]["pull_request"], "17");
    refused(&f, false, "duplicate requeue");
    reblock(&f);
    assert_eq!(requeue(&f, false).unwrap()["resumes"], answer["resumes"]);
    assert_eq!(recorded(&f, "published_owner_requeued"), 1);
    assert_eq!(task_run_count(&f), runs, "requeue only records admission");

    let current_base = git(&f.repo, &["rev-parse", "main"]);
    assert_ne!(current_base, f.state.pipeline["prepare_branch"]["base_sha"]);
    let (run, setup) = next(&f);
    assert_eq!(task_run_count(&f), runs + 1);
    assert_eq!(setup["base_sha"], current_base);
    configure_before_pr_review(&f, &run.run_id);
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    let resumed = f.action(
        "candidate_resume",
        json!({"job_run_id":run.run_id,"task_ids":[f.task],
        "workspace_path":checkout,"base_sha":setup["base_sha"]}),
    );
    assert_eq!(resumed["outcome"], "resumed_carried");
    assert_eq!(resumed["implement"], false);
    assert_eq!(resumed["reused_branch"], f.branch);
    assert_eq!(resumed["reused_head_sha"], f.head);
    assert_eq!(resumed["prior_pull_request"], "17");
    checkpoint(
        &f,
        &run.run_id,
        step_index(&f, "resume_candidate"),
        "resume_candidate",
        resumed,
    );

    let commit = f.action(
        "git_commit",
        json!({"job_run_id":run.run_id,"scope":"all","workspace_path":checkout,
        "base_sha":setup["base_sha"],"base_ref":setup["base_ref"]}),
    );
    assert_eq!(commit["base_sha"], current_base);
    let delivery_head = commit["commit_sha"].clone();
    let original_base = f.state.pipeline["worktree"]["base_sha"].as_str().unwrap();
    assert_eq!(
        git(&checkout, &["diff", &current_base, "HEAD"]),
        git(&f.repo, &["diff", original_base, &f.head]),
        "the successor carries the exact preserved patch onto the current base"
    );
    checkpoint(&f, &run.run_id, 1, "commit", commit);
    let prepared = f.action(
        "pr_prepare",
        json!({"job_run_id":run.run_id,"completed_task_ids":[f.task],"workspace_path":checkout,
        "authenticate_preparation":true,"base":"main","base_sync":"remote"}),
    );
    assert_eq!(prepared["base_sha"], current_base);
    assert_eq!(prepared["head_sha"], delivery_head);
    assert_eq!(prepared["remote_sha"], f.head);
    checkpoint(&f, &run.run_id, 2, "prepare_branch", prepared.clone());
    let mut input = prepared.clone();
    input["preparation"] = prepared;
    input["step_id"] = json!("sync_base");
    input["job_run_id"] = json!(run.run_id);
    input["completed_task_ids"] = json!([f.task]);
    input["workspace_path"] = json!(checkout);
    let sync = f.action("git_rebase", input);
    assert_eq!(sync["decision"], "skipped_current");
    assert_eq!(sync["base_sha"], current_base);
    assert_eq!(sync["head_sha_before"], delivery_head);
    assert_eq!(sync["remote_sha_before"], f.head);
    checkpoint(&f, &run.run_id, 3, "sync_base", sync.clone());

    let mut gate = json!({"job_run_id":run.run_id,"completed_task_ids":[f.task],
        "workspace_path":checkout,"base_sha":sync["base_sha"],"base_ref":sync["base_ref"]});
    let validated = f.action("candidate_validate", gate.clone());
    assert_eq!(validated["decision"], "passed");
    assert_eq!(validated["tested_head"], sync["head_sha"]);
    assert_eq!(validated["base_sha"], current_base);
    checkpoint(
        &f,
        &run.run_id,
        step_index(&f, "validate"),
        "validate",
        validated,
    );
    gate["base"] = json!("main");
    gate["base_sync"] = json!("remote");
    gate["mode"] = json!("pr");
    let review = f.action("review_gate_admit", gate.clone());
    assert_eq!(review["applies"], true);
    assert_eq!(review["head_sha"], sync["head_sha"]);
    assert_eq!(review["base_sha"], current_base);
    let report = json!({"schema_version":REVIEW_CONTRACT_VERSION,"attempt_id":review["attempt_id"],
        "verdict":"accept","summary":"Checked the preserved patch on the current base","findings":[],
        "validation":[{"id":"V1","command":"true","outcome":"passed","role":"required"}],
        "escalation":null});
    let path = f.repo.join(".orbit/tmp/recovered-review.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, report.to_string()).unwrap();
    orbit_core::adapter::tool_execution::run_tool(
        &f.runtime,
        "orbit.task.artifact.put",
        json!({"id":f.task,"model":"codex","path":REVIEW_REPORT_ARTIFACT,"source_path":path}),
    )
    .unwrap();
    gate["admission"] = review;
    let settled = f.action("review_gate_settle", gate);
    assert_eq!(settled["gate"], "passed");
    assert_eq!(settled["reviewed_head_sha"], delivery_head);

    f.assert_original();
}

fn failed_sync_handoff_still_requires_owner_evidence_and_publication_identity() {
    let (f, owner_commit) = failed_sync_handoff_fixture();
    let runs = task_run_count(&f);
    let forge: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    for (field, value, expected) in [
        (
            "checkpoint_owner",
            json!("jrun-another-owner"),
            "ownership disagrees",
        ),
        (
            "task_spec_digest",
            json!("0".repeat(64)),
            "task specification changed",
        ),
        ("branch", json!("orbit/other-branch"), "publication branch"),
        ("pr_number", json!("18"), "task PR association"),
    ] {
        tamper_receipt(&f, field, value);
        let error = refused(&f, false, field);
        assert!(error.contains(expected), "{field}: {error}");
        orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &f.state)
            .unwrap();
    }
    let mut changed_forge = forge.clone();
    changed_forge["headRefOid"] = json!(owner_commit);
    std::fs::write(&f.answer, changed_forge.to_string()).unwrap();
    let error = refused(&f, false, "changed PR head lease");
    assert!(error.contains("provider PR identity changed"), "{error}");
    std::fs::write(&f.answer, forge.to_string()).unwrap();

    let reference = format!("refs/heads/{}", f.branch);
    git(
        &f.repo,
        &[
            "push",
            "-q",
            &format!("--force-with-lease={reference}:{}", f.head),
            "origin",
            &format!("{owner_commit}:{reference}"),
        ],
    );
    let error = refused(&f, false, "changed remote head lease");
    assert!(error.contains("published branch lease drifted"), "{error}");
    git(
        &f.repo,
        &["push", "-q", "origin", &format!("{}:{reference}", f.head)],
    );

    let mut state = f.state.clone();
    state.pipeline.as_object_mut().unwrap().remove("commit");
    state.step_states.remove(&1);
    state.step_outputs.remove(&1);
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
    let error = refused(&f, false, "missing owner commit");
    assert!(
        error.contains("lacks an authenticated preservation parent"),
        "{error}"
    );

    let mut state = f.state.clone();
    let receipt = &mut state.failure_activity_checkpoint.as_mut().unwrap().output;
    receipt["preservation_commit_created"] = json!(false);
    receipt["committed_files"] = json!([]);
    let prepared = &state.pipeline["prepare_branch"];
    let alleged_sync = json!({"phase":"rebase","decision":"rebased","head":f.branch,
        "base":"main","base_sha":prepared["base_sha"],"head_sha_before":owner_commit,
        "head_sha":f.head,"rewritten":true});
    state.step_outputs.insert(3, alleged_sync.clone());
    state.record_pipeline_output("sync_base", alleged_sync);
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
    let error = refused(&f, false, "head supported only by failed sync output");
    assert!(
        error.contains("sync_base checkpoint is not authenticated success"),
        "{error}"
    );
    assert_eq!(task_run_count(&f), runs, "refusals create no repair run");
}

/// The final-recovery decision's own `requeue` answer takes the same route.
fn the_final_recovery_requeue_answer_resumes_a_validate_failure_handoff() {
    let (f, _) = escalated_handoff_fixture(None, None);
    forget_the_failed_step_state(&f);
    let request = task::list_decision_requests(&f.runtime, None, Some(&f.task), false)
        .unwrap()
        .pop()
        .expect("the escalation opened a requeue decision");
    task::answer_decision_request_as_human(
        &f.runtime,
        &request.id,
        "done",
        None,
        "human:operator".to_string(),
        Some("cli".to_string()),
    )
    .unwrap();
    assert_eq!(status(&f), TaskStatus::Backlog);
    assert_eq!(recorded(&f, "published_owner_requeued"), 1);
    assert_next_run_resumes_the_published_candidate(&f);
}

/// Each condition of the handoff check refuses under its own name, with
/// nothing written.
fn a_refused_handoff_names_the_condition_that_disagreed() {
    let case = |name: &str, tamper: &dyn Fn(&Fixture), named: &str| {
        let (f, _) = escalated_handoff_fixture(None, None);
        forget_the_failed_step_state(&f);
        tamper(&f);
        let error = refused(&f, false, name);
        assert!(error.contains(named), "{name}: {error}");
        for other in [
            "ownership disagrees",
            "failed step disagrees",
            "base disagrees",
            "specification digest disagrees",
        ] {
            assert!(
                other == named || !error.contains(other),
                "{name} also names {other}: {error}"
            );
        }
    };
    case(
        "ownership",
        &|f| tamper_receipt(f, "checkpoint_owner", json!("jrun-another-owner")),
        "ownership disagrees",
    );
    case(
        "failed step",
        &|f| {
            let mut state =
                orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
                    .unwrap()
                    .unwrap();
            state
                .step_states
                .insert(step_index(f, "validate"), JobRunState::Success);
            orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state)
                .unwrap();
        },
        "failed step disagrees",
    );
    case(
        "base",
        &|f| tamper_receipt(f, "original_base_sha", json!("0".repeat(40))),
        "base disagrees",
    );
    // Requeue's own spec check answers a stale digest first, so the handoff
    // check's digest refusal is read through explicit source-repair inspection.
    let (f, _) = escalated_handoff_fixture(None, None);
    forget_the_failed_step_state(&f);
    tamper_receipt(&f, "task_spec_digest", json!("0".repeat(64)));
    let error = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        f.request("inspect"),
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("specification digest disagrees"), "{error}");
}

crate::scenario_table!(
    handoff_requeue_scenarios,
    requeue_recovers_the_owner_commit_after_sync_fails_with_output,
    failed_sync_handoff_still_requires_owner_evidence_and_publication_identity,
    requeue_resumes_a_validate_failure_handoff_whose_failed_step_has_no_recorded_state,
    the_final_recovery_requeue_answer_resumes_a_validate_failure_handoff,
    a_refused_handoff_names_the_condition_that_disagreed,
    plain_status_update_resumes_the_failure_handoff_candidate,
    plain_status_update_refuses_changed_publication_and_discard_closes_it,
    plain_status_update_refuses_an_unbound_pull_request,
    a_backlog_return_that_selects_the_crew_keeps_the_candidate_resumable,
    a_backlog_return_that_redraws_the_crew_keeps_the_candidate_resumable,
    operator_requeue_resumes_the_failure_handoff_candidate_and_pull_request,
    requeue_keeps_the_published_owner_refusals,
    requeue_refuses_a_newer_cancelled_run_even_with_host_reuse_receipt,
    requeue_names_the_held_completion_resume,
    changed_or_discarded_candidates_are_refused_with_a_discard_exit,
    a_transient_infra_block_is_requeued_onto_its_candidate_after_the_probe,
    transient_requeues_are_bounded_per_publication,
    nothing_is_requeued_until_the_publishing_run_stops,
    a_human_word_on_a_transient_block_stands,
    automatic_authentication_failures_are_bounded,
    an_unloadable_activity_catalog_defers_automatic_requeue_until_repaired,
    a_refused_publication_is_recorded_once,
    a_requeue_without_a_receipt_refuses_an_unbound_pull_request,
    a_repeated_operator_requeue_keeps_one_preservation_record,
    a_repeated_requeue_of_a_changed_task_is_refused_with_a_discard_exit,
    advanced_sync_base_failure_handoff_requeues_exact_candidate
);

fn advanced_sync_base_failure_handoff_requeues_exact_candidate() {
    let (f, synchronized_head) = advanced_base_handoff_fixture();
    let prepared = &f.state.pipeline["prepare_branch"];
    let sync = &f.state.pipeline["sync_base"];
    let receipt = &f.state.failure_activity_checkpoint.as_ref().unwrap().output;
    assert_ne!(prepared["base_sha"], sync["base_sha"]);
    assert_eq!(receipt["target_base_sha"], sync["base_sha"]);
    assert_eq!(receipt["prepared_base_sha"], prepared["base_sha"]);
    assert_eq!(receipt["synchronized_base_sha"], sync["base_sha"]);
    assert_eq!(sync["head_sha"], synchronized_head);
    let binding = f.inspect();
    assert_eq!(binding["head_sha"], f.head);
    assert_eq!(binding["pull_request"], "17");
    assert_eq!(binding["base_sha"], sync["base_sha"]);

    for (field, value) in [
        ("target_base_sha", prepared["base_sha"].clone()),
        ("synchronized_base_sha", prepared["base_sha"].clone()),
        ("head_sha", json!(synchronized_head)),
        ("branch", json!("other-branch")),
        ("pr_number", json!("18")),
    ] {
        tamper_receipt(&f, field, value);
        refused(&f, false, field);
        orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &f.state)
            .unwrap();
    }
    let mut historical = f.state.clone();
    let receipt = historical
        .failure_activity_checkpoint
        .as_mut()
        .unwrap()
        .output
        .as_object_mut()
        .unwrap();
    receipt.remove("prepared_base_sha");
    receipt.remove("synchronized_base_sha");
    receipt.insert("target_base_sha".into(), prepared["base_sha"].clone());
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &historical)
        .unwrap();
    assert_eq!(f.inspect()["base_sha"], sync["base_sha"]);
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &f.state).unwrap();
    let runs = task_run_count(&f);
    let answer = requeue(&f, false).unwrap();
    assert_eq!(answer["resumes"]["head_sha"], f.head);
    assert_eq!(answer["resumes"]["pull_request"], "17");
    assert_eq!(task_run_count(&f), runs);
}
