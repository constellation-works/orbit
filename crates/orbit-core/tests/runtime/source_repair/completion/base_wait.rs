//! A published completion that fails on the same required check as its base.

use chrono::{DateTime, Duration};
use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_core::app::resident;
use orbit_core::app::routine::{
    DiscoveredWorkspaces, RoutineMachineIdentity, RoutineWorkspaceProvider, SweepOptions,
};
use orbit_core::app::task::{
    FinalRecoveryCompletion, FinalRecoveryOutcome, FinalRecoveryRequest, FinalRecoveryRequeueBound,
    TaskAddParams, TaskUpdateParams,
};
use orbit_core::runtime::context::ActorIdentity;
use orbit_core::runtime::task_pr_forge::{
    ForgePullRequest, LeasePullRequest, PullRequestBlockers, TaskPrForge,
};
use orbit_core::runtime::{JobRuns, Run};
use orbit_core::test_support::{EngineHost, run_sweep_at};
use orbit_engine::PluginBrokerHandle as _;
use orbit_store::contract::{KeyedJobRunAdmission, TaskHistoryUpdateParams};
use orbit_types::task::{
    DECISION_REQUESTED_EVENT, DecisionRecommendationSource, DecisionRequestState, TaskArtifact,
    TaskHistoryEntry,
};
use orbit_types::tool::McpCapability;
use orbit_types::workflow::{FinalRecoveryAfter, FinalRecoveryDecision, JobRunState};
use orbit_types::workspace::{Workspace, WorkspaceStatus};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::resident_cycle;
use crate::task_delivery::source_repair::assert_card_is_plain;
use crate::task_delivery::source_repair::escalated_publication::{ChecksForge, green_forge};
use crate::task_delivery::source_repair::handoff_requeue;
use crate::task_delivery::source_repair::held_backlog_act::UnreadableChecksForge;
use crate::task_delivery::source_repair::published_owner;
use crate::task_delivery::source_repair::requeue_command::assert_displayed_requeue_commands;

/// A forge that counts the reads of a pull request's checks.
struct CountingForge(Arc<dyn TaskPrForge>, Arc<AtomicUsize>);

impl TaskPrForge for CountingForge {
    fn open_pull_requests(&self, repo_root: &Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        self.0.open_pull_requests(repo_root)
    }

    fn pull_request_blockers(
        &self,
        repo_root: &Path,
        number: u64,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        self.1.fetch_add(1, Ordering::SeqCst);
        self.0.pull_request_blockers(repo_root, number)
    }

    fn lease_pull_request(
        &self,
        repo_root: &Path,
        branch: &str,
    ) -> Result<Option<LeasePullRequest>, OrbitError> {
        self.0.lease_pull_request(repo_root, branch)
    }

    fn authenticated_login(&self, repo_root: &Path) -> Result<String, OrbitError> {
        self.0.authenticated_login(repo_root)
    }

    fn close_pull_request(
        &self,
        repo_root: &Path,
        number: u64,
        comment: &str,
    ) -> Result<(), OrbitError> {
        self.0.close_pull_request(repo_root, number, comment)
    }
}

/// Discovers only the fixture's workspace for a sweep at a chosen time.
struct FixtureWorkspace(Run);

impl RoutineWorkspaceProvider for FixtureWorkspace {
    fn discover_workspaces(&self, _root: &Path) -> Result<DiscoveredWorkspaces, OrbitError> {
        Ok(DiscoveredWorkspaces {
            entries: vec![(
                Workspace {
                    id: self.0.base().workspace_id()?,
                    name: "recovery".into(),
                    retired_names: Vec::new(),
                    owner_machine_id: None,
                    git_remote: None,
                    ship_mode: None,
                    base_branch: "main".into(),
                    status: WorkspaceStatus::Active,
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                },
                self.0.clone(),
            )],
            ..Default::default()
        })
    }
}

pub(crate) fn completion_requeues_under_base_wait_before_asking_recovery() {
    let (f, _) = fixture_with_auto_fix(false);
    base_wait(&f);
}

/// Run the published tail into a `base_green` final-recovery wait: the PR's
/// required check fails on its head and on the base.
fn base_wait(f: &Fixture) {
    tail_forge(f, "lost_read");
    std::fs::write(f._root.path().join("lost-read"), "reads succeed").unwrap();
    let job = f
        ._root
        .path()
        .join("global/resources/jobs/task_pr_pipeline.yaml");
    let mut spec: Value = serde_yaml::from_str(&std::fs::read_to_string(&job).unwrap()).unwrap();
    spec["spec"]["steps"]
        .as_array_mut()
        .unwrap()
        .last_mut()
        .unwrap()["default_input"]["max_wait_seconds"] = json!(0);
    std::fs::write(&job, serde_yaml::to_string(&spec).unwrap()).unwrap();

    let failed = json!({
        "__typename":"CheckRun", "name":"native", "status":"COMPLETED",
        "conclusion":"FAILURE", "isRequired":true,
        "checkSuite":{"workflowRun":{"workflow":{"name":"CI"}}}
    });
    let contexts = json!({"contexts":{"pageInfo":{"hasNextPage":false},"nodes":[failed]}});
    let answer = json!({"data":{"repository":{"pullRequest":{
        "headRefOid":f.head,
        "commits":{"nodes":[{"commit":{"oid":f.head,"statusCheckRollup":contexts}}]},
        "baseRef":{"target":{"statusCheckRollup":contexts}}
    }}}});
    let required = f._root.path().join("required-checks.json");
    std::fs::write(&required, answer.to_string()).unwrap();

    let gh = f._root.path().join("bin/gh");
    let script = std::fs::read_to_string(&gh).unwrap();
    let line = script
        .lines()
        .find(|line| line.contains("*isRequired*)"))
        .unwrap();
    let script = script.replace(
        line,
        &format!("     *isRequired*) cat '{}' ;;", required.display()),
    );
    std::fs::write(&gh, script).unwrap();

    let mut published: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    published["mergeStateStatus"] = json!("BLOCKED");
    published["statusCheckRollup"] = json!([failed]);
    std::fs::write(&f.answer, published.to_string()).unwrap();
    let (result, attempts) = run_tail_expect(f, 1);
    assert!(!result.is_ok_and(|outcome| outcome.success));
    assert_eq!(attempts, ["complete_pr"]);
    let state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    assert!(matches!(
        state.final_recovery.and_then(|recovery| recovery.decision),
        Some(FinalRecoveryDecision::Requeue {
            after: Some(FinalRecoveryAfter::BaseGreen),
            ..
        })
    ));
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Backlog
    );
    assert!(
        task::get_task_decision_requests(&f.runtime, &f.task)
            .unwrap()
            .is_empty()
    );
    assert!(
        RunLifecycle::admit_task_for_workflow(
            &EngineHost::new(&f.runtime),
            &f.task,
            "worktree_setup",
        )
        .is_err()
    );
}

fn tick(rt: &Run, now: DateTime<Utc>) {
    run_sweep_at(
        &rt.base().global_root(),
        SweepOptions::default(),
        RoutineMachineIdentity {
            machine_id: "fixture".into(),
            machine_name: "fixture".into(),
        },
        &FixtureWorkspace(rt.clone()),
        now,
    )
    .unwrap();
}

/// The request a published PR's expired `base_green` wait raises, with the
/// required check still failing on the recorded head.
fn expired_base_wait() -> (Fixture, DecisionRequest, ChecksForge) {
    let (mut f, _) = fixture_with_auto_fix(false);
    base_wait(&f);
    // The executor ends the run failed without its failure activity, since
    // final recovery settled it.
    let mut run = EngineHost::new(&f.runtime)
        .get_job_run(&f.source.run_id)
        .unwrap()
        .unwrap();
    run.state = JobRunState::Failed;
    run.pid = None;
    run.finished_at = Some(Utc::now());
    published_owner::save_run(&f, &run);
    let state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    assert!(state.failure_activity_checkpoint.is_none());
    // The forge still reports the shared required check failing on the
    // recorded head.
    let forge = green_forge(&mut f);
    forge.set(&f.head, &["native"], &[], &[]);
    let wait = task::get_task_history(f.runtime.stored(), &f.task)
        .unwrap()
        .into_iter()
        .rfind(|entry| entry.event == "final_recovery_wait")
        .unwrap();
    tick(&f.runtime, wait.at + Duration::hours(24));
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Blocked
    );
    let mut requests = task::get_task_decision_requests(&f.runtime, &f.task).unwrap();
    assert_eq!(
        requests.len(),
        1,
        "expected one request after expiry, got {requests:?}"
    );
    let request = requests.remove(0);
    (f, request, forge)
}

/// A published PR's `base_green` wait that expires raises a request whose
/// options can be settled: keeping the task blocked applies at once, and the
/// requeue resumes the pull request once its recorded head is green again,
/// instead of always refusing for the failure-handoff receipt the settled
/// run never wrote.
pub(crate) fn expired_published_base_wait_settles_through_its_options() {
    let (f, request, forge) = expired_base_wait();
    let request = &request;
    let ids: Vec<_> = request.answers.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(ids, ["done", "dismiss"], "{request:?}");
    assert_eq!(request.recommended.as_deref(), Some("dismiss"));
    // Waiting is Orbit's own advice. Lists, schedulers and residents read it
    // without asking the forge, so they get it unchecked.
    let reads = Arc::new(AtomicUsize::new(0));
    let counting = orbit_core::runtime::with_task_pr_forge(
        f.runtime.clone(),
        Arc::new(CountingForge(Arc::new(forge.clone()), reads.clone())),
    );
    let listed = task::list_decision_requests(&counting, None, None, false).unwrap();
    assert_eq!(listed[0].recommended.as_deref(), Some("dismiss"));
    assert_eq!(
        listed[0].marks.recommendation.as_ref().unwrap().source,
        DecisionRecommendationSource::NotChecked
    );
    assert_eq!(reads.load(Ordering::SeqCst), 0, "a list asks nothing");
    // Opening the request checks it against the red pull request, once.
    let recommendation = |rt: &Run| {
        let shown = task::decision_request_shown(rt, &request.id, None).unwrap();
        assert_eq!(shown["recommended"], "dismiss");
        shown["recommendation"].clone()
    };
    let checked = recommendation(&counting);
    assert_eq!(checked["answer"], "dismiss");
    assert_eq!(checked["source"], "orbit_checked", "{checked}");
    assert!(checked["checked_at"].is_string(), "{checked}");
    assert_eq!(reads.swap(0, Ordering::SeqCst), 1);
    // A forge that cannot be read proves nothing about the other answer.
    let unreadable = orbit_core::runtime::with_task_pr_forge(
        f.runtime.clone(),
        Arc::new(CountingForge(
            Arc::new(UnreadableChecksForge(forge.clone())),
            reads.clone(),
        )),
    );
    let unchecked = recommendation(&unreadable);
    assert_eq!(unchecked["source"], "not_checked", "{unchecked}");
    assert!(unchecked["checked_at"].is_null(), "{unchecked}");
    assert_eq!(
        reads.load(Ordering::SeqCst),
        1,
        "a refused read is not repeated"
    );
    assert_card_is_plain(request);
    let action = request.operator_detail.as_deref().unwrap_or_default();
    assert!(action.contains("required check"), "{action}");
    assert!(action.contains("--discard-candidate"), "{action}");
    assert_displayed_requeue_commands(action, &f.task);

    let human =
        orbit_core::runtime::with_actor(f.runtime.clone(), ActorIdentity::human("human:operator"));
    let answer = |id: &str| {
        task::answer_decision_request_as_human(
            &human,
            &request.id,
            id,
            None,
            "human:operator".into(),
            None,
        )
    };
    // The recorded head is still red: the requeue says so, not that a
    // receipt is missing, and changes nothing.
    let refusal = answer("done").unwrap_err().to_string();
    assert!(refusal.contains("required checks failed"), "{refusal}");
    assert!(!refusal.contains("no receipt"), "{refusal}");
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Blocked
    );

    // Its checks pass on the recorded head after a rerun.
    forge.set(&f.head, &[], &[], &["native"]);
    // Pressing the advice shown while they were red says why it no longer
    // holds, and writes neither an answer nor a comment.
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    let comments = task::get_task_comments(f.runtime.stored(), &f.task).unwrap();
    reads.store(0, Ordering::SeqCst);
    let read_before_lock = Arc::new(AtomicUsize::new(0));
    let (seen, counted) = (read_before_lock.clone(), reads.clone());
    let counted_human =
        orbit_core::runtime::with_actor(counting.clone(), ActorIdentity::human("human:operator"));
    let stale = orbit_core::test_support::with_decision_answer_checkpoint(
        move || seen.store(counted.load(Ordering::SeqCst), Ordering::SeqCst),
        || {
            task::answer_decision_request_as_human(
                &counted_human,
                &request.id,
                "dismiss",
                None,
                "human:operator".into(),
                None,
            )
        },
    )
    .unwrap_err();
    assert!(
        matches!(&stale, OrbitError::DecisionRefused { code, .. }
            if *code == DecisionRefusalCode::AnswerNotApplicable),
        "{stale}"
    );
    assert_eq!(read_before_lock.load(Ordering::SeqCst), 1);
    assert_eq!(
        reads.load(Ordering::SeqCst),
        1,
        "no forge read under the task lock"
    );
    let stale = stale.to_string();
    assert!(stale.contains("no longer recommended"), "{stale}");
    assert!(stale.contains("answer `done`"), "{stale}");
    assert_eq!(
        task::get_task_history(f.runtime.stored(), &f.task).unwrap(),
        history
    );
    assert_eq!(
        task::get_task_comments(f.runtime.stored(), &f.task).unwrap(),
        comments
    );
    let fresh = task::decision_request_shown(&f.runtime, &request.id, None).unwrap();
    assert_eq!(fresh["state"], "open", "{fresh}");
    // The reader sees short words, which keep the condition; the record keeps its own.
    assert_eq!(
        request.answers[0].label,
        "Requeue — resume the pull request"
    );
    let shown = &fresh["answers"][0];
    assert_eq!(shown["label"], "Try again", "{fresh}");
    let sentence = shown["consequence"].as_str().unwrap();
    assert!(sentence.contains("every required check"), "{sentence}");
    assert_eq!(fresh["answers"][1]["label"], "Leave it stopped", "{fresh}");
    let action = fresh["human_action"].as_str().unwrap();
    assert!(action.contains("press \"Try again\""), "{action}");
    assert!(!action.contains("Requeue"), "{action}");
    assert_eq!(fresh["answers"][0]["id"], "done", "{fresh}");
    assert_eq!(
        recommendation(&f.runtime),
        Value::Null,
        "once the pull request can go on, keeping it blocked is not recommended"
    );
    let kept = preservations(&f);
    let answered = answer("done").unwrap();
    assert_eq!(answered.state, DecisionRequestState::Answered);
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Backlog
    );
    // The final-recovery preservation stays the run's one binding, and the
    // next run resumes that pull request.
    assert_eq!(preservations(&f), kept);
    handoff_requeue::assert_next_run_resumes_the_published_candidate(&f);
}

fn preservations(f: &Fixture) -> usize {
    task::get_task_history(f.runtime.stored(), &f.task)
        .unwrap()
        .iter()
        .filter(|entry| entry.event == "published_owner_requeued")
        .count()
}

/// A published run's `base_green` requeue past the shared requeue bound
/// raises the wait review with an answer that applies at once, not only a
/// requeue its red recorded head refuses.
pub(crate) fn published_base_wait_past_the_requeue_bound_offers_a_settleable_answer() {
    let mut f = Fixture::new();
    published_owner::publication(&mut f);
    let raised = raise_past_the_requeue_bound(&f);
    let ids: Vec<_> = raised.answers.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(ids, ["done", "dismiss"], "{raised:?}");
    assert_eq!(raised.recommended.as_deref(), Some("dismiss"));
    assert!(raised.wait_history.join("\n").contains("base_green"));
    assert_card_is_plain(&raised);
    let action = raised.operator_detail.as_deref().unwrap_or_default();
    assert!(
        action.contains("published this task's pull request")
            && action.contains("recorded head")
            && action.contains("required check"),
        "{action}"
    );
    assert_displayed_requeue_commands(action, &f.task);

    let human =
        orbit_core::runtime::with_actor(f.runtime.clone(), ActorIdentity::human("human:operator"));
    let answered = task::answer_decision_request_as_human(
        &human,
        &raised.id,
        "dismiss",
        None,
        "human:operator".into(),
        None,
    )
    .unwrap();
    assert_eq!(answered.state, DecisionRequestState::Answered);
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Blocked
    );
}

/// A task that leaves `blocked` between show's two reads refuses every
/// answer of its request, which says nothing for keeping it blocked: the
/// advice is not marked checked.
pub(crate) fn shown_wait_advice_is_dropped_when_the_task_leaves_blocked_mid_read() {
    let mut f = Fixture::new();
    published_owner::publication(&mut f);
    let raised = raise_past_the_requeue_bound(&f);
    let runtime = f.runtime.clone();
    let task_id = f.task.clone();
    let shown = orbit_core::test_support::with_decision_answer_checkpoint(
        move || {
            EngineHost::new(&runtime)
                .apply_task_automation_update(
                    &task_id,
                    TaskAutomationUpdate {
                        status: Some(TaskStatus::InProgress),
                        ..Default::default()
                    },
                )
                .unwrap();
        },
        || task::decision_request_shown(&f.runtime, &raised.id, None),
    )
    .unwrap();
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::InProgress,
        "the status changed during the read"
    );
    assert_eq!(shown["recommended"], "dismiss", "{shown}");
    assert_eq!(shown["recommendation"], Value::Null, "{shown}");
}

/// [`expired_base_wait`] whose required checks have since passed, so `done`
/// can go through and pressing `dismiss` is refused as stale advice. The
/// returned runtime counts the forge's check reads.
fn green_wait_review() -> (Fixture, DecisionRequest, ChecksForge, Run, Arc<AtomicUsize>) {
    let (f, raised, forge) = expired_base_wait();
    forge.set(&f.head, &[], &[], &["native"]);
    let reads = Arc::new(AtomicUsize::new(0));
    let counting = orbit_core::runtime::with_task_pr_forge(
        f.runtime.clone(),
        Arc::new(CountingForge(Arc::new(forge.clone()), reads.clone())),
    );
    (f, raised, forge, counting, reads)
}

/// A request that closes between a `dismiss` press's lookup and its lock is
/// refused as what it now is, not as advice on a request that stays open.
pub(crate) fn dismiss_of_a_wait_review_closed_mid_press_reports_the_request_state() {
    #[derive(Debug, Clone, Copy)]
    enum Close {
        Answered,
        Superseded,
        Expired,
    }
    for close in [Close::Answered, Close::Superseded, Close::Expired] {
        let (f, raised, forge, counting, reads) = green_wait_review();
        let human = |rt: &Run| {
            orbit_core::runtime::with_actor(rt.clone(), ActorIdentity::human("human:operator"))
        };
        let dismiss = |rt: &Run, id: &str| {
            task::answer_decision_request_as_human(
                rt,
                id,
                "dismiss",
                None,
                "human:operator".into(),
                None,
            )
        };
        let hook: Box<dyn FnOnce()> = match close {
            // Another operator keeps it blocked while the checks are red.
            Close::Answered => {
                let (other, forge) = (human(&f.runtime), forge.clone());
                let (id, head) = (raised.id.clone(), f.head.clone());
                Box::new(move || {
                    forge.set(&head, &["native"], &[], &[]);
                    dismiss(&other, &id).unwrap();
                    forge.set(&head, &[], &[], &["native"]);
                })
            }
            Close::Superseded => {
                let (rt, task_id) = (f.runtime.clone(), f.task.clone());
                let mut newer = raised.clone();
                newer.id = format!("{}-newer", raised.id);
                Box::new(move || append_request(&rt, &task_id, &newer))
            }
            Close::Expired => {
                let log = task_events_log(f._root.path(), &f.task);
                let id = raised.id.clone();
                Box::new(move || expire_request(&log, &id))
            }
        };
        let reads_before_lock = Arc::new(AtomicUsize::new(0));
        let (seen, counted) = (reads_before_lock.clone(), reads.clone());
        let operator = human(&counting);
        let refusal = orbit_core::test_support::with_decision_answer_checkpoint(
            move || {
                seen.store(counted.load(Ordering::SeqCst), Ordering::SeqCst);
                hook();
            },
            || dismiss(&operator, &raised.id),
        )
        .unwrap_err();
        let expected = match close {
            Close::Answered | Close::Superseded => DecisionRefusalCode::RequestSuperseded,
            Close::Expired => DecisionRefusalCode::RequestExpired,
        };
        assert!(
            matches!(&refusal, OrbitError::DecisionRefused { code, .. } if *code == expected),
            "{close:?}: {refusal}"
        );
        assert_eq!(
            task::get_task(f.runtime.stored(), &f.task).unwrap().status,
            TaskStatus::Blocked,
            "{close:?}"
        );
        assert_eq!(reads_before_lock.load(Ordering::SeqCst), 1, "{close:?}");
        assert_eq!(
            reads.load(Ordering::SeqCst),
            1,
            "{close:?}: no forge read under the task lock"
        );
    }
}

fn append_request(rt: &Run, task_id: &str, request: &DecisionRequest) {
    let entry = TaskHistoryEntry::new(Utc::now(), "system", DECISION_REQUESTED_EVENT)
        .with_note(Some(serde_json::to_string(request).unwrap()))
        .with_operation_id(Some(request.id.clone()));
    rt.stored()
        .stores()
        .task_history()
        .update_task_history(
            task_id,
            TaskHistoryUpdateParams {
                actor: "system".into(),
                append_history: vec![entry],
                ..Default::default()
            },
        )
        .unwrap();
}

fn task_events_log(root: &Path, task_id: &str) -> PathBuf {
    fn walk(dir: &Path, task_id: &str) -> Option<PathBuf> {
        for entry in std::fs::read_dir(dir).ok()?.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let log = path.join("events.jsonl");
            if entry.file_name() == task_id && log.is_file() {
                return Some(log);
            }
            if let Some(found) = walk(&path, task_id) {
                return Some(found);
            }
        }
        None
    }
    walk(root, task_id).expect("the task's history log")
}

/// Move the recorded expiry of request `id` into the past: no public write
/// changes it, and waiting for it would take days.
fn expire_request(log: &Path, id: &str) {
    let mut expired = 0;
    let lines: Vec<String> = std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|line| {
            let mut entry: Value = serde_json::from_str(line).unwrap();
            let request = entry["note"]
                .as_str()
                .and_then(|note| serde_json::from_str::<Value>(note).ok())
                .filter(|note| note["id"] == id && note["expires_at"].is_string());
            if let Some(mut request) = request {
                request["expires_at"] = json!(Utc::now() - Duration::hours(1));
                entry["note"] = json!(request.to_string());
                expired += 1;
            }
            entry.to_string()
        })
        .collect();
    assert_eq!(expired, 1, "one recorded request to expire");
    std::fs::write(log, lines.join("\n") + "\n").unwrap();
}

/// A resident cannot answer a request that asks for a human action. It hears
/// that, not the advice recheck, and the forge is not read for it.
pub(crate) fn resident_dismiss_of_a_published_wait_review_is_refused_without_a_forge_read() {
    let (f, raised, _, counting, reads) = green_wait_review();
    let workspace = counting.base().workspace_id().unwrap();
    let mandate = task::add_task(
        &counting,
        TaskAddParams {
            title: "[orchestration]: published waits".into(),
            tags: vec!["resident".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let body = json!({
        "schema": "resident.mandate/v1", "goal": "Settle published waits",
        "exit_criteria": ["The watched task is done or rejected"],
        "workspaces": [workspace], "watch": {"tasks": [f.task]},
        "crew": "fixture", "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    task::update_task_as_human(
        &counting,
        &mandate,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                body.to_string(),
            )],
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();
    resident_cycle::call(
        &counting,
        "orbit.resident.grant",
        json!({"task_id": mandate, "add": ["answer_triage"], "workspaces": [workspace]}),
        McpCapability::Operator,
    )
    .unwrap();
    let jobs = JobRuns::shared(counting.stored().sqlite_store().unwrap(), workspace.clone());
    let admitted = jobs
        .insert_automation_job_run(
            "resident_cycle_pipeline",
            json!({"task_ids": [mandate]}),
            "resident-cycle-published-wait",
        )
        .unwrap();
    let KeyedJobRunAdmission::Admitted(cycle) = admitted else {
        panic!("a fresh run key admits its run");
    };
    resident::begin_resident_cycle(&counting, &cycle.run_id, Utc::now()).unwrap();

    // The dispatched cycle's environment: managed, and no operator.
    let cycle_env = |socket: Option<&str>| {
        let inherited = std::env::vars_os().filter(|(name, _)| name != "ORBIT_OPERATOR");
        let managed = [
            ("ORBIT_MANAGED_RUN_CONTEXT", Some("1")),
            ("ORBIT_RUN_ID", Some(cycle.run_id.as_str())),
            ("ORBIT_PLUGIN_BROKER", socket),
        ]
        .into_iter()
        .filter_map(|(name, value)| Some((name.into(), value?.into())));
        orbit_common::Env::from_vars(inherited.chain(managed))
    };
    let broker = resident_cycle::resident_test_broker(
        &orbit_core::test_support::with_runtime_env(counting.clone(), cycle_env(None)),
        &mandate,
        &cycle.run_id,
    );
    let env = cycle_env(broker.socket_path().to_str());
    reads.store(0, Ordering::SeqCst);
    let refusal = resident_cycle::agent_call_in(
        &orbit_core::test_support::with_runtime_env(counting.clone(), env.clone()),
        env,
        "orbit.decision.answer",
        json!({"id": raised.id, "answer": "dismiss", "workspace": workspace, "model": "codex"}),
    )
    .unwrap_err();
    assert!(
        refusal.contains("resident_answer_refused") && refusal.contains("human action"),
        "{refusal}"
    );
    assert_eq!(reads.load(Ordering::SeqCst), 0, "{refusal}");
    assert_eq!(
        task::get_decision_request(&f.runtime, &raised.id)
            .unwrap()
            .unwrap()
            .state,
        DecisionRequestState::Open
    );
}

/// Raise the published wait review by spending the shared requeue bound.
fn raise_past_the_requeue_bound(f: &Fixture) -> DecisionRequest {
    let observed = task::final_recovery_revision(
        f.runtime.stored(),
        &task::get_task(f.runtime.stored(), &f.task).unwrap(),
    )
    .unwrap();
    let request = FinalRecoveryRequest {
        task_id: f.task.clone(),
        run_id: f.source.run_id.clone(),
        observed,
        repo_root: f.repo.clone(),
        base_ref: "origin/main".into(),
        completion: FinalRecoveryCompletion::Review,
        requeue_bound: FinalRecoveryRequeueBound {
            max_requeues: 0,
            window: Duration::hours(24),
        },
    };
    let outcome = task::apply_final_recovery(
        &f.runtime,
        &request,
        Some(&json!({
            "decision": "requeue",
            "after": "base_green",
            "reason": "Required checks failed on both the candidate and the base: native."
        })),
    )
    .unwrap();
    assert!(
        matches!(outcome, FinalRecoveryOutcome::Escalated { .. }),
        "{outcome:?}"
    );
    let mut requests = task::get_task_decision_requests(&f.runtime, &f.task).unwrap();
    assert_eq!(
        requests.len(),
        1,
        "one request past the bound: {requests:?}"
    );
    requests.remove(0)
}

/// A conditional requeue past the shared bound after a successful `push` and
/// failed/missing `pr_open` checkpoint must not claim a PR was published or
/// tell the operator to rerun PR checks; it offers a settleable `dismiss`
/// option and actionable guidance for the push-without-PR state.
pub(crate) fn push_without_pr_open_past_the_requeue_bound_qualifies_wait_guidance() {
    let mut f = Fixture::new();
    published_owner::publication(&mut f);
    assert_eq!(f.source.state, JobRunState::Running);
    let mut state = f.state.clone();
    assert!(state.pipeline.get("push").is_some_and(|v| !v.is_null()));
    assert!(
        state
            .pipeline
            .as_object_mut()
            .unwrap()
            .remove("pr_open")
            .is_some()
    );
    state.record_step(
        5,
        JobRunState::Failed,
        None,
        Some("forge rate limit".into()),
    );
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();

    let current = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(
        current.job_run_id.as_deref(),
        Some(f.source.run_id.as_str())
    );
    assert!(
        state.published_through_pipeline(),
        "push alone satisfies published_through_pipeline"
    );
    let observed = task::final_recovery_revision(f.runtime.stored(), &current).unwrap();
    let request = FinalRecoveryRequest {
        task_id: f.task.clone(),
        run_id: f.source.run_id.clone(),
        observed,
        repo_root: f.repo.clone(),
        base_ref: "origin/main".into(),
        completion: FinalRecoveryCompletion::Review,
        requeue_bound: FinalRecoveryRequeueBound {
            max_requeues: 0,
            window: Duration::hours(24),
        },
    };
    let outcome = task::apply_final_recovery(
        &f.runtime,
        &request,
        Some(&json!({
            "decision": "requeue",
            "after": "base_green",
            "reason": "pr_open failed while base checks were red."
        })),
    )
    .unwrap();
    assert!(
        matches!(outcome, FinalRecoveryOutcome::Escalated { .. }),
        "{outcome:?}"
    );
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Blocked
    );
    let requests = task::get_task_decision_requests(&f.runtime, &f.task).unwrap();
    let [raised] = requests.as_slice() else {
        panic!("expected one request past the bound, got {requests:?}");
    };
    let ids: Vec<_> = raised.answers.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(ids, ["dismiss"], "{raised:?}");
    assert_eq!(raised.recommended.as_deref(), Some("dismiss"));
    assert!(raised.wait_history.join("\n").contains("base_green"));
    assert_card_is_plain(raised);
    let action = raised.operator_detail.as_deref().unwrap_or_default();
    assert!(
        action.contains(&f.source.run_id)
            && action.contains("no authenticated pull request")
            && action.contains("--discard-candidate"),
        "{action}"
    );
    assert_displayed_requeue_commands(action, &f.task);
    assert!(
        !action.contains("published this task's pull request")
            && !action.contains("rerun the pull request's failed required checks"),
        "{action}"
    );

    let human =
        orbit_core::runtime::with_actor(f.runtime.clone(), ActorIdentity::human("human:operator"));
    let answered = task::answer_decision_request_as_human(
        &human,
        &raised.id,
        "dismiss",
        None,
        "human:operator".into(),
        None,
    )
    .unwrap();
    assert_eq!(answered.state, DecisionRequestState::Answered);
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Blocked
    );
}
