//! Regression for the owner sign-off failure handoff that required requeue,
//! a hand merge and a forced completion (the published handoff incident).

#[path = "handoff_landing/owner_approval.rs"]
mod owner_approval;

use orbit_common::OrbitError;
use orbit_core::app::task::{
    self, Command, DashboardAction, DashboardWrite, DecisionListProfile, DecisionListQuery,
    MERGE_SETTLEMENT_REFUSED_EVENT, MergeSettlementRefusal, MergeSettlementRefusalCode,
};
use orbit_core::app::{DashboardOrigin, Session};
use orbit_core::composition::core_for_session;
use orbit_core::runtime::context::ActorIdentity;
use orbit_core::runtime::task_pr_forge::{
    ForgePullRequest, HandoffLandingPullRequest, LeasePullRequest, MergedPullRequest,
    PullRequestBlockers, PullRequestMergeOutcome, TaskPrForge,
};
use orbit_engine::RunLifecycle;
use orbit_store::contract::TaskArtifactUpdateParams;
use orbit_types::task::{ArtifactWriter, Task, TaskArtifact, TaskComment, TaskHistoryEntry};
use orbit_types::task::{DecisionRequest, DecisionRequestState};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::telemetry::incident::{FailureClass, classify_failure};
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::{
    REVIEW_CONTRACT_VERSION, REVIEW_GATE_ARTIFACT, ReviewBudget, ReviewCertificate,
    ReviewConsumption, ReviewVerdict, ReviewerIdentity,
};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use super::decision_answer::raise_block_triage;
use super::failed_publication::{escalated_completion_fixture, escalated_handoff_fixture};
use super::*;

const MERGE: &str = "1234567890123456789012345678901234567890";

thread_local! {
    /// Runs once inside the fake forge's merge call, before it merges: the
    /// window after the landing's pre-merge fence released the task lock.
    static ON_MERGE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
    /// Runs once while the fake forge answers for a merged head's checks: the
    /// window between judging a task and writing its settlement.
    static ON_MERGED_CHECKS: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

#[derive(Clone)]
pub(super) struct Forge(Arc<Mutex<ForgeState>>);

impl Forge {
    pub(super) fn for_fixture(f: &Fixture) -> Self {
        Self(Arc::new(Mutex::new(ForgeState {
            pull: Some(HandoffLandingPullRequest {
                blockers: PullRequestBlockers {
                    pull: ForgePullRequest {
                        number: 17,
                        head_branch: f.branch.clone(),
                        body: format!("Delivers {}.", f.task),
                        author: "orbit-bot".into(),
                    },
                    head_sha: f.head.clone(),
                    conflicting: false,
                    passed_required_checks: vec!["Check".into()],
                    requires_status_checks: Some(true),
                    merge_base: Some(crate::external_merge_fixture::judged_merge_base()),
                    ..PullRequestBlockers::default()
                },
                base_branch: "main".into(),
                draft: false,
            }),
            merged: None,
            merged_checks: None,
            merged_list_reads: 0,
            check_reads: 0,
            identity_reads: 0,
            coverage: None,
            lost_merge_reply: false,
            merge_quota_refusal: false,
            merge_base_modified: false,
            merge_not_sent: None,
            advance_base_on_blocker_read: None,
            blocker_reads: 0,
            sends: 0,
            merge_refusal: None,
            merge_commit: MERGE.into(),
            merges: 0,
        })))
    }

    /// Report the open pull request at `head`.
    pub(super) fn set_head(&self, head: &str) {
        let mut state = self.state();
        state.pull.as_mut().unwrap().blockers.head_sha = head.to_string();
    }

    /// Report the open pull request's merge-base commit as `sha`.
    pub(super) fn set_base_sha(&self, sha: String) {
        self.state()
            .pull
            .as_mut()
            .unwrap()
            .blockers
            .merge_base
            .as_mut()
            .unwrap()
            .base_sha = sha;
    }

    /// How many merges the forge performed.
    pub(super) fn merges(&self) -> usize {
        self.state().merges
    }

    fn state(&self) -> MutexGuard<'_, ForgeState> {
        self.0.lock().unwrap()
    }

    fn merge(&self) {
        let mut state = self.state();
        let pull = state.pull.take().unwrap();
        let merge_commit = state.merge_commit.clone();
        state.merged_checks = Some(pull.blockers.clone());
        state.merged = Some(MergedPullRequest {
            pull: pull.blockers.pull,
            url: "https://github.com/owner/repository/pull/17".into(),
            base_branch: pull.base_branch,
            head_sha: pull.blockers.head_sha,
            merge_commit,
            merged_at: Utc::now(),
        });
        state.merges += 1;
    }
}

impl TaskPrForge for Forge {
    fn pull_request_identity(
        &self,
        _: &Path,
        _: u64,
    ) -> Result<Option<orbit_core::runtime::task_pr_forge::PullRequestIdentity>, OrbitError> {
        use orbit_core::runtime::task_pr_forge::PullRequestIdentity as Id;
        let mut state = self.state();
        state.identity_reads += 1;
        Ok(state.pull.as_ref().map(|p| Id {
            number: p.blockers.pull.number,
            url: "https://github.com/owner/repository/pull/17".into(),
            head_branch: p.blockers.pull.head_branch.clone(),
            head_sha: p.blockers.head_sha.clone(),
            base_branch: p.base_branch.clone(),
            merged: false,
        }))
    }

    fn open_pull_requests(&self, _: &Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        Ok(self
            .state()
            .pull
            .iter()
            .map(|p| p.blockers.pull.clone())
            .collect())
    }

    fn handoff_landing_pull_request(
        &self,
        _: &Path,
        _: u64,
    ) -> Result<Option<HandoffLandingPullRequest>, OrbitError> {
        Ok(self.state().pull.clone())
    }

    fn merged_pull_requests(&self, _: &Path) -> Result<Vec<MergedPullRequest>, OrbitError> {
        let mut state = self.state();
        state.merged_list_reads += 1;
        Ok(state.merged.iter().cloned().collect())
    }

    fn open_pull_request_url(&self, _: &Path, _: u64) -> Result<Option<String>, OrbitError> {
        Ok(Some(
            "https://github.com/owner/repository/pull/17".to_owned(),
        ))
    }

    fn merged_pull_request_checks(
        &self,
        _: &Path,
        _: &MergedPullRequest,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        if let Some(hook) = ON_MERGED_CHECKS.with(|slot| slot.borrow_mut().take()) {
            hook();
        }
        let mut state = self.state();
        state.check_reads += 1;
        Ok(state.merged_checks.clone())
    }

    fn hosted_bubblewrap_tests(
        &self,
        _: &Path,
        _: u64,
        head: &str,
        _: bool,
    ) -> Result<Option<orbit_types::workflow::ObservedEvidence>, OrbitError> {
        Ok(self
            .state()
            .coverage
            .as_ref()
            .filter(|(sha, _)| sha == head)
            .map(|(_, test)| {
                let mut evidence = orbit_types::workflow::ObservedEvidence::new(
                    orbit_types::workflow::PostHandoffEvidence::BubblewrapTests,
                    "hosted CI passed",
                );
                evidence.bubblewrap_tests.push(test.clone());
                evidence
            }))
    }

    fn lease_pull_request(
        &self,
        _: &Path,
        _: &str,
    ) -> Result<Option<LeasePullRequest>, OrbitError> {
        Ok(self.state().pull.as_ref().map(|pull| LeasePullRequest {
            number: pull.blockers.pull.number,
            base_branch: pull.base_branch.clone(),
            merged: false,
        }))
    }

    fn pull_request_blockers(
        &self,
        _: &Path,
        _: u64,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        let mut state = self.state();
        state.blocker_reads += 1;
        let reads = state.blocker_reads;
        if let Some((at, next_sha)) = state.advance_base_on_blocker_read.clone()
            && reads == at
            && let Some(base) = state
                .pull
                .as_mut()
                .and_then(|pull| pull.blockers.merge_base.as_mut())
        {
            base.base_sha = next_sha;
            state.advance_base_on_blocker_read = None;
        }
        Ok(state.pull.as_ref().map(|pull| pull.blockers.clone()))
    }

    fn merge_pull_request(
        &self,
        _: &Path,
        number: u64,
        head: &str,
        _: &orbit_types::workflow::MergeMessage,
    ) -> Result<PullRequestMergeOutcome, OrbitError> {
        {
            let state = self.state();
            let pull = state.pull.as_ref().unwrap();
            assert_eq!(number, 17);
            assert_eq!(
                head, pull.blockers.head_sha,
                "merge uses the receipt's exact candidate lease"
            );
            drop(state);
            let mut state = self.state();
            if state.merge_quota_refusal {
                return Err(OrbitError::PrivateVcs(Box::new(
                    orbit_common::PrivateVcsFailure {
                        operation: "pr.merge".into(),
                        class: orbit_common::PrivateVcsFailureClass::LocalMergeQuotaRefused,
                        message: "local merge quota exhausted".into(),
                        read_throttle: None,
                    },
                )));
            }
            if let Some(reason) = &state.merge_not_sent {
                return Ok(PullRequestMergeOutcome::NotSent {
                    reason: reason.clone(),
                });
            }
            if state.merge_base_modified {
                state.sends += 1;
                return Ok(PullRequestMergeOutcome::BaseModified {
                    reason: concat!(
                        "gh: Base branch was modified. ",
                        "Review and try the merge again. (HTTP 405)",
                    )
                    .into(),
                });
            }
            state.sends += 1;
            if state.lost_merge_reply {
                return Err(OrbitError::Execution("lost merge reply".into()));
            }
            if let Some(reason) = &state.merge_refusal {
                return Ok(PullRequestMergeOutcome::Refused {
                    reason: reason.clone(),
                });
            }
        }
        if let Some(hook) = ON_MERGE.with(|slot| slot.borrow_mut().take()) {
            hook();
        }
        self.merge();
        let merge_commit = self.state().merged.as_ref().unwrap().merge_commit.clone();
        Ok(PullRequestMergeOutcome::Merged { merge_commit })
    }

    fn authenticated_login(&self, _: &Path) -> Result<String, OrbitError> {
        Ok("orbit-bot".into())
    }

    fn close_pull_request(&self, _: &Path, _: u64, _: &str) -> Result<(), OrbitError> {
        Ok(())
    }
}

/// Turns the merged pull request the forge reports into another case.
type ForgeChange = fn(&mut ForgeState);

struct ForgeState {
    pull: Option<HandoffLandingPullRequest>,
    merged: Option<MergedPullRequest>,
    merged_checks: Option<PullRequestBlockers>,
    merged_list_reads: usize,
    check_reads: usize,
    identity_reads: usize,
    coverage: Option<(String, String)>,
    lost_merge_reply: bool,
    merge_quota_refusal: bool,
    merge_base_modified: bool,
    merge_not_sent: Option<String>,
    advance_base_on_blocker_read: Option<(usize, String)>,
    blocker_reads: usize,
    sends: usize,
    merge_refusal: Option<String>,
    /// The commit the next merge reports.
    merge_commit: String,
    merges: usize,
}

/// Answer a decision request as the named human, with no rationale.
fn choose(
    runtime: &orbit_core::runtime::Run,
    request: &str,
    option: &str,
    by: &str,
) -> Result<DecisionRequest, OrbitError> {
    task::answer_decision_request_as_human(runtime, request, option, None, by.into(), None)
}

pub(super) fn land(f: &Fixture, request: &DecisionRequest) -> Result<DecisionRequest, OrbitError> {
    task::answer_decision_request_as_human(
        &f.runtime,
        &request.id,
        "land",
        Some("Owner accepts the candidate".into()),
        "human:owner".into(),
        Some("cli".into()),
    )
}

/// The dashboard's landing answer, from a session that holds the operator
/// capability when `operator` is set.
fn press_land(
    f: &Fixture,
    request: &DecisionRequest,
    operator: bool,
) -> Result<DecisionRequest, OrbitError> {
    task::exec(
        &core_for_session(f.runtime.clone(), Session::new(operator)),
        Command::dashboard(DashboardWrite {
            verb: "decision_answer",
            target_id: None,
            caller: None,
            role: Some("human:owner".into()),
            model: None,
            detail: json!({"decision_id": request.id, "answer": "land"}),
            origin: DashboardOrigin::default(),
            action: DashboardAction::AnswerDecision {
                id: request.id.clone(),
                answer: "land".into(),
                note: None,
                author: "human:owner".into(),
            },
        }),
    )
    .and_then(|outcome| outcome.into_decision_request())
    .map(|request| *request)
}

/// The error text of the newest landing press's own audit row.
fn landing_failure(f: &Fixture) -> String {
    let rows = orbit_core::app::audit::list_audit_events(
        f.runtime.stored(),
        None,
        Some("task.mutation".into()),
        None,
        None,
        100,
    )
    .unwrap();
    let row = rows
        .into_iter()
        .filter(|row| row.subcommand.as_deref() == Some("decision_answer"))
        .max_by_key(|row| row.id)
        .expect("the landing press's row");
    row.error_message.expect("a refused landing")
}

fn failure_class(text: &str) -> FailureClass {
    classify_failure("task.mutation", AuditEventStatus::Failure, Some(text))
}

fn decision(f: &Fixture, request: &DecisionRequest) -> DecisionRequest {
    task::get_decision_request(&f.runtime, &request.id)
        .unwrap()
        .expect("the block-triage request")
}

fn offers(f: &Fixture, request: &DecisionRequest, option: &str) -> bool {
    decision(f, request).answers.iter().any(|a| a.id == option)
}

fn stored_task(f: &Fixture) -> Task {
    task::get_task(f.runtime.stored(), &f.task).unwrap()
}

fn history(f: &Fixture) -> Vec<TaskHistoryEntry> {
    task::get_task_history(f.runtime.stored(), &f.task).unwrap()
}

fn comments(f: &Fixture) -> Vec<TaskComment> {
    task::get_task_comments(f.runtime.stored(), &f.task).unwrap()
}

/// Everything a refusal must leave alone: the task, its history and comments.
fn snapshot(f: &Fixture) -> (Value, Vec<TaskHistoryEntry>, Vec<TaskComment>) {
    let task = serde_json::to_value(stored_task(f)).unwrap();
    (task, history(f), comments(f))
}

#[track_caller]
fn assert_status(f: &Fixture, expected: TaskStatus, case: &str) {
    assert_eq!(stored_task(f).status, expected, "{case}");
}

fn settled_entries(f: &Fixture) -> Vec<TaskHistoryEntry> {
    let mut entries = history(f);
    entries.retain(|entry| entry.event == "external_merge_settled");
    entries
}

fn refusals(f: &Fixture) -> Vec<MergeSettlementRefusal> {
    history(f)
        .into_iter()
        .filter(|entry| entry.event == MERGE_SETTLEMENT_REFUSED_EVENT)
        .map(|entry| {
            serde_json::from_str(entry.note.as_deref().expect("refusal note"))
                .expect("valid MergeSettlementRefusal JSON")
        })
        .collect()
}

/// The explicit settle of this task's merged pull request.
fn settle(f: &Fixture) -> Result<task::ExternalMergeSettlement, OrbitError> {
    with_steady_source_clock(|| task::settle_externally_merged_task(&f.runtime, &f.task))
}

/// One owner pass over every externally merged task.
fn sweep(f: &Fixture) -> Vec<task::ExternalMergeSettlement> {
    with_steady_source_clock(|| task::settle_externally_merged_tasks(&f.runtime)).unwrap()
}

/// Serve a fresh green forge on the fixture's runtime.
fn install_forge(f: &mut Fixture) -> Forge {
    let forge = Forge::for_fixture(f);
    f.runtime = orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(forge.clone()));
    forge
}

fn as_owner(f: &mut Fixture) {
    let owner = ActorIdentity::human("human:owner");
    f.runtime = orbit_core::runtime::with_actor(f.runtime.clone(), owner);
}

fn owner_lands_green_handoff_and_refusals_change_nothing() {
    let (mut f, _) = escalated_handoff_fixture(Some(false), None);
    let config_path = f.repo.join(".orbit/config.toml");
    let config = std::fs::read_to_string(&config_path).unwrap();
    std::fs::write(&config_path, format!("{config}\n[[completion.hold]]\nname = \"owner sign-off\"\ntypes = [\"feature\", \"bug\", \"chore\", \"refactor\"]\n")).unwrap();
    f.runtime = orbit_core::runtime::with_automation_machine_identity(
        orbit_core::composition::from_roots(&f._root.path().join("global"), &f.repo.join(".orbit"))
            .unwrap(),
        Some("hm_fixture".into()),
    );
    let forge = install_forge(&mut f);
    as_owner(&mut f);
    let request = raise_block_triage(&f);
    assert_eq!(
        request.answers.len(),
        2,
        "legacy stored request has only its original options"
    );
    for profile in [DecisionListProfile::Tool, DecisionListProfile::Dashboard] {
        let listed = task::list_decision_requests_projected(
            &f.runtime,
            &DecisionListQuery {
                gates: vec!["block_triage".into()],
                task_id: Some(f.task.clone()),
                ..Default::default()
            },
            profile,
        )
        .unwrap();
        let rows = listed
            .get("requests")
            .or_else(|| listed.get("items"))
            .unwrap();
        assert!(
            rows[0]["answers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["id"] == "land"),
            "both operator surfaces receive the derived answer"
        );
    }
    let compact = task::open_decisions_json(&f.runtime, &f.task).unwrap();
    let card = compact
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == request.id)
        .unwrap();
    assert!(
        card["options"]
            .as_array()
            .unwrap()
            .iter()
            .any(|option| option["id"] == "land"),
        "task detail receives the same land option as decision list"
    );
    let baseline = snapshot(&f);
    assert_status(&f, TaskStatus::Blocked, "before landing");
    let green = forge.state().pull.clone();
    for condition in [
        "head",
        "failed",
        "pending",
        "unreported",
        "inconclusive",
        "unreadable",
        "closed",
        "draft",
        "conflict",
        "forge refusal",
        "target",
    ] {
        {
            let mut state = forge.state();
            state.pull = green.clone();
            state.merge_refusal = None;
            let pull = state.pull.as_mut().unwrap();
            let checks = &mut pull.blockers;
            match condition {
                "head" => checks.head_sha = "f".repeat(40),
                "failed" => checks.failed_required_checks.push("failed".into()),
                "pending" => checks.pending_required_checks.push("pending".into()),
                "unreported" => checks.unreported_required_checks.push("classic-ci".into()),
                "inconclusive" => checks.inconclusive_required_checks.push("Check".into()),
                "unreadable" => checks.requires_status_checks = None,
                "closed" => state.pull = None,
                "draft" => pull.draft = true,
                "conflict" => checks.conflicting = true,
                "target" => pull.base_branch = "other".into(),
                _ => state.merge_refusal = Some(condition.into()),
            }
        }
        let error = land(&f, &request).unwrap_err().to_string();
        let expected = match condition {
            "target" => "target branch",
            // Required checks that are not provably green, [ORB-39484].
            "unreported" | "inconclusive" | "unreadable" => "nothing was applied",
            _ => condition,
        };
        assert!(error.contains(expected), "{condition}: {error}");
        assert_eq!(snapshot(&f), baseline, "{condition}");
        let state = decision(&f, &request).state;
        assert_eq!(state, DecisionRequestState::Open, "{condition}");
        assert_eq!(forge.merges(), 0, "{condition}");
    }
    forge.state().pull = green;
    forge.state().merge_refusal = None;
    let agent = orbit_core::runtime::with_actor(f.runtime.clone(), ActorIdentity::agent("codex"));
    let error = choose(&agent, &request.id, "land", "human:spoofed")
        .unwrap_err()
        .to_string();
    assert!(error.contains("only the operator"), "{error}");
    for actor in ["system", "precedent", "codex"] {
        assert!(
            choose(&f.runtime, &request.id, "land", actor).is_err(),
            "automation cannot choose land: {actor}"
        );
    }
    let answered = land(&f, &request).unwrap();
    assert_eq!(answered.state, DecisionRequestState::Answered);
    assert_eq!(answered.resolution.unwrap().answered_by, "human:owner");
    assert_status(&f, TaskStatus::Done, "owner lands");
    let history = history(&f);
    assert!(
        history
            .iter()
            .any(|e| e.event == "decision_answered" && e.by == "human:owner")
    );
    let settled = history
        .iter()
        .find(|e| e.event == "external_merge_settled")
        .expect("owner decision records external_merge_settled");
    assert_eq!(settled.to_status, Some(TaskStatus::Done));
    assert_eq!(
        settled.note.as_deref(),
        Some(
            format!("settled from pull request #17, merged into main as {MERGE} by owner decision")
                .as_str()
        )
    );
    assert_eq!(
        settled.decision,
        Some(orbit_types::task::TaskDecision::ExternalMergeSettled(
            orbit_types::workflow::handoff::ExternalMergeSettlementEvidence {
                pr_number: 17,
                base_branch: "main".into(),
                merge_commit: MERGE.into(),
            }
        )),
        "owner decision attaches typed settlement evidence"
    );
    assert!(
        comments(&f)
            .iter()
            .any(|c| c.by == "human:owner" && c.message.contains("Owner accepts the candidate"))
    );
    assert!(history.iter().any(|e| matches!(&e.decision,
        Some(orbit_types::task::TaskDecision::CompletionHeld(hold)) if hold.rule == "owner sign-off")),
        "human approval records and satisfies the completion hold");
    assert_eq!(forge.merges(), 1);
}

/// A blocked handoff fixture whose forge holds a green pull request, the
/// owner's runtime and the open block-triage request offering `land`.
pub(super) fn green_landing() -> (Fixture, Forge, DecisionRequest) {
    let (mut f, _) = escalated_handoff_fixture(Some(false), None);
    let forge = install_forge(&mut f);
    as_owner(&mut f);
    let request = raise_block_triage(&f);
    (f, forge, request)
}

/// A second operator's requeue, the plain approval option `2`.
fn a_dashboard_lands_a_handoff_with_the_operator_session() {
    let (f, forge, request) = green_landing();
    let baseline = snapshot(&f);
    let refused = press_land(&f, &request, false).expect_err("the session is not the operator's");
    assert!(
        matches!(&refused, OrbitError::AuthorizationDenied(denial)
            if denial.operation.id == "decision.answer"),
        "{refused}"
    );
    assert_eq!(snapshot(&f), baseline);
    assert_eq!(decision(&f, &request).state, DecisionRequestState::Open);
    assert_eq!(forge.merges(), 0);

    // A forge fault and a policy refusal share one wire code. The row tells
    // them apart without the fault's text, and each keeps its class.
    forge.state().merge_refusal = Some("the forge said: not found".into());
    let fault = press_land(&f, &request, true).unwrap_err().to_string();
    forge.state().merge_refusal = None;
    assert!(fault.contains("the forge said: not found"), "{fault}");
    let recorded = landing_failure(&f);
    assert_eq!(recorded, "landing_failed: decision.answer failed");
    assert_eq!(failure_class(&recorded), FailureClass::Unexpected);
    assert_eq!(failure_class(&fault), FailureClass::Unexpected);
    crate::task_hold_fixture::set(&f.runtime, &f.task);
    let held = press_land(&f, &request, true).unwrap_err().to_string();
    crate::task_hold_fixture::release(&f.runtime, &f.task);
    assert!(held.contains("Wait for the vendor"), "{held}");
    assert_eq!(failure_class(&landing_failure(&f)), failure_class(&held));
    assert_eq!(forge.merges(), 0);

    let answered = press_land(&f, &request, true).unwrap();
    assert_eq!(answered.state, DecisionRequestState::Answered);
    assert_eq!(forge.merges(), 1);
    assert_status(&f, TaskStatus::Done, "the operator lands");
}

fn competing_requeue(f: &Fixture, request: &DecisionRequest) -> impl FnOnce() + 'static {
    let runtime =
        orbit_core::runtime::with_actor(f.runtime.clone(), ActorIdentity::human("human:other"));
    let id = request.id.clone();
    move || {
        choose(&runtime, &id, "2", "human:other").unwrap();
    }
}

/// What an answer was judged on can change after the landing's unlocked forge
/// reads and preflight return, but before its merge. The evidence is reread
/// just before the merge: a base that moved (the 09:10Z ruling), or a pending
/// or failed required check that appeared, refuses, and so does a competing
/// answer or task edit. Nothing merges or settles, and only the competing
/// write stands.
fn a_change_before_the_decision_merge_refuses_the_landing() {
    use orbit_core::runtime::task_pr_forge::ForgeMergeBase;
    let judged = crate::external_merge_fixture::judged_merge_base;
    let edit = "Edited while the landing was in flight";
    for case in [
        "retarget", "advance", "pending", "failed", "requeue", "edit",
    ] {
        let (f, forge, request) = green_landing();
        let remote = forge.clone();
        let runtime = f.runtime.clone();
        let id = f.task.clone();
        let requeue = competing_requeue(&f, &request);
        let hook: Box<dyn FnOnce()> = Box::new(move || match case {
            "requeue" => requeue(),
            "edit" => {
                let params = task::TaskUpdateParams {
                    description: Some(edit.into()),
                    ..Default::default()
                };
                task::update_task_as_human(&runtime, &id, params, "human:other".into()).unwrap();
            }
            _ => {
                let mut state = remote.state();
                let checks = &mut state.pull.as_mut().unwrap().blockers;
                match case {
                    "retarget" => {
                        checks.merge_base = Some(ForgeMergeBase {
                            base_branch: "other-base".into(),
                            ..judged()
                        })
                    }
                    "advance" => {
                        checks.merge_base = Some(ForgeMergeBase {
                            base_sha: "moved-tip".into(),
                            ..judged()
                        })
                    }
                    "pending" => checks.pending_required_checks.push("Lint".into()),
                    _ => checks.failed_required_checks.push("Lint".into()),
                }
            }
        });
        let error = orbit_core::test_support::with_handoff_landing_merge_checkpoint(hook, || {
            land(&f, &request)
        })
        .expect_err("a change before the merge must refuse Approve-and-land")
        .to_string();
        let stale = "delivery_evidence_stale";
        // Admission passed before the hook ran, so a competing write's refusal
        // is the pre-merge fence's; its outcome is checked below.
        let needles = match case {
            "retarget" => [stale, "now targets base 'other-base'", "no merge was sent"],
            "advance" => [
                stale,
                "moved from base-tip to moved-tip",
                "no merge was sent",
            ],
            "pending" | "failed" => [case, "Lint", "nothing was applied"],
            _ => ["nothing was applied"; 3],
        };
        for needle in needles {
            assert!(error.contains(needle), "{case}: {error}");
        }
        assert_eq!(forge.merges(), 0, "{case}: no merge is sent");
        let history = history(&f);
        assert!(
            !history.iter().any(|entry| entry.by == "human:owner"
                || matches!(
                    entry.event.as_str(),
                    "external_merge_settled" | "pre_merge_evidence_recorded"
                )),
            "{case}: the landing wrote nothing: {history:?}"
        );
        let stored = decision(&f, &request);
        if case == "requeue" {
            assert_status(&f, TaskStatus::Backlog, case);
            assert_eq!(stored.state, DecisionRequestState::Answered);
            let resolution = stored.resolution.unwrap();
            assert_eq!(
                (
                    resolution.answer_id.as_str(),
                    resolution.answered_by.as_str()
                ),
                ("2", "human:other")
            );
            continue;
        }
        assert_status(&f, TaskStatus::Blocked, case);
        assert_eq!(stored.state, DecisionRequestState::Open, "{case}");
        if case == "edit" {
            assert_eq!(stored_task(&f).description, edit);
        }
        if !matches!(case, "pending" | "failed") {
            continue;
        }

        // Once the check is green again on the same head, base and policy,
        // Approve-and-land merges normally.
        {
            let mut state = forge.state();
            let checks = &mut state.pull.as_mut().unwrap().blockers;
            checks.pending_required_checks.clear();
            checks.failed_required_checks.clear();
        }
        let answered = land(&f, &request).expect("stable green retry lands");
        assert_eq!(answered.state, DecisionRequestState::Answered, "{case}");
        assert_eq!(forge.merges(), 1, "{case}: merged once");
        assert_status(&f, TaskStatus::Done, case);
    }
}

/// An answer cannot merge a held task. Releasing the hold leaves the same
/// request open, and its answer then lands.
fn a_held_task_refuses_the_decision_landing() {
    let (f, forge, request) = green_landing();
    crate::task_hold_fixture::set(&f.runtime, &f.task);
    let refused = land(&f, &request).expect_err("held").to_string();
    assert!(refused.contains("Wait for the vendor"), "{refused}");
    assert_eq!(forge.merges(), 0);
    assert_status(&f, TaskStatus::Blocked, "held");
    assert_eq!(decision(&f, &request).state, DecisionRequestState::Open);
    crate::task_hold_fixture::release(&f.runtime, &f.task);
    land(&f, &request).expect("released");
    assert_eq!(forge.merges(), 1);
}

/// [ORB-39484] Operator Approve-and-land refuses to merge while any required
/// check (rulesets + classic protection, including `enforce_admins: false`) is
/// unreported, inconclusive or unreadable. The owner-landing table holds the
/// forge-reported cases; this one reads through the real adapter.
fn handoff_decision_refuses_unreported_inconclusive_or_unreadable_checks() {
    // Real GhTaskPrForge with classic protection `enforce_admins: false`:
    // one classic check passed (`isRequired: false`), a second is unreported.
    use orbit_core::runtime::task_pr_forge::GhTaskPrForge;
    use std::os::unix::fs::PermissionsExt;

    let (mut f, _) = escalated_handoff_fixture(Some(false), None);
    let scratch = tempfile::TempDir::new().unwrap();
    let merge_log = scratch.path().join("merges.log");
    let graphql = scratch.path().join("graphql.json");
    std::fs::write(
        &graphql,
        json!({"data":{"repository":{"pullRequest":{
            "state":"OPEN","isDraft":false,"baseRefName":"main","mergeable":"MERGEABLE",
            "headRefName":f.branch,"headRefOid":f.head,"body":format!("Delivers {}.", f.task),
            "author":{"login":"orbit-bot"},
            "baseRef":{"branchProtectionRule":null,"target":{"oid":"base-tip"}},
            "commits":{"nodes":[{"commit":{"oid":f.head,"statusCheckRollup":{"contexts":{
                "pageInfo":{"hasNextPage":false},
                "nodes":[{"__typename":"CheckRun","name":"ci-ubuntu","status":"COMPLETED",
                    "conclusion":"SUCCESS","isRequired":false,
                    "checkSuite":{"app":{"databaseId":15368}}}]
            }}}}]}
        }}}})
        .to_string(),
    )
    .unwrap();
    let protection = scratch.path().join("protection.json");
    std::fs::write(
        &protection,
        json!({
            "enforce_admins": {"enabled": false},
            "required_status_checks": {
                "strict": false,
                "contexts": ["ci-ubuntu", "ci-macos"],
                "checks": [
                    {"context": "ci-ubuntu", "app_id": null},
                    {"context": "ci-macos", "app_id": null}
                ]
            }
        })
        .to_string(),
    )
    .unwrap();
    let gh = scratch.path().join("gh");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\ncase \"$*\" in\n\
             *graphql*) cat '{}' ;;\n\
             *'api user'*) echo 'orbit-bot' ;;\n\
             *'repo view'*) echo '{{\"squashMergeAllowed\":true}}' ;;\n\
             *'/protection'*) cat '{}' ;;\n\
             *'/rules/branches/'*) echo '[]' ;;\n\
             *'/merge'*) echo \"$*\" >> '{}'; echo '{{\"merged\":true,\"sha\":\"{MERGE}\"}}' ;;\n\
             *) exit 99 ;;\nesac\n",
            graphql.display(),
            protection.display(),
            merge_log.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let env = orbit_common::Env::from_vars([
        (
            "PATH".to_string(),
            format!("{}:/usr/bin:/bin", scratch.path().display()),
        ),
        ("HOME".to_string(), scratch.path().display().to_string()),
    ]);
    let real = Arc::new(GhTaskPrForge::new(&env));
    f.runtime = orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), real);
    as_owner(&mut f);
    let request = raise_block_triage(&f);
    let error = land(&f, &request)
        .expect_err(
            "unreported classic check under enforce_admins=false must refuse Approve-and-land",
        )
        .to_string();
    assert!(error.contains("nothing was applied"), "gh: {error}");
    assert!(
        !merge_log.exists(),
        "gh: Approve-and-land must not send merge while classic check ci-macos is unreported"
    );
    assert_status(&f, TaskStatus::Blocked, "gh");
}

/// A competing answer that commits while the merge call is in flight (after
/// the fence released the task lock) cannot stop the merge: the answer
/// reports the merge and settles the task from it as an external merge.
fn a_competing_decision_during_the_merge_settles_from_the_merge() {
    let (f, forge, request) = green_landing();
    let hook = competing_requeue(&f, &request);
    ON_MERGE.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    let error = land(&f, &request).unwrap_err().to_string();
    ON_MERGE.with(|slot| *slot.borrow_mut() = None);
    assert!(
        error.contains(&format!("pull request #17 was merged into main as {MERGE}"))
            && error.contains("settled from that merge"),
        "{error}"
    );
    assert_eq!(forge.merges(), 1);
    assert_status(&f, TaskStatus::Done, "during the merge");
    assert!(!settled_entries(&f).is_empty());
    let resolution = decision(&f, &request).resolution.unwrap();
    assert_eq!(resolution.answered_by, "human:other");
}

fn requeued_failure_handoff_settles_after_external_merge() {
    let (mut f, _) = escalated_handoff_fixture(Some(false), None);
    let forge = install_forge(&mut f);
    as_owner(&mut f);
    let request = raise_block_triage(&f);
    choose(&f.runtime, &request.id, "2", "human:owner").unwrap();
    assert_status(&f, TaskStatus::Backlog, "requeued");
    assert!(
        settle(&f).is_err(),
        "an unmerged PR never completes backlog work"
    );
    forge.merge();
    let settled = sweep(&f);
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0].previous_status, TaskStatus::Backlog);
    assert_eq!(settled[0].merge_commit, MERGE);
    assert_status(&f, TaskStatus::Done, "settled");
    assert!(!history(&f).iter().any(|e| e.event == "forced"));
}

/// The workspace reviews before landing, and the run was handed over before
/// its review: the merge does not stand in for it.
fn requeued_failure_handoff_settles_after_a_verified_merge_under_review_policy() {
    let (mut f, _) = escalated_handoff_fixture(None, None);
    let forge = install_forge(&mut f);
    as_owner(&mut f);
    let request = raise_block_triage(&f);
    choose(&f.runtime, &request.id, "2", "human:owner").unwrap();
    forge.merge();
    settle(&f).unwrap();
    assert_status(&f, TaskStatus::Done, "verified merge");
}

/// A requeue preserves the pull request a failed run handed over, never a
/// proof of its checks. Only a merge of the recorded head, with its required
/// checks passed and no open decision, settles the task.
fn requeued_failure_handoff_needs_its_recorded_head_to_settle() {
    let cases: [(&str, ForgeChange, &str); 6] = [
        (
            "failed",
            |state| {
                let checks = state.merged_checks.as_mut().unwrap();
                checks.failed_required_checks = std::mem::take(&mut checks.passed_required_checks);
            },
            "required checks",
        ),
        (
            "pending",
            |state| {
                let checks = state.merged_checks.as_mut().unwrap();
                checks.pending_required_checks = std::mem::take(&mut checks.passed_required_checks);
            },
            "required checks",
        ),
        (
            "unread policy",
            |state| state.merged_checks.as_mut().unwrap().requires_status_checks = None,
            "required checks",
        ),
        (
            "no evidence",
            |state| state.merged_checks = None,
            "required checks",
        ),
        (
            "another head",
            |state| {
                let other = "0".repeat(40);
                state.merged_checks.as_mut().unwrap().head_sha = other.clone();
                state.merged.as_mut().unwrap().head_sha = other;
            },
            "could not be verified",
        ),
        (
            "another branch",
            |state| {
                let merged = state.merged.as_mut().unwrap();
                merged.pull.head_branch.push_str("-other");
            },
            "is merged",
        ),
    ];
    for (case, change, reason) in cases {
        let (mut f, _) = escalated_handoff_fixture(Some(false), None);
        let forge = install_forge(&mut f);
        as_owner(&mut f);
        let request = raise_block_triage(&f);
        choose(&f.runtime, &request.id, "2", "human:owner").unwrap();
        forge.merge();
        let (merged, checks) = {
            let state = forge.state();
            (state.merged.clone(), state.merged_checks.clone())
        };
        change(&mut forge.state());
        if reason == "required checks" {
            settle(&f).unwrap();
            assert_status(&f, TaskStatus::Done, case);
            continue;
        }
        let error = settle(&f).expect_err(case).to_string();
        assert!(error.contains(reason), "{case}: {error}");
        assert!(sweep(&f).is_empty(), "{case}");
        assert_status(&f, TaskStatus::Backlog, case);
        {
            let mut state = forge.state();
            state.merged = merged;
            state.merged_checks = checks;
        }
        settle(&f).unwrap_or_else(|error| panic!("{case}, repaired: {error}"));
        assert_status(&f, TaskStatus::Done, case);
    }
}

/// The checks are read without the task lock. A plan edit, a decision or
/// another handover record that arrives meanwhile is not what the review and
/// the evidence covered, so the settlement refuses, by name and in the sweep.
fn a_change_during_the_check_read_keeps_a_requeued_handoff_open() {
    use orbit_core::app::run::{read_run_state, write_run_state};
    let task_changed = "changed after the merge was matched";
    let record_changed = "the preserved delivery changed after the merge was matched";
    for (case, by_name, reason) in [
        ("plan", true, task_changed),
        ("plan", false, task_changed),
        ("decision", true, task_changed),
        ("decision", false, task_changed),
        ("record", true, record_changed),
        ("record", false, record_changed),
    ] {
        let (mut f, _) = escalated_handoff_fixture(Some(false), None);
        let forge = install_forge(&mut f);
        as_owner(&mut f);
        let request = raise_block_triage(&f);
        choose(&f.runtime, &request.id, "2", "human:owner").unwrap();
        forge.merge();
        let report = json!({"run_id": f.source.run_id, "criteria": [
            {"criterion": 1, "status": "partial", "reason": "checks", "owed_to": "required_checks"},
        ]});
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    append_history: vec![
                        TaskHistoryEntry::new(
                            Utc::now(),
                            "system",
                            orbit_types::workflow::UNMET_CRITERIA_REPORTED_EVENT,
                        )
                        .with_note(Some(report.to_string())),
                    ],
                    ..Default::default()
                },
            )
            .unwrap();
        let (runtime, id) = (f.runtime.clone(), f.task.clone());
        let mut raised = history(&f)
            .into_iter()
            .rfind(|entry| entry.event == "decision_requested")
            .unwrap();
        raised.at = Utc::now();
        raised.note = raised
            .note
            .map(|note| note.replace(&request.id, "dr-00000000000000aa"));
        ON_MERGED_CHECKS.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                if case == "record" {
                    let stored = runtime.stored();
                    let run = task::get_task(stored, &id).unwrap().job_run_id.unwrap();
                    let mut state = read_run_state(stored, &run).unwrap().unwrap();
                    let record = state.failure_activity_checkpoint.as_mut().unwrap();
                    record.output["head_sha"] = json!("0".repeat(40));
                    write_run_state(stored, &run, &state).unwrap();
                    return;
                }
                let update = match case {
                    "plan" => TaskAutomationUpdate {
                        plan: Some("Edited while the checks were read.".into()),
                        ..Default::default()
                    },
                    _ => TaskAutomationUpdate {
                        append_history: vec![raised],
                        ..Default::default()
                    },
                };
                orbit_core::test_support::EngineHost::new(&runtime)
                    .apply_task_automation_update(&id, update)
                    .unwrap();
            }));
        });
        if by_name {
            let error = settle(&f).expect_err(case).to_string();
            assert!(error.contains(reason), "{case}: {error}");
        } else {
            assert!(sweep(&f).is_empty(), "{case}");
        }
        assert!(
            ON_MERGED_CHECKS.with(|slot| slot.borrow().is_none()),
            "{case}: the change arrived during the read"
        );
        assert_status(&f, TaskStatus::Backlog, case);
    }
}

fn required_review_hides_land_for_an_unreviewed_handoff() {
    for (reviewer, offered) in [(Some(true), false), (Some(false), true)] {
        let (mut f, _) = escalated_handoff_fixture(reviewer, None);
        as_owner(&mut f);
        let request = raise_block_triage(&f);
        assert_eq!(
            offers(&f, &request, "land"),
            offered,
            "only the exact settled review candidate may land"
        );
        assert!(offers(&f, &request, "2"), "requeue remains available");
    }
}

fn handoff_landing_reads_draft_and_checks_from_the_real_forge_adapter() {
    use orbit_core::runtime::task_pr_forge::GhTaskPrForge;
    let (f, _) = escalated_handoff_fixture(None, None);
    let response = f._root.path().join("landing-rollup.json");
    let mut document = json!({"data":{"repository":{"pullRequest":{
        "state":"OPEN", "isDraft":false, "baseRefName":"main", "mergeable":"MERGEABLE",
        "headRefName": f.branch, "headRefOid": f.head, "body":format!("Delivers {}.", f.task),
        "author":{"login":"orbit-bot"}, "commits":{"nodes":[{"commit":{
            "oid":f.head, "statusCheckRollup":{"contexts":{"pageInfo":{"hasNextPage":false},
                "nodes":[{"__typename":"CheckRun", "name":"Check", "status":"COMPLETED",
                    "conclusion":"SUCCESS", "isRequired":true}]}}
        }}]}
    }}}});
    std::fs::write(
        f._root.path().join("bin/gh"),
        format!(
            "#!/bin/sh\ncase \"$1 $2\" in\n'api graphql') cat '{}' ;;\n*) exit 99;;\nesac\n",
            response.display()
        ),
    )
    .unwrap();
    for draft in [false, true] {
        document["data"]["repository"]["pullRequest"]["isDraft"] = json!(draft);
        std::fs::write(&response, document.to_string()).unwrap();
        let read = GhTaskPrForge::new(&orbit_common::Env::capture())
            .handoff_landing_pull_request(&f.repo, 17)
            .unwrap()
            .unwrap();
        assert_eq!(read.draft, draft);
        assert_eq!(read.base_branch, "main");
        assert_eq!(read.blockers.head_sha, f.head);
        assert_eq!(read.blockers.passed_required_checks, vec!["Check"]);
    }
    document["data"]["repository"]["pullRequest"]["state"] = json!("CLOSED");
    std::fs::write(&response, document.to_string()).unwrap();
    assert!(
        GhTaskPrForge::new(&orbit_common::Env::capture())
            .handoff_landing_pull_request(&f.repo, 17)
            .unwrap()
            .is_none()
    );
}

fn periodic_settlement_recovers_a_stopped_completion_during_rest_rate_limiting() {
    let (f, _, _) = escalated_completion_fixture();
    let recent = f._root.path().join("recent-merges.json");
    std::fs::write(
        f._root.path().join("bin/gh"),
        format!(
            "#!/bin/sh\ncase \"$1 $2 $3 $4\" in\n\
             'pr list --state merged') cat '{}' ;;\n\
             'pr list --state open') printf '[]' ;;\n\
             'pr view 17 --json') cat '{}' ;;\n\
             'api user --jq .login') printf 'gh: API rate limit exceeded (HTTP 403)\\n' >&2; exit 1 ;;\n\
             *) exit 99 ;;\nesac\n",
            recent.display(),
            f.answer.display(),
        ),
    )
    .unwrap();
    let mut pr: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    pr["state"] = json!("CLOSED");
    pr["author"] = json!({"login":"orbit-bot"});
    pr["body"] = json!(format!("Delivers {}.", f.task));
    std::fs::write(&f.answer, pr.to_string()).unwrap();
    std::fs::write(&recent, "[]").unwrap();
    assert!(sweep(&f).is_empty());
    assert!(settle(&f).is_err());
    assert_status(&f, TaskStatus::Blocked, "closed");

    pr["mergeCommit"] = json!({"oid": MERGE});
    let merged_at = "2026-11-20T02:41:33Z";
    pr["mergedAt"] = json!(merged_at);
    // Even with a merge SHA, a closed answer is not a merged one.
    std::fs::write(&recent, json!([&pr]).to_string()).unwrap();
    assert!(sweep(&f).is_empty());
    pr["state"] = json!("MERGED");
    for (field, wrong) in [
        ("baseRefName", json!("release")),
        ("headRefOid", json!(MERGE)),
        (
            "url",
            json!("https://github.com/elsewhere/repository/pull/17"),
        ),
        ("mergedAt", Value::Null),
    ] {
        let mut stale = pr.clone();
        stale[field] = wrong;
        std::fs::write(&recent, json!([stale]).to_string()).unwrap();
        assert!(sweep(&f).is_empty(), "{field}");
        assert_status(&f, TaskStatus::Blocked, field);
    }
    std::fs::write(&recent, json!([pr]).to_string()).unwrap();
    let settled = sweep(&f);
    assert_eq!(settled.len(), 1, "{settled:?}");
    assert_eq!(settled[0].task_id, f.task);
    assert_eq!(settled[0].pr_number, 17);
    assert_eq!(settled[0].merge_commit, MERGE);
    assert_status(&f, TaskStatus::Done, "merged");
    let entries = settled_entries(&f);
    let entry = entries.first().expect("settlement in task history");
    assert_eq!(entry.from_status, Some(TaskStatus::Blocked));
    assert_eq!(entry.to_status, Some(TaskStatus::Done));
    let note = entry.note.as_deref().unwrap();
    for detail in ["#17", MERGE, merged_at] {
        assert!(note.contains(detail), "{note}");
    }
}

fn stopped_review_publication() -> (Fixture, PathBuf) {
    stopped_review_publication_in(JobRunState::Success)
}

/// [`stopped_review_publication`] whose stopped native run ends in `state`.
fn stopped_review_publication_in(state: JobRunState) -> (Fixture, PathBuf) {
    let (mut f, checkout, _) = escalated_completion_fixture();
    f.source.state = state;
    super::published_owner::save_run(&f, &f.source);
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Review),
                ..Default::default()
            },
        )
        .unwrap();
    (f, checkout)
}

/// [`stopped_review_publication_in`] for a run that stopped while it waited on
/// its pull request's checks: the state a held or interrupted landing reads.
fn stopped_waiting_publication(state: JobRunState) -> (Fixture, PathBuf) {
    let (mut f, checkout) = stopped_review_publication_in(state);
    let mut run_state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    run_state.completion_deadlines.insert("17".into(), u64::MAX);
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &run_state)
        .unwrap();
    f.state = run_state;
    (f, checkout)
}

/// Commit `content` as `name` in `dir`, returning the new head.
fn commit_file(dir: &Path, name: &str, content: &str, message: &str) -> String {
    std::fs::write(dir.join(name), content).unwrap();
    git(dir, &["add", name]);
    git(dir, &["commit", "-qm", message]);
    git(dir, &["rev-parse", "HEAD"])
}

/// Publish the checkout's head on the delivery branch.
fn push_branch(f: &Fixture, checkout: &Path) {
    let refspec = format!("HEAD:{}", f.branch);
    git(checkout, &["push", "-q", "origin", &refspec]);
}

fn reset_to_origin_main(repo: &Path) {
    git(repo, &["checkout", "-q", "main"]);
    git(repo, &["reset", "-q", "--hard", "origin/main"]);
}

fn push_main(repo: &Path) {
    git(repo, &["push", "-q", "origin", "HEAD:main"]);
}

/// Squash `head` onto `origin/main`, as the forge does, returning the commit.
fn squash_onto_main(repo: &Path, head: &str) -> String {
    reset_to_origin_main(repo);
    git(repo, &["merge", "-q", "--squash", head]);
    git(repo, &["commit", "-qm", "Squash-merge the delivery"]);
    push_main(repo);
    git(repo, &["rev-parse", "HEAD"])
}

/// Make the fake forge's next merge squash `head` onto `origin/main` and
/// report that squash commit as the merge, as the forge does.
pub(super) fn squash_on_merge(f: &Fixture, forge: &Forge, head: &str) {
    let repo = f.repo.clone();
    let head = head.to_string();
    let forge = forge.clone();
    ON_MERGE.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
            git(&repo, &["fetch", "-q", "origin"]);
            let merge = squash_onto_main(&repo, &head);
            forge.state().merge_commit = merge;
        }));
    });
}

fn a_moved_stopped_publication_is_not_merged_and_asks_for_the_discard_in_time() {
    // ORB-25994: a stopped native run published head A. A pull request that
    // moved to B must not be merged: settlement would reject B afterwards.
    //
    // ORB-34192: pull request #13627's stop was `publication_identity_changed`
    // from 08:45Z, and nothing asked. The first owner pass after thirty
    // minutes raises one request on a human-crew holder, recommending the
    // discard; the delivery task itself holds none.
    let (mut f, _) = stopped_review_publication();
    f.add_human_crew();
    let forge = install_forge(&mut f);
    let moved = "b".repeat(40);
    forge.set_head(&moved);
    let holders = |f: &Fixture| {
        task::list_tasks(f.runtime.stored())
            .unwrap()
            .into_iter()
            .filter(|holder| {
                holder
                    .tags
                    .iter()
                    .any(|tag| tag == task::LANDING_STOP_DECISION_TAG)
            })
            .collect::<Vec<_>>()
    };
    for _ in 0..2 {
        assert!(
            task::land_completion_authorized_tasks(&f.runtime)
                .unwrap()
                .is_empty()
        );
        assert!(holders(&f).is_empty(), "a stop judged now has not stood");
    }

    assert_eq!(forge.merges(), 0, "the moved head is not merged");
    assert_status(&f, TaskStatus::Review, "moved head");
    let recorded = history(&f)
        .into_iter()
        .filter(|entry| entry.event == "landing_follow_up")
        .map(|entry| entry.note.unwrap())
        .collect::<Vec<_>>();
    assert_eq!(recorded.len(), 1, "recorded once: {recorded:?}");
    assert!(
        recorded[0].contains("publication_identity_changed") && recorded[0].contains(&moved),
        "{}",
        recorded[0]
    );

    let refusal = task::land_task_pull_request(&f.runtime, &f.task, None).unwrap_err();
    let reason = refusal.to_string();
    assert!(
        reason.contains(&f.head) && reason.contains(&moved),
        "{reason}"
    );
    assert_eq!(
        forge.merges(),
        0,
        "manual landing must stop before sending a merge"
    );

    // The same stop, as first recorded thirty-one minutes ago.
    let recorded = history(&f)
        .into_iter()
        .find(|entry| entry.event == task::LANDING_FOLLOW_UP_EVENT)
        .expect("the pass records the stop");
    let mut earlier = recorded.clone();
    earlier.at = chrono::Utc::now() - chrono::Duration::minutes(31);
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: vec![earlier],
                ..Default::default()
            },
        )
        .unwrap();
    task::land_completion_authorized_tasks(&f.runtime).unwrap();
    task::land_completion_authorized_tasks(&f.runtime).unwrap();

    let holders = holders(&f);
    assert_eq!(holders.len(), 1, "{holders:?}");
    let raised = task::get_task_decision_requests(&f.runtime, &holders[0].id).unwrap();
    assert_eq!(raised.len(), 1, "{raised:?}");
    assert_eq!(raised[0].state, DecisionRequestState::Open);
    assert_eq!(
        raised[0]
            .answers
            .iter()
            .map(|answer| answer.label.as_str())
            .collect::<Vec<_>>(),
        [
            "Discard the candidate and run the task again",
            "Finish it by hand",
            "Leave it"
        ],
        "the discard is recommended, and no repair is offered"
    );
    assert!(
        task::get_task_decision_requests(&f.runtime, &f.task)
            .unwrap()
            .iter()
            .all(|request| request.gate != orbit_types::task::DecisionGate::AgentRequest),
        "no request is raised on the delivery task"
    );
    assert_eq!(forge.merges(), 0, "nothing merged");

    forge.set_head(&f.head);
    let landed = task::land_completion_authorized_tasks(&f.runtime).unwrap();
    assert_eq!(landed.len(), 1, "{landed:?}");
    assert_eq!(forge.merges(), 1);
    assert_status(&f, TaskStatus::Done, "restored head");
}

/// The stopped publication of `f`, merged at `head` as a squash commit on
/// `origin/main`, with the forge reporting it merged at that head.
fn squash_merged_at(f: &mut Fixture, checkout: &Path, head: &str) -> (Forge, String) {
    push_branch(f, checkout);
    git(&f.repo, &["fetch", "-q", "origin"]);
    let merge = squash_onto_main(&f.repo, head);
    let forge = install_forge(f);
    forge.set_head(head);
    forge.merge();
    forge.state().merged.as_mut().unwrap().merge_commit = merge.clone();
    (forge, merge)
}

/// Bring the published branch in `checkout` up to a newly advanced
/// `origin/main` with a merge commit, as the forge's branch update does.
fn refresh_from_advanced_base(f: &Fixture, checkout: &Path) -> String {
    reset_to_origin_main(&f.repo);
    commit_file(
        &f.repo,
        "advanced-base.txt",
        "advanced base\n",
        "Advance the base",
    );
    push_main(&f.repo);
    git(checkout, &["fetch", "-q", "origin", "main"]);
    git(
        checkout,
        &["merge", "-q", "--no-ff", "--no-edit", "origin/main"],
    );
    git(checkout, &["rev-parse", "HEAD"])
}

/// A review-less run's `landing_push` is `when:`-skipped: checkpointed as a
/// success with a null output and listed in `skipped_steps`.
fn skip_landing_push(f: &mut Fixture) {
    let path = f
        ._root
        .path()
        .join("global/resources/jobs/task_pr_pipeline.yaml");
    let yaml = std::fs::read_to_string(&path).unwrap();
    let step =
        "    - id: landing_push\n      target: 'activity:git_push'\n      when: '{{ false }}'\n";
    std::fs::write(&path, yaml + step).unwrap();
    let run_id = &f.source.run_id;
    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), run_id)
        .unwrap()
        .unwrap();
    state.record_step(8, JobRunState::Success, Some(Value::Null), None);
    state.record_step_skipped(8, true);
    state.pipeline["landing_push"] = Value::Null;
    orbit_core::app::run::write_run_state(f.runtime.stored(), run_id, &state).unwrap();
    f.state = state;
}

/// A stopped completion's merged head settles exactly on proven history: the
/// published head, or target-branch commits on top of it (ORB-26871: a held
/// delivery's PR was brought up to its base, squash-merged, and refused as
/// unmerged). Any other later commit inherits none of the stopped run's
/// evidence, and a refreshed head that cannot be fetched is refused too.
fn a_stopped_completion_settles_only_on_a_provable_merged_head() {
    for case in [
        "base refresh",
        // It published nothing, so settlement must not demand a reviewer
        // correction for it.
        "when-skipped landing_push",
        "beyond its base",
        "beyond its review",
        "unavailable origin",
    ] {
        let (mut f, checkout, _) = escalated_completion_fixture();
        let mut head = f.head.clone();
        match case {
            "when-skipped landing_push" => skip_landing_push(&mut f),
            "beyond its review" => {
                head = commit_file(&checkout, "review-fix.txt", "fix\n", "Reviewer fix");
                record_review_certificate(&f, &f.repo, &head, |_, _| {});
            }
            _ => {
                head = refresh_from_advanced_base(&f, &checkout);
                assert_ne!(head, f.head);
            }
        }
        if matches!(case, "beyond its base" | "beyond its review") {
            head = commit_file(&checkout, "hand-fix.txt", "unreviewed\n", "Hand-pushed fix");
        }
        let (_, merge) = squash_merged_at(&mut f, &checkout, &head);

        if matches!(case, "base refresh" | "when-skipped landing_push") {
            let settled = settle(&f).unwrap_or_else(|error| panic!("{case}: {error}"));
            assert_eq!(settled.pr_number, 17, "{case}");
            assert_eq!(settled.merge_commit, merge, "{case}");
            assert_status(&f, TaskStatus::Done, case);
            if case == "base refresh" {
                let note = settled_entries(&f)
                    .into_iter()
                    .find_map(|entry| entry.note)
                    .expect("settlement in task history");
                assert!(
                    note.contains(&f.head) && note.contains(&head) && note.contains(&merge),
                    "the note names the published head and the delivered merged head: {note}"
                );
            }
            continue;
        }

        if case == "unavailable origin" {
            let missing_origin = f.repo.join("missing-origin");
            let url = missing_origin.to_str().unwrap();
            git(&f.repo, &["remote", "set-url", "origin", url]);
        }
        let before = snapshot(&f);
        let error = settle(&f)
            .expect_err("an unverified merged head is refused")
            .to_string();
        let needles = if case == "unavailable origin" {
            ["fetch", "origin/main"]
        } else {
            ["refreshed head could not be verified"; 2]
        };
        for needle in needles {
            assert!(error.contains(needle), "{case}: {error}");
        }
        assert_eq!(snapshot(&f), before, "{case}");
        if case != "unavailable origin" {
            assert!(
                sweep(&f).is_empty(),
                "{case}: the owner pass refuses it too"
            );
        }
        assert_status(&f, TaskStatus::Blocked, case);
    }
}

/// A stopped publication in `review` whose merged pull request cannot be
/// verified (a hand-pushed repair commit, or another target branch): the sweep
/// refuses and records the refusal once per (reason, head). The repair commit
/// also raises one attention item whose next step reviews the merged head.
fn a_refused_merged_publication_records_it_once_and_raises_clearable_attention() {
    use orbit_core::app::attention;
    use orbit_core::composition::core_for_command;

    let query_attention = |runtime: &orbit_core::runtime::Run, task_id: &str| -> Value {
        let map: serde_json::Map<String, Value> = serde_json::from_value(json!({
            "kind": "merge_settlement_refused",
            "task": task_id,
        }))
        .unwrap();
        let attention::Outcome::Envelope(response) = attention::exec(
            &core_for_command(runtime.clone()),
            attention::Command::Query(attention::Input::new(map)),
        )
        .unwrap() else {
            panic!("expected attention envelope");
        };
        assert_eq!(response["degraded"], json!([]), "{response}");
        response
    };

    for case in ["hand repair", "retargeted"] {
        let (mut f, checkout) = stopped_review_publication();
        let head = if case == "hand repair" {
            refresh_from_advanced_base(&f, &checkout);
            commit_file(
                &checkout,
                "captain-fix.txt",
                "hand repair\n",
                "Captain repair commit",
            )
        } else {
            f.head.clone()
        };
        let (forge, _) = squash_merged_at(&mut f, &checkout, &head);
        if case == "retargeted" {
            forge.state().merged.as_mut().unwrap().base_branch = "wrong-target".into();
        }

        // Repeating the sweep with the same reason and head adds no entry.
        for _ in 0..2 {
            assert!(sweep(&f).is_empty(), "{case}");
            assert_eq!(refusals(&f).len(), 1, "{case}: {:?}", refusals(&f));
        }
        assert_status(&f, TaskStatus::Review, case);
        let recorded = refusals(&f).remove(0);
        assert_eq!(recorded.pull_request, 17, "{case}");
        assert_eq!(recorded.head_sha, head, "{case}");
        if case == "retargeted" {
            let reason = &recorded.reason;
            assert!(reason.contains("wrong-target") && reason.contains("main"));
            continue;
        }
        assert_eq!(
            recorded.code,
            MergeSettlementRefusalCode::UnverifiedMergedHead
        );
        assert!(
            recorded
                .reason
                .contains("pull request #17 merged, but its refreshed head could not be verified"),
            "{recorded:?}"
        );

        let envelope = query_attention(&f.runtime, &f.task);
        let items = envelope["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "{envelope}");
        let item = &items[0];
        assert_eq!(item["kind"], "merge_settlement_refused");
        assert_eq!(item["refs"]["task_id"], f.task);
        assert_eq!(item["refs"]["pr_number"], "17");
        assert_eq!(item["detail"]["code"], "unverified_merged_head");
        assert_eq!(item["detail"]["head_sha"], head);
        assert!(
            item["reason"]
                .as_str()
                .unwrap()
                .contains("refreshed head could not be verified"),
            "{item}"
        );
        assert_eq!(
            item["next"]["command"],
            "gh pr view 17 --json url,state,headRefOid,mergeStateStatus,statusCheckRollup"
        );
        assert!(
            item["next"]["summary"]
                .as_str()
                .unwrap()
                .contains("Review merged PR #17"),
            "{item}"
        );
        assert!(
            item["next"]["also"].as_array().unwrap().iter().any(|alt| {
                alt["command"]
                    .as_str()
                    .unwrap_or_default()
                    .contains(&format!("task update {} --approve", f.task))
            }),
            "{item}"
        );

        // Leaving review clears the attention item.
        task::approve_task(&f.runtime, &f.task, None, None).unwrap();
        assert_status(&f, TaskStatus::Done, case);
        let after_approve = query_attention(&f.runtime, &f.task);
        assert!(
            after_approve["items"].as_array().unwrap().is_empty(),
            "{after_approve}"
        );
    }
}

fn resolve_conflict(f: &Fixture, checkout: &Path) -> String {
    // Both branches change the same published file so the base merge really
    // requires an operator resolution.
    reset_to_origin_main(&f.repo);
    commit_file(&f.repo, "source.txt", "base side\n", "Conflicting base");
    push_main(&f.repo);
    git(checkout, &["fetch", "-q", "origin", "main"]);
    let conflict = crate::git_test_support::command()
        .current_dir(checkout)
        .args(["merge", "--no-edit", "origin/main"])
        .output()
        .unwrap();
    assert!(!conflict.status.success(), "merge must conflict");
    commit_file(
        checkout,
        "source.txt",
        "manual resolution\n",
        "Resolve base conflict",
    )
}

/// A stopped completion with a replacement can discharge a check-owed shortfall.
fn replacement_settlement_reads_owed_checks() {
    const TEST: &str = "orbit-core::runtime boundary::first";
    for (case, kind, status, state) in [
        (
            "auto-fix",
            "required_checks",
            TaskStatus::Review,
            JobRunState::Success,
        ),
        (
            "review",
            "required_checks",
            TaskStatus::Blocked,
            JobRunState::Failed,
        ),
        (
            "auto-fix",
            "bubblewrap_tests",
            TaskStatus::Review,
            JobRunState::Timeout,
        ),
        (
            "review",
            "bubblewrap_tests",
            TaskStatus::Review,
            JobRunState::Success,
        ),
    ] {
        let (mut f, checkout) = stopped_review_publication_in(state);
        let head = resolve_conflict(&f, &checkout);
        if case == "auto-fix" {
            published_owner::record_auto_fix_push(&f, "system", &f.head, &head, &f.source.run_id);
        } else {
            record_review_certificate(&f, &f.repo, &head, |_, _| {});
        }
        let mut criterion =
            json!({"criterion": 1, "status": "partial", "reason": "checks", "owed_to": kind});
        if kind == "bubblewrap_tests" {
            criterion["bubblewrap_tests"] = json!([TEST]);
        }
        let report = json!({"run_id": f.source.run_id, "criteria": [criterion]});
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    status: Some(status),
                    append_history: vec![
                        TaskHistoryEntry::new(
                            Utc::now(),
                            "system",
                            orbit_types::workflow::UNMET_CRITERIA_REPORTED_EVENT,
                        )
                        .with_note(Some(report.to_string())),
                    ],
                    ..Default::default()
                },
            )
            .unwrap();
        let (forge, _) = squash_merged_at(&mut f, &checkout, &head);
        forge.state().coverage = Some((head.clone(), TEST.into()));
        settle(&f).unwrap_or_else(|error| panic!("{case} {kind} {status:?}: {error}"));
        assert_status(&f, TaskStatus::Done, case);
        let met: Vec<_> = history(&f)
            .into_iter()
            .filter(|entry| {
                entry.event == orbit_types::workflow::UNMET_CRITERIA_MET_BY_PIPELINE_EVENT
            })
            .collect();
        assert_eq!(met.len(), 1, "{case} {kind}");
        let note: Value = serde_json::from_str(met[0].note.as_deref().unwrap()).unwrap();
        assert_eq!(note["criteria"][0]["owed_to"], kind);
    }
}

/// A reviewed replacement the owner checkout has never held: it was committed
/// elsewhere, and the forge serves it only from the pull request's retained ref.
/// The explicit settle fetches it before it judges the check-owed criterion.
fn replacement_settlement_fetches_the_reviewed_head() {
    for case in [
        "passing",
        "failed checks",
        "missing checks",
        "unserved head",
        "unauthenticated review",
        "exact head",
    ] {
        let (mut f, _) = stopped_review_publication();
        let origin = git(&f.repo, &["ls-remote", "--get-url", "origin"]);
        let reviewer = f._root.path().join("reviewer");
        let clone = reviewer.to_str().unwrap();
        git(
            &f.repo,
            &["clone", "-q", "--branch", &f.branch, &origin, clone],
        );
        git(&reviewer, &["config", "user.name", "Reviewer"]);
        git(&reviewer, &["config", "user.email", "reviewer@example.com"]);
        git(&reviewer, &["config", "maintenance.auto", "false"]);
        let reviewed = if case == "exact head" {
            commit_file(&reviewer, "unmerged.txt", "unmerged\n", "Reviewed later")
        } else {
            resolve_conflict(&f, &reviewer)
        };
        if case != "unserved head" {
            git(
                &reviewer,
                &["push", "-q", "origin", "HEAD:refs/pull/17/head"],
            );
        }
        record_review_certificate(&f, &reviewer, &reviewed, |_, ledger| {
            if case == "unauthenticated review" {
                ledger.attempts[0].run_id = "other-run".into();
            }
        });
        let report = json!({"run_id": f.source.run_id, "criteria": [
            {"criterion": 1, "status": "partial", "reason": "checks",
                "owed_to": "required_checks"},
        ]});
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    append_history: vec![
                        TaskHistoryEntry::new(
                            Utc::now(),
                            "system",
                            orbit_types::workflow::UNMET_CRITERIA_REPORTED_EVENT,
                        )
                        .with_note(Some(report.to_string())),
                    ],
                    ..Default::default()
                },
            )
            .unwrap();
        let (merged_head, merge) = if case == "exact head" {
            (f.head.clone(), squash_onto_main(&f.repo, &f.head))
        } else {
            let merge = squash_onto_main(&reviewer, &reviewed);
            (reviewed.clone(), merge)
        };
        git(&f.repo, &["fetch", "-q", "origin"]);
        let held = crate::git_test_support::command()
            .current_dir(&f.repo)
            .args(["cat-file", "-e", &format!("{reviewed}^{{commit}}")])
            .output()
            .unwrap();
        assert!(
            !held.status.success(),
            "{case}: the owner must lack the reviewed head before the settle"
        );
        let forge = install_forge(&mut f);
        forge.set_head(&merged_head);
        forge.merge();
        forge.state().merged.as_mut().unwrap().merge_commit = merge;
        match case {
            "failed checks" => {
                let mut state = forge.state();
                let checks = state.merged_checks.as_mut().unwrap();
                checks.failed_required_checks = std::mem::take(&mut checks.passed_required_checks);
            }
            "missing checks" => forge.state().merged_checks = None,
            _ => {}
        }

        let outcome = settle(&f);
        let met: Vec<_> = history(&f)
            .into_iter()
            .filter(|entry| {
                entry.event == orbit_types::workflow::UNMET_CRITERIA_MET_BY_PIPELINE_EVENT
            })
            .collect();
        if matches!(case, "unserved head" | "unauthenticated review") {
            let error = outcome.expect_err(case).to_string();
            assert!(error.contains("could not be verified"), "{case}: {error}");
            assert_status(&f, TaskStatus::Review, case);
            assert!(met.is_empty(), "{case}");
            continue;
        }
        outcome.unwrap_or_else(|error| panic!("{case}: {error}"));
        assert_status(&f, TaskStatus::Done, case);
        let proved = matches!(case, "passing" | "exact head");
        assert_eq!(met.len(), usize::from(proved), "{case}");
        assert_eq!(
            history(&f)
                .iter()
                .filter(|entry| entry.event == "merged_delivery_follow_up")
                .count(),
            usize::from(!proved),
            "{case}"
        );
    }
}

fn replacement_settlement_records_the_remaining_work() {
    for case in ["ordinary", "post deploy", "exact head"] {
        let (mut f, checkout) = stopped_review_publication();
        let head = if case == "exact head" {
            f.head.clone()
        } else {
            let head = resolve_conflict(&f, &checkout);
            published_owner::record_auto_fix_push(&f, "system", &f.head, &head, &f.source.run_id);
            head
        };
        let mut criteria = vec![
            json!({"criterion": 1, "status": "partial", "reason": "checks",
                "owed_to": "required_checks"}),
        ];
        if case == "ordinary" {
            criteria.push(json!({"criterion": 2, "status": "partial", "reason": "work remains"}));
        }
        let mut entries = vec![
            TaskHistoryEntry::new(
                Utc::now(),
                "system",
                orbit_types::workflow::UNMET_CRITERIA_REPORTED_EVENT,
            )
            .with_note(Some(
                json!({"run_id": f.source.run_id, "criteria": criteria}).to_string(),
            )),
        ];
        if case == "post deploy" {
            let owed = json!({"run_id": f.source.run_id, "criteria": [
                {"criterion": 2, "host": "deployment", "command": "measure", "target": "pass"}
            ]});
            entries.push(
                TaskHistoryEntry::new(
                    Utc::now(),
                    "system",
                    orbit_types::workflow::POST_DEPLOY_OWED_EVENT,
                )
                .with_note(Some(owed.to_string())),
            );
        }
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    append_history: entries,
                    ..Default::default()
                },
            )
            .unwrap();
        squash_merged_at(&mut f, &checkout, &head);
        settle(&f).unwrap();
        assert_status(&f, TaskStatus::Done, case);
        assert_eq!(
            history(&f)
                .iter()
                .filter(|entry| entry.event == "merged_delivery_follow_up")
                .count(),
            usize::from(case != "exact head"),
            "{case}"
        );
    }
}

/// A hand-resolved conflict replaces the published head. It settles on a
/// recorded auto-fix push or an accepted review, once the required checks
/// pass; a misbound or superseded review settles nothing.
fn a_resolved_conflict_settles_only_on_a_verified_successor_or_bound_review() {
    for case in [
        "auto-fix push",
        "accepted review",
        "refreshed review",
        "run",
        "repository",
        "base",
        "incomplete",
        "superseded",
    ] {
        let (mut f, checkout) = stopped_review_publication();
        let mut head = resolve_conflict(&f, &checkout);
        if case == "auto-fix push" {
            let run_id = &f.source.run_id;
            published_owner::record_auto_fix_push(&f, "system", &f.head, &head, run_id);
        } else {
            record_review_certificate(&f, &f.repo, &head, |cert, ledger| match case {
                "run" => ledger.attempts[0].run_id = "other-run".into(),
                "repository" => cert.repository = "other/repository".into(),
                "base" => cert.base.commit.clone_from(&f.head),
                "incomplete" => cert.validation_complete = false,
                "superseded" => {
                    let mut newer = ledger.attempts[0].clone();
                    newer.index += 1;
                    newer.attempt_id.push_str("-new");
                    ledger.attempts.push(newer);
                }
                _ => {}
            });
        }
        if case == "refreshed review" {
            head = refresh_from_advanced_base(&f, &checkout);
        }
        squash_merged_at(&mut f, &checkout, &head);
        match case {
            "auto-fix push" => {
                assert_eq!(sweep(&f).len(), 1);
                assert!(sweep(&f).is_empty());
                assert!(settle(&f).is_err());
                let notes = settled_entries(&f);
                assert_eq!(notes.len(), 1);
                let note = notes[0].note.as_deref().unwrap();
                assert!(
                    note.contains(&f.head)
                        && note.contains(&head)
                        && note.contains(&f.source.run_id),
                    "{note}"
                );
            }
            "accepted review" | "refreshed review" => {
                settle(&f).expect("accepted review covers the merged head");
                assert_status(&f, TaskStatus::Done, case);
            }
            _ => {
                let reason = settle(&f).unwrap_err().to_string();
                assert!(
                    reason.contains(&head) && reason.contains(&f.head),
                    "{case}: {reason}"
                );
                assert_status(&f, TaskStatus::Review, case);
            }
        }
    }
}

fn hand_resolved_local_merge_has_an_explicit_operator_close() {
    use orbit_core::app::task::TaskUpdateParams;
    use orbit_types::tool::{McpCapability, ToolSessionContext};
    use std::collections::BTreeSet;

    let (mut f, checkout, _) = escalated_completion_fixture();
    // The failed completion recorded intent to rebase, but never authenticated a push.
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: vec![
                    orbit_types::task::TaskHistoryEntry::new(
                        Utc::now(),
                        "system",
                        orbit_types::workflow::PR_COMPLETION_MUTATION_STARTED_EVENT,
                    )
                    .with_note(Some(
                        json!({"operation":"rebase","run_id":f.source.run_id,
                "pr_number":"17","head_sha":f.head})
                        .to_string(),
                    )),
                ],
                ..Default::default()
            },
        )
        .unwrap();
    let head = resolve_conflict(&f, &checkout);
    let (_, merge) = squash_merged_at(&mut f, &checkout, &head);
    published_owner::record_auto_fix_push(&f, "operator", &f.head, &head, &f.source.run_id);
    published_owner::record_auto_fix_push(&f, "system", &f.head, &head, "other-run");
    let reason = settle(&f).unwrap_err().to_string();
    for detail in [&f.head, &head, "required checks", "settle-merged"] {
        assert!(reason.contains(detail), "{reason}");
    }
    for _ in 0..2 {
        assert!(sweep(&f).is_empty());
    }
    let refusals = refusals(&f);
    assert_eq!(refusals.len(), 1);
    assert_eq!(
        refusals[0].code,
        MergeSettlementRefusalCode::UnverifiedMergedHead
    );
    assert_eq!(refusals[0].head_sha, head);
    assert!(refusals[0].reason.contains(&f.head));

    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["state"] = json!("MERGED");
    answer["headRefOid"] = json!(head);
    answer["mergeCommit"] = json!({"oid": merge});
    std::fs::write(&f.answer, answer.to_string()).unwrap();
    let evidence = format!(
        "Operator reviewed and validated merged head {head}, merge {merge}, PR 17, published head {}.",
        f.head
    );
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            status: Some(TaskStatus::InProgress),
            plan: Some("Verify the merged delivery.".into()),
            execution_summary: Some(evidence),
            ..Default::default()
        },
        "operator".into(),
    )
    .unwrap();
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            status: Some(TaskStatus::Review),
            ..Default::default()
        },
        "operator".into(),
    )
    .unwrap();
    let operator = ToolSessionContext {
        effective_capabilities: BTreeSet::from([McpCapability::Operator]),
        ..Default::default()
    };
    let snapshot = task::desktop_task_snapshot(&f.runtime, &f.task, &operator).unwrap();
    assert_eq!(snapshot.reviewed_head.as_deref(), Some(head.as_str()));
    assert!(!snapshot.actions.complete.enabled);
    let reason = format!("{:?}", snapshot.actions.complete);
    assert!(
        reason.contains("explicit task completion transition"),
        "{reason}"
    );
    let inspection = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.task.reconcile_review",
        json!({"action":"inspect", "id":f.task}),
    )
    .unwrap();
    assert_eq!(inspection["eligible"], false);
    assert!(
        inspection["refusal"]
            .as_str()
            .unwrap()
            .contains("not executed on another machine")
    );
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
        "operator".into(),
    )
    .unwrap();
    assert_status(&f, TaskStatus::Done, "operator close");
}

/// `objects` is a repository that holds `reviewed_head`; the owner's may not.
pub(super) fn record_review_certificate(
    fx: &Fixture,
    objects: &Path,
    reviewed_head: &str,
    change: impl FnOnce(&mut ReviewCertificate, &mut orbit_types::workflow::ReviewLedger),
) {
    let task_id = fx.task.as_str();
    let base_commit = &fx.base;
    let task = task::get_task(fx.runtime.stored(), task_id).unwrap();
    let digest = orbit_automation::review::combined_task_meaning_digest(&[(
        task_id.to_string(),
        orbit_automation::review::task_meaning_digest(&task).unwrap(),
    )])
    .unwrap();
    let base_tree = git(&fx.repo, &["rev-parse", &format!("{base_commit}^{{tree}}")]);
    let head_tree = git(
        objects,
        &["rev-parse", &format!("{reviewed_head}^{{tree}}")],
    );
    use orbit_types::workflow::{ReviewAttempt, ReviewAttemptState, ReviewLedger};
    let ws = fx.runtime.base().workspace_id().unwrap();
    let mut cert = ReviewCertificate {
        schema_version: REVIEW_CONTRACT_VERSION,
        attempt_id: format!("rev-attempt-{task_id}-{reviewed_head}"),
        lineage_key: format!("{ws}/{task_id}/main/{}", fx.source.run_id),
        task_ids: vec![task_id.to_string()],
        task_meaning_digest: digest,
        repository: "owner/repository".into(),
        base: SourceRevision {
            commit: base_commit.to_string(),
            tree: base_tree,
        },
        reviewed_candidate: SourceRevision {
            commit: reviewed_head.to_string(),
            tree: head_tree.clone(),
        },
        final_candidate: SourceRevision {
            commit: reviewed_head.to_string(),
            tree: head_tree,
        },
        implementation_commits: Vec::new(),
        repair_commits: Vec::new(),
        verdict: ReviewVerdict::Accept,
        assurance: None,
        findings: Vec::new(),
        validation: Vec::new(),
        required_validation_commands: None,
        baseline_commands: Vec::new(),
        validation_complete: true,
        retained_obligations: Vec::new(),
        retired_validation: Vec::new(),
        validation_scope: Vec::new(),
        reviewer: ReviewerIdentity {
            crew: "sol".to_string(),
            provider: "codex".to_string(),
            model: "test".to_string(),
            reasoning_effort: None,
            implementer_model: None,
            same_model_as_implementer: false,
        },
        consumed: ReviewConsumption { seconds: 1 },
        budget: ReviewBudget { minutes: 10 },
        escalation: None,
        selectors_widened: Vec::new(),
        evidence_carried: None,
        baseline_red: Vec::new(),
        host_overrides: Vec::new(),
        known_red: Vec::new(),
        host_evidence: Vec::new(),
        owed_evidence: Vec::new(),
        owner_owed_evidence: Vec::new(),
        host_validation: Vec::new(),
        resumed_hold_attempt: None,
        issued_at: Utc::now(),
    };
    let mut ledger = ReviewLedger::new(
        &cert.lineage_key,
        cert.task_ids.clone(),
        cert.budget,
        Utc::now(),
    );
    ledger.attempts.push(ReviewAttempt {
        attempt_id: cert.attempt_id.clone(),
        index: 1,
        run_id: fx.source.run_id.clone(),
        task_meaning_digest: cert.task_meaning_digest.clone(),
        candidate: cert.reviewed_candidate.clone(),
        started_at: Utc::now(),
        state: ReviewAttemptState::Settled {
            verdict: cert.verdict,
        },
        elapsed_seconds: Some(1),
        released_at: None,
        reviewer_seconds: 1,
        reviewer_running: None,
    });
    change(&mut cert, &mut ledger);
    fx.runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            tx.review().put_ledger(&ws, None, &mut ledger, Utc::now())?;
            orbit_core::test_support::review_ledger::record_certificate(tx, &ws, &cert)
        })
        .unwrap();
    let artifact =
        TaskArtifact::from_text(REVIEW_GATE_ARTIFACT, serde_json::to_string(&cert).unwrap());
    fx.runtime
        .stored()
        .stores()
        .task_artifacts()
        .upsert_task_artifacts(
            task_id,
            TaskArtifactUpdateParams {
                actor: "system".into(),
                writer: Some(ArtifactWriter::System),
                upsert_artifacts: vec![artifact],
                ..Default::default()
            },
        )
        .unwrap();
}

/// A green handoff whose receipt head is a clean merge of an advanced base,
/// the case that used to fetch while the task write lock was held.
fn refreshed_green_landing() -> (Fixture, Forge, DecisionRequest) {
    let (mut f, _) = escalated_handoff_fixture(Some(false), None);
    let checkout = f._root.path().join("refresh-checkout");
    git(
        &f.repo,
        &[
            "worktree",
            "add",
            "--detach",
            checkout.to_str().unwrap(),
            &f.head,
        ],
    );
    let reviewed = f.head.clone();
    let refreshed = refresh_from_advanced_base(&f, &checkout);
    assert_ne!(
        refreshed, reviewed,
        "the receipt head must differ from the reviewed commit"
    );
    push_branch(&f, &checkout);
    git(
        &f.repo,
        &["worktree", "remove", "--force", checkout.to_str().unwrap()],
    );
    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    // The handoff proof publishes the refreshed commit. The review certificate
    // stays on the reviewed commit, so landing takes the refreshed-head check.
    // Step output and the pipeline entry must stay the same record.
    rewrite_checkpoint(&mut state, "review_gate_settle", |output| {
        output["reviewed_head_sha"] = json!(&refreshed);
    });
    rewrite_checkpoint(&mut state, "review_validate", |output| {
        output["tested_head"] = json!(&refreshed);
    });
    let output = &mut state.failure_activity_checkpoint.as_mut().unwrap().output;
    output["head_sha"] = json!(&refreshed);
    output["push"]["local_sha"] = json!(&refreshed);
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
    f.state = state;
    f.head = refreshed;
    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["headRefOid"] = json!(&f.head);
    std::fs::write(&f.answer, answer.to_string()).unwrap();
    let forge = install_forge(&mut f);
    as_owner(&mut f);
    let request = raise_block_triage(&f);
    (f, forge, request)
}

/// Keep a checkpoint's step output and pipeline entry the same record.
fn rewrite_checkpoint(
    state: &mut orbit_types::workflow::PipelineState,
    step_id: &str,
    edit: impl FnOnce(&mut Value),
) {
    let index = state
        .step_outputs
        .iter()
        .find(|(_, output)| state.pipeline.get(step_id) == Some(*output))
        .map(|(index, _)| *index);
    edit(
        state
            .pipeline
            .get_mut(step_id)
            .unwrap_or_else(|| panic!("{step_id} missing")),
    );
    if let Some(index) = index {
        state
            .step_outputs
            .insert(index, state.pipeline[step_id].clone());
    }
}

/// Log remote git verbs, and whether the landing-admission lock probe's
/// marker file existed when the verb ran.
pub(super) fn install_fetch_log(f: &Fixture, marker: &Path, log: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let bin = f._root.path().join("bin");
    let real_git = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|dir| *dir != bin)
        .map(|dir| dir.join("git"))
        .find(|candidate| candidate.is_file())
        .expect("git on PATH");
    let script = format!(
        "#!/bin/sh\nlocked=unlocked\n[ -f '{marker}' ] && locked=locked\nfor arg in \"$@\"; do\n  case \"$arg\" in\n    --get-url) break ;;\n    ls-remote|fetch|push|pull|clone)\n      printf '%s %s\\n' \"$locked\" \"$*\" >> '{log}'\n      break ;;\n  esac\ndone\nexec '{git}' \"$@\"\n",
        marker = marker.display(),
        log = log.display(),
        git = real_git.display(),
    );
    let path = bin.join("git");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(log, "").unwrap();
}

pub(super) fn fetch_lines(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// Log the landing's remote git verbs against its lock probe's marker.
fn probed_fetch_log(f: &Fixture) -> (PathBuf, PathBuf) {
    let marker = f._root.path().join("landing-lock");
    let log = f._root.path().join("fetch-log");
    install_fetch_log(f, &marker, &log);
    (marker, log)
}

#[track_caller]
fn assert_fetched_only_outside_the_lock(log: &Path, case: &str) {
    let calls = fetch_lines(log);
    assert!(
        calls
            .iter()
            .any(|line| line.starts_with("unlocked ") && line.contains("fetch")),
        "{case}: the refreshed-head check still fetches outside the lock: {calls:?}"
    );
    assert!(
        calls.iter().all(|line| !line.starts_with("locked ")),
        "{case}: no remote git while the task write lock is held: {calls:?}"
    );
}

fn refreshed_handoff_head_lands_once_and_a_changed_head_is_refused() {
    // Each fixture holds the process environment, so the cases cannot overlap.
    {
        let (f, forge, request) = refreshed_green_landing();
        assert!(
            offers(&f, &request, "land"),
            "the existing review check accepts this refreshed head"
        );
        let (marker, log) = probed_fetch_log(&f);
        let answered = orbit_core::test_support::with_handoff_landing_lock_probe(marker, || {
            land(&f, &request)
        })
        .expect("an accepted refreshed head lands");
        assert_eq!(answered.state, DecisionRequestState::Answered);
        assert_eq!(
            answered.resolution.as_ref().map(|resolution| {
                (
                    resolution.answer_id.as_str(),
                    resolution.answered_by.as_str(),
                )
            }),
            Some(("land", "human:owner"))
        );
        assert_eq!(forge.merges(), 1, "the handoff lands once");
        assert_status(&f, TaskStatus::Done, "accepted");
        assert_eq!(settled_entries(&f).len(), 1);
        assert_fetched_only_outside_the_lock(&log, "accepted");
    }

    let (f, forge, request) = refreshed_green_landing();
    assert!(offers(&f, &request, "land"));
    let before = snapshot(&f);
    let (marker, log) = probed_fetch_log(&f);
    let runtime = f.runtime.clone();
    let run_id = f.source.run_id.clone();
    let error = orbit_core::test_support::with_handoff_landing_lock_probe(marker, || {
        orbit_core::test_support::with_decision_answer_checkpoint(
            move || {
                let mut state = orbit_core::app::run::read_run_state(runtime.stored(), &run_id)
                    .unwrap()
                    .unwrap();
                state.failure_activity_checkpoint.as_mut().unwrap().output["head_sha"] =
                    json!("f".repeat(40));
                orbit_core::app::run::write_run_state(runtime.stored(), &run_id, &state).unwrap();
            },
            || land(&f, &request),
        )
    })
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("pre-landing review") && error.contains("nothing was applied"),
        "{error}"
    );
    assert_eq!(forge.merges(), 0);
    assert_eq!(snapshot(&f), before);
    let stored = decision(&f, &request);
    assert_eq!(stored.state, DecisionRequestState::Open);
    assert!(stored.resolution.is_none());
    assert_fetched_only_outside_the_lock(&log, "changed head");
}

fn an_interrupted_publication_refreshed_clean_lands_through_land() {
    // ORB-38728: a held or interrupted native publication whose pull request
    // was cleanly refreshed onto its base, with its required checks green,
    // lands through `orbit.workflow` land at the refreshed head. A head that is
    // not a verified clean refresh is refused before any merge request.
    for state in [JobRunState::Interrupted, JobRunState::Held] {
        let (mut f, checkout) = stopped_waiting_publication(state);
        // The settled review covers the published head; the refresh keeps it.
        record_review_certificate(&f, &f.repo, &f.head, |_, _| {});
        let refreshed = refresh_from_advanced_base(&f, &checkout);
        assert_ne!(refreshed, f.head);
        push_branch(&f, &checkout);
        let forge = install_forge(&mut f);
        forge.set_head(&refreshed);
        squash_on_merge(&f, &forge, &refreshed);
        let landed = task::land_task_pull_request(&f.runtime, &f.task, None)
            .unwrap_or_else(|error| panic!("{state:?}: a verified clean refresh lands: {error}"));
        let squash = forge.state().merge_commit.clone();
        assert_eq!(landed.pull_request, 17, "{state:?}");
        assert_eq!(landed.merge_commit, squash, "{state:?}");
        assert_eq!(landed.status, TaskStatus::Done, "{state:?}: {landed:?}");
        assert_eq!(forge.merges(), 1, "{state:?}: merged once");
        assert_status(&f, TaskStatus::Done, &format!("{state:?}"));
    }

    let (mut f, checkout) = stopped_waiting_publication(JobRunState::Interrupted);
    record_review_certificate(&f, &f.repo, &f.head, |_, _| {});
    refresh_from_advanced_base(&f, &checkout);
    let edited = commit_file(
        &checkout,
        "unverified.txt",
        "unverified\n",
        "Edit after the refresh",
    );
    push_branch(&f, &checkout);
    let base_runtime = f.runtime.clone();
    for moved in [edited, "b".repeat(40)] {
        let forge = Forge::for_fixture(&f);
        forge.set_head(&moved);
        f.runtime =
            orbit_core::runtime::with_task_pr_forge(base_runtime.clone(), Arc::new(forge.clone()));
        let refusal = task::land_task_pull_request(&f.runtime, &f.task, None)
            .unwrap_err()
            .to_string();
        assert!(
            refusal.contains("task_landing_refused") && refusal.contains(&moved),
            "{refusal}"
        );
        assert_eq!(forge.merges(), 0, "an unverified head is not merged");
    }
    assert_status(&f, TaskStatus::Review, "unverified head");
}

fn exact_and_replacement_heads_settle_once_with_bound_evidence() {
    let report_required_checks = |f: &Fixture| {
        let report = json!({"run_id": f.source.run_id, "criteria": [
            {"criterion": 1, "status": "partial", "reason": "checks",
                "owed_to": "required_checks"},
        ]});
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    append_history: vec![
                        TaskHistoryEntry::new(
                            Utc::now(),
                            "system",
                            orbit_types::workflow::UNMET_CRITERIA_REPORTED_EVENT,
                        )
                        .with_note(Some(report.to_string())),
                    ],
                    ..Default::default()
                },
            )
            .unwrap();
    };

    // Exact published-head merge with an unrelated reviewed candidate.
    {
        let (mut f, checkout) = stopped_review_publication();
        let exact_head = f.head.clone();
        let other_head = commit_file(&checkout, "unmerged.txt", "unmerged\n", "Reviewed later");
        record_review_certificate(&f, &checkout, &other_head, |_, _| {});
        git(&checkout, &["reset", "-q", "--hard", &exact_head]);
        report_required_checks(&f);
        let (forge, _) = squash_merged_at(&mut f, &checkout, &exact_head);
        assert_eq!(sweep(&f).len(), 1);
        assert_status(&f, TaskStatus::Done, "exact published head");
        assert!(sweep(&f).is_empty());
        assert_eq!(forge.state().merged_list_reads, 1);
        assert_eq!(forge.state().check_reads, 1);
        assert!(refusals(&f).is_empty());
    }

    // Genuine merged replacement whose first sweep lacks passing checks.
    {
        let (mut f, checkout) = stopped_review_publication();
        let replacement_head = resolve_conflict(&f, &checkout);
        record_review_certificate(&f, &f.repo, &replacement_head, |_, _| {});
        report_required_checks(&f);
        let (forge, _) = squash_merged_at(&mut f, &checkout, &replacement_head);
        forge.state().merged_checks = None;
        assert_eq!(sweep(&f).len(), 1);
        assert_status(&f, TaskStatus::Done, "replacement proof");
        assert_eq!(
            history(&f)
                .iter()
                .filter(|entry| entry.event == "merged_delivery_follow_up")
                .count(),
            1
        );
        assert!(sweep(&f).is_empty());
    }
}

crate::scenario_table!(
    handoff_landing_regressions,
    replacement_settlement_reads_owed_checks,
    replacement_settlement_fetches_the_reviewed_head,
    replacement_settlement_records_the_remaining_work,
    exact_and_replacement_heads_settle_once_with_bound_evidence,
    a_resolved_conflict_settles_only_on_a_verified_successor_or_bound_review,
    a_stopped_completion_settles_only_on_a_provable_merged_head,
    owner_lands_green_handoff_and_refusals_change_nothing,
    a_dashboard_lands_a_handoff_with_the_operator_session,
    a_change_before_the_decision_merge_refuses_the_landing,
    a_held_task_refuses_the_decision_landing,
    handoff_decision_refuses_unreported_inconclusive_or_unreadable_checks,
    a_competing_decision_during_the_merge_settles_from_the_merge,
    requeued_failure_handoff_settles_after_external_merge,
    requeued_failure_handoff_needs_its_recorded_head_to_settle,
    requeued_failure_handoff_settles_after_a_verified_merge_under_review_policy,
    a_change_during_the_check_read_keeps_a_requeued_handoff_open,
    required_review_hides_land_for_an_unreviewed_handoff,
    handoff_landing_reads_draft_and_checks_from_the_real_forge_adapter,
    periodic_settlement_recovers_a_stopped_completion_during_rest_rate_limiting,
    a_moved_stopped_publication_is_not_merged_and_asks_for_the_discard_in_time,
    a_refused_merged_publication_records_it_once_and_raises_clearable_attention,
    hand_resolved_local_merge_has_an_explicit_operator_close,
    refreshed_handoff_head_lands_once_and_a_changed_head_is_refused,
    an_interrupted_publication_refreshed_clean_lands_through_land,
);
